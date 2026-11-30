// SPDX-License-Identifier: GPL-3.0-or-later
use super::{Startup, replace_file, run, task::task_xml};
use std::{
    ffi::OsString,
    fs,
    io::ErrorKind,
    os::windows::{ffi::OsStringExt, fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    ptr,
};
use windows_sys::Win32::{
    System::Threading::CREATE_NO_WINDOW,
    UI::Shell::{CSIDL_PROGRAM_FILES, CSIDL_SYSTEM, SHGetFolderPathW},
};

pub(super) const EXECUTABLE: &str = "cmp-voltage-startup.exe";

fn shell_folder(id: u32) -> Result<PathBuf, String> {
    let mut path = [0u16; 260];
    // SAFETY: SHGetFolderPathW writes its MAX_PATH result into the supplied buffer.
    let hr = unsafe {
        SHGetFolderPathW(
            ptr::null_mut(),
            id as i32,
            ptr::null_mut(),
            0,
            path.as_mut_ptr(),
        )
    };
    if hr < 0 {
        return Err(format!(
            "Cannot locate the Windows system folder (HRESULT {hr:#010x})"
        ));
    }
    let end = path
        .iter()
        .position(|&c| c == 0)
        .ok_or("Invalid Windows system directory")?;
    let path = PathBuf::from(OsString::from_wide(&path[..end]));
    if !path.is_absolute() {
        return Err("Windows did not report an absolute system directory".into());
    }
    Ok(path)
}

fn system_command(executable: &str) -> Result<Command, String> {
    let mut command = Command::new(shell_folder(CSIDL_SYSTEM)?.join(executable));
    command.creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}

fn account_sid() -> Result<String, String> {
    let output = system_command("whoami.exe")?
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .map_err(|e| format!("Cannot identify the Windows account: {e}"))?;
    if !output.status.success() {
        return Err("Cannot identify the Windows account".into());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let sid = text
        .trim()
        .rsplit(',')
        .next()
        .unwrap_or_default()
        .trim()
        .trim_matches('"');
    if !sid.strip_prefix("S-1-").is_some_and(|v| {
        v.split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    }) {
        return Err("Windows returned an invalid account SID".into());
    }
    Ok(sid.into())
}

pub(super) fn location() -> Result<Startup, String> {
    let account = account_sid()?;
    let directory = shell_folder(CSIDL_PROGRAM_FILES)?
        .join("CMP Voltage Startup")
        .join(&account);
    Ok(Startup { directory, account })
}

pub(super) fn running_executable() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| e.to_string())
}

fn check_protected(path: &Path) -> Result<(), String> {
    const REPARSE_POINT: u32 = 0x400;
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && m.file_attributes() & REPARSE_POINT == 0 => Ok(()),
        Ok(_) => Err("The Windows startup directory cannot be a junction or symbolic link".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Cannot inspect the Windows startup directory: {e}")),
    }
}

pub(super) fn check_directory(startup: &Startup) -> Result<(), String> {
    check_protected(
        startup
            .directory
            .parent()
            .ok_or("Missing parent directory")?,
    )?;
    check_protected(&startup.directory)
}

pub(super) fn prepare_directory(startup: &Startup) -> Result<(), String> {
    check_directory(startup)?;
    fs::create_dir_all(&startup.directory)
        .map_err(|e| format!("Cannot create the Windows startup directory: {e}"))?;
    check_directory(startup)
}

pub(super) fn enable(startup: &Startup, executable: &Path) -> Result<(), String> {
    let path = startup.directory.join("task.xml");
    let executable = executable
        .to_str()
        .ok_or("Invalid startup executable path")?;
    let xml = task_xml(&startup.account, executable);
    let data: Vec<_> = std::iter::once(0xfeff_u16)
        .chain(xml.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    replace_file(&path, &mut data.as_slice(), 0o644)?;
    run(
        system_command("schtasks.exe")?
            .args(["/Create", "/TN", &task_name(startup), "/XML"])
            .arg(&path)
            .arg("/F"),
        "Register Windows sign-in task",
    )
}

pub(super) fn disable(startup: &Startup) -> Result<(), String> {
    run(
        system_command("schtasks.exe")?.args(["/Delete", "/TN", &task_name(startup), "/F"]),
        "Remove Windows sign-in task",
    )
}

fn task_name(startup: &Startup) -> String {
    format!("CMP Voltage Startup {}", startup.account)
}
