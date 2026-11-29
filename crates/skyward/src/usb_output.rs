//! Guard paths written on a temporarily writable USB mount.

use anyhow::{ensure, Context, Result};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path};

#[cfg(target_os = "android")]
pub fn check(mount: &Path, into: &Path) -> Result<()> {
    ensure!(skyward_block::mount::visible(mount)?.is_some_and(|m| m.root == Path::new("/")),
        "no USB filesystem mounted at {}", mount.display());
    direct_dirs(mount, into)
}

pub(crate) fn direct_dirs(mount: &Path, into: &Path) -> Result<()> {
    let relative = into.strip_prefix(mount).context("output is outside the USB mount")?;
    let mut path = mount.to_path_buf();
    for item in relative.components() {
        let Component::Normal(name) = item else {
            anyhow::bail!("output is outside the USB mount");
        };
        path.push(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) => ensure!(meta.is_dir(), "{} is not a direct directory", path.display()),
            Err(e) if e.kind() == ErrorKind::NotFound => {},
            Err(e) => return Err(e).with_context(|| format!("look at {}", path.display())),
        }
    }
    Ok(())
}

/// Run the write and put the drive back into its usual read-only state.
#[cfg(target_os = "android")]
pub fn writable<T>(mount: &Path, write: impl FnOnce() -> Result<T>) -> Result<T> {
    use skyward_block::mount::remount_writable;
    remount_writable(mount, true)?;
    match (write(), remount_writable(mount, false)) {
        (result, Ok(())) => result,
        (Ok(_), Err(error)) => Err(error),
        (Err(error), Err(remount)) => Err(error.context(format!("remount USB read-only: {remount:#}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_output_rejects_paths_that_leave_the_mount() {
        let drive = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let mount = drive.path();
        assert!(direct_dirs(mount, &mount.join("Skyward/logs")).is_ok());
        assert!(direct_dirs(mount, &mount.join("../logs")).is_err());
        std::os::unix::fs::symlink(elsewhere.path(), mount.join("Skyward")).unwrap();
        assert!(direct_dirs(mount, &mount.join("Skyward/logs")).is_err());
    }
}
