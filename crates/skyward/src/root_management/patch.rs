use crate::raphael_boot::{flash, read_back};
use anyhow::{Result, ensure};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

type Hash = [u8; 32];

fn kernel_markers(boot: &mut (impl Read + Seek), len: u64) -> Result<Vec<bool>> {
    const KERNEL_OFFSET: u64 = 4096;
    const RAW_WRAPPER: &[u8; 16] = b"UNCOMPRESSED_IMG";

    boot.seek(SeekFrom::Start(KERNEL_OFFSET))?;
    let mut prefix = [0; RAW_WRAPPER.len()];
    (&mut *boot).take(len).read_exact(&mut prefix)?;
    let mut bytes: Box<dyn Read> = if &prefix == RAW_WRAPPER {
        // Raphael stores a little-endian Image length before the raw ARM64
        // Image; appended DTBs are counted only in the Boot header's length.
        let mut size = [0; 4];
        let mut payload = boot.take(len - prefix.len() as u64);
        payload.read_exact(&mut size)?;
        let size = u64::from(u32::from_le_bytes(size));
        ensure!((64..=payload.limit()).contains(&size), "invalid wrapped ARM64 kernel size");
        Box::new(payload.take(size))
    } else {
        boot.seek(SeekFrom::Start(KERNEL_OFFSET))?;
        let kernel = boot.take(len);
        if prefix.starts_with(&[0x1f, 0x8b]) {
            // A Raphael gzip member can be followed by uncompressed device trees.
            Box::new(flate2::read::GzDecoder::new(kernel))
        } else {
            Box::new(kernel)
        }
    };
    let mut header = [0; 64];
    bytes.read_exact(&mut header)?;
    ensure!(&header[56..60] == b"ARM\x64", "not a supported ARM64 Android kernel");
    super::scan_kernel(bytes, &[b"binder_alloc", b"skip_initramfs\0", b"want_initramfs\0"])
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    original: Hash,
    patched: Hash,
    dtbo: Hash,
}

fn regular(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let stat = file.metadata()?;
    ensure!(
        stat.is_file() && stat.nlink() == 1,
        "not a regular private file: {}",
        path.display()
    );
    Ok(file)
}

fn backup(root: &Path, patched: Hash, dtbo: Hash, size: u64) -> Result<(File, Hash)> {
    let dir = root.join(hex::encode(patched));
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "invalid Boot rollback directory"
    );
    let record: Record = serde_json::from_reader(regular(&dir.join("record.json"))?.take(4096))?;
    ensure!(
        record.patched == patched && record.dtbo == dtbo,
        "Boot rollback belongs to a different target"
    );
    let mut original = regular(&dir.join("boot.img"))?;
    ensure!(
        original.metadata()?.len() == size && read_back(&mut original, size)? == record.original,
        "original Boot rollback image is damaged"
    );
    Ok((original, record.original))
}

fn copy_partition(device: &mut File, path: &Path, size: u64) -> Result<File> {
    let mut out = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    device.rewind()?;
    ensure!(
        io::copy(&mut device.take(size), &mut out)? == size,
        "short Boot read"
    );
    out.sync_all()?;
    out.rewind()?;
    Ok(out)
}

fn write_checked(
    device: &mut File,
    size: u64,
    mut new: impl Read,
    expected_old: Hash,
    expected_new: Hash,
    mut original: File,
) -> Result<(), (anyhow::Error, bool)> {
    let before = || -> Result<()> {
        ensure!(
            original.metadata()?.len() == size && read_back(&mut original, size)? == expected_old,
            "cannot verify Boot rollback before writing"
        );
        original.rewind()?;
        ensure!(
            read_back(device, size)? == expected_old,
            "live Boot changed during preparation"
        );
        Ok(())
    };
    let mut before = before;
    before().map_err(|e| (e, false))?;
    match flash(device, (&mut new).take(size), size, expected_new) {
        Ok(()) => Ok(()),
        Err(error) => match flash(device, original, size, expected_old) {
            Ok(()) => Err((error.context("write failed; previous Boot restored"), false)),
            Err(undo) => Err((
                error.context(format!("Boot rollback failed: {undo:#}")),
                true,
            )),
        },
    }
}

#[cfg(target_os = "android")]
mod device {
    use super::super::{
        Event, RootTarget, inspect,
    };
    use super::*;
    use anyhow::Context;
    use std::os::unix::{fs::{FileTypeExt, symlink}, process::CommandExt};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const BOOT_SIZE: u64 = 128 << 20;
    type End = Result<RootTarget, (anyhow::Error, bool)>;
    const STOCK: RootTarget = RootTarget::Android {
        ksu_ramdisk: false,
        ksu_kernel: false,
        magisk: false,
    };
    const MAGISK: RootTarget = RootTarget::Android {
        ksu_ramdisk: false,
        ksu_kernel: false,
        magisk: true,
    };

    fn header(boot: &mut File) -> Result<(u64, u64)> {
        boot.rewind()?;
        let mut h = [0; 44];
        boot.read_exact(&mut h)?;
        let word = |at| u32::from_le_bytes(h[at..at + 4].try_into().unwrap());
        ensure!(
            &h[..8] == b"ANDROID!" && word(36) == 4096 && word(40) <= 2,
            "unsupported Boot header"
        );
        let (kernel, ramdisk) = (u64::from(word(8)), u64::from(word(16)));
        ensure!(
            kernel > 0 && 4096 + kernel.div_ceil(4096) * 4096 + ramdisk <= boot.metadata()?.len(),
            "truncated Boot image"
        );
        Ok((kernel, ramdisk))
    }

    fn unpack_apk(apk: File, directory: &Path) -> Result<()> {
        let mut zip = zip::ZipArchive::new(apk)?;
        for (entry, name) in [
            ("assets/boot_patch.sh", "boot_patch.sh"),
            ("lib/arm64-v8a/libbusybox.so", "busybox"),
            ("lib/arm64-v8a/libmagiskboot.so", "magiskboot"),
            ("lib/arm64-v8a/libmagiskinit.so", "magiskinit"),
            ("lib/arm64-v8a/libmagisk.so", "magisk"),
            ("lib/arm64-v8a/libinit-ld.so", "init-ld"),
        ] {
            let mut item = zip.by_name(entry).with_context(|| format!("open Magisk component {entry}"))?;
            ensure!(
                item.is_file() && (1..=8 << 20).contains(&item.size()),
                "invalid Magisk component {entry}"
            );
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o700)
                .open(directory.join(name))?;
            let expected = item.size();
            ensure!(
                io::copy(&mut item, &mut file)? == expected,
                "truncated Magisk component {entry}"
            );
        }
        Ok(())
    }

    fn private_dir(path: &Path) -> Result<()> {
        let m = path.symlink_metadata()?;
        ensure!(
            m.is_dir() && m.uid() == 0 && m.mode() & 0o077 == 0,
            "unsafe Boot rollback directory"
        );
        Ok(())
    }

    fn store(create: bool) -> Result<PathBuf> {
        use std::os::unix::fs::DirBuilderExt;
        let data = Path::new("/data");
        let mounted = skyward_block::mount::visible(data)?.context("Data is not mounted")?;
        ensure!(
            !mounted.read_only
                && mounted.root == Path::new("/")
                && matches!(mounted.filesystem.as_str(), "f2fs" | "ext4"),
            "Boot rollback needs writable physical Data"
        );
        let path = data.join(".skyward-root-rollback");
        if create {
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => File::open(data)?.sync_all()?,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        private_dir(&path)?;
        Ok(path)
    }

    fn partition(name: &str, size: u64, write: bool) -> Result<File> {
        let path = Path::new(skyward_block::BY_NAME).join(name);
        let id = skyward_block::devnum(&path)?;
        ensure!(
            skyward_block::size_bytes(&path)? == size,
            "unexpected {name} size"
        );
        let file = OpenOptions::new().read(true).write(write).open(&path)?;
        let m = file.metadata()?;
        ensure!(
            m.file_type().is_block_device()
                && (
                    libc::major(m.rdev() as _) as u32,
                    libc::minor(m.rdev() as _) as u32
                ) == id,
            "{name} partition link changed"
        );
        Ok(file)
    }

    fn dtbo() -> Result<Hash> {
        read_back(&mut partition("dtbo", 32 << 20, false)?, 32 << 20)
    }

    pub fn boot_hash() -> Result<Hash> {
        read_back(&mut partition("boot", BOOT_SIZE, false)?, BOOT_SIZE)
    }

    fn available(root: &Path, live: &mut File) -> Result<(File, Hash)> {
        live.rewind()?;
        ensure!(
            inspect(&mut *live)? == MAGISK,
            "current Boot is not the Magisk image"
        );
        backup(root, read_back(live, BOOT_SIZE)?, dtbo()?, BOOT_SIZE)
    }

    pub fn has_rollback() -> Result<()> {
        let root = store(false)?;
        available(&root, &mut partition("boot", BOOT_SIZE, false)?).map(|_| ())
    }

    fn run_patcher(dir: &Path, executables: &Path, legacy: bool) -> Result<()> {
        // Source only the image patcher, without the installer's mount/flash/migration hooks.
        for name in ["boot_patch.sh", "magiskboot", "magiskinit", "magisk", "init-ld"] {
            symlink(executables.join(name), dir.join(name))?;
        }
        let mut log = tempfile::tempfile_in(dir)?;
        let mut child = Command::new(executables.join("busybox")).args([
            "ash", "-c", "ui_print() { printf '%s\n' \"$1\"; }; abort() { ui_print \"$1\"; exit 1; }; . ./boot_patch.sh boot.img",
        ]).current_dir(dir).process_group(0).env_clear().env("PATH", format!("{}:/system/bin:/sbin", executables.display()))
            .env("ASH_STANDALONE", "1").env("BOOTMODE", "false").env("SOURCEDMODE", "true")
            .env("KEEPVERITY", "true").env("KEEPFORCEENCRYPT", "true").env("PATCHVBMETAFLAG", "false")
            .env("RECOVERYMODE", "false").env("LEGACYSAR", if legacy { "true" } else { "false" })
            .stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log.try_clone()?).spawn().context("start official Magisk Boot patcher")?;
        let until = Instant::now() + Duration::from_secs(90);
        let result = loop {
            if let Some(status) = child.try_wait()? {
                break if status.success() { Ok(()) } else { Err(anyhow::anyhow!("Magisk Boot patcher failed ({status})")) };
            }
            if Instant::now() >= until {
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.wait();
                break Err(anyhow::anyhow!("Magisk Boot patcher timed out"));
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let len = log.metadata()?.len();
        log.seek(SeekFrom::Start(len.saturating_sub(8192)))?;
        let mut tail = Vec::new();
        log.take(8192).read_to_end(&mut tail)?;
        let tail = String::from_utf8_lossy(&tail);
        for line in tail.lines().rev().take(24).collect::<Vec<_>>().into_iter().rev() {
            let _ = skyward_sys::kmsg(&format!("Magisk: {}", line.chars().take(240).collect::<String>()));
        }
        result.map_err(|error| match tail.lines().filter(|line| !line.trim().is_empty()).next_back() {
            Some(last) => anyhow::anyhow!("{error}: {}", last.chars().take(160).collect::<String>()),
            None => error,
        })
    }

    fn install(servers: skyward_net::http::Servers, dynamic: bool, before_install: Option<Hash>) -> End {
        let prepare = || -> Result<_> {
            ensure!(crate::raphael_layout::battery_ready()?, "Boot operation requires 40% battery");
            let mut live = partition("boot", BOOT_SIZE, false)?;
            ensure!(
                inspect(&mut live)? == STOCK,
                "current Android Boot is unsupported or already rooted"
            );
            let root = store(true)?;
            let backup_stage = tempfile::Builder::new()
                .prefix(".pending-")
                .tempdir_in(&root)?;
            let mut original =
                copy_partition(&mut live, &backup_stage.path().join("boot.img"), BOOT_SIZE)?;
            let old_hash = read_back(&mut original, BOOT_SIZE)?;
            ensure!(before_install != Some(old_hash), "Boot did not change during the install");
            let dtbo_hash = dtbo()?;
            original.rewind()?;
            ensure!(
                inspect(&mut original)? == STOCK,
                "Boot changed while taking snapshot"
            );
            let (len, ramdisk) = header(&mut original)?;
            let flags = kernel_markers(&mut original, len)?;
            let legacy = ramdisk == 0 && !dynamic && flags[1] && !flags[2];
            ensure!(
                flags[0] && (ramdisk != 0 || legacy),
                "no supported Android boot ramdisk or legacy SAR kernel"
            );
            let work = tempfile::Builder::new().prefix(".work-").tempdir_in(&root)?;
            // Magisk's magiskboot uses mmap and makes its own stock copy; keep those images off tmpfs.
            copy_partition(&mut original, &work.path().join("boot.img"), BOOT_SIZE)?;
            let executables = tempfile::Builder::new().prefix("skyward-magisk-").tempdir_in("/tmp")?;
            let mut apk = tempfile::tempfile_in(work.path())?;
            super::super::patch_apk(servers, &mut apk, before_install.is_some())?;
            unpack_apk(apk, executables.path())?;
            run_patcher(work.path(), executables.path(), legacy)?;
            let mut new = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(work.path().join("new-boot.img"))?;
            let stat = new.metadata()?;
            ensure!(
                stat.is_file() && stat.nlink() == 1 && (4096..=BOOT_SIZE).contains(&stat.len()),
                "invalid Magisk output size"
            );
            ensure!(
                inspect(&mut new)? == MAGISK,
                "Magisk output did not pass Android Boot verification"
            );
            let (len, ramdisk) = header(&mut new)?;
            ensure!(
                ramdisk > 0 && (!legacy || kernel_markers(&mut new, len)?[2]),
                "legacy SAR patch did not take effect"
            );
            new.set_len(BOOT_SIZE)?;
            let patched = read_back(&mut new, BOOT_SIZE)?;
            ensure!(patched != old_hash, "official patcher did not change Boot");
            let record = Record {
                original: old_hash,
                patched,
                dtbo: dtbo_hash,
            };
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(backup_stage.path().join("record.json"))?;
            serde_json::to_writer(&file, &record)?;
            file.sync_all()?;
            File::open(backup_stage.path())?.sync_all()?;
            let destination = root.join(hex::encode(patched));
            if !destination.exists() {
                fs::rename(backup_stage.path(), destination)?;
            }
            File::open(&root)?.sync_all()?;
            let (saved, saved_hash) = backup(&root, patched, dtbo_hash, BOOT_SIZE)?;
            ensure!(
                saved_hash == old_hash,
                "another original already exists for this patched Boot"
            );
            ensure!(
                dtbo()? == dtbo_hash && crate::raphael_layout::battery_ready()?,
                "DTBO changed or battery is below 40%"
            );
            new.rewind()?;
            Ok((
                partition("boot", BOOT_SIZE, true)?,
                new,
                saved,
                old_hash,
                patched,
                work,
            ))
        };
        let (mut live, new, original, old_hash, patched, _work) =
            prepare().map_err(|e| (e, false))?;
        write_checked(&mut live, BOOT_SIZE, new, old_hash, patched, original)?;
        Ok(MAGISK)
    }

    fn restore() -> End {
        let prepare = || -> Result<_> {
            let root = store(false)?;
            let mut live = partition("boot", BOOT_SIZE, true)?;
            let patched = read_back(&mut live, BOOT_SIZE)?;
            let dtbo_hash = dtbo()?;
            let (mut original, original_hash) = available(&root, &mut live)?;
            original.rewind()?;
            ensure!(
                inspect(&mut original)? == STOCK,
                "rollback image is not unrooted Android Boot"
            );
            original.rewind()?;
            let folder = tempfile::Builder::new()
                .prefix("skyward-root-undo-")
                .tempdir_in("/tmp")?;
            let previous = copy_partition(&mut live, &folder.path().join("boot.img"), BOOT_SIZE)?;
            ensure!(
                dtbo()? == dtbo_hash && crate::raphael_layout::battery_ready()?,
                "DTBO changed or battery is below 40%"
            );
            Ok((live, original, previous, patched, original_hash, folder))
        };
        let (mut live, original, previous, patched, original_hash, _folder) =
            prepare().map_err(|e| (e, false))?;
        write_checked(
            &mut live,
            BOOT_SIZE,
            original,
            patched,
            original_hash,
            previous,
        )?;
        Ok(STOCK)
    }

    pub fn start(
        cfg: &skyward_config::DeviceConfig,
        undo: bool,
        servers: skyward_net::http::Servers,
        before_install: Option<Hash>,
    ) -> Result<skyward_sys::worker::Worker<Event>> {
        ensure!(
            crate::raphael_boot::supported(cfg),
            "not a supported Raphael boot partition"
        );
        let dynamic = cfg.raphael_retrofit;
        skyward_sys::worker::Worker::start("root boot", move |tell| {
            if let Some(before) = before_install {
                match boot_hash() {
                    Ok(after) if after == before => { tell.tell(Event::BootUnchanged); return; }
                    Err(error) => { tell.tell(Event::Boot { restore: false, result: Err((error, false)) }); return; }
                    Ok(_) => {}
                }
            }
            let result = if undo {
                restore()
            } else {
                install(servers, dynamic, before_install)
            };
            tell.tell(Event::Boot {
                restore: undo,
                result,
            });
        })
    }
}

#[cfg(target_os = "android")]
pub use device::{boot_hash, has_rollback, start};

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::{Cursor, Write};

    fn boot_with_kernel(kernel: &[u8]) -> Cursor<Vec<u8>> {
        let mut boot = vec![0; 4096];
        boot.extend_from_slice(kernel);
        // These bytes are outside the kernel section and must not affect detection.
        boot.extend_from_slice(b"want_initramfs\0");
        Cursor::new(boot)
    }

    fn wrap_kernel(image: &[u8]) -> Vec<u8> {
        let mut wrapped = b"UNCOMPRESSED_IMG".to_vec();
        wrapped.extend_from_slice(&(image.len() as u32).to_le_bytes());
        wrapped.extend_from_slice(image);
        wrapped
    }

    #[test]
    fn detects_raw_gzip_and_wrapped_raphael_kernels() -> Result<()> {
        let mut raw = vec![0; 64];
        raw[56..60].copy_from_slice(b"ARM\x64");
        raw.extend_from_slice(b"binder_alloc\0skip_initramfs\0");
        let mut wrapped = wrap_kernel(&raw);
        wrapped.extend_from_slice(b"want_initramfs\0"); // appended DTB, not ARM64 Image
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(&raw)?;
        let mut gzip = gzip.finish()?;
        gzip.extend_from_slice(b"appended DTB");
        for kernel in [&raw, &gzip, &wrapped] {
            assert_eq!(kernel_markers(&mut boot_with_kernel(kernel), kernel.len() as u64)?, [true, true, false]);
        }

        let pos = raw.len() - b"skip_initramfs\0".len();
        raw[pos..].copy_from_slice(b"want_initramfs\0");
        let patched = wrap_kernel(&raw);
        assert_eq!(kernel_markers(&mut boot_with_kernel(&patched), patched.len() as u64)?, [true, false, true]);
        Ok(())
    }

    #[test]
    fn wrapped_kernel_still_requires_a_complete_arm64_header() {
        let mut wrapped = wrap_kernel(&[0; 64]);
        assert!(kernel_markers(&mut boot_with_kernel(&wrapped), 84).is_err());
        wrapped[76..80].copy_from_slice(b"ARM\x64");
        for len in [8, 16, 19, 83] {
            assert!(kernel_markers(&mut boot_with_kernel(&wrapped), len).is_err());
        }
        for image_size in [0_u32, 63, 65, u32::MAX] {
            wrapped[16..20].copy_from_slice(&image_size.to_le_bytes());
            assert!(kernel_markers(&mut boot_with_kernel(&wrapped), 84).is_err());
        }
    }

    #[test]
    #[ignore = "requires stock and patched Raphael Boot image copies"]
    fn validates_raphael_boot_fixture() -> Result<()> {
        use super::super::{RootTarget, inspect};
        for (var, magisk) in [("SKYWARD_STOCK_BOOT", false), ("SKYWARD_PATCHED_BOOT", true)] {
            let mut boot = File::open(std::env::var_os(var).expect(var))?;
            assert_eq!(inspect(&mut boot)?, RootTarget::Android {
                ksu_ramdisk: false, ksu_kernel: false, magisk,
            });
            let mut size = [0; 4];
            boot.seek(SeekFrom::Start(8))?;
            boot.read_exact(&mut size)?;
            let flags = kernel_markers(&mut boot, u64::from(u32::from_le_bytes(size)))?;
            assert!(flags[0] && flags[if magisk { 2 } else { 1 }], "{var}: {flags:?}");
        }
        Ok(())
    }

    #[test]
    fn guarded_write_and_rollback() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("partition");
        let current = [1; 4096];
        let changed = [2; 4096];
        fs::write(&path, current)?;
        let mut device = OpenOptions::new().write(true).read(true).open(&path)?;
        let snapshot = dir.path().join("boot.img");
        drop(copy_partition(&mut device, &snapshot, 4096)?);
        let old = Sha256::digest(current).into();
        let new = Sha256::digest(changed).into();
        let write = |dev: &mut File, bytes: &[u8], before, after| {
            write_checked(dev, 4096, bytes, before, after, regular(&snapshot).unwrap())
        };
        assert!(matches!(
            write(&mut device, &changed[..512], old, new),
            Err((_, false))
        ));
        assert_eq!(fs::read(&path)?, current);
        assert!(matches!(
            write(&mut device, &changed, old, [0; 32]),
            Err((_, false))
        ));
        assert_eq!(fs::read(&path)?, current);
        assert!(write(&mut device, &changed, old, new).is_ok());
        assert!(matches!(
            write(&mut device, &current, old, old),
            Err((_, false))
        ));
        assert_eq!(fs::read(path)?, changed);
        Ok(())
    }

    #[test]
    fn rollback_checks_target_and_image() -> Result<()> {
        let root = tempfile::tempdir()?;
        let patched = [2; 32];
        let path = root.path().join(hex::encode(patched));
        fs::create_dir(&path)?;
        let previous = [3; 512];
        let record = Record {
            patched,
            original: Sha256::digest(previous).into(),
            dtbo: [1; 32],
        };
        fs::write(path.join("record.json"), serde_json::to_vec(&record)?)?;
        fs::write(path.join("boot.img"), previous)?;
        assert!(backup(root.path(), patched, record.dtbo, 512).is_ok());
        assert!(backup(root.path(), patched, [0; 32], 512).is_err());
        fs::write(path.join("boot.img"), [4; 512])?;
        assert!(backup(root.path(), patched, record.dtbo, 512).is_err());
        Ok(())
    }
}
