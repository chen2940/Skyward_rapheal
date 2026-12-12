//! Guard backup and export paths below a storage mount.

use anyhow::{ensure, Context, Result};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

#[cfg(target_os = "android")]
pub fn check(mount: &Path, into: &Path) -> Result<()> {
    ensure!(skyward_block::mount::visible(mount)?.is_some_and(|m| m.root == Path::new("/")),
        "no USB filesystem mounted at {}", mount.display());
    direct_dirs(mount, into)
}

pub(crate) fn direct_dirs(mount: &Path, into: &Path) -> Result<()> {
    check_dirs(mount, into, None, true)
}

pub(crate) fn direct_dirs_on_volume(mount: &Path, path: &Path, allow_missing: bool) -> Result<()> {
    let volume = fs::metadata(mount).with_context(|| format!("look at {}", mount.display()))?.dev();
    check_dirs(mount, path, Some(volume), allow_missing)
}

fn check_dirs(mount: &Path, into: &Path, volume: Option<u64>, allow_missing: bool) -> Result<()> {
    let relative = into.strip_prefix(mount).with_context(|| format!("{} is outside {}", into.display(), mount.display()))?;
    let mut path = mount.to_path_buf();
    for item in relative.components() {
        let Component::Normal(name) = item else {
            anyhow::bail!("{} is outside {}", into.display(), mount.display());
        };
        path.push(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                ensure!(meta.is_dir(), "{} is not a direct directory", path.display());
                ensure!(volume.is_none_or(|device| device == meta.dev()), "{} is on a different volume", path.display());
            }
            Err(error) if allow_missing && error.kind() == ErrorKind::NotFound => {},
            Err(e) => return Err(e).with_context(|| format!("look at {}", path.display())),
        }
    }
    Ok(())
}

pub(crate) fn ensure_storage_dirs(root: &Path, into: &Path, create: impl Fn(&Path) -> Result<()>) -> Result<()> {
    direct_dirs_on_volume(root, into, true)?;
    let relative = into.strip_prefix(root)?;
    let mut path = root.to_path_buf();
    for component in relative.components() {
        path.push(component);
        if let Err(error) = fs::symlink_metadata(&path) {
            if error.kind() != ErrorKind::NotFound {
                return Err(error).with_context(|| format!("look at {}", path.display()));
            }
            create(&path)?;
        }
        direct_dirs_on_volume(root, &path, false)?;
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
    fn shared_output_folders_are_created_once_and_existing_contents_are_kept() -> Result<()> {
        let storage = tempfile::tempdir()?;
        let root = storage.path();
        let paths = ["Skyward/logs", "Skyward/backups", "Skyward/wallpaper", "DCIM/Screenshots", "Skyward/plugin", "Skyward/Download"];
        for relative in paths {
            ensure_storage_dirs(root, &root.join(relative), |path| Ok(fs::create_dir(path)?))?;
        }
        let log = root.join("Skyward/logs/old.log");
        fs::write(&log, b"keep")?;
        for relative in paths {
            ensure_storage_dirs(root, &root.join(relative), |_| panic!("directory already exists"))?;
        }
        assert_eq!(fs::read(log)?, b"keep");
        Ok(())
    }

    #[test]
    fn shared_output_folders_do_not_follow_links_or_replace_files() -> Result<()> {
        let storage = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let root = storage.path();
        let skyward = root.join("Skyward");
        std::os::unix::fs::symlink(outside.path(), &skyward)?;
        let create = |path: &Path| Ok(fs::create_dir(path)?);
        assert!(ensure_storage_dirs(root, &skyward.join("logs"), create).is_err());
        assert!(!outside.path().join("logs").exists());
        fs::remove_file(&skyward)?;
        fs::create_dir(&skyward)?;
        let blocked = skyward.join("logs");
        fs::write(&blocked, b"user file")?;
        assert!(ensure_storage_dirs(root, &blocked, create).is_err());
        assert_eq!(fs::read(blocked)?, b"user file");
        ensure_storage_dirs(root, &skyward.join("wallpaper"), create)?;
        Ok(())
    }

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

    #[test]
    fn first_backup_can_create_its_base_but_restore_requires_an_existing_folder() {
        let storage = tempfile::tempdir().unwrap();
        let root = storage.path();
        let base = root.join(skyward_backup::FOLDER);
        let backup = base.join("20261201-120000");
        assert!(!base.exists());
        direct_dirs_on_volume(root, &base, true).unwrap();
        fs::create_dir_all(&base).unwrap();
        let missing = direct_dirs_on_volume(root, &backup, false).unwrap_err();
        assert_eq!(missing.downcast_ref::<std::io::Error>().unwrap().kind(), ErrorKind::NotFound);
        assert!(missing.to_string().contains(&backup.display().to_string()));
        fs::create_dir(&backup).unwrap();
        direct_dirs_on_volume(root, &backup, false).unwrap();
    }

    #[test]
    fn a_missing_backup_folder_cannot_be_created_through_a_symlink() {
        let storage = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let root = storage.path();
        std::os::unix::fs::symlink(elsewhere.path(), root.join("Skyward")).unwrap();
        let into = root.join(skyward_backup::FOLDER);
        assert!(direct_dirs_on_volume(root, &into, true).is_err());
        assert!(direct_dirs_on_volume(root, &into, false).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_existing_parent_on_a_different_volume_is_rejected() {
        let error = direct_dirs_on_volume(Path::new("/"), Path::new("/proc/Skyward/backups"), true).unwrap_err();
        assert_eq!(error.to_string(), "/proc is on a different volume");
    }
}
