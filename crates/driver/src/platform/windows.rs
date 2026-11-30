// SPDX-License-Identifier: GPL-3.0-or-later
use libloading::{
    Library,
    os::windows::{LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library as Dll},
};
use std::{
    env,
    error::Error,
    ffi::{OsStr, OsString},
    io,
    marker::PhantomData,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    ptr,
    rc::Rc,
};
use windows_sys::{
    Win32::{
        Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
        UI::Shell::{CSIDL_PROGRAM_FILES, SHGetFolderPathW},
    },
    core::w,
};

#[cfg(not(target_pointer_width = "64"))]
compile_error!("The Windows backend requires a 64-bit target for nvapi64.dll.");

fn load(path: &OsStr, flags: u32) -> Result<Library, String> {
    // SAFETY: callers select an NVIDIA DLL from System32 or a system-resolved
    // Program Files path. The owning driver session keeps it loaded.
    unsafe { Dll::load_with_flags(path, flags) }
        .map(Into::into)
        .map_err(|e| {
            let detail = e
                .source()
                .map(ToString::to_string)
                .unwrap_or_else(|| e.to_string());
            format!(
                "{}: {detail}",
                std::path::Path::new(path)
                    .file_name()
                    .unwrap_or(path)
                    .to_string_lossy()
            )
        })
}

fn legacy_nvml() -> Option<PathBuf> {
    let mut buf = [0u16; 260];
    // SAFETY: SHGetFolderPathW writes at most MAX_PATH wide characters to buf.
    let hr = unsafe {
        SHGetFolderPathW(
            ptr::null_mut(),
            CSIDL_PROGRAM_FILES as i32,
            ptr::null_mut(),
            0,
            buf.as_mut_ptr(),
        )
    };
    if hr < 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0)?;
    let dir = PathBuf::from(OsString::from_wide(&buf[..len]));
    if !dir.is_absolute() {
        return None;
    }
    Some(
        dir.join("NVIDIA Corporation")
            .join("NVSMI")
            .join("nvml.dll"),
    )
}

pub(crate) fn nvml_library() -> Result<Library, String> {
    load(OsStr::new("nvml.dll"), LOAD_LIBRARY_SEARCH_SYSTEM32).or_else(|system_error| {
        if let Some(path) = legacy_nvml().filter(|p| p.is_file()) {
            load(
                path.as_os_str(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
            .map_err(|e| format!("Cannot load NVML (System32: {system_error}; NVSMI: {e})"))
        } else {
            Err(format!(
                "Cannot load NVML from the installed NVIDIA driver: {system_error}"
            ))
        }
    })
}

pub(crate) fn nvapi_library() -> Result<Library, String> {
    load(OsStr::new("nvapi64.dll"), LOAD_LIBRARY_SEARCH_SYSTEM32)
        .map_err(|e| format!("Cannot load NVAPI from System32: {e}"))
}

pub(crate) fn default_profile_path() -> Result<PathBuf, String> {
    env::current_exe()
        .map(|p| p.with_file_name("profiles.conf"))
        .map_err(|e| e.to_string())
}

// NV-CONTROL is provided by the Linux display driver.
pub(crate) fn display_voltage(_: Option<&str>) -> Option<f64> {
    None
}

pub(crate) struct WriterLock {
    handle: OwnedHandle,
    // A Windows mutex must be released by the thread that acquired it.
    _thread: PhantomData<Rc<()>>,
}
impl Drop for WriterLock {
    fn drop(&mut self) {
        // SAFETY: constructed only after acquiring this live handle on this thread.
        unsafe { ReleaseMutex(self.handle.as_raw_handle()) };
    }
}
pub(crate) fn writer_lock() -> Result<WriterLock, String> {
    // SAFETY: the mutex name is a static UTF-16 string, with default security
    // attributes. Initial ownership is false even when the mutex is newly created.
    let raw = unsafe { CreateMutexW(ptr::null(), 0, w!("Global\\cmp-tune-writer")) };
    if raw.is_null() {
        return Err(format!(
            "Cannot open tuning mutex: {}",
            io::Error::last_os_error()
        ));
    }
    // SAFETY: CreateMutexW transferred ownership of this non-null kernel handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: handle stays alive for the entire wait and through lock release.
    match unsafe { WaitForSingleObject(handle.as_raw_handle(), 30_000) } {
        WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(WriterLock {
            handle,
            _thread: PhantomData,
        }),
        WAIT_TIMEOUT => Err("Timed out waiting for another tuning process".into()),
        _ => Err(format!(
            "Cannot acquire tuning mutex: {}",
            io::Error::last_os_error()
        )),
    }
}
