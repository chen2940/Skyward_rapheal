use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::{CStr, CString},
    fs::{File, Permissions},
    io,
    os::{fd::{AsRawFd, FromRawFd, OwnedFd}, unix::fs::{MetadataExt, PermissionsExt}},
    path::Path,
};

pub(super) const BROWSER_UID: u32 = 99090;

pub(crate) struct Downloads {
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
    pub(crate) fn new(storage: &Path, owner: u32) -> Result<Self> {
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

    pub(crate) fn fd(&self) -> &OwnedFd { &self.staging }

    pub(super) fn session_name(&self) -> &std::ffi::OsStr {
        self._temporary.path().file_name().expect("download session basename")
    }

    fn prepare_publish(&self, name: &str) -> Result<(CString, File)> {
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
        Ok((basename, file))
    }

    /// Only for trusted, digest-verified downloads staged by this process.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn replace_verified(&self, name: &str) -> Result<String> {
        ensure!(self.owner == unsafe { libc::geteuid() }, "untrusted download staging owner");
        let (basename, _file) = self.prepare_publish(name)?;
        super::syscall(unsafe {
            libc::renameat(self.staging.as_raw_fd(), basename.as_ptr(), self.target.as_raw_fd(), basename.as_ptr())
        }).context("replace verified download")?;
        self.target.sync_all()?;
        Ok(name.to_owned())
    }

    pub(crate) fn publish(&self, name: &str) -> Result<String> {
        let (basename, file) = self.prepare_publish(name)?;
        let staging = self.staging.as_raw_fd();
        let source = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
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
    use std::os::unix::fs::{FileExt, symlink};

    #[test]
    fn publishes_large_download_and_discards_unfinished_staging() -> Result<()> {
        let storage = tempfile::tempdir()?;
        let download = Downloads::new(storage.path(), unsafe { libc::geteuid() })?;
        let target = storage.path().join("Skyward/Download");
        let session = target.join(download.session_name());
        let incoming = session.join("incoming");
        let offset = (4_u64 << 30) + 1;
        File::create(incoming.join("large.zip"))?.write_all_at(b"end", offset)?;
        File::create(incoming.join("incomplete.zip"))?.set_len(257_u64 << 20)?;
        assert_eq!(download.publish("large.zip")?, "large.zip");
        drop(download);
        let file = File::open(target.join("large.zip"))?;
        assert_eq!(file.metadata()?.len(), offset + 3);
        let mut tail = [0; 3];
        file.read_exact_at(&mut tail, offset)?;
        assert_eq!(&tail, b"end");
        assert!(!session.exists());
        assert!(!target.join("incomplete.zip").exists());
        assert_eq!(fs::read_dir(&target)?.count(), 1);
        Ok(())
    }

    #[test]
    fn verified_download_replaces_only_its_target() -> Result<()> {
        let storage = tempfile::tempdir()?;
        let download = Downloads::new(storage.path(), unsafe { libc::geteuid() })?;
        let incoming = download._temporary.path().join("incoming");
        let target = storage.path().join("Skyward/Download");
        fs::write(target.join("Magisk.apk"), b"old")?;
        fs::write(target.join("unrelated"), b"keep")?;
        symlink(target.join("unrelated"), incoming.join("Magisk.apk"))?;
        assert!(download.replace_verified("Magisk.apk").is_err());
        assert_eq!(fs::read(target.join("Magisk.apk"))?, b"old");
        fs::remove_file(incoming.join("Magisk.apk"))?;
        fs::write(incoming.join("Magisk.apk"), b"verified")?;
        assert_eq!(download.replace_verified("Magisk.apk")?, "Magisk.apk");
        assert_eq!(fs::read(target.join("Magisk.apk"))?, b"verified");
        assert_eq!(fs::read(target.join("unrelated"))?, b"keep");
        drop(download);
        assert_eq!(fs::read_dir(target)?.count(), 2);
        Ok(())
    }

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
