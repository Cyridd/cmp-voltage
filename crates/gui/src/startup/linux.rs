// SPDX-License-Identifier: GPL-3.0-or-later
use super::{Startup, replace_file, run};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

pub(super) const EXECUTABLE: &str = "cmp-voltage-startup";
const UNIT: &str = "cmp-voltage-startup.service";
const UNIT_SOURCE: &str = include_str!("../../../../packaging/systemd/cmp-voltage-startup.service");

pub(super) fn location() -> Result<Startup, String> {
    Ok(Startup {
        directory: "/var/lib/cmp-voltage".into(),
    })
}

pub(super) fn running_executable() -> Result<PathBuf, String> {
    Ok("/proc/self/exe".into())
}

pub(super) fn check_directory(startup: &Startup) -> Result<(), String> {
    match fs::symlink_metadata(&startup.directory) {
        Ok(m) if m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0 => Ok(()),
        Ok(_) => Err("The startup directory must be owned and writable only by root".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Cannot inspect the startup directory: {e}")),
    }
}

pub(super) fn prepare_directory(startup: &Startup) -> Result<(), String> {
    match fs::create_dir(&startup.directory) {
        Ok(()) => fs::set_permissions(&startup.directory, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("Cannot set startup directory permissions: {e}"))?,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
        Err(e) => return Err(format!("Cannot create the startup directory: {e}")),
    }
    check_directory(startup)
}

pub(super) fn enable(_: &Startup, _: &Path) -> Result<(), String> {
    let path = Path::new("/etc/systemd/system").join(UNIT);
    replace_file(&path, &mut UNIT_SOURCE.as_bytes(), 0o644)?;
    run(
        Command::new("/usr/bin/systemctl").arg("daemon-reload"),
        "Reload systemd units",
    )?;
    run(
        Command::new("/usr/bin/systemctl").args(["reenable", UNIT]),
        "Enable systemd startup service",
    )
}

pub(super) fn disable(_: &Startup) -> Result<(), String> {
    run(
        Command::new("/usr/bin/systemctl").args(["disable", UNIT]),
        "Disable systemd startup service",
    )
}

#[cfg(test)]
#[test]
fn systemd_unit_runs_at_boot_and_after_resume() {
    for target in [
        "multi-user.target",
        "suspend.target",
        "hibernate.target",
        "hybrid-sleep.target",
        "suspend-then-hibernate.target",
    ] {
        assert!(
            UNIT_SOURCE.contains(target),
            "systemd unit must include {target}"
        );
    }
    assert!(!UNIT_SOURCE.contains("RemainAfterExit"));
}
