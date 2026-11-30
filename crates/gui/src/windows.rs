// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    ffi::OsStr,
    io, iter,
    mem::size_of,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr,
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_CANCELLED, WAIT_OBJECT_0},
        System::{
            Com::{
                COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
            },
            Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject},
        },
        UI::{
            Shell::{
                SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
            },
            WindowsAndMessaging::{
                MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MessageBoxW, SW_SHOWNORMAL,
            },
        },
    },
    core::w,
};

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(iter::once(0)).collect()
}

// ShellExecuteEx takes a single Windows argument string. Double backslashes
// before a quote (including the closing delimiter) according to the argv rules.
fn quote_argument(value: &str) -> String {
    let mut quoted = String::from("\"");
    let mut slashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        if ch == '"' {
            quoted.extend(iter::repeat_n('\\', slashes * 2 + 1));
        } else {
            quoted.extend(iter::repeat_n('\\', slashes));
        }
        quoted.push(ch);
        slashes = 0;
    }
    quoted.extend(iter::repeat_n('\\', slashes * 2));
    quoted.push('"');
    quoted
}

pub fn authorize(flag: &str, json: &str) -> Result<String, String> {
    let child = launch(&[flag, json])?;
    // SAFETY: the process handle remains live for the wait and exit query.
    if unsafe { WaitForSingleObject(child.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error().to_string());
    }
    match exit_code(&child)?.ok_or("The tuning helper is still running")? {
        0 => Ok("Settings applied.".into()),
        1 => Err(
            "Settings could not be applied. The tuning helper displayed the driver error.".into(),
        ),
        code => Err(format!("The tuning helper exited with code {code}.")),
    }
}

pub fn launch(arguments: &[&str]) -> Result<OwnedHandle, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = wide(exe.as_os_str());
    let args = arguments
        .iter()
        .map(|arg| quote_argument(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let args = wide(OsStr::new(&args));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: exe.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: this dedicated worker owns its COM apartment through ShellExecuteExW.
    let hr = unsafe {
        CoInitializeEx(
            ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    if hr < 0 {
        return Err(format!(
            "Could not initialize the Windows shell (HRESULT {hr:#010x})."
        ));
    }
    // SAFETY: the structure and NUL-terminated argument buffers live through the call.
    let launched = unsafe { ShellExecuteExW(&mut info) };
    let launch_error = (launched == 0).then(io::Error::last_os_error);
    // SAFETY: balances the successful CoInitializeEx call on this same worker.
    unsafe { CoUninitialize() };
    if let Some(err) = launch_error {
        return Err(if err.raw_os_error() == Some(ERROR_CANCELLED as i32) {
            "Administrator authorization was cancelled.".into()
        } else {
            format!("Could not start the tuning helper: {err}")
        });
    }
    if info.hProcess.is_null() {
        return Err("The tuning helper did not return a process handle.".into());
    }
    // SAFETY: SEE_MASK_NOCLOSEPROCESS transfers this kernel handle to the caller.
    Ok(unsafe { OwnedHandle::from_raw_handle(info.hProcess) })
}

pub fn exit_code(child: &OwnedHandle) -> Result<Option<u32>, String> {
    let handle = child.as_raw_handle();
    // SAFETY: the process handle remains live through both calls.
    match unsafe { WaitForSingleObject(handle, 0) } {
        WAIT_OBJECT_0 => (),
        windows_sys::Win32::Foundation::WAIT_TIMEOUT => return Ok(None),
        _ => return Err(io::Error::last_os_error().to_string()),
    }
    let mut code = 0;
    // SAFETY: handle is valid and code is writable for one DWORD.
    if unsafe { GetExitCodeProcess(handle, &mut code) } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(Some(code))
}

// An elevated process has no inherited console. Display driver failures and
// partial-support notices in the helper so their full text reaches the user.
pub fn message(text: &str, error: bool) {
    let text = wide(OsStr::new(text));
    let style = if error {
        MB_ICONERROR
    } else {
        MB_ICONINFORMATION
    };
    // SAFETY: both strings are NUL-terminated and valid until the dialog returns.
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            text.as_ptr(),
            w!("CMP Voltage"),
            MB_OK | style,
        )
    };
}
