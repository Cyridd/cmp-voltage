// SPDX-License-Identifier: GPL-3.0-or-later
use crate::backend::Completion;
use cmp_driver::{TrialOutcome, TrialRequest};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, BufRead, Read, Write},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const KEEP: u8 = b'K';

#[derive(Deserialize, Serialize)]
enum Message {
    Started { remaining_ms: u64 },
    Kept,
    Restored,
    Failed(String),
}

pub struct TrialControl {
    pub deadline: Instant,
    input: Box<dyn Write + Send>,
}

impl TrialControl {
    pub fn keep(&mut self) -> Result<(), String> {
        self.input.write_all(&[KEEP]).map_err(|e| e.to_string())
    }
}

fn exchange(
    mut output: impl BufRead,
    input: impl Write + Send + 'static,
    on_started: impl FnOnce(TrialControl) -> bool,
) -> Result<Completion, String> {
    match receive(&mut output)? {
        Message::Started { remaining_ms } if remaining_ms <= cmp_driver::MAX_TRIAL_SECS * 1000 => {
            let control = TrialControl {
                deadline: Instant::now() + Duration::from_millis(remaining_ms),
                input: Box::new(input),
            };
            if !on_started(control) {
                return Err("The curve test window closed".into());
            }
        }
        Message::Failed(error) => return Err(error),
        _ => return Err("Unexpected curve test response".into()),
    }
    match receive(&mut output)? {
        Message::Kept => Ok(Completion::Applied(
            "Curve test kept. Settings verified.".into(),
        )),
        Message::Restored => Ok(Completion::Restored),
        Message::Failed(error) => Err(error),
        Message::Started { .. } => Err("Unexpected curve test response".into()),
    }
}

fn receive(stream: &mut impl BufRead) -> Result<Message, String> {
    let mut line = String::new();
    if stream.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
        return Err("The curve test helper closed without reporting the result".into());
    }
    serde_json::from_str(&line).map_err(|e| format!("Invalid curve test response: {e}"))
}

fn send(stream: &mut impl Write, message: &Message) -> io::Result<()> {
    serde_json::to_writer(&mut *stream, message)?;
    stream.write_all(b"\n")?;
    stream.flush()
}

pub fn helper(
    json: &str,
    mut input: impl Read + Send + 'static,
    mut output: impl Write,
) -> Result<(), String> {
    let result = serde_json::from_str(json)
        .map_err(|e| e.to_string())
        .and_then(|request| {
            cmp_driver::trial_curve(request, |deadline| {
                let (tx, rx) = mpsc::channel();
                if thread::Builder::new()
                    .name("cmp-keep".into())
                    .spawn(move || {
                        let mut byte = [0];
                        let keep = input.read_exact(&mut byte).is_ok() && byte[0] == KEEP;
                        let _ = tx.send(keep);
                    })
                    .is_err()
                {
                    return false;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if send(
                    &mut output,
                    &Message::Started {
                        remaining_ms: remaining.as_millis() as u64,
                    },
                )
                .is_err()
                {
                    return false;
                }
                rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) == Ok(true)
            })
        });
    let message = match result {
        Ok(TrialOutcome::Kept) => Message::Kept,
        Ok(TrialOutcome::Restored) => Message::Restored,
        Err(error) => Message::Failed(error),
    };
    let delivery = send(&mut output, &message);
    match (message, delivery) {
        (Message::Failed(error), Err(_)) => Err(error),
        _ => Ok(()),
    }
}

#[cfg(target_os = "linux")]
pub fn start(
    request: TrialRequest,
    on_started: impl FnOnce(TrialControl) -> bool,
) -> Result<Completion, String> {
    use std::{
        io::BufReader,
        os::unix::process::CommandExt,
        process::{Command, Stdio},
    };
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let json = serde_json::to_string(&request).map_err(|e| e.to_string())?;
    let mut child = Command::new("/usr/bin/pkexec")
        .args(["--disable-internal-agent"])
        .arg(exe)
        .args(["--trial", &json])
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let input = child.stdin.take().ok_or("Missing curve test input")?;
    let output = child.stdout.take().ok_or("Missing curve test output")?;
    let result = exchange(BufReader::new(output), input, on_started);
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!(
            "Curve test authorization or helper failed: {status}"
        ));
    }
    result
}

#[cfg(any(windows, test))]
mod windows_transport {
    #[cfg(windows)]
    use super::{Completion, TrialControl, TrialRequest, exchange, helper};
    #[cfg(windows)]
    use std::{io, io::BufReader, net::Ipv4Addr, net::TcpListener, thread, time::Instant};
    use std::{
        io::{Read, Write},
        net::TcpStream,
        time::Duration,
    };

    #[cfg(windows)]
    const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
    const HELPER_NONCE_TIMEOUT: Duration = Duration::from_millis(500);

    // The helper connects out to the port owned by the requesting GUI. Each
    // end proves knowledge of a different nonce from the elevated invocation.
    #[cfg(windows)]
    pub fn start(
        request: TrialRequest,
        on_started: impl FnOnce(TrialControl) -> bool,
    ) -> Result<Completion, String> {
        let mut random = [0_u8; 32];
        getrandom::fill(&mut random).map_err(|e| e.to_string())?;
        let nonce: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let (helper_nonce, gui_nonce) = nonce.split_at(32);
        let port_listener =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
        port_listener
            .set_nonblocking(true)
            .map_err(|e| e.to_string())?;
        let port = port_listener
            .local_addr()
            .map_err(|e| e.to_string())?
            .port()
            .to_string();
        let json = serde_json::to_string(&request).map_err(|e| e.to_string())?;
        let child = crate::windows::launch(&["--trial", &port, &nonce, &json])?;
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        loop {
            if let Some(code) = crate::windows::exit_code(&child)? {
                return Err(format!("The curve test helper exited with code {code}."));
            }
            if Instant::now() >= deadline {
                return Err("Could not connect to the elevated curve test helper".into());
            }
            match port_listener.accept() {
                Ok((stream, _)) => {
                    let Some(stream) = accept_helper(stream, helper_nonce, gui_nonce)? else {
                        continue;
                    };
                    let input = stream.try_clone().map_err(|e| e.to_string())?;
                    return exchange(BufReader::new(stream), input, on_started);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20))
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    fn accept_helper(
        mut stream: TcpStream,
        helper_nonce: &str,
        gui_nonce: &str,
    ) -> Result<Option<TcpStream>, String> {
        // Winsock can inherit the listener's nonblocking mode on accept.
        stream.set_nonblocking(false).map_err(|e| e.to_string())?;
        configure(&stream, Some(HELPER_NONCE_TIMEOUT))?;
        if receive_nonce(&mut stream, helper_nonce).is_err() {
            return Ok(None);
        }
        stream
            .write_all(gui_nonce.as_bytes())
            .map_err(|e| e.to_string())?;
        stream.set_read_timeout(None).map_err(|e| e.to_string())?;
        Ok(Some(stream))
    }

    #[cfg(windows)]
    pub fn run(port: &str, nonce: &str, json: &str) -> Result<(), String> {
        let port = port.parse::<u16>().map_err(|_| "Invalid curve test port")?;
        if nonce.len() != 64 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid curve test nonce".into());
        }
        let (helper_nonce, gui_nonce) = nonce.split_at(32);
        let mut stream =
            TcpStream::connect((Ipv4Addr::LOCALHOST, port)).map_err(|e| e.to_string())?;
        configure(&stream, Some(HANDSHAKE_TIMEOUT))?;
        stream
            .write_all(helper_nonce.as_bytes())
            .map_err(|e| e.to_string())?;
        receive_nonce(&mut stream, gui_nonce)?;
        stream.set_read_timeout(None).map_err(|e| e.to_string())?;
        let input = stream.try_clone().map_err(|e| e.to_string())?;
        helper(json, input, stream)
    }

    fn configure(stream: &TcpStream, timeout: Option<Duration>) -> Result<(), String> {
        stream
            .set_nodelay(true)
            .and_then(|()| stream.set_read_timeout(timeout))
            .and_then(|()| stream.set_write_timeout(timeout))
            .map_err(|e| e.to_string())
    }

    fn receive_nonce(stream: &mut TcpStream, expected: &str) -> Result<(), String> {
        let mut bytes = [0; 32];
        stream.read_exact(&mut bytes).map_err(|e| e.to_string())?;
        if bytes != expected.as_bytes() {
            return Err("Invalid curve test connection".into());
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::trial::{Completion, KEEP, Message, exchange, send};
        use std::{
            io::{BufReader, ErrorKind},
            net::{Ipv4Addr, TcpListener},
            sync::mpsc,
            thread,
        };

        #[test]
        fn accepted_socket_waits_for_the_helper_after_authentication() {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let address = listener.local_addr().unwrap();
            let helper_nonce = "a".repeat(32);
            let gui_nonce = "b".repeat(32);
            let (proceed, ready) = mpsc::channel();
            let peer = thread::spawn({
                let helper_nonce = helper_nonce.clone();
                let gui_nonce = gui_nonce.clone();
                move || {
                    let mut stream = TcpStream::connect(address).unwrap();
                    configure(&stream, Some(Duration::from_secs(3))).unwrap();
                    ready.recv_timeout(Duration::from_secs(3)).unwrap();
                    stream.write_all(helper_nonce.as_bytes()).unwrap();
                    receive_nonce(&mut stream, &gui_nonce).unwrap();
                    thread::sleep(HELPER_NONCE_TIMEOUT + Duration::from_millis(100));
                    send(
                        &mut stream,
                        &Message::Started {
                            remaining_ms: 29_999,
                        },
                    )
                    .unwrap();
                    let mut keep = [0];
                    stream.read_exact(&mut keep).unwrap();
                    assert_eq!(keep, [KEEP]);
                    send(&mut stream, &Message::Kept).unwrap();
                }
            });

            let (mut stream, _) = listener.accept().unwrap();
            stream.set_nonblocking(true).unwrap();
            assert_eq!(
                stream.read(&mut [0]).unwrap_err().kind(),
                ErrorKind::WouldBlock
            );
            proceed.send(()).unwrap();
            let stream = accept_helper(stream, &helper_nonce, &gui_nonce)
                .unwrap()
                .expect("helper should authenticate");
            let input = stream.try_clone().unwrap();
            let result = exchange(BufReader::new(stream), input, |mut control| {
                control.keep().unwrap();
                true
            });
            assert!(matches!(result, Ok(Completion::Applied(_))));
            peer.join().unwrap();
        }
    }
}

#[cfg(windows)]
pub use windows_transport::{run, start};

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        io::Cursor,
        sync::{Arc, Mutex},
    };

    #[derive(Clone, Default)]
    struct Input(Arc<Mutex<Vec<u8>>>);
    impl Write for Input {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn keep_is_sent_only_when_requested_and_reports_helper_outcome() {
        let input = Input::default();
        let deadline = RefCell::new(None);
        let outcome = exchange(
            Cursor::new(b"{\"Started\":{\"remaining_ms\":29999}}\n\"Kept\"\n"),
            input.clone(),
            |mut control| {
                deadline.replace(Some(control.deadline));
                assert!(input.0.lock().unwrap().is_empty());
                control.keep().unwrap();
                true
            },
        );
        assert!(deadline.into_inner().unwrap() > Instant::now());
        assert!(matches!(outcome, Ok(Completion::Applied(_))));
        assert_eq!(*input.0.lock().unwrap(), [KEEP]);
    }

    #[test]
    fn early_failure_and_restore_are_reported_separately() {
        let input = Input::default();
        let failure = exchange(
            Cursor::new(b"{\"Failed\":\"invalid draft\"}\n"),
            input.clone(),
            |_| panic!("A failed draft cannot start"),
        );
        assert!(matches!(failure, Err(e) if e == "invalid draft"));
        let restored = exchange(
            Cursor::new(b"{\"Started\":{\"remaining_ms\":29999}}\n\"Restored\"\n"),
            input.clone(),
            |_| true,
        );
        assert!(matches!(restored, Ok(Completion::Restored)));
        assert!(input.0.lock().unwrap().is_empty());
    }
}
