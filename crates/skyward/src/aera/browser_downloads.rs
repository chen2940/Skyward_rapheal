use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::{CStr, CString},
    fs::{File, Permissions},
    io,
    os::{fd::{AsRawFd, FromRawFd, OwnedFd}, unix::fs::{MetadataExt, PermissionsExt}},
    path::Path,
};

pub(super) const BROWSER_UID: u32 = 99090;

pub(super) struct Downloads {
    staging: OwnedFd,
    _temporary: tempfile::TempDir,
    target: File,
    owner: u32,
}

fn child_dir(parent: &File, name: &CStr) -> Result<File> {
    let parent_fd = parent.as_raw_fd();
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    let mut fd = unsafe { libc::openat(parent_fd, name.as_ptr(), flags) };
    let mut created = false;
    if fd < 0 && io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
        if unsafe { libc::mkdirat(parent_fd, name.as_ptr(), 0o700) } == 0 {
            created = true;
        } else {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::AlreadyExists { return Err(error.into()); }
        }
        fd = unsafe { libc::openat(parent_fd, name.as_ptr(), flags) };
    }
    let dir = unsafe { File::from_raw_fd(super::syscall(fd)?) };
    let parent_meta = parent.metadata()?;
    ensure!(parent_meta.dev() == dir.metadata()?.dev(), "download directory is on a different volume");
    if created {
        super::syscall(unsafe { libc::fchown(fd, parent_meta.uid(), parent_meta.gid()) })?;
        dir.set_permissions(Permissions::from_mode(parent_meta.mode() & 0o2777))?;
    }
    Ok(dir)
}

impl Downloads {
    pub(super) fn new(storage: &Path, owner: u32) -> Result<Self> {
        let target = child_dir(&child_dir(&File::open(storage)?, c"Skyward")?, c"Download")
            .context("open /sdcard/Skyward/Download")?;
        let path = format!("/proc/self/fd/{}", target.as_raw_fd());
        let temporary = tempfile::Builder::new().prefix(".aera-").tempdir_in(path)?;
        let directory = File::open(temporary.path())?;
        let staging = child_dir(&directory, c"incoming")?;
        staging.set_permissions(Permissions::from_mode(0o700))?;
        let fd = staging.as_raw_fd();
        super::syscall(unsafe { libc::fchown(fd, owner, u32::MAX) }).context("set download staging owner")?;
        Ok(Self { staging: staging.into(), _temporary: temporary, target, owner })
    }

    pub(super) fn fd(&self) -> &OwnedFd { &self.staging }

    pub(super) fn session_name(&self) -> &std::ffi::OsStr {
        self._temporary.path().file_name().expect("download session basename")
    }

    pub(super) fn publish(&self, name: &str) -> Result<String> {
        ensure!(!name.is_empty() && name.len() <= 200 && !name.starts_with(['.', ' ']) &&
            name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._- ()".contains(&byte)),
            "invalid download filename");
        let basename = CString::new(name)?;
        let staging = self.staging.as_raw_fd();
        let raw = unsafe { libc::openat(staging, basename.as_ptr(), libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        let file = unsafe { File::from_raw_fd(super::syscall(raw)?) };
        let meta = file.metadata()?;
        ensure!(meta.is_file() && meta.nlink() == 1 && meta.uid() == self.owner, "invalid download file");
        let source = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        let target_meta = self.target.metadata()?;
        let opened = File::open(source.to_str()?)?;
        super::syscall(unsafe { libc::fchown(opened.as_raw_fd(), target_meta.uid(), target_meta.gid()) })?;
        opened.set_permissions(Permissions::from_mode(target_meta.mode() & 0o666))?;
        let (stem, extension) = name.rsplit_once('.').map_or((name, ""), |(stem, _)| (stem, &name[stem.len()..]));
        for index in 1..=1000 {
            let filename = if index == 1 { name.to_owned() } else { format!("{stem} ({index}){extension}") };
            let destination = CString::new(filename.as_str())?;
            if unsafe { libc::linkat(libc::AT_FDCWD, source.as_ptr(), self.target.as_raw_fd(), destination.as_ptr(), libc::AT_SYMLINK_FOLLOW) } == 0 {
                unsafe { libc::unlinkat(staging, basename.as_ptr(), 0); }
                return Ok(filename);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::AlreadyExists { return Err(error).context("save completed download"); }
        }
        bail!("too many downloads with the same name")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn publishes_only_finished_regular_files_without_overwriting() -> Result<()> {
        let storage = tempfile::tempdir()?;
        let download = Downloads::new(storage.path(), unsafe { libc::geteuid() })?;
        let incoming = download._temporary.path().join("incoming");
        let target = storage.path().join("Skyward/Download");
        assert!(!storage.path().join("skyward").exists());
        fs::write(target.join("file.zip"), b"previous")?;
        fs::write(incoming.join("file.zip"), b"download")?;
        fs::write(incoming.join("unfinished"), b"partial")?;
        symlink(target.join("file.zip"), incoming.join("link.zip"))?;
        assert!(download.publish("../file.zip").is_err());
        assert!(download.publish("link.zip").is_err());
        assert_eq!(download.publish("file.zip")?, "file (2).zip");
        assert_eq!(fs::read(target.join("file.zip"))?, b"previous");
        assert_eq!(fs::read(target.join("file (2).zip"))?, b"download");
        drop(download);
        assert_eq!(fs::read_dir(target)?.count(), 2);
        Ok(())
    }

    #[test]
    fn rejects_storage_subdirectory_symlinks() -> Result<()> {
        let storage = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        symlink(outside.path(), storage.path().join("Skyward"))?;
        assert!(Downloads::new(storage.path(), unsafe { libc::geteuid() }).is_err());
        assert_eq!(fs::read_dir(outside.path())?.count(), 0);
        Ok(())
    }
}
