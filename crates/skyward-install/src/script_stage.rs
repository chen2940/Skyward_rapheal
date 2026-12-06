use anyhow::{Context, Result, ensure};
use std::ffi::{CStr, CString};
use std::fs::DirBuilder;
#[cfg(target_os = "android")]
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Component, Path};
use std::ptr::null;

pub(crate) struct ExecutableStage {
    directory: CString,
    flags: libc::c_ulong,
}

#[cfg(target_os = "android")]
pub(crate) struct InstallScratch {
    _directory: tempfile::TempDir,
    mount: ScratchMount,
}

#[cfg(target_os = "android")]
#[derive(Clone)]
pub(crate) struct ScratchMount {
    source: CString,
    flags: libc::c_ulong,
}

#[cfg(target_os = "android")]
impl InstallScratch {
    pub(crate) fn data(required: u64) -> Result<Self> {
        let volume = Path::new("/data");
        let mounted = skyward_block::mount::visible(volume)?.context("open Data before installing this Raphael ROM")?;
        ensure!(!mounted.read_only && mounted.root == Path::new("/") && matches!(mounted.filesystem.as_str(), "ext4" | "f2fs")
            && fs::canonicalize(volume)? == volume, "this Raphael ROM needs writable physical storage at /data");
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        if unsafe { libc::statvfs(c"/data".as_ptr(), stat.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error()).context("read available space for the Raphael installer");
        }
        let stat = unsafe { stat.assume_init() };
        let free = u128::from(stat.f_bavail) * u128::from(stat.f_frsize);
        ensure!(free >= u128::from(required) + 64 * 1024 * 1024, "not enough free space on /data for the Raphael installer's unpacked files");
        let target = Path::new("/tmp/install");
        match fs::create_dir(target) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("create the Raphael installer mountpoint"),
        }
        ensure!(target.symlink_metadata()?.is_dir() && fs::canonicalize(target)? == target
            && !skyward_block::mount::is_mount_point(target)?, "unexpected existing path at /tmp/install");
        let directory = tempfile::Builder::new().prefix(".skyward-rom-").tempdir_in(volume)?;
        let source = CString::new(directory.path().as_os_str().as_encoded_bytes())?;
        let flags = exec_flags(mount_flags(&source)?);
        Ok(Self { _directory: directory, mount: ScratchMount { source, flags } })
    }

    pub(crate) fn mount(&self) -> ScratchMount { self.mount.clone() }
}

#[cfg(target_os = "android")]
impl ScratchMount {
    pub(crate) fn enter(&self) -> io::Result<()> {
        let target = c"/tmp/install";
        if unsafe { libc::mount(self.source.as_ptr(), target.as_ptr(), null(), libc::MS_BIND, null()) } != 0
            || unsafe { libc::mount(null(), target.as_ptr(), null(), self.flags, null()) } != 0
        {
            return Err(io::Error::last_os_error());
        }
        let flags = mount_flags(target)?;
        if flags & (libc::ST_RDONLY | libc::ST_NOEXEC) != 0
            || flags & (libc::ST_NOSUID | libc::ST_NODEV) != (libc::ST_NOSUID | libc::ST_NODEV)
        {
            return Err(io::Error::from_raw_os_error(libc::EPERM));
        }
        Ok(())
    }

}

enum StageVolume {
    ReadOnly,
    Executable,
    NeedsBind(ExecutableStage),
}

fn is_tmpfs(path: &Path) -> Result<bool> {
    let target = CString::new(path.as_os_str().as_encoded_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::statfs(target.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error()).with_context(|| format!("identify filesystem at {}", path.display()));
    }
    Ok(unsafe { stat.assume_init() }.f_type == libc::TMPFS_MAGIC as _)
}

impl ExecutableStage {
    pub(crate) fn magisk(data: Option<&Path>, cache: Option<&Path>) -> Result<Option<Self>> {
        for (volume, name) in [(data, "adb"), (cache, "data_adb")] {
            let Some(volume) = volume else { continue };
            if name == "adb" && is_tmpfs(volume)? {
                continue;
            }
            match Self::prepare(volume, name)
                .with_context(|| format!("prepare the Magisk work directory under {}", volume.display()))?
            {
                StageVolume::ReadOnly => continue,
                StageVolume::Executable => return Ok(None),
                StageVolume::NeedsBind(stage) => return Ok(Some(stage)),
            }
        }
        Ok(None)
    }

    fn prepare(volume: &Path, name: &str) -> Result<StageVolume> {
        let mut components = Path::new(name).components();
        ensure!(matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none(),
            "expected one staging directory name");
        let metadata = volume.symlink_metadata()?;
        ensure!(metadata.is_dir(), "the staging volume is not a directory");
        let flags = mount_flags(&CString::new(volume.as_os_str().as_encoded_bytes())?)?;
        if flags & libc::ST_RDONLY != 0 {
            return Ok(StageVolume::ReadOnly);
        }
        if flags & libc::ST_NOEXEC == 0 {
            return Ok(StageVolume::Executable);
        }
        let path = volume.join(name);
        match DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).with_context(|| format!("create {}", path.display())),
        }
        let stage = path.symlink_metadata()?;
        ensure!(stage.is_dir() && stage.dev() == metadata.dev() && stage.uid() == 0 && stage.mode() & 0o022 == 0,
            "{} is not a protected directory on the staging volume", path.display());
        let directory = CString::new(path.as_os_str().as_encoded_bytes())?;
        let stage_flags = mount_flags(&directory)?;
        ensure!(stage_flags & libc::ST_RDONLY == 0 && stage_flags & libc::ST_NOEXEC != 0,
            "{} has unexpected mount permissions", path.display());
        Ok(StageVolume::NeedsBind(Self { directory, flags: exec_flags(stage_flags) }))
    }

    pub(crate) fn path(&self) -> &CStr {
        &self.directory
    }

    pub(crate) fn enter(&self) -> io::Result<()> {
        let path = self.directory.as_ptr();
        if unsafe { libc::mount(path, path, null(), libc::MS_BIND, null()) } != 0
            || unsafe { libc::mount(null(), path, null(), self.flags, null()) } != 0
        {
            return Err(io::Error::last_os_error());
        }
        let flags = mount_flags(self.path())?;
        if flags & (libc::ST_RDONLY | libc::ST_NOEXEC) != 0
            || flags & (libc::ST_NOSUID | libc::ST_NODEV) != (libc::ST_NOSUID | libc::ST_NODEV)
        {
            return Err(io::Error::from_raw_os_error(libc::EPERM));
        }
        Ok(())
    }
}

fn mount_flags(path: &CStr) -> io::Result<libc::c_ulong> {
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { stat.assume_init() }.f_flag)
}

fn exec_flags(original: libc::c_ulong) -> libc::c_ulong {
    let mut flags = libc::MS_REMOUNT | libc::MS_BIND | libc::MS_NOSUID | libc::MS_NODEV;
    for (read, mount) in [(libc::ST_NOATIME, libc::MS_NOATIME), (libc::ST_NODIRATIME, libc::MS_NODIRATIME), (libc::ST_RELATIME, libc::MS_RELATIME)] {
        if original & read != 0 {
            flags |= mount;
        }
    }
    flags
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    #[test]
    fn executable_bind_keeps_other_restrictions() {
        let flags = exec_flags(libc::ST_NOEXEC | libc::ST_NOATIME);
        assert_eq!(flags, libc::MS_REMOUNT | libc::MS_BIND | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOATIME);
    }

    #[test]
    #[ignore = "requires Linux CAP_SYS_ADMIN in a private mount namespace"]
    fn magisk_uses_cache_for_read_only_or_temporary_data() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let data = parent.path().join("data");
        let cache = parent.path().join("cache");
        fs::create_dir(&data)?;
        fs::create_dir(&cache)?;
        let data_target = CString::new(data.as_os_str().as_encoded_bytes())?;
        let cache_target = CString::new(cache.as_os_str().as_encoded_bytes())?;
        let noexec = libc::MS_NOEXEC | libc::MS_NOSUID | libc::MS_NODEV;
        assert_eq!(unsafe { libc::unshare(libc::CLONE_NEWNS) }, 0, "{}", io::Error::last_os_error());
        assert_eq!(unsafe { libc::mount(null(), c"/".as_ptr(), null(), libc::MS_REC | libc::MS_PRIVATE, null()) }, 0);
        assert_eq!(unsafe { libc::mount(c"tmpfs".as_ptr(), cache_target.as_ptr(), c"tmpfs".as_ptr(), noexec, null()) }, 0);
        assert_eq!(unsafe { libc::mount(c"ramfs".as_ptr(), data_target.as_ptr(), c"ramfs".as_ptr(), noexec, null()) }, 0);

        let assert_stage = |data_mount, expected: &Path| -> Result<()> {
            let stage = ExecutableStage::magisk(data_mount, Some(&cache))?.expect("an executable view is needed");
            assert_eq!(stage.path().to_bytes(), expected.as_os_str().as_encoded_bytes());
            Ok(())
        };
        assert_stage(Some(&data), &data.join("adb"))?;
        assert!(!cache.join("data_adb").exists());
        assert_eq!(unsafe { libc::mount(null(), data_target.as_ptr(), null(), libc::MS_REMOUNT | libc::MS_RDONLY | noexec, null()) }, 0);
        assert_stage(Some(&data), &cache.join("data_adb"))?;
        assert_stage(None, &cache.join("data_adb"))?;

        assert_eq!(unsafe { libc::mount(c"tmpfs".as_ptr(), data_target.as_ptr(), c"tmpfs".as_ptr(), noexec, null()) }, 0);
        assert_stage(Some(&data), &cache.join("data_adb"))?;
        assert!(!data.join("adb").exists());
        assert!(ExecutableStage::magisk(Some(&data), None)?.is_none());
        assert_eq!(unsafe { libc::umount(data_target.as_ptr()) }, 0);
        assert_eq!(unsafe { libc::umount(data_target.as_ptr()) }, 0);
        assert_eq!(unsafe { libc::umount(cache_target.as_ptr()) }, 0);
        Ok(())
    }

    #[test]
    #[ignore = "requires Linux CAP_SYS_ADMIN in a private mount namespace"]
    fn only_the_installer_can_execute_from_the_staging_subdirectory() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let volume = parent.path().join("data");
        fs::create_dir(&volume)?;
        let target = CString::new(volume.as_os_str().as_encoded_bytes())?;
        let script = c"mode=0755";
        assert_eq!(unsafe { libc::unshare(libc::CLONE_NEWNS) }, 0, "{}", io::Error::last_os_error());
        assert_eq!(unsafe { libc::mount(null(), c"/".as_ptr(), null(), libc::MS_REC | libc::MS_PRIVATE, null()) }, 0);
        assert_eq!(unsafe { libc::mount(c"tmpfs".as_ptr(), target.as_ptr(), c"tmpfs".as_ptr(),
            libc::MS_NOEXEC | libc::MS_NOSUID | libc::MS_NODEV, script.as_ptr().cast()) }, 0);
        let StageVolume::NeedsBind(stage) = ExecutableStage::prepare(&volume, "adb")? else {
            panic!("the test volume needs a separate view");
        };
        assert!(ExecutableStage::prepare(&volume, "../outside").is_err());
        std::os::unix::fs::symlink("adb", volume.join("alias"))?;
        assert!(ExecutableStage::prepare(&volume, "alias").is_err());
        let nested = volume.join("adb/magisk");
        fs::create_dir(&nested)?;
        let staged = nested.join("probe");
        fs::copy("/bin/true", &staged)?;
        let other = volume.join("probe");
        fs::copy("/bin/true", &other)?;
        let mut child = Command::new("/bin/sh");
        child.args(["-c", "\"$1\" && ! \"$2\" 2>/dev/null", "probe"]).arg(&staged).arg(&other);
        unsafe {
            child.pre_exec(move || {
                if libc::unshare(libc::CLONE_NEWNS) != 0
                    || libc::mount(null(), c"/".as_ptr(), null(), libc::MS_REC | libc::MS_PRIVATE, null()) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                stage.enter()
            });
        }
        assert!(child.status()?.success());
        for path in [staged, other] {
            assert_eq!(Command::new(path).status().unwrap_err().raw_os_error(), Some(libc::EACCES));
        }
        assert_eq!(unsafe { libc::umount(target.as_ptr()) }, 0);
        Ok(())
    }
}
