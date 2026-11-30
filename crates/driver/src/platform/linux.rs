// SPDX-License-Identifier: GPL-3.0-or-later
use libloading::Library;
use std::{
    io::ErrorKind,
    os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixDatagram},
    },
    thread,
    time::{Duration, Instant},
};
use std::{
    path::PathBuf,
    process::{Command, Stdio},
};

pub(crate) fn nvml_library() -> Result<Library, String> {
    // SAFETY: load the system NVIDIA driver, whose init/fini are library-managed.
    unsafe { Library::new("libnvidia-ml.so.1") }.map_err(|e| format!("Cannot load NVML: {e}"))
}
pub(crate) fn nvapi_library() -> Result<Library, String> {
    // SAFETY: the driver session owns this library until its final call returns.
    unsafe { Library::new("libnvidia-api.so.1") }.map_err(|e| format!("NVAPI unavailable: {e}"))
}
pub(crate) fn default_profile_path() -> Result<PathBuf, String> {
    Ok("/etc/cmp-tune.conf".into())
}
pub(crate) fn writer_lock() -> Result<UnixDatagram, String> {
    let addr = SocketAddr::from_abstract_name(b"cmp-tune-writer").map_err(|e| e.to_string())?;
    let start = Instant::now();
    loop {
        match UnixDatagram::bind_addr(&addr) {
            Ok(s) => return Ok(s),
            Err(e)
                if e.kind() == ErrorKind::AddrInUse
                    && start.elapsed() < Duration::from_secs(30) =>
            {
                thread::sleep(Duration::from_millis(100))
            }
            Err(e) => return Err(format!("Cannot obtain tuning lock: {e}")),
        }
    }
}
pub(crate) fn display_voltage(uuid: Option<&str>) -> Option<f64> {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return None;
    }
    let target = format!("[gpu:{}]/GPUCurrentCoreVoltage", uuid?);
    let mut child = Command::new("/usr/bin/nvidia-settings")
        .args(["-t", "-q", &target])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let out = child.wait_with_output().ok()?;
                if !out.status.success() {
                    return None;
                }
                let uv = std::str::from_utf8(&out.stdout)
                    .ok()?
                    .trim()
                    .parse::<u32>()
                    .ok()?;
                return (uv > 0).then_some(f64::from(uv) / 1000.);
            }
            Ok(None) if start.elapsed() < Duration::from_secs(3) => {
                thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}
