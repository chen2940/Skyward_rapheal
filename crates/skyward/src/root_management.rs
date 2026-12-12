//! Read the next Android boot, never the recovery's own privileges.

use anyhow::{Context, Result, ensure};
use skyward_ui::app::{KernelSuStatus, MagiskStatus, RootProvider, RootTarget, ZygiskSetting};
#[cfg(target_os = "android")]
use skyward_ui::app::{ModuleAction, RootModule};
#[cfg(target_os = "android")]
use std::fs;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

#[cfg(any(target_os = "android", test))]
mod patch;
mod kernelsu;
mod modules;

pub(crate) const PATCH_VERSION: &str = "31.1";

const RAMDISK_LIMIT: u64 = 32 << 20;
const KERNEL_LIMIT: u64 = 128 << 20;

#[cfg(any(target_os = "android", test))]
pub(crate) fn post_install_boot_candidate(outcome: &skyward_install::Outcome) -> bool {
    use skyward_install::Outcome;
    match outcome {
        Outcome::Ran { .. } => true,
        Outcome::Flashed { partition, slots } => partition == "boot" && slots.is_empty(),
        _ => false,
    }
}

fn scan_kernel(mut reader: impl Read, needles: &[&[u8]]) -> Result<Vec<bool>> {
    let mut found = vec![false; needles.len()];
    let overlap = needles.iter().map(|s| s.len()).max().unwrap_or(1) - 1;
    let mut buf = vec![0; 64 * 1024 + overlap];
    let (mut tail, mut total) = (0, 0_u64);
    loop {
        let read = reader.read(&mut buf[tail..])?;
        if read == 0 { break; }
        total += read as u64;
        ensure!(total <= KERNEL_LIMIT, "unpacked kernel is too large");
        let end = tail + read;
        for (flag, needle) in found.iter_mut().zip(needles) {
            if !*flag { *flag = buf[..end].windows(needle.len()).any(|s| s == *needle); }
        }
        tail = overlap.min(end);
        buf.copy_within(end - tail..end, 0);
    }
    Ok(found)
}

const KSU_MARKERS: &[&[u8]] = &[b"KernelSU:", b"ksu_handle_", b"kernelsu_work_queue"];

fn embedded_ksu(boot: &mut (impl Read + Seek), length: u64) -> Result<bool> {
    boot.seek(SeekFrom::Start(4096))?;
    let mut magic = [0; 2];
    boot.read_exact(&mut magic)?;
    boot.seek(SeekFrom::Start(4096))?;
    let kernel = boot.take(length);
    let flags = if magic == [0x1f, 0x8b] {
        // Raphael kernels can have uncompressed device trees appended after the gzip member.
        scan_kernel(flate2::read::GzDecoder::new(kernel), KSU_MARKERS)?
    } else {
        scan_kernel(kernel, KSU_MARKERS)?
    };
    Ok(flags.into_iter().any(|v| v))
}

fn inspect(boot: impl Read + Seek) -> Result<RootTarget> {
    inspect_status(boot, &mut MagiskStatus::default(), &mut KernelSuStatus::default())
}

fn inspect_status(mut boot: impl Read + Seek, status: &mut MagiskStatus, ksu: &mut KernelSuStatus) -> Result<RootTarget> {
    let mut h = [0; 608];
    boot.read_exact(&mut h)?;
    let word = |at| u32::from_le_bytes(h[at..at + 4].try_into().unwrap()) as u64;
    if &h[..8] != b"ANDROID!" || word(36) != 4096 || word(40) > 2 || !(1..=128 << 20).contains(&word(8)) {
        return Ok(RootTarget::Unsupported);
    }
    let qcom = h[64..608].split(|&b| b == 0 || b == b' ').any(|part| part == b"androidboot.hardware=qcom");
    let len = word(16);
    if len > RAMDISK_LIMIT { return Ok(RootTarget::Unsupported); }
    if len == 0 {
        if qcom { status.boot_ramdisk = Some(false); }
        return Ok(if qcom { RootTarget::Android { ksu_ramdisk: false, ksu_kernel: embedded_ksu(&mut boot, word(8))?, magisk: false } } else { RootTarget::Unsupported });
    }
    boot.seek(SeekFrom::Start(4096 + word(8).div_ceil(4096) * 4096))?;
    let mut data = Vec::new();
    (&mut boot).take(len).read_to_end(&mut data)?;
    if data.len() as u64 != len { return Ok(RootTarget::Unsupported); }
    let archive = if data.starts_with(b"070701") {
        data
    } else {
        let bytes = data.as_slice();
        let decoder: Box<dyn Read> = if bytes.starts_with(&[0x1f, 0x8b]) {
            Box::new(flate2::read::MultiGzDecoder::new(bytes))
        } else if bytes.starts_with(&[0x02, 0x21, 0x4c, 0x18]) || bytes.starts_with(&[0x04, 0x22, 0x4d, 0x18]) {
            Box::new(lz4_flex::frame::FrameDecoder::new(bytes))
        } else if bytes.starts_with(&[0x5d, 0x00]) {
            let stream = liblzma::stream::Stream::new_lzma_decoder(64 << 20)?;
            Box::new(liblzma::bufread::XzDecoder::new_stream(bytes, stream))
        } else if bytes.starts_with(b"\xfd7zXZ\0") {
            let stream = liblzma::stream::Stream::new_stream_decoder(64 << 20, 0)?;
            Box::new(liblzma::bufread::XzDecoder::new_stream(bytes, stream))
        } else {
            return Ok(RootTarget::Unsupported);
        };
        let mut unpacked = Vec::new();
        decoder.take(RAMDISK_LIMIT + 1).read_to_end(&mut unpacked)?;
        ensure!(unpacked.len() as u64 <= RAMDISK_LIMIT, "boot ramdisk exceeds inspection limit");
        unpacked
    };
    if !archive.starts_with(b"070701") { return Ok(RootTarget::Unsupported); }
    let (mut android, mut ksu_ramdisk, mut magisk) = (qcom, false, false);
    let (mut init, mut core) = (None, None);
    let mut rest = archive.as_slice();
    loop {
        let encoded = rest.get(94..102).and_then(|word| std::str::from_utf8(word).ok()).context("missing cpio name length")?;
        ensure!((1..=4096).contains(&usize::from_str_radix(encoded, 16)?), "invalid cpio name length");
        let mut entry = cpio::NewcReader::new(rest)?;
        if entry.entry().is_trailer() { break; }
        match entry.entry().name().trim_start_matches("./") {
            "system/bin/init" | "first_stage_ramdisk" | "init.rc" => android = true,
            path if path.rsplit('/').next() == Some("kernelsu.ko") && entry.entry().mode() & 0o170000 == 0o100000 => {
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes)?;
                ksu.module_version = if ksu_ramdisk { None } else { kernelsu::module_version(&bytes) };
                ksu_ramdisk = true;
            }
            ".backup/.magisk" => magisk = true,
            "init" => check_component(&mut init, &mut entry, 184_376, "c0c7cc1c8e1afb92bff602164f6aa1bb4103f5028d076216d8bef48496e2f4dc")?,
            "overlay.d/sbin/magisk.xz" => check_component(&mut core, &mut entry, 146_424, "2199d318d039cd574a066c9e053faccd3bb44aa240b88e9ae2c9e9e222cf493a")?,
            _ => {}
        }
        rest = entry.finish()?;
    }
    Ok(if android || magisk || ksu_ramdisk {
        status.boot_ramdisk = Some(true);
        // Official 31.1 ARM64 init and the script's compressed core payload.
        status.patch_version = (magisk && init == Some(true) && core == Some(true)).then_some(PATCH_VERSION);
        RootTarget::Android { ksu_ramdisk, ksu_kernel: embedded_ksu(&mut boot, word(8))?, magisk }
    } else { RootTarget::Unsupported })
}

fn check_component(previous: &mut Option<bool>, entry: &mut cpio::NewcReader<&[u8]>, size: u32, expected: &str) -> Result<()> {
    if previous.is_some() || entry.entry().mode() & 0o170000 != 0o100000 || entry.entry().file_size() != size {
        *previous = Some(false);
        return Ok(());
    }
    let mut bytes = Vec::with_capacity(size as usize);
    entry.read_to_end(&mut bytes)?;
    let sha = ring::digest::digest(&ring::digest::SHA256, &bytes);
    *previous = Some(bytes.len() == size as usize && hex::encode(sha.as_ref()) == expected);
    Ok(())
}

#[derive(serde::Deserialize)]
struct Release { tag_name: String, draft: bool, prerelease: bool, assets: Vec<Asset> }

#[derive(serde::Deserialize)]
struct Asset { name: String, size: u64, digest: Option<String>, browser_download_url: String }

const APK_LIMIT: u64 = 64 << 20;

fn repository(provider: RootProvider) -> &'static str {
    match provider { RootProvider::KernelSu => "tiann/KernelSU", RootProvider::Magisk => "topjohnwu/Magisk" }
}

fn release_asset(provider: RootProvider, body: impl Read) -> Result<(String, Asset, [u8; 32])> {
    let release: Release = serde_json::from_reader(body)?;
    let tag = release.tag_name;
    let token = |s: &str| !s.is_empty() && s.len() <= 96 && !s.starts_with('.') && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    ensure!(!release.draft && !release.prerelease && token(&tag), "not an official stable release");
    let prefix = format!("https://github.com/{}/releases/download/{tag}/", repository(provider));
    let mut candidates = release.assets.into_iter().filter(|asset| {
        token(&asset.name) && asset.browser_download_url.strip_prefix(&prefix) == Some(asset.name.as_str()) && match provider {
            RootProvider::Magisk => asset.name == format!("Magisk-{tag}.apk"),
            RootProvider::KernelSu => asset.name.starts_with(&format!("KernelSU_{tag}_")) && asset.name.ends_with("-release.apk"),
        }
    });
    let asset = candidates.next().context("official release APK is missing")?;
    ensure!(candidates.next().is_none() && (1..=APK_LIMIT).contains(&asset.size), "invalid or ambiguous APK asset");
    let mut digest = [0; 32];
    hex::decode_to_slice(asset.digest.as_deref().and_then(|s| s.strip_prefix("sha256:")).context("missing official SHA-256")?, &mut digest)?;
    Ok((tag, asset, digest))
}

#[cfg(target_os = "android")]
pub enum Event {
    Read(Result<RootDetection>),
    Modules(Result<Vec<RootModule>>),
    ModuleChanged(ModuleAction, Result<()>, Result<Vec<RootModule>>),
    Synced(RootProvider, Result<(String, String)>),
    Boot { restore: bool, result: Result<RootTarget, (anyhow::Error, bool)> },
    BootUnchanged,
}

#[cfg(target_os = "android")]
pub struct RootDetection {
    pub target: RootTarget,
    pub rollback: bool,
    pub magisk: skyward_ui::app::MagiskStatus,
    pub kernelsu: KernelSuStatus,
}

#[cfg(target_os = "android")]
pub use patch::{boot_hash, start as boot_job};

#[cfg(target_os = "android")]
fn live_target() -> Result<RootTarget> {
    inspect(File::open(Path::new(skyward_block::BY_NAME).join("boot"))?)
}

#[cfg(target_os = "android")]
pub fn read(data: bool) -> Result<skyward_sys::worker::Worker<Event>> {
    skyward_sys::worker::Worker::start("root detection", move |tell| {
        let result = (|| {
            let mut magisk = MagiskStatus::default();
            let mut kernelsu = KernelSuStatus::default();
            let boot = File::open(Path::new(skyward_block::BY_NAME).join("boot"))?;
            let target = inspect_status(boot, &mut magisk, &mut kernelsu)?;
            if data && matches!(target, RootTarget::Android { .. }) && skyward_block::mount::is_mount_point(Path::new("/data")).unwrap_or(false) {
                kernelsu.managers = kernelsu::managers(Path::new("/data/app"));
            }
            let patched = matches!(target, RootTarget::Android { magisk: true, .. });
            let rollback = if data && patched {
                match patch::has_rollback() {
                    Ok(()) => true,
                    Err(error) => {
                        let _ = skyward_sys::kmsg(&format!("Root rollback unavailable: {error:#}"));
                        false
                    }
                }
            } else { false };
            if data && patched {
                match saved_zygisk() {
                    Ok(setting) => magisk.zygisk = setting,
                    Err(e) => { let _ = skyward_sys::kmsg(&format!("Zygisk settings unavailable: {e:#}")); }
                }
            }
            Ok(RootDetection { target, rollback, magisk, kernelsu })
        })();
        tell.tell(Event::Read(result));
    })
}

#[cfg(target_os = "android")]
pub fn module_job(change: Option<(String, ModuleAction)>) -> Result<skyward_sys::worker::Worker<Event>> {
    skyward_sys::worker::Worker::start("root modules", move |tell| {
        let store = || -> Result<modules::Store> {
            let data = Path::new("/data");
            ensure!(skyward_block::mount::is_mount_point(data)?, "Data is not mounted");
            modules::Store::open(data)
        };
        if let Some((id, action)) = change {
            let result = store().and_then(|store| store.change(&id, action));
            tell.tell(Event::ModuleChanged(action, result, store().and_then(|store| store.list())));
        } else {
            tell.tell(Event::Modules(store().and_then(|store| store.list())));
        }
    })
}

#[cfg(target_os = "android")]
fn saved_zygisk() -> Result<ZygiskSetting> {
    use rusqlite::OpenFlags;
    let adb = Path::new("/data/adb");
    ensure!(adb.symlink_metadata()?.is_dir(), "invalid Magisk data directory");
    let db = adb.join("magisk.db");
    let meta = db.symlink_metadata()?;
    ensure!(meta.is_file() && meta.len() <= 16 << 20, "invalid Magisk database");
    // Don't create recovery-side journal files or report possibly stale settings.
    for suffix in ["magisk.db-wal", "magisk.db-journal"] {
        match adb.join(suffix).symlink_metadata() {
            Ok(m) if !m.is_file() || m.len() != 0 => return Ok(ZygiskSetting::Unknown),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    let connection = rusqlite::Connection::open_with_flags(
        "file:/data/adb/magisk.db?immutable=1",
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    zygisk_setting(&connection)
}

#[cfg(any(target_os = "android", test))]
fn zygisk_setting(db: &rusqlite::Connection) -> Result<ZygiskSetting> {
    use rusqlite::OptionalExtension;
    db.pragma_update(None, "trusted_schema", false)?;
    let value = db.query_row("SELECT value FROM settings WHERE key = 'zygisk'", [], |row| row.get::<_, i64>(0)).optional()?;
    Ok(match value {
        None => ZygiskSetting::NotConfigured,
        Some(0) => ZygiskSetting::Disabled,
        Some(1) => ZygiskSetting::Enabled,
        _ => ZygiskSetting::Unknown,
    })
}

#[cfg(target_os = "android")]
fn fetch_release_at(provider: RootProvider, agent: &ureq::Agent, revision: &str) -> Result<(String, Asset, [u8; 32])> {
    use std::time::Duration;
    let mut response = agent.get(format!("https://api.github.com/repos/{}/releases/{revision}", repository(provider)))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "Skyward-Recovery")
        .config().max_redirects(0).https_only(true).timeout_global(Some(Duration::from_secs(30))).build().call()?;
    ensure!(response.status().is_success(), "GitHub release API returned {}", response.status());
    release_asset(provider, response.body_mut().as_reader().take(1 << 20))
}

#[cfg(target_os = "android")]
fn fetch_apk(agent: &ureq::Agent, asset: &Asset, expected: [u8; 32], output: &mut File) -> Result<()> {
    use std::time::Duration;
    let mut response = agent.get(&asset.browser_download_url)
        .header("User-Agent", "Skyward-Recovery")
        .config().max_redirects(3).https_only(true).timeout_global(Some(Duration::from_secs(180))).build().call()?;
    ensure!(response.status().is_success(), "GitHub asset returned {}", response.status());
    let copied = io::copy(&mut response.body_mut().as_reader().take(asset.size + 1), output)?;
    ensure!(copied == asset.size, "APK size mismatch");
    verify_apk(output, expected)
}

#[cfg(target_os = "android")]
fn verify_apk(output: &mut File, expected: [u8; 32]) -> Result<()> {
    use sha2::{Digest, Sha256};
    output.rewind()?;
    let mut hash = Sha256::new();
    io::copy(output, &mut hash)?;
    ensure!(<[u8; 32]>::from(hash.finalize()) == expected, "APK SHA-256 mismatch");
    output.rewind()?;
    Ok(())
}

#[cfg(target_os = "android")]
fn patch_apk(servers: skyward_net::http::Servers, output: &mut File, after_install: bool) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::time::{Duration, Instant};

    const NAME: &str = "Magisk-v31.1.apk";
    const SIZE: u64 = 10_679_283;
    const DIGEST: &str = "89cefac0a318afa39fb3880c45c87b036c05bc1ebf02a7a715b7f8d7c26ac6e7";
    let mut digest = [0; 32];
    hex::decode_to_slice(DIGEST, &mut digest)?;
    let local = Path::new(skyward_crypto::data::SDCARD).join("Skyward/Download").join(NAME);
    match fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(local) {
        Ok(file) => {
            let stat = file.metadata()?;
            ensure!(stat.is_file() && stat.len() == SIZE, "invalid local Magisk APK size or file type");
            ensure!(io::copy(&mut file.take(SIZE + 1), output)? == SIZE, "local Magisk APK size changed");
            return verify_apk(output, digest).context("verify local Skyward/Download/Magisk-v31.1.apk");
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("open local Skyward/Download/Magisk-v31.1.apk"),
    }
    let until = Instant::now() + Duration::from_secs(if after_install { 25 } else { 0 });
    while servers.lock().expect("WLAN DNS state").is_empty() {
        ensure!(Instant::now() < until, "connect WLAN or provide the official Magisk-v31.1.apk in Skyward/Download");
        std::thread::sleep(Duration::from_millis(200));
    }
    let asset = Asset {
        name: NAME.into(), size: SIZE, digest: None,
        browser_download_url: format!("https://github.com/topjohnwu/Magisk/releases/download/v31.1/{NAME}"),
    };
    fetch_apk(&skyward_net::http::agent(servers), &asset, digest, output)
}

#[cfg(target_os = "android")]
pub fn download(provider: RootProvider, storage: std::path::PathBuf, servers: skyward_net::http::Servers) -> Result<skyward_sys::worker::Worker<Event>> {
    skyward_sys::worker::Worker::start("root release", move |tell| {
        let run = || -> Result<(String, String)> {
            use std::os::fd::AsRawFd;
            use std::fs::OpenOptions;
            ensure!(matches!(live_target()?, RootTarget::Android { .. }), "unsupported target boot");
            let agent = skyward_net::http::agent(servers);
            let (tag, asset, expected) = fetch_release_at(provider, &agent, "latest")?;
            let uid = unsafe { libc::geteuid() };
            let destination = crate::aera::browser::downloads::Downloads::new(&storage, uid)?;
            let file = Path::new("/proc/self/fd").join(destination.fd().as_raw_fd().to_string()).join(&asset.name);
            let mut output = OpenOptions::new().read(true).write(true).create_new(true).open(file)?;
            fetch_apk(&agent, &asset, expected, &mut output)?;
            output.sync_all()?;
            Ok((tag, destination.replace_verified(&asset.name)?))
        };
        tell.tell(Event::Synced(provider, run()));
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the SukiSU built-in Boot in SKYWARD_KSU_BOOT"]
    fn detects_current_builtin_sukisu_fixture() -> Result<()> {
        let path = std::env::var_os("SKYWARD_KSU_BOOT").context("SKYWARD_KSU_BOOT")?;
        assert!(matches!(inspect(File::open(path)?)?,
            RootTarget::Android { ksu_kernel: true, ksu_ramdisk: false, .. }));
        Ok(())
    }

    #[test]
    #[ignore = "requires a Magisk-patched Boot and Android settings database"]
    fn detects_current_magisk_fixture() -> Result<()> {
        let mut status = MagiskStatus::default();
        let target = inspect_status(File::open(std::env::var_os("SKYWARD_CURRENT_BOOT").context("SKYWARD_CURRENT_BOOT")?)?, &mut status, &mut KernelSuStatus::default())?;
        assert!(matches!(target, RootTarget::Android { magisk: true, .. }));
        assert_eq!(status.boot_ramdisk, Some(true));
        assert_eq!(status.patch_version, Some(PATCH_VERSION));
        let db = rusqlite::Connection::open_with_flags(
            std::env::var_os("SKYWARD_MAGISK_DB").context("SKYWARD_MAGISK_DB")?,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        assert_eq!(zygisk_setting(&db)?, ZygiskSetting::NotConfigured);
        Ok(())
    }

    #[test]
    fn zygisk_only_reports_an_explicit_saved_setting() -> Result<()> {
        let db = rusqlite::Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE settings (key TEXT PRIMARY KEY, value INTEGER)")?;
        assert_eq!(zygisk_setting(&db)?, ZygiskSetting::NotConfigured);
        db.execute_batch("INSERT INTO settings VALUES ('zygisk', 1)")?;
        assert_eq!(zygisk_setting(&db)?, ZygiskSetting::Enabled);
        db.execute_batch("UPDATE settings SET value = 0")?;
        assert_eq!(zygisk_setting(&db)?, ZygiskSetting::Disabled);
        db.execute_batch("UPDATE settings SET value = 2")?;
        assert_eq!(zygisk_setting(&db)?, ZygiskSetting::Unknown);
        Ok(())
    }

    #[test]
    fn only_successful_scripts_and_unslotted_boot_images_are_patch_candidates() {
        use skyward_install::Outcome;
        let flashed = |partition: &str, slots| Outcome::Flashed { partition: partition.into(), slots };
        assert!(post_install_boot_candidate(&Outcome::Ran { wipe_cache: false }));
        assert!(post_install_boot_candidate(&flashed("boot", vec![])));
        assert!(!post_install_boot_candidate(&flashed("dtbo", vec![])));
        assert!(!post_install_boot_candidate(&flashed("boot", vec![skyward_vab::Slot::A])));
        assert!(!post_install_boot_candidate(&Outcome::Cancelled));
        assert!(!post_install_boot_candidate(&Outcome::Failed(skyward_install::Failure::Disconnected)));
    }

    #[test]
    fn detects_magisk_in_lz4_ramdisk() -> Result<()> {
        use std::io::Write;
        let mut cpio = Vec::new();
        cpio::NewcBuilder::new(".backup/.magisk").write(&mut cpio, 0).finish()?;
        cpio::newc::trailer(&mut cpio)?;
        let mut frame = lz4_flex::frame::FrameEncoder::new(Vec::new());
        frame.write_all(&cpio)?;
        let compressed = lz4_flex::block::compress(&cpio);
        let legacy = [&[0x02, 0x21, 0x4c, 0x18][..], &(compressed.len() as u32).to_le_bytes(), &compressed].concat();
        for ramdisk in [cpio, frame.finish()?, legacy] {
            let mut boot = vec![0; 8192];
            boot[..8].copy_from_slice(b"ANDROID!");
            boot[8..12].copy_from_slice(&64_u32.to_le_bytes());
            boot[16..20].copy_from_slice(&(ramdisk.len() as u32).to_le_bytes());
            boot[36..40].copy_from_slice(&4096_u32.to_le_bytes());
            boot.extend(ramdisk);
            assert_eq!(inspect(io::Cursor::new(boot))?, RootTarget::Android {
                ksu_ramdisk: false, ksu_kernel: false, magisk: true,
            });
        }
        Ok(())
    }

    #[test]
    fn raphael_targets() -> Result<()> {
        let Some(root) = std::env::var_os("SKYWARD_TEST_BOOT_TARGETS") else { return Ok(()); };
        let root = Path::new(&root);
        assert_eq!(inspect(File::open(root.join("Android/boot.img"))?)?, RootTarget::Android { ksu_ramdisk: false, ksu_kernel: true, magisk: false });
        assert_eq!(inspect(File::open(root.join("Windows/boot.img"))?)?, RootTarget::Unsupported);
        Ok(())
    }

    #[test]
    fn release_refuses_prerelease_and_foreign_assets() {
        let asset = serde_json::json!({"name":"Magisk-v31.1.apk", "size":1024, "digest":format!("sha256:{}", "01".repeat(32)),
            "browser_download_url":"https://github.com/topjohnwu/Magisk/releases/download/v31.1/Magisk-v31.1.apk"});
        let mut response = serde_json::json!({"tag_name":"v31.1", "draft":false, "prerelease":false, "assets":[asset]});
        let parse = |response: &serde_json::Value| release_asset(RootProvider::Magisk, response.to_string().as_bytes());
        assert!(parse(&response).is_ok());
        response["prerelease"] = true.into();
        assert!(parse(&response).is_err());
        response["prerelease"] = false.into();
        response["assets"][0]["browser_download_url"] = "https://github.com/else/Magisk/releases/download/v31.1/Magisk-v31.1.apk".into();
        assert!(parse(&response).is_err());
    }

    #[test]
    fn oversized_cpio_names_are_rejected() {
        let mut image = vec![0; 8192];
        image[..8].copy_from_slice(b"ANDROID!");
        image[8..12].copy_from_slice(&1_u32.to_le_bytes());
        image[16..20].copy_from_slice(&110_u32.to_le_bytes());
        image[36..40].copy_from_slice(&4096_u32.to_le_bytes());
        image.extend_from_slice(b"070701");
        image.extend_from_slice(&[b'0'; 88]);
        image.extend_from_slice(b"ffffffff00000000");
        assert!(inspect(io::Cursor::new(image)).is_err());
    }
}
