//! Multi-Android systems that live as files on the primary Data partition.
//!
//! The primary group keeps the phone's own partitions and partition table.
//! Every other group is a set of areas, each a pinned file under
//! `/data/skyward/systems/<letter>` whose blocks the first program maps as
//! the group's partitions, plus the gzip-compressed boot images that start
//! it through that program. Switching writes only boot, dtbo and vbmeta.

use super::{multi_android_supported, with_cache};
use crate::raphael::file_groups::{
    BOOT_ROLES, BootFiles, BootImage, DATA_RESERVE, Deployment, FIRMWARE_ROLES, GIB, Hash, Layout, ROM_ROLES, System,
    VERSION, boot_layout, check_live_boot, partition_hash, plan_layout, prepare_boot,
};
pub(crate) use crate::raphael::file_groups::MainAccess;
use crate::raphael_gpt::multi_android::Group;
use crate::{raphael_layout, standalone};
use anyhow::{Context, Result, ensure};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use skyward_block::area::{self, Area, HEADER, MappedArea};
use skyward_block::{dm, erase, fstab, mount, probe, tools};
use skyward_install::package::MultiAndroidImages;
use skyward_sys::bcb;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

const ARGUMENT: &str = "--skyward-multi-android-pending-v3";
const METADATA: &str = "/metadata";
const DEPLOYMENT_DIR: &str = "/metadata/skyward";
const DEPLOYMENT: &str = "multi-android.json";
const MIRROR: &str = ".skyward-multi-android-v3";
const JOURNAL: &str = ".skyward-multi-android-pending-v3";
const PRIMARY_BOOT: &str = ".skyward-multi-android-primary-boot";
const FOLDER: &str = "/data/skyward/systems";
const CHUNK: usize = 1 << 20;
const RECORD_LIMIT: u64 = 1 << 20;
const ROM_PREFIX: usize = 8192 + 4;
/// Where the release packer keeps the first program in the recovery
/// partition's free padding, past the boot image and its AVB metadata.
const SHIM_OFFSET: u64 = 0x0340_0000;
const SHIM_MAGIC: &[u8; 16] = b"SKYWARD-SHIM-V1\0";
const SHIM_HEAD: u64 = 16 + 8 + 32;
const SHIM_LIMIT: u64 = 32 << 20;
const SCRIPT_NOTE: &str = "The ZIP's own installer will run against the new group. Its boot images are checked after it finishes.";

pub(crate) enum InstallEvent {
    Progress(skyward_ui::app::MultiAndroidProgress),
    Output(String),
    /// Shared firmware the ZIP installer changed, staged for review.
    Firmware(Vec<skyward_ui::app::MultiAndroidFirmware>),
}

fn report_firmware(manifest: Option<super::firmware::Manifest>, report: &mut dyn FnMut(InstallEvent)) {
    let Some(manifest) = manifest else { return };
    report(InstallEvent::Firmware(manifest.entries.into_iter().map(|entry| skyward_ui::app::MultiAndroidFirmware {
        name: entry.name, bytes: entry.bytes, boot_chain: entry.boot_chain,
    }).collect()));
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum Change {
    Activate { from: Group, to: Group },
}

/// What a switch left in cache before it touched the boot partitions.
#[derive(Serialize, Deserialize)]
struct Journal {
    change: Change,
    /// The hash of each boot partition's whole content after the switch.
    to_boot: Vec<Hash>,
    /// The manifest as it stands once the switch is done.
    deployment: Deployment,
}

struct BootPartition {
    name: &'static str,
    bytes: u64,
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / GIB as f64
}

fn random_id() -> [u8; 16] {
    let mut id = [0u8; 16];
    if let Ok(mut file) = File::open("/dev/urandom") {
        let _ = file.read_exact(&mut id);
    }
    if id == [0; 16] {
        let digest = Sha256::digest(format!("skyward-multi-android-{}", std::process::id()));
        id.copy_from_slice(&digest[..16]);
    }
    id
}

// ---- records -------------------------------------------------------------

fn write_framed(path: &Path, bytes: &[u8]) -> Result<()> {
    let directory = path.parent().context("a record needs a folder")?;
    let mut file = tempfile::Builder::new().prefix(".skyward-multi-android-").tempfile_in(directory)?;
    file.write_all(&Sha256::digest(bytes))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

fn replace_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let directory = path.parent().context("a record needs a folder")?;
    let mut file = tempfile::Builder::new().prefix(".skyward-multi-android-").tempfile_in(directory)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

fn read_framed<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("open {}", path.display())),
    };
    ensure!(file.metadata()?.is_file(), "invalid multi-Android record {}", path.display());
    let mut bytes = Vec::new();
    file.take(RECORD_LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() >= 32 && bytes.len() as u64 <= RECORD_LIMIT, "invalid multi-Android record size in {}", path.display());
    let (hash, contents) = bytes.split_at(32);
    ensure!(hash == &Sha256::digest(contents)[..], "multi-Android record checksum mismatch in {}", path.display());
    Ok(Some(serde_json::from_slice(contents)?))
}

/// Do `work` on /metadata, mounted read-only where it is not mounted yet,
/// and writable for the time of the work when asked.
fn with_metadata<T>(write: bool, work: impl FnOnce() -> Result<T>) -> Result<T> {
    let at = Path::new(METADATA);
    let mounted_here = !mount::is_mount_point(at)?;
    if mounted_here {
        mount::mount_ro(&standalone::device("metadata")?, at)?;
    }
    let restore_ro = write && mount::visible(at)?.is_some_and(|visible| visible.read_only);
    if restore_ro && let Err(error) = mount::remount_writable(at, true) {
        if mounted_here {
            let _ = mount::umount(at);
        }
        return Err(error);
    }
    let result = work();
    let mut cleanup = Ok(());
    if restore_ro && let Err(error) = mount::remount_writable(at, false) {
        cleanup = Err(error);
    }
    if mounted_here && let Err(error) = mount::umount(at) {
        if cleanup.is_ok() {
            cleanup = Err(error);
        }
    }
    match result {
        Ok(value) => {
            cleanup?;
            Ok(value)
        }
        Err(error) => {
            let _ = cleanup;
            Err(error)
        }
    }
}

fn metadata_path() -> PathBuf {
    Path::new(DEPLOYMENT_DIR).join(DEPLOYMENT)
}

fn check_manifest(deployment: &Deployment) -> Result<()> {
    ensure!(deployment.version == VERSION, "unsupported multi-Android manifest version {}", deployment.version);
    ensure!(deployment.systems.contains_key(&Group::A), "multi-Android manifest has no primary system");
    ensure!(deployment.systems.contains_key(&deployment.active), "multi-Android manifest's active system is missing");
    for (group, system) in &deployment.systems {
        system.config(*group).with_context(|| format!("multi-Android group {}", group.letter()))?;
        // The primary group has no areas to prepare and is always usable.
        ensure!(system.ready || *group != deployment.active || *group == Group::A, "the active multi-Android group is not completely installed");
        if *group != Group::A {
            ensure!(system.boot.is_some(), "multi-Android group {} has no boot images", group.letter());
        }
    }
    if let Some(hashes) = &deployment.boot_hashes {
        ensure!(hashes.len() == BOOT_ROLES.len(), "multi-Android manifest has an invalid boot image record");
    }
    Ok(())
}

fn save_manifest(deployment: &Deployment) -> Result<()> {
    check_manifest(deployment)?;
    let bytes = serde_json::to_vec(deployment)?;
    ensure!(bytes.len() as u64 + 32 <= RECORD_LIMIT, "multi-Android manifest is too large");
    with_metadata(true, || {
        fs::create_dir_all(DEPLOYMENT_DIR)?;
        write_framed(&metadata_path(), &bytes)
    }).context("save the multi-Android manifest on metadata")?;
    if let Err(error) = with_cache(|directory| write_framed(&directory.join(MIRROR), &bytes)) {
        let _ = skyward_sys::kmsg(&format!("multi-Android: could not mirror the manifest in cache: {error:#}"));
    }
    Ok(())
}

fn load_manifest() -> Result<Option<Deployment>> {
    let metadata = if standalone::present("metadata")? {
        with_metadata(false, || read_framed(&metadata_path()))
    } else {
        Ok(None)
    };
    match metadata {
        Ok(Some(deployment)) => {
            check_manifest(&deployment).context("multi-Android manifest")?;
            Ok(Some(deployment))
        }
        // Metadata is readable and holds no manifest: no groups are set up.
        Ok(None) => Ok(None),
        Err(error) => match with_cache(|directory| read_framed(&directory.join(MIRROR))) {
            Ok(Some(deployment)) => {
                check_manifest(&deployment).context("multi-Android manifest in cache")?;
                let _ = skyward_sys::kmsg(&format!("multi-Android: using the manifest kept in cache after: {error:#}"));
                Ok(Some(deployment))
            }
            Ok(None) => Err(error).context("read the multi-Android manifest"),
            Err(mirror) => Err(error).context(format!("read the multi-Android manifest (cache copy: {mirror:#})")),
        },
    }
}

fn remove_manifest() -> Result<()> {
    with_metadata(true, || {
        match fs::remove_file(metadata_path()) {
            Ok(()) => File::open(DEPLOYMENT_DIR)?.sync_all()?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    })?;
    with_cache(|directory| {
        remove_folder(&directory.join(PRIMARY_BOOT))?;
        match fs::remove_file(directory.join(MIRROR)) {
            Ok(()) => File::open(directory)?.sync_all()?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    })
}

fn journal_image(index: usize) -> String {
    format!("{JOURNAL}.boot{index}")
}

fn load_journal() -> Result<Option<Journal>> {
    with_cache(|directory| read_framed(&directory.join(JOURNAL)))
}

fn clear_journal() -> Result<()> {
    with_cache(|directory| {
        let mut removed = false;
        let names = std::iter::once(JOURNAL.to_string()).chain((0..BOOT_ROLES.len()).map(journal_image));
        for name in names {
            match fs::remove_file(directory.join(&name)) {
                Ok(()) => removed = true,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        if removed {
            File::open(directory)?.sync_all()?;
        }
        Ok(())
    })
}

fn arm() -> Result<()> {
    let misc = bcb::misc();
    let previous = bcb::read(&misc)?;
    ensure!(previous.command.is_empty() && previous.args.is_empty(), "another boot request is pending");
    let request = bcb::Bcb { command: "boot-recovery".into(), args: vec![ARGUMENT.into()] };
    bcb::write(&misc, &request)?;
    ensure!(bcb::read(&misc)? == request, "could not verify the recovery boot request");
    Ok(())
}

fn disarm() -> Result<()> {
    bcb::clear(&bcb::misc())?;
    clear_journal()
}

pub(crate) fn pending(message: &bcb::Bcb) -> bool {
    message.args.iter().any(|arg| arg == ARGUMENT)
}

fn legacy_layout_present() -> Result<bool> {
    for name in ["bootimg_a", "bootimg_b", "system_a", "system_b", "userdata_a", "userdata_b", "metadata_a", "metadata_b", "skyward_txn"] {
        if standalone::present(name)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn check_pending() -> Result<()> {
    ensure!(!pending(&bcb::read(&bcb::misc())?), "a multi-Android switch is pending; restart Recovery");
    Ok(())
}

pub(crate) fn check_main(access: MainAccess) -> Result<()> {
    check_pending()?;
    let active = load_manifest()?.filter(|deployment| deployment.secondary_count() != 0).map(|deployment| deployment.active);
    access.check(active)
}

// ---- primary Data and the partition layout -------------------------------

fn free_data() -> Result<u64> {
    Ok(mount::space(Path::new("/data"))?.available)
}

fn check_data() -> Result<()> {
    let visible = mount::visible(Path::new("/data"))?.context("Data is not open; unlock internal storage first")?;
    ensure!(visible.root == Path::new("/") && !visible.read_only && matches!(visible.filesystem.as_str(), "ext4" | "f2fs"),
        "multi-Android needs primary Data mounted writable as ext4 or f2fs");
    let entries = fstab::read("/data")?;
    ensure!(!entries.is_empty(), "the ROM's fstab does not describe /data");
    ensure!(skyward_crypto::encryption::whole(&entries)?.is_none(), "multi-Android does not support metadata-encrypted Data");
    ensure!(standalone::present("metadata")?, "multi-Android needs the metadata partition");
    ensure!(!legacy_layout_present()?, "an older partition-group multi-Android layout is present; restore the stock partition table before using file-backed groups");
    Ok(())
}

fn primary_sizes(firmware: &[String]) -> Result<BTreeMap<String, u64>> {
    let mut sizes = BTreeMap::new();
    for role in ["system", "vendor", "cust", "metadata"].into_iter().chain(firmware.iter().map(String::as_str)) {
        if standalone::present(role)? {
            let device = standalone::device(role)?;
            sizes.insert(role.to_string(), skyward_block::size_bytes(&device)?);
        }
    }
    for role in ["system", "vendor", "metadata"] {
        ensure!(sizes.contains_key(role), "the primary layout has no {role} partition");
    }
    Ok(sizes)
}

fn present_firmware() -> Result<Vec<String>> {
    let mut roles = Vec::new();
    for role in FIRMWARE_ROLES {
        if standalone::present(role)? {
            roles.push(role.to_string());
        }
    }
    Ok(roles)
}

fn group_folder(group: Group) -> PathBuf {
    Path::new(FOLDER).join(group.letter().to_string())
}

fn remove_folder(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
    }
}

// ---- boot partitions and images ------------------------------------------

fn boot_partitions() -> Result<Vec<BootPartition>> {
    BOOT_ROLES.iter().map(|name| {
        let device = standalone::device(name).with_context(|| format!("the {name} partition is missing"))?;
        let bytes = skyward_block::size_bytes(&device)?;
        ensure!(bytes >= 256 && bytes.is_multiple_of(512), "the {name} partition has an invalid size");
        Ok(BootPartition { name, bytes })
    }).collect()
}

fn open_boot_partitions(write: bool) -> Result<Vec<File>> {
    BOOT_ROLES.iter().map(|name| {
        let device = standalone::device(name).with_context(|| format!("the {name} partition is missing"))?;
        if write {
            raphael_layout::claim(&device).with_context(|| format!("claim {name}"))
        } else {
            // by-name entries are symlinks to the partition node.
            File::open(&device).with_context(|| format!("open {name}"))
        }
    }).collect()
}

fn digest(file: &File, offset: u64, length: u64) -> Result<Hash> {
    let mut hash = Sha256::new();
    let mut bytes = vec![0; CHUNK];
    let mut at = 0;
    while at < length {
        let count = (length - at).min(bytes.len() as u64) as usize;
        file.read_exact_at(&mut bytes[..count], offset + at)?;
        hash.update(&bytes[..count]);
        at += count as u64;
    }
    Ok(hash.finalize().into())
}

fn sync_image(file: &File, offset: u64, capacity: u64) -> Result<()> {
    file.sync_all()?;
    let status = unsafe { libc::posix_fadvise(file.as_raw_fd(), offset as libc::off_t, capacity as libc::off_t, libc::POSIX_FADV_DONTNEED) };
    ensure!(status == 0, "drop cached pages before image readback: {}", io::Error::from_raw_os_error(status));
    Ok(())
}

/// Writes `bytes` of `source` at `offset`, pads the rest of `capacity` with
/// zeros, and reads the whole range back.
fn write_image(source: &mut dyn Read, bytes: u64, file: &File, offset: u64, capacity: u64) -> Result<Hash> {
    ensure!(bytes <= capacity, "image exceeds its physical partition");
    let mut hash = Sha256::new();
    let mut buffer = vec![0; CHUNK];
    let mut at = 0;
    while at < capacity {
        let size = (capacity - at).min(buffer.len() as u64) as usize;
        let data = bytes.saturating_sub(at).min(size as u64) as usize;
        source.read_exact(&mut buffer[..data])?;
        buffer[data..size].fill(0);
        file.write_all_at(&buffer[..size], offset + at)?;
        hash.update(&buffer[..size]);
        at += size as u64;
    }
    ensure!(source.read(&mut [0; 1])? == 0, "image stream is longer than its declared size");
    sync_image(file, offset, capacity)?;
    let hash: Hash = hash.finalize().into();
    ensure!(digest(file, offset, capacity)? == hash, "image failed readback verification");
    Ok(hash)
}

fn write_transfer(source: &mut dyn Read, ranges: &[(u64, u64)], file: &File, offset: u64, capacity: u64) -> Result<()> {
    let mut sorted = ranges.to_vec();
    sorted.sort_unstable();
    let mut gaps = Vec::new();
    let mut at = 0;
    for (start, end) in sorted {
        ensure!(at <= start && start < end && end <= capacity, "invalid static OTA target range");
        if at < start {
            gaps.push((at, start));
        }
        at = end;
    }
    if at < capacity {
        gaps.push((at, capacity));
    }
    let mut buffer = vec![0; CHUNK];
    let mut hash = Sha256::new();
    for &(start, end) in ranges {
        let mut at = start;
        while at < end {
            let count = (end - at).min(buffer.len() as u64) as usize;
            source.read_exact(&mut buffer[..count])?;
            file.write_all_at(&buffer[..count], offset + at)?;
            hash.update(&buffer[..count]);
            at += count as u64;
        }
    }
    for &(start, end) in &gaps {
        let mut at = start;
        while at < end {
            let count = (end - at).min(buffer.len() as u64) as usize;
            buffer[..count].fill(0);
            file.write_all_at(&buffer[..count], offset + at)?;
            hash.update(&buffer[..count]);
            at += count as u64;
        }
    }
    sync_image(file, offset, capacity)?;
    let mut readback = Sha256::new();
    let mut bytes = vec![0; CHUNK];
    for &(start, end) in ranges.iter().chain(&gaps) {
        let mut at = 0;
        while at < end - start {
            let count = (end - start - at).min(bytes.len() as u64) as usize;
            file.read_exact_at(&mut bytes[..count], offset + start + at)?;
            readback.update(&bytes[..count]);
            at += count as u64;
        }
    }
    ensure!(readback.finalize() == hash.finalize(), "static OTA image failed readback verification");
    Ok(())
}

fn zero_range(file: &File, offset: u64, capacity: u64) -> Result<()> {
    let zeros = vec![0; CHUNK];
    let mut at = 0;
    while at < capacity {
        let count = (capacity - at).min(zeros.len() as u64) as usize;
        file.write_all_at(&zeros[..count], offset + at)?;
        at += count as u64;
    }
    sync_image(file, offset, capacity)
}

/// The first program that lays a secondary group's areas out, kept by the
/// release packer in the recovery partition's padding.
fn shim() -> Result<Vec<u8>> {
    let device = standalone::device("recovery")?;
    let size = skyward_block::size_bytes(&device)?;
    ensure!(size >= SHIM_OFFSET + SHIM_HEAD, "the recovery partition is too small to hold the first program");
    let file = File::open(&device).with_context(|| format!("open {}", device.display()))?;
    let mut head = [0u8; SHIM_HEAD as usize];
    file.read_exact_at(&mut head, SHIM_OFFSET).context("read the first program from the recovery partition")?;
    ensure!(&head[..16] == SHIM_MAGIC, "this Recovery image carries no multi-Android first program; build it with the release packer");
    let length = u64::from_le_bytes(head[16..24].try_into().expect("8 bytes"));
    ensure!(length > 0 && length <= SHIM_LIMIT && SHIM_OFFSET + SHIM_HEAD + length <= size,
        "the recovery partition's first program has an invalid length");
    let mut bytes = vec![0u8; length as usize];
    file.read_exact_at(&mut bytes, SHIM_OFFSET + SHIM_HEAD).context("read the first program from the recovery partition")?;
    ensure!(Sha256::digest(&bytes)[..] == head[24..56], "the recovery partition's first program is damaged");
    Ok(bytes)
}

fn store_boot_file(folder: &Path, role: &str, raw: &[u8]) -> Result<BootImage> {
    let path = folder.join(format!("{role}.img.gz"));
    let mut gz = Vec::new();
    {
        let mut encoder = GzEncoder::new(&mut gz, Compression::new(6));
        encoder.write_all(raw)?;
        encoder.finish()?;
    }
    replace_file(&path, &gz)?;
    Ok(BootImage { raw_sha: Sha256::digest(raw).into(), gz_sha: Sha256::digest(&gz).into(), raw_len: raw.len() as u64 })
}

fn load_boot_gzip(folder: &Path, role: &str, image: &BootImage) -> Result<Vec<u8>> {
    let path = folder.join(format!("{role}.img.gz"));
    let gz = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    ensure!(Sha256::digest(&gz)[..] == image.gz_sha, "{} is damaged", path.display());
    Ok(gz)
}

fn load_boot_image(folder: &Path, role: &str, image: &BootImage) -> Result<Vec<u8>> {
    let gz = load_boot_gzip(folder, role, image)?;
    let mut raw = Vec::with_capacity(image.raw_len as usize);
    GzDecoder::new(&gz[..]).read_to_end(&mut raw).with_context(|| format!("unpack {role} image"))?;
    ensure!(raw.len() as u64 == image.raw_len && Sha256::digest(&raw)[..] == image.raw_sha, "the saved {role} image is damaged");
    Ok(raw)
}

fn store_boot_set(folder: &Path, system: &mut System, raws: &[Vec<u8>]) -> Result<()> {
    let mut saved = Vec::new();
    for (role, raw) in BOOT_ROLES.iter().zip(raws) {
        saved.push(store_boot_file(folder, role, raw).with_context(|| format!("save the group's {role} image"))?);
    }
    system.boot = Some(BootFiles { boot: saved[0].clone(), dtbo: saved[1].clone(), vbmeta: saved[2].clone() });
    Ok(())
}

/// The images that start `group`: the primary's saved images as they are,
/// or a secondary's own images with the first program and the group's
/// layout put into them.
fn read_boot_set(folder: &Path, files: &BootFiles) -> Result<[Vec<u8>; 3]> {
    let mut raw: [Vec<u8>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (index, role) in BOOT_ROLES.iter().enumerate() {
        raw[index] = load_boot_image(folder, role, files.get(role).context("missing boot image record")?)
            .with_context(|| format!("load the group's {role} image"))?;
    }
    Ok(raw)
}

fn mirror_primary_boot(cache: &Path, data: &Path, files: &BootFiles) -> Result<()> {
    let mirror = cache.join(PRIMARY_BOOT);
    fs::create_dir_all(&mirror)?;
    for role in BOOT_ROLES {
        let image = files.get(role).context("missing primary boot image record")?;
        let compressed = load_boot_gzip(data, role, image)?;
        replace_file(&mirror.join(format!("{role}.img.gz")), &compressed)?;
    }
    File::open(cache)?.sync_all()?;
    Ok(())
}

fn read_primary_boot_from_data(folder: &Path, files: &BootFiles) -> Result<[Vec<u8>; 3]> {
    let data = Path::new("/data");
    if mount::is_mount_point(data)? {
        return read_boot_set(folder, files);
    }
    let source = standalone::device("userdata")?;
    let temporary = tempfile::Builder::new().prefix("skyward-primary-boot.").tempdir_in("/tmp")?;
    let saved = temporary.path().join(folder.strip_prefix(data)?);
    mount::mount_ro(&source, temporary.path()).context("open the filesystem containing the primary boot backup")?;
    let images = read_boot_set(&saved, files);
    let unmounted = mount::umount(temporary.path());
    if unmounted.is_err() {
        let _ = mount::umount_detach(temporary.path());
    }
    let images = images?;
    unmounted?;
    Ok(images)
}

fn prepared_boot(system: &System, group: Group, shim: &[u8], folder: &Path) -> Result<[Vec<u8>; 3]> {
    let files = system.boot.as_ref().context("the group's boot images are missing")?;
    if group == Group::A {
        return match with_cache(|cache| read_boot_set(&cache.join(PRIMARY_BOOT), files)) {
            Ok(raw) => Ok(raw),
            Err(cache) => read_primary_boot_from_data(folder, files).with_context(|| format!(
                "restore the primary boot images from Data (Cache copy unavailable: {cache:#})"
            )),
        };
    }
    let raw = read_boot_set(folder, files)?;
    let config = system.config(group)?;
    prepare_boot([&raw[0], &raw[1], &raw[2]], shim, &config)
}

#[cfg(test)]
mod boot_tests {
    use super::*;

    #[test]
    fn primary_boot_can_be_restored_from_cache_without_data() -> Result<()> {
        let data = tempfile::tempdir()?;
        let cache = tempfile::tempdir()?;
        let originals = [vec![1; 512], vec![2; 512], vec![3; 512]];
        let files = BootFiles {
            boot: store_boot_file(data.path(), "boot", &originals[0])?,
            dtbo: store_boot_file(data.path(), "dtbo", &originals[1])?,
            vbmeta: store_boot_file(data.path(), "vbmeta", &originals[2])?,
        };
        mirror_primary_boot(cache.path(), data.path(), &files)?;
        data.close()?;
        let mirror = cache.path().join(PRIMARY_BOOT);
        assert_eq!(read_boot_set(&mirror, &files)?, originals);
        fs::write(mirror.join("dtbo.img.gz"), b"invalid")?;
        assert!(read_boot_set(&mirror, &files).is_err());
        Ok(())
    }
}

fn write_boot_partition(device: &File, raw: &[u8], capacity: u64) -> Result<Hash> {
    ensure!(raw.len() as u64 <= capacity, "image of {} bytes exceeds its {capacity}-byte partition", raw.len());
    let mut source = raw;
    write_image(&mut source, raw.len() as u64, device, 0, capacity)
}

// ---- areas as block devices ----------------------------------------------

/// Areas of one group mapped together as block devices for the work at hand.
struct OpenAreas {
    areas: Vec<(String, MappedArea)>,
}

impl OpenAreas {
    fn open(areas: &BTreeMap<String, Area>, roles: &[&str], writable: bool) -> Result<Self> {
        let mut open = Vec::new();
        for role in roles {
            let Some(area) = areas.get(*role) else { continue };
            let name = format!("skyward-ma-{role}");
            match area.map_range(&name, true, writable) {
                Ok(mapped) => open.push((role.to_string(), mapped)),
                Err(error) => {
                    for (_, mapped) in open.drain(..).rev() {
                        let _ = mapped.close();
                    }
                    return Err(error).with_context(|| format!("map the {role} area"));
                }
            }
        }
        Ok(Self { areas: open })
    }

    fn path(&self, role: &str) -> Result<&Path> {
        self.areas.iter().find(|(name, _)| name == role).map(|(_, mapped)| mapped.path())
            .with_context(|| format!("no mapped {role} area"))
    }

    /// The mapped device opened for writing.
    fn file(&self, role: &str) -> Result<File> {
        Ok(OpenOptions::new().read(true).write(true).open(self.path(role)?)?)
    }

    /// The mapped device opened for reading only, for read-only mappings.
    fn read_file(&self, role: &str) -> Result<File> {
        Ok(File::open(self.path(role)?)?)
    }

    fn close(mut self) -> Result<()> {
        let mut failed = Vec::new();
        for (role, mapped) in std::mem::take(&mut self.areas).into_iter().rev() {
            if let Err(error) = mapped.close() {
                failed.push(format!("{role}: {error:#}"));
            }
        }
        ensure!(failed.is_empty(), "release mapped areas: {}", failed.join("; "));
        Ok(())
    }
}

impl Drop for OpenAreas {
    fn drop(&mut self) {
        for (_, mapped) in self.areas.drain(..).rev() {
            let _ = mapped.close();
        }
    }
}

fn map_group(areas: &BTreeMap<String, Area>, writable: bool) -> Result<OpenAreas> {
    let roles: Vec<&str> = areas.keys().map(String::as_str).collect();
    OpenAreas::open(areas, &roles, writable)
}

/// Record where each area's blocks lie again after writing through a
/// mapping, filling any holes a discard left.
fn refresh_areas(areas: &mut BTreeMap<String, Area>) -> Result<()> {
    for (role, area) in areas.iter_mut() {
        area.refresh_extents().with_context(|| format!("record the {role} area's blocks after writing"))?;
    }
    Ok(())
}

fn read_area_prefix(mapped: &OpenAreas, role: &str, bytes: u64) -> Result<Vec<u8>> {
    let file = mapped.read_file(role)?;
    let mut prefix = vec![0u8; bytes as usize];
    file.read_exact_at(&mut prefix, 0)?;
    Ok(prefix)
}

fn read_area_prefix_open(areas: &BTreeMap<String, Area>, role: &str, bytes: u64) -> Result<Vec<u8>> {
    let mapped = OpenAreas::open(areas, &[role], false)?;
    let result = read_area_prefix(&mapped, role, bytes);
    let closed = mapped.close();
    let value = result?;
    closed?;
    Ok(value)
}

fn format_metadata(mapped: &OpenAreas) -> Result<()> {
    let tool = tools::find("mke2fs")?;
    ensure!(tool.libraries.is_empty(), "mke2fs must be available in the recovery ramdisk");
    erase::make_no_discard(mapped.path("metadata")?, "ext4", &[], false).context("prepare secondary metadata")?;
    File::open(mapped.path("metadata")?)?.sync_all()?;
    Ok(())
}

fn rom_capacities(system: &System) -> Result<[u64; 3]> {
    let mut capacities = [0u64; 3];
    for (index, role) in ROM_ROLES.into_iter().enumerate() {
        if let Some(area) = system.areas.get(role) {
            capacities[index] = area.size - HEADER;
        }
    }
    Ok(capacities)
}

// ---- ROM packages --------------------------------------------------------

fn package_file(path: &Path) -> Result<File> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)
        .with_context(|| format!("open ROM package {}", path.display()))?;
    ensure!(file.metadata()?.is_file(), "the ROM package must be a regular file");
    Ok(file)
}

fn inspect_rom(zip: &mut MultiAndroidImages<File>) -> Result<([u64; 2], bool)> {
    if let Some(sizes) = zip.static_transfer_sizes() {
        ensure!(sizes.into_iter().all(|bytes| bytes >= ROM_PREFIX as u64), "static ROM image is too small");
        return Ok((sizes, false));
    }
    let mut retrofit = false;
    let mut sizes = [0; 2];
    for (index, name) in ROM_ROLES.into_iter().take(2).enumerate() {
        sizes[index] = zip.with_image(&format!("{name}.img"), u64::MAX, |image, bytes| {
            let mut prefix = [0; ROM_PREFIX];
            image.read_exact(&mut prefix)?;
            if index == 0 {
                retrofit = standalone::has_lp_geometry(io::Cursor::new(prefix))?;
            }
            if !retrofit {
                check_static_image(name, &prefix, bytes)?;
            }
            Ok(bytes)
        })?;
    }
    Ok((sizes, retrofit))
}

fn check_cust(zip: &mut MultiAndroidImages<File>, capacity: u64) -> Result<()> {
    if zip.is_static_ota() && !zip.has_cust_image() {
        return Ok(());
    }
    let static_ota = zip.is_static_ota();
    zip.with_image("cust.img", capacity, |_, bytes| {
        ensure!(static_ota || bytes == capacity, "cust image must match the complete physical backing size");
        Ok(())
    })
}

fn write_rom_image(zip: &mut MultiAndroidImages<File>, name: &str, file: &File, offset: u64, capacity: u64) -> Result<()> {
    let index = match name { "system" => Some(0), "vendor" => Some(1), _ => None };
    let bytes = if let Some((sizes, index)) = zip.static_transfer_sizes().zip(index) {
        zip.with_transfer(name, capacity, |source, ranges| write_transfer(source, ranges, file, offset, capacity))?;
        sizes[index]
    } else if name == "cust" && zip.is_static_ota() && !zip.has_cust_image() {
        return zero_range(file, offset, capacity).context("initialize secondary CUST");
    } else {
        zip.with_image(&format!("{name}.img"), capacity, |image, bytes| {
            write_image(image, bytes, file, offset, capacity)?;
            Ok(bytes)
        })?
    };
    // AVB locates the footer relative to the physical end of the partition.
    if bytes < capacity && bytes >= 64 {
        let mut magic = [0; 4];
        file.read_exact_at(&mut magic, offset + bytes - 64)?;
        ensure!(&magic != b"AVBf", "{name} needs a {bytes}-byte partition to retain its AVB footer");
    }
    Ok(())
}

/// Names ROM packages give each switched firmware image.
fn firmware_images(role: &str) -> &'static [&'static str] {
    match role {
        "modem" => &["NON-HLOS.bin", "modem.img"],
        "dsp" => &["dspso.bin", "dsp.img"],
        "bluetooth" => &["BTFM.bin", "bluetooth.img"],
        _ => &[],
    }
}

/// Writes the ROM's own copy of a switched firmware partition, when it has
/// one, padding to the partition size. Returns whether it wrote.
fn write_firmware_image(zip: &mut MultiAndroidImages<File>, role: &str, file: &File, offset: u64, capacity: u64) -> Result<bool> {
    for name in firmware_images(role) {
        if zip.image_members(name).is_none() {
            continue;
        }
        zip.with_image(name, capacity, |image, bytes| write_image(image, bytes, file, offset, capacity).map(|_| ()))
            .with_context(|| format!("write {role} from {name}"))?;
        return Ok(true);
    }
    Ok(false)
}

/// Only an explicitly unlocked bootloader relaxes the AVB pairing rules.
fn bootloader_unlocked() -> bool {
    crate::recovery_protect::bootloader_unlocked() == Some(true)
}

fn checked_boot_header(name: &str, source: &mut dyn Read, bytes: u64, primary: &File, unlocked: bool) -> Result<(Vec<u8>, Vec<String>)> {
    let magic: &[u8] = match name {
        "boot" | "init_boot" => b"ANDROID!",
        "vendor_boot" => b"VNDRBOOT",
        "dtbo" => &[0xd7, 0xb7, 0xab, 0x1e],
        _ => b"AVB0",
    };
    ensure!(bytes >= 256, "truncated {name} image");
    let mut header = vec![0; 256];
    source.read_exact(&mut header)?;
    ensure!(header.starts_with(magic), "unrecognized {name} image");
    let mut notes = Vec::new();
    if name.starts_with("vbmeta") {
        let mut original = [0; 256];
        primary.read_exact_at(&mut original, 0)?;
        notes = crate::raphael_gpt::multi_android::vbmeta_pair(name, &header, &original, unlocked)?;
    }
    Ok((header, notes))
}

fn check_boot_images(zip: &mut MultiAndroidImages<File>, boot: &[BootPartition], primary: &[File]) -> Result<Vec<String>> {
    let unlocked = bootloader_unlocked();
    let mut notes = Vec::new();
    for (role, primary) in boot.iter().zip(primary) {
        notes.extend(zip.with_image(&format!("{}.img", role.name), role.bytes, |image, bytes| {
            checked_boot_header(role.name, image, bytes, primary, unlocked).map(|(_, notes)| notes)
        })?);
    }
    Ok(notes)
}

fn verify_rom(
    retrofit: bool,
    mut read: impl FnMut(usize, u64, &mut [u8]) -> Result<()>,
    capacities: [u64; 3],
) -> Result<()> {
    if retrofit {
        let metadata = skyward_lp::read_with(|offset, length| {
            ensure!(offset.checked_add(length as u64).is_some_and(|last| last <= capacities[0]), "LP metadata is outside system");
            let mut bytes = vec![0; length];
            read(0, offset, &mut bytes)?;
            Ok(bytes)
        }, 0)?;
        let names = skyward_lp::raphael::installed_backing_names(&metadata)?;
        skyward_lp::raphael::validate_installed(&metadata, &capacities[..names.len()])?;
    } else {
        for (index, (name, limit)) in ROM_ROLES.into_iter().zip(capacities).take(2).enumerate() {
            let mut header = [0; ROM_PREFIX];
            read(index, 0, &mut header)?;
            check_static_image(name, &header, limit)?;
        }
    }
    Ok(())
}

fn check_static_image(name: &str, header: &[u8; ROM_PREFIX], limit: u64) -> Result<()> {
    ensure!(!standalone::has_lp_geometry(io::Cursor::new(header))?, "static {name} contains LP geometry");
    let filesystem = probe::android_filesystem(header[1024..4096].try_into()?)?;
    ensure!(filesystem.is_some_and(|(filesystem, bytes)| standalone::allows_physical_filesystem(true, name, filesystem) && bytes <= limit),
        "{name} has no supported static filesystem fitting its {limit}-byte image");
    Ok(())
}

/// A ROM ZIP as multi-Android installs it: complete partition images it
/// writes itself, or an installer it runs against the target group.
enum Rom {
    Images { zip: MultiAndroidImages<File>, sizes: [u64; 2], retrofit: bool },
    Script,
}

fn open_rom(path: &Path) -> Result<Rom> {
    let images = MultiAndroidImages::open(package_file(path)?).and_then(|mut zip| {
        let (sizes, retrofit) = inspect_rom(&mut zip).context("ROM system/vendor images")?;
        Ok(Rom::Images { zip, sizes, retrofit })
    });
    match images {
        Ok(rom) => Ok(rom),
        Err(images) if skyward_install::isolated::has_installer(package_file(path)?)? => {
            skyward_install::package::check_multi_android_script(package_file(path)?)
                .with_context(|| format!("the ZIP has no complete partition images ({images:#}) and its installer cannot run in a secondary group"))?;
            Ok(Rom::Script)
        }
        Err(images) => Err(images),
    }
}

impl Rom {
    fn layout_rom(&self) -> Option<([u64; 2], bool)> {
        match self {
            Self::Images { sizes, retrofit, .. } => Some((*sizes, *retrofit)),
            Self::Script => None,
        }
    }
}

// ---- installers ----------------------------------------------------------

/// Device-mapper nodes made for one installer run, removed when dropped.
#[derive(Default)]
struct Slices(Vec<String>);

impl Slices {
    fn linear(&mut self, name: String, parent: &Path, range: (u64, u64), readonly: bool) -> Result<PathBuf> {
        let (start, end) = range;
        ensure!(start < end && start.is_multiple_of(512) && end.is_multiple_of(512), "invalid installer slice {name}");
        ensure!(end <= skyward_block::size_bytes(parent)?, "installer slice {name} exceeds its backing device");
        let target = dm::Target::Linear { sectors: (end - start) / 512, device: skyward_block::devnum(parent)?, offset: start / 512 };
        let path = dm::create(&name, &[target], readonly)?;
        self.0.push(name.clone());
        ensure!(skyward_block::size_bytes(&path)? == end - start && dm::readonly(&name)? == readonly,
            "unexpected installer slice geometry or permissions for {name}");
        Ok(path)
    }

    fn close(mut self) -> Result<()> {
        let mut failed = Vec::new();
        for name in self.0.drain(..).rev() {
            if let Err(error) = dm::remove(&name) {
                failed.push(format!("{name}: {error:#}"));
            }
        }
        ensure!(failed.is_empty(), "release installer slices: {}", failed.join("; "));
        Ok(())
    }
}

impl Drop for Slices {
    fn drop(&mut self) {
        for name in self.0.drain(..).rev() {
            let _ = dm::remove(&name);
        }
    }
}

/// Shared partitions offered to an installer: firmware it may update is
/// captured in RAM snapshots, device state stays read-only. Partitions of
/// multi-Android groups and of the target view are left out. Busy ones are
/// skipped and named.
fn shared_partitions(slices: &mut Slices, capture: &mut super::firmware::Capture,
    writable: &[skyward_install::isolated::Node], report: &mut dyn FnMut(InstallEvent))
    -> Result<Vec<skyward_install::isolated::Node>>
{
    use super::firmware::{Access, access};
    let mut nodes = Vec::new();
    let mut skipped = Vec::new();
    let mut names = fs::read_dir(skyward_block::BY_NAME)?.filter_map(|entry| entry.ok()?.file_name().into_string().ok()).collect::<Vec<_>>();
    names.sort();
    for (index, name) in names.into_iter().enumerate() {
        let managed = crate::raphael_gpt::multi_android::reserved_name(&name)
            || crate::raphael_gpt::multi_android::live_roles().chain(crate::raphael_gpt::multi_android::optional_boot()).any(|role| role == name)
            || writable.iter().any(|node| node.name == name);
        if managed || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-') {
            continue;
        }
        let device = standalone::device(&name)?;
        let bytes = skyward_block::size_bytes(&device)?;
        if bytes < 512 || !bytes.is_multiple_of(512) {
            continue;
        }
        let made = match access(&name) {
            Access::Capture => {
                // The modem partition is mounted read-only as firmware; a
                // snapshot reads through the mount, which is fine.
                capture.add(index, &name, &device)
            }
            Access::ReadOnly => slices.linear(format!("skyward-ma-ro{index}"), &device, (0, bytes), true),
        };
        match made {
            Ok(path) => nodes.push(skyward_install::isolated::Node { name, device: path }),
            Err(_) => skipped.push(name),
        }
    }
    if !skipped.is_empty() {
        report(InstallEvent::Output(format!("Not exposed to the installer while in use: {}", skipped.join(", "))));
    }
    let captured = capture.parts.iter().map(|part| part.name.as_str()).collect::<Vec<_>>();
    if !captured.is_empty() {
        report(InstallEvent::Output(format!("Firmware writes are held in RAM for review: {}", captured.join(", "))));
        // A typical full ROM rewrites about 300 MiB of firmware.
        let headroom = capture.headroom()?;
        ensure!(headroom >= 384 << 20,
            "Recovery has only {} MiB of free memory to hold firmware the installer may write; free RAM or install from USB",
            headroom >> 20);
    }
    Ok(nodes)
}

/// Runs the ZIP's installer against `writable`, with shared firmware
/// captured and the rest read-only. Returns the firmware it changed.
fn run_installer(package: &Path, mut writable: Vec<skyward_install::isolated::Node>, mut slices: Slices,
    report: &mut dyn FnMut(InstallEvent)) -> Result<Option<super::firmware::Manifest>>
{
    super::firmware::discard()?;
    let mut capture = super::firmware::Capture::default();
    let shared = shared_partitions(&mut slices, &mut capture, &writable, report)?;
    report(InstallEvent::Output(format!("Running the ZIP installer against {} with {} shared partitions",
        writable.iter().map(|node| node.name.as_str()).collect::<Vec<_>>().join(", "), shared.len())));
    writable.extend(shared);
    let code = skyward_install::isolated::run(package, &writable, &mut |line| report(InstallEvent::Output(line)));
    drop(writable);
    let closed = slices.close();
    let code = code?;
    closed?;
    if code != 0 {
        capture.close()?;
        anyhow::bail!("the ZIP installer failed (exit {code}); see the output above");
    }
    capture.finish(&mut |line| report(InstallEvent::Output(line)))
}

/// Boot images an installer works on, as loop devices over files in the
/// group's folder; removed when the work is done.
struct BootWork {
    paths: Vec<PathBuf>,
    attached: Vec<(String, PathBuf)>,
}

impl BootWork {
    fn create(folder: &Path, boot: &[BootPartition], seed: impl Fn(usize, &str, &File) -> Result<()>) -> Result<Self> {
        let mut work = Self { paths: Vec::new(), attached: Vec::new() };
        for (index, part) in boot.iter().enumerate() {
            let path = folder.join(format!("{}.work", part.name));
            let file = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path)
                .with_context(|| format!("prepare {} for the installer", part.name))?;
            let seeded = file.set_len(part.bytes).map_err(anyhow::Error::from)
                .and_then(|()| seed(index, part.name, &file))
                .and_then(|()| Ok(file.sync_all()?));
            if let Err(error) = seeded {
                let _ = fs::remove_file(&path);
                work.remove_files()?;
                return Err(error);
            }
            work.paths.push(path.clone());
            match skyward_block::loopdev::attach_rw(&path, 0, part.bytes) {
                Ok(device) => work.attached.push((part.name.to_string(), device)),
                Err(error) => {
                    let _ = fs::remove_file(&path);
                    work.remove_files()?;
                    return Err(error).with_context(|| format!("attach {} work image", part.name));
                }
            }
        }
        Ok(work)
    }

    fn nodes(&self) -> Vec<skyward_install::isolated::Node> {
        self.attached.iter().map(|(role, device)| skyward_install::isolated::Node { name: role.clone(), device: device.clone() }).collect()
    }

    fn detach(&mut self) -> Result<()> {
        let mut failed = Vec::new();
        for (role, device) in self.attached.drain(..).rev() {
            if let Err(error) = skyward_block::loopdev::detach(&device) {
                failed.push(format!("{role}: {error:#}"));
            }
        }
        ensure!(failed.is_empty(), "release the installer's boot images: {}", failed.join("; "));
        Ok(())
    }

    fn raw(&self, index: usize, bytes: u64) -> Result<Vec<u8>> {
        let path = self.paths.get(index).context("missing boot work image")?;
        let file = File::open(path)?;
        ensure!(file.metadata()?.len() == bytes, "{} has changed size", path.display());
        let mut raw = vec![0u8; bytes as usize];
        file.read_exact_at(&mut raw, 0)?;
        Ok(raw)
    }

    fn remove_files(&self) -> Result<()> {
        for path in &self.paths {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).with_context(|| format!("remove {}", path.display())),
            }
        }
        Ok(())
    }
}

impl Drop for BootWork {
    fn drop(&mut self) {
        for (_, device) in self.attached.drain(..) {
            let _ = skyward_block::loopdev::detach(&device);
        }
    }
}

fn check_work_boot(work: &BootWork, boot: &[BootPartition], primary_boot: &[File], report: &mut dyn FnMut(InstallEvent)) -> Result<Vec<Vec<u8>>> {
    let unlocked = bootloader_unlocked();
    let mut raws = Vec::new();
    for (index, part) in boot.iter().enumerate() {
        let raw = work.raw(index, part.bytes)?;
        let mut cursor = io::Cursor::new(&raw[..]);
        let (_, notes) = checked_boot_header(part.name, &mut cursor, part.bytes, &primary_boot[index], unlocked)
            .with_context(|| format!("{} written by the installer", part.name))?;
        for note in notes {
            report(InstallEvent::Output(note));
        }
        let mut primary = vec![0u8; part.bytes as usize];
        primary_boot[index].read_exact_at(&mut primary, 0)?;
        if raw == primary {
            report(InstallEvent::Output(format!("The installer left {} unchanged; the group uses the primary system's image", part.name)));
        }
        raws.push(raw);
    }
    Ok(raws)
}

// ---- inspecting what a group holds ---------------------------------------

fn inspect_static_partition<T>(device: &Path, role: &str, action: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    let directory = tempfile::Builder::new().prefix("multi-android-rom-").tempdir_in(skyward_sys::RUN)?;
    let root = directory.path();
    let size = skyward_block::size_bytes(device)?;
    let (filesystem, options) = standalone::physical_mount(true, role, File::open(device)?, size)?;
    let options = options.iter().copied().chain(["noexec"]).map(String::from).collect::<Vec<_>>();
    ensure!(options.iter().any(|option| option == "ro"), "multi-Android ROM inspection requires a read-only mount");
    mount::mount(device, root, filesystem, &options)?;
    let result = action(root);
    if let Err(error) = mount::umount(root) {
        let _ = directory.keep();
        return Err(error);
    }
    result
}

fn has_recovery_restore_files(system: &System) -> Result<bool> {
    let mapped = OpenAreas::open(&system.areas, &["system"], false)?;
    let device = mapped.path("system")?.to_path_buf();
    let found = (|| -> Result<bool> {
        if standalone::has_lp_geometry(File::open(&device)?)? {
            return Ok(false);
        }
        inspect_static_partition(&device, "system", |root| {
            Ok([root.to_owned(), root.join("system")].iter().any(|system| {
                system.symlink_metadata().is_ok_and(|info| info.is_dir())
                    && system.join("bin").symlink_metadata().is_ok_and(|info| info.is_dir())
                    && system.join("bin/install-recovery.sh").symlink_metadata().is_ok_and(|info| info.is_file())
                    && system.join("recovery-from-boot.p").symlink_metadata().is_ok_and(|info| info.is_file())
            }))
        })
    })();
    let closed = mapped.close();
    let found = found?;
    closed?;
    Ok(found)
}

fn static_data_entry(vendor: &Path) -> Result<Option<fstab::Entry>> {
    inspect_static_partition(vendor, "vendor", |root| {
        let etc = root.join("etc");
        if !etc.symlink_metadata().is_ok_and(|info| info.is_dir()) {
            return Ok(None);
        }
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(etc.join("fstab.qcom")) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ELOOP) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        const LIMIT: u64 = 64 << 10;
        let info = file.metadata()?;
        ensure!(info.is_file() && info.len() <= LIMIT, "invalid secondary Vendor fstab");
        let mut text = String::new();
        file.take(LIMIT + 1).read_to_string(&mut text)?;
        ensure!(text.len() as u64 <= LIMIT, "oversized secondary Vendor fstab");
        let entries = fstab::entries(&text).into_iter().filter(|entry| {
            entry.mount_point == "/data" && matches!(entry.device.as_str(),
                "/dev/block/by-name/userdata" | "/dev/block/bootdevice/by-name/userdata")
        }).collect::<Vec<_>>();
        if entries.is_empty() || entries.iter().any(skyward_crypto::encryption::made_afresh) {
            return Ok(None);
        }
        let [entry] = entries.as_slice() else { anyhow::bail!("ambiguous secondary Data fstab without formattable") };
        ensure!(matches!(entry.filesystem.as_str(), "ext4" | "f2fs"), "unsupported secondary Data filesystem {}", entry.filesystem);
        ensure!(!entry.extras.iter().any(|flag| matches!(flag.as_str(), "logical" | "slotselect" | "slotselect_other")),
            "secondary Data does not describe a physical A-only partition");
        Ok(Some(entry.clone()))
    })
}

fn vendor_data_entry(areas: &BTreeMap<String, Area>) -> Result<Option<fstab::Entry>> {
    let vendor = OpenAreas::open(areas, &["vendor"], false)?;
    let result = static_data_entry(vendor.path("vendor")?);
    let closed = vendor.close();
    let entry = result?;
    closed?;
    Ok(entry)
}

fn initialize_static_data(areas: &BTreeMap<String, Area>) -> Result<()> {
    let Some(entry) = vendor_data_entry(areas)? else { return Ok(()) };
    let entries = std::slice::from_ref(&entry);
    let legacy_ice = skyward_crypto::encryption::legacy_qti_ice(entries) && entry.filesystem == "ext4";
    ensure!(legacy_ice || skyward_crypto::encryption::plain_data(entries)?,
        "secondary Data requires a ROM-managed encrypted format or legacy ICE ext4");
    let userdata = OpenAreas::open(areas, &["userdata"], true)?;
    let device = userdata.path("userdata")?.to_path_buf();
    let outcome = (|| -> Result<()> {
        if legacy_ice {
            erase::RaphaelIceExt4::prepare(&device)?.make()?;
        } else {
            erase::make_no_discard(&device, &entry.filesystem, &entry.extras, false)?;
        }
        File::open(&device)?.sync_all()?;
        ensure!(probe::filesystem(&device)?.as_deref() == Some(entry.filesystem.as_str()),
            "formatted secondary Data did not read back as {}", entry.filesystem);
        Ok(())
    })();
    let closed = userdata.close();
    outcome?;
    closed?;
    Ok(())
}

/// Prepares secondary Data after a ZIP installer ran. The installer may
/// have set up the filesystem the ROM expects. Otherwise Data is made the
/// way formatting it from Recovery would make it.
fn initialize_script_data(areas: &BTreeMap<String, Area>) -> Result<()> {
    let entry = vendor_data_entry(areas)?;
    let userdata = OpenAreas::open(areas, &["userdata"], true)?;
    let device = userdata.path("userdata")?.to_path_buf();
    let outcome = (|| -> Result<()> {
        let present = probe::filesystem(&device)?;
        match &entry {
            // The ROM formats Data on first boot, or its fstab is not where
            // the check looks: keep the ext4 prepared before the installer.
            None => ensure!(present.is_some(), "secondary Data has no filesystem after the installer"),
            Some(entry) => {
                let entries = std::slice::from_ref(entry);
                if skyward_crypto::encryption::legacy_qti_ice(entries) && entry.filesystem == "ext4" {
                    erase::RaphaelIceExt4::prepare(&device)?.make()?;
                } else if present.as_deref() != Some(entry.filesystem.as_str()) {
                    // Keep a matching filesystem: installers such as Flyme
                    // enable ext4 encryption on the Data they were given.
                    erase::make_no_discard(&device, &entry.filesystem, &entry.extras, false)?;
                }
                ensure!(probe::filesystem(&device)?.as_deref() == Some(entry.filesystem.as_str()),
                    "secondary Data did not read back as {}", entry.filesystem);
            }
        }
        File::open(&device)?.sync_all()?;
        Ok(())
    })();
    let closed = userdata.close();
    outcome?;
    closed?;
    Ok(())
}

fn group_is_retrofit(system: &System) -> Result<bool> {
    let prefix = read_area_prefix_open(&system.areas, "system", ROM_PREFIX as u64)?;
    standalone::has_lp_geometry(io::Cursor::new(prefix))
}

fn verify_group_rom(system: &System, retrofit: bool) -> Result<()> {
    let mut roles = vec!["system", "vendor"];
    if system.areas.contains_key("cust") {
        roles.push("cust");
    }
    let mapped = OpenAreas::open(&system.areas, &roles, false)?;
    let capacities = rom_capacities(system)?;
    let result = verify_rom(retrofit, |index, offset, bytes| {
        let file = mapped.read_file(roles[index])?;
        file.read_exact_at(bytes, offset)?;
        Ok(())
    }, capacities);
    let closed = mapped.close();
    result?;
    closed?;
    Ok(())
}

// ---- planning ------------------------------------------------------------

struct InstallPlan {
    rom: Rom,
    target: Group,
    layout: Layout,
    boot: Vec<BootPartition>,
    primary_boot: Vec<File>,
    notes: Vec<String>,
}

fn next_target(deployment: Option<&Deployment>) -> Result<Group> {
    match deployment {
        Some(deployment) => deployment.next_group().context("all multi-Android group letters are in use"),
        None => Group::try_from(1).map_err(anyhow::Error::msg),
    }
}

fn group_firmware(deployment: Option<&Deployment>) -> Result<Vec<String>> {
    match deployment {
        Some(deployment) if deployment.secondary_count() > 0 => Ok(deployment.firmware.clone()),
        _ => present_firmware(),
    }
}

fn plan_install(package: &Path, secondary_gib: u64, chosen: [Option<u64>; 2]) -> Result<(Option<Deployment>, InstallPlan)> {
    ensure!(load_journal()?.is_none(), "a multi-Android switch is pending; restart Recovery");
    let deployment = load_manifest()?;
    let target = next_target(deployment.as_ref())?;
    let boot = boot_partitions()?;
    let primary_boot = open_boot_partitions(false)?;
    let firmware = group_firmware(deployment.as_ref())?;
    let primary = primary_sizes(&firmware)?;
    let mut rom = open_rom(package).context("ROM package")?;
    let layout = plan_layout(target, firmware.clone(), rom.layout_rom(), chosen, secondary_gib, &primary).context("Group layout")?;
    if let Some(deployment) = &deployment {
        ensure!(deployment.firmware == layout.firmware, "installed groups disagree on their firmware roles");
    }
    let mut notes = Vec::new();
    match &mut rom {
        Rom::Images { zip, .. } => {
            if let Some(&capacity) = layout.capacities.get("cust") {
                check_cust(zip, capacity).context("ROM cust image")?;
            } else if zip.has_cust_image() {
                anyhow::bail!("the ROM has a cust image, but the primary layout has no cust partition");
            }
            notes.extend(check_boot_images(zip, &boot, &primary_boot).context("Boot images")?);
        }
        Rom::Script => notes.push(SCRIPT_NOTE.into()),
    }
    Ok((deployment, InstallPlan { rom, target, layout, boot, primary_boot, notes }))
}

fn check_space(layout: &Layout) -> Result<u64> {
    let free = free_data()?;
    let needed = layout.total_bytes.checked_add(DATA_RESERVE).context("multi-Android layout size overflow")?;
    ensure!(free >= needed,
        "primary Data has {:.2} GiB free, and the new group needs {:.2} GiB with {:.2} GiB kept free",
        gib(free), gib(layout.total_bytes), gib(DATA_RESERVE));
    Ok(free)
}

pub(super) fn preflight(path: &Path, secondary_gib: u64, chosen: [Option<u64>; 2]) -> Result<skyward_ui::app::MultiAndroidCapacity> {
    let data = check_data().context("Primary Data");
    let planned = plan_install(path, secondary_gib, chosen);
    match (planned, data) {
        (Ok((_, plan)), Ok(())) => {
            let free = check_space(&plan.layout)?;
            Ok(skyward_ui::app::MultiAndroidCapacity {
                primary_free_before: free,
                primary_free_after: free - plan.layout.total_bytes,
                group_bytes: plan.layout.total_bytes,
                slot: plan.target.into(),
                system_bytes: plan.layout.capacities["system"],
                vendor_bytes: plan.layout.capacities["vendor"],
                script: matches!(plan.rom, Rom::Script),
                notes: plan.notes,
            })
        }
        (Err(package), Err(data)) => anyhow::bail!("{package:#}\n{data:#}"),
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}

/// What installing a ZIP that runs its own installer would lay out, for
/// the `multi-android-plan` command.
pub(crate) fn plan(secondary_gib: u64) -> Result<serde_json::Value> {
    check_data().context("Primary Data")?;
    ensure!(load_journal()?.is_none(), "a multi-Android switch is pending; restart Recovery");
    let deployment = load_manifest()?;
    let target = next_target(deployment.as_ref())?;
    let firmware = group_firmware(deployment.as_ref())?;
    let primary = primary_sizes(&firmware)?;
    let layout = plan_layout(target, firmware, None, [None, None], secondary_gib, &primary)?;
    let free = free_data()?;
    let roles = layout.capacities.iter()
        .map(|(role, &bytes)| (role.clone(), serde_json::json!({ "bytes": bytes, "area_bytes": bytes + HEADER })))
        .collect::<BTreeMap<_, _>>();
    Ok(serde_json::json!({
        "layout": "raphael-file-backed",
        "read_only": true,
        "target": target.letter().to_string(),
        "primary_data_free_before_bytes": free,
        "primary_data_free_after_bytes": free.saturating_sub(layout.total_bytes),
        "group_bytes": layout.total_bytes,
        "roles": roles,
        "firmware": layout.firmware,
    }))
}

// ---- writing a new group -------------------------------------------------

fn read_zip_boot(zip: &mut MultiAndroidImages<File>, boot: &[BootPartition], primary_boot: &[File], report: &mut dyn FnMut(InstallEvent)) -> Result<Vec<Vec<u8>>> {
    use skyward_ui::app::MultiAndroidProgress::Image;
    let unlocked = bootloader_unlocked();
    let total = ROM_ROLES.len() + BOOT_ROLES.len();
    let mut raws = Vec::new();
    for (index, role) in BOOT_ROLES.iter().enumerate() {
        report(InstallEvent::Progress(Image { name: role, index: ROM_ROLES.len() + index, total }));
        let bytes = boot[index].bytes;
        let raw = zip.with_image(&format!("{role}.img"), bytes, |image, bytes| {
            let (header, _) = checked_boot_header(role, image, bytes, &primary_boot[index], unlocked)?;
            let mut raw = Vec::with_capacity(bytes as usize);
            raw.extend_from_slice(&header);
            image.read_to_end(&mut raw)?;
            ensure!(raw.len() as u64 == bytes, "truncated {role} image");
            Ok(raw)
        })?;
        raws.push(raw);
    }
    Ok(raws)
}

fn fill_new_group(
    rom: &mut Rom, system: &mut System, layout: &Layout, folder: &Path, package: &Path,
    boot: &[BootPartition], primary_boot: &[File], report: &mut dyn FnMut(InstallEvent),
) -> Result<()> {
    use skyward_ui::app::MultiAndroidProgress::{Image, Stage};
    use InstallEvent::{Output, Progress};
    let total = ROM_ROLES.len() + BOOT_ROLES.len();
    match rom {
        Rom::Images { zip, retrofit, .. } => {
            let mapped = map_group(&system.areas, true)?;
            let outcome = (|| -> Result<()> {
                for (index, role) in ROM_ROLES.into_iter().enumerate() {
                    let Some(area) = system.areas.get(role) else { continue };
                    let capacity = area.size - HEADER;
                    report(Progress(Image { name: role, index, total }));
                    let file = mapped.file(role)?;
                    if role == "cust" && zip.is_static_ota() && !zip.has_cust_image() {
                        zero_range(&file, 0, capacity).context("initialize secondary CUST")?;
                    } else {
                        write_rom_image(zip, role, &file, 0, capacity).with_context(|| format!("write {role}"))?;
                    }
                }
                let capacities = rom_capacities(system)?;
                verify_rom(*retrofit, |index, offset, bytes| {
                    let file = mapped.read_file(ROM_ROLES[index])?;
                    file.read_exact_at(bytes, offset)?;
                    Ok(())
                }, capacities)?;
                // The group starts from the primary's firmware. A ROM image
                // may then replace it, in this group only.
                for role in &layout.firmware {
                    let area = system.areas.get(role).context("missing firmware area")?;
                    let capacity = area.size - HEADER;
                    let source = standalone::device(role)?;
                    let bytes = skyward_block::size_bytes(&source)?;
                    ensure!(bytes == capacity, "{role} copy does not match the primary's size");
                    let file = mapped.file(role)?;
                    write_image(&mut File::open(&source)?.take(bytes), bytes, &file, 0, capacity)
                        .with_context(|| format!("copy {role} into the new group"))?;
                    report(Output(format!("Copied {role} into the new group")));
                }
                for role in &layout.firmware {
                    let area = system.areas.get(role).context("missing firmware area")?;
                    let capacity = area.size - HEADER;
                    let file = mapped.file(role)?;
                    if write_firmware_image(zip, role, &file, 0, capacity)? {
                        report(Output(format!("Wrote the ROM's {role} into the new group")));
                    }
                }
                let raws = read_zip_boot(zip, boot, primary_boot, report)?;
                let prefix = read_area_prefix(&mapped, "system", ROM_PREFIX as u64)?;
                let (fstab, legacy_sar, system_filesystem) = boot_layout(&raws[0], &prefix).context("read the ROM's first-stage fstab")?;
                system.legacy_sar = legacy_sar;
                system.system_filesystem = system_filesystem;
                system.fstab = fstab;
                store_boot_set(folder, system, &raws)?;
                // Metadata holds the ROM's encryption metadata; formatting
                // it gives the empty ext4 the ROM expects.
                format_metadata(&mapped)?;
                Ok(())
            })();
            let closed = mapped.close();
            outcome?;
            closed?;
            refresh_areas(&mut system.areas)?;
            if !*retrofit {
                report(Output("Initializing secondary Data for the target ROM".into()));
                initialize_static_data(&system.areas).context("Initialize secondary Data")?;
                refresh_areas(&mut system.areas)?;
            }
        }
        Rom::Script => {
            // A fresh ext4 lets installers that inspect /data, such as ones
            // that check for an existing install, see an empty Data.
            let mapped = map_group(&system.areas, true)?;
            let prepared = (|| -> Result<()> {
                erase::make_no_discard(mapped.path("userdata")?, "ext4", &[], false).context("prepare secondary Data for the installer")?;
                Ok(())
            })();
            let closed = mapped.close();
            prepared?;
            closed?;
            refresh_areas(&mut system.areas)?;
            // The installer sees the target's boot images seeded from the
            // primary system, so a script that patches rather than replaces
            // them still works.
            let mut work = BootWork::create(folder, boot, |index, _role, file| {
                let bytes = boot[index].bytes;
                let mut source = primary_boot[index].try_clone()?;
                source.seek(io::SeekFrom::Start(0))?;
                write_image(&mut source.take(bytes), bytes, file, 0, bytes)
                    .with_context(|| format!("seed {} for the installer", boot[index].name))?;
                Ok(())
            })?;
            let mapped = map_group(&system.areas, true)?;
            let outcome = (|| -> Result<()> {
                let mut nodes = Vec::new();
                for role in system.areas.keys() {
                    nodes.push(skyward_install::isolated::Node { name: role.clone(), device: mapped.path(role)?.to_path_buf() });
                }
                nodes.extend(work.nodes());
                report(Progress(Stage(2)));
                let firmware_changes = run_installer(package, nodes, Slices::default(), report)?;
                report_firmware(firmware_changes, report);
                Ok(())
            })();
            let closed = mapped.close();
            let detached = work.detach();
            outcome?;
            closed?;
            detached?;
            refresh_areas(&mut system.areas)?;
            let retrofit = group_is_retrofit(system)?;
            verify_group_rom(system, retrofit).context("check what the installer wrote")?;
            let raws = check_work_boot(&work, boot, primary_boot, report)?;
            work.remove_files()?;
            let prefix = read_area_prefix_open(&system.areas, "system", ROM_PREFIX as u64)?;
            let (fstab, legacy_sar, system_filesystem) = boot_layout(&raws[0], &prefix).context("read the ROM's first-stage fstab")?;
            system.legacy_sar = legacy_sar;
            system.system_filesystem = system_filesystem;
            system.fstab = fstab;
            store_boot_set(folder, system, &raws)?;
            if !retrofit {
                report(Output("Initializing secondary Data for the target ROM".into()));
                initialize_script_data(&system.areas).context("Initialize secondary Data")?;
                refresh_areas(&mut system.areas)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn install(
    cfg: &skyward_config::DeviceConfig,
    package: &Path,
    _from_data: bool,
    secondary_gib: u64,
    options: skyward_ui::app::MultiAndroidOptions,
    report: &mut dyn FnMut(InstallEvent),
) -> Result<()> {
    use skyward_ui::app::MultiAndroidProgress::Stage;
    use InstallEvent::{Output, Progress};
    report(Progress(Stage(0)));
    ensure!(multi_android_supported(cfg), "multi-Android requires A-only Raphael");
    let label = checked_label(&options.label)?;
    check_data().context("Primary Data")?;
    let (deployment, mut plan) = plan_install(package, secondary_gib, options.backing)?;
    check_space(&plan.layout)?;
    for note in &plan.notes {
        report(Output(note.clone()));
    }
    let mut deployment = deployment.unwrap_or_else(|| Deployment::new(random_id()));
    let target = plan.target;
    let folder = group_folder(target);
    if folder.exists() {
        // A failed install leaves only files this page made; the manifest
        // has no group here.
        remove_folder(&folder).context("clear the leftover files of an earlier install")?;
    }
    fs::create_dir_all(&folder).with_context(|| format!("make {}", folder.display()))?;
    report(Progress(Stage(1)));
    let mut system = System::new(random_id(), label);
    for (role, &capacity) in &plan.layout.capacities {
        let path = folder.join(format!("{role}.img"));
        let mut quiet = |_done: u64, _total: u64| {};
        let area = area::create(&path, HEADER + capacity, &mut quiet)
            .with_context(|| format!("create the {role} area on primary Data"))?;
        system.areas.insert(role.clone(), area);
    }
    report(Progress(Stage(2)));
    let filled = fill_new_group(&mut plan.rom, &mut system, &plan.layout, &folder, package, &plan.boot, &plan.primary_boot, report);
    if let Err(error) = filled {
        for area in system.areas.values() {
            let _ = area.remove();
        }
        let _ = remove_folder(&folder);
        return Err(error);
    }
    system.ready = true;
    deployment.systems.insert(target, system);
    if deployment.firmware.is_empty() {
        deployment.firmware = plan.layout.firmware.clone();
    }
    if let Err(error) = save_manifest(&deployment) {
        if let Some(system) = deployment.systems.remove(&target) {
            for area in system.areas.values() {
                let _ = area.remove();
            }
        }
        let _ = remove_folder(&folder);
        return Err(error);
    }
    if options.activate {
        report(Progress(Stage(3)));
        switch_to(&mut deployment, target, report)?;
    } else {
        report(Progress(Stage(4)));
    }
    Ok(())
}

// ---- switching -----------------------------------------------------------

fn switch_to(deployment: &mut Deployment, target: Group, report: &mut dyn FnMut(InstallEvent)) -> Result<()> {
    use skyward_ui::app::MultiAndroidProgress::Stage;
    use InstallEvent::{Output, Progress};
    let from = deployment.active;
    ensure!(target != from, "that system already starts");
    let system = deployment.systems.get(&target).context("missing multi-Android group record")?;
    ensure!(system.ready, "the system is not completely installed");
    ensure!(load_journal()?.is_none(), "a multi-Android switch is pending; restart Recovery");
    let shim = if target == Group::A {
        Vec::new()
    } else {
        for (role, area) in &system.areas {
            area.verify().with_context(|| format!("verify group {} {role}", target.letter()))?;
        }
        shim()?
    };
    let boot = boot_partitions()?;
    let current = open_boot_partitions(false)?;
    let current_hashes: Vec<Hash> = current.iter().zip(&boot).map(|(file, part)| digest(file, 0, part.bytes)).collect::<Result<_>>()?;
    check_live_boot(from, deployment.boot_hashes.as_deref(), &current_hashes)?;
    let mut next = deployment.clone();
    // Leaving the primary: keep the boot images it starts from as they are
    // now, re-saving them only when they changed.
    if from == Group::A {
        let folder = group_folder(Group::A);
        let stored = next.systems.get(&Group::A).and_then(|system| system.boot.as_ref()).cloned();
        let unchanged = match &stored {
            Some(files) => {
                let mut same = true;
                for (index, role) in BOOT_ROLES.iter().enumerate() {
                    if let Some(image) = files.get(role) {
                        same &= image.raw_len == boot[index].bytes && image.raw_sha == current_hashes[index];
                    } else {
                        same = false;
                    }
                }
                same
            }
            None => false,
        };
        if !unchanged {
            fs::create_dir_all(&folder).with_context(|| format!("make {}", folder.display()))?;
            let mut saved = Vec::new();
            for (index, role) in BOOT_ROLES.iter().enumerate() {
                let mut raw = vec![0u8; boot[index].bytes as usize];
                current[index].read_exact_at(&mut raw, 0)?;
                saved.push(store_boot_file(&folder, role, &raw).with_context(|| format!("save the primary's {role} image"))?);
            }
            let primary = next.systems.get_mut(&Group::A).context("missing primary record")?;
            primary.boot = Some(BootFiles { boot: saved[0].clone(), dtbo: saved[1].clone(), vbmeta: saved[2].clone() });
        }
        let files = next.systems.get(&Group::A).and_then(|primary| primary.boot.as_ref()).context("the primary boot images are missing")?;
        with_cache(|cache| mirror_primary_boot(cache, &folder, files)).context("save the primary boot images to Cache before leaving the primary system")?;
    }
    let images = prepared_boot(next.systems.get(&target).context("missing group record")?, target, &shim, &group_folder(target))?;
    let to_hashes: Vec<Hash> = images.iter().zip(&boot).map(|(raw, part)| partition_hash(raw, part.bytes)).collect::<Result<_>>()?;
    next.active = target;
    next.boot_hashes = Some(to_hashes.clone());
    let journal = Journal { change: Change::Activate { from, to: target }, to_boot: to_hashes.clone(), deployment: next.clone() };
    with_cache(|directory| {
        for (index, raw) in images.iter().enumerate() {
            replace_file(&directory.join(journal_image(index)), raw)?;
        }
        write_framed(&directory.join(JOURNAL), &serde_json::to_vec(&journal)?)
    }).context("stage the switch in cache")?;
    arm()?;
    report(Progress(Stage(3)));
    let devices = open_boot_partitions(true)?;
    let written = (|| -> Result<()> {
        for (index, raw) in images.iter().enumerate() {
            let hash = write_boot_partition(&devices[index], raw, boot[index].bytes)?;
            ensure!(hash == to_hashes[index], "written {} image differs from what was prepared", boot[index].name);
            report(Output(format!("Wrote the {} image for group {}", boot[index].name, target.letter())));
        }
        Ok(())
    })();
    if let Err(error) = written {
        return Err(error.context("the switch journal stays in cache; restart Recovery to finish the switch"));
    }
    save_manifest(&next)?;
    *deployment = next;
    disarm()?;
    report(Progress(Stage(4)));
    Ok(())
}

/// Finishes a switch that a restart interrupted, at Recovery start. Returns
/// whether Recovery restarts again.
pub(crate) fn resume() -> Result<bool> {
    let Some(journal) = load_journal()? else { return Ok(false) };
    let Change::Activate { from, to } = journal.change;
    let boot = boot_partitions()?;
    ensure!(journal.to_boot.len() == boot.len(), "invalid multi-Android switch journal");
    let devices = open_boot_partitions(true)?;
    let images = with_cache(|directory| {
        let mut images = Vec::new();
        for index in 0..boot.len() {
            match fs::read(directory.join(journal_image(index))) {
                Ok(bytes) => images.push(Some(bytes)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => images.push(None),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(images)
    })?;
    for (index, (device, part)) in devices.iter().zip(&boot).enumerate() {
        let expected = journal.to_boot[index];
        if digest(device, 0, part.bytes)? == expected {
            continue;
        }
        let raw = images[index].as_ref()
            .with_context(|| format!("the staged {} image is missing; cannot finish the switch", part.name))?;
        ensure!(partition_hash(raw, part.bytes)? == expected, "the staged {} image does not match the switch journal", part.name);
        write_boot_partition(device, raw, part.bytes)?;
        skyward_sys::kmsg(&format!("multi-Android: rewrote the {} image to finish a switch", part.name))?;
    }
    save_manifest(&journal.deployment)?;
    disarm()?;
    skyward_sys::kmsg(&format!("multi-Android: finished switching from group {} to group {}", from.letter(), to.letter()))?;
    Ok(false)
}

// ---- managing groups -----------------------------------------------------

fn checked_label(label: &str) -> Result<String> {
    let label = label.trim();
    ensure!(label.chars().count() <= 40 && !label.chars().any(char::is_control), "invalid multi-Android label");
    Ok(label.to_owned())
}

pub(crate) fn installed_groups() -> Result<Vec<skyward_ui::app::MultiAndroidGroup>> {
    let Some(deployment) = load_manifest()? else { return Ok(Vec::new()) };
    let mut groups = Vec::new();
    for (group, system) in &deployment.systems {
        let primary = *group == Group::A;
        let data_bytes = if primary {
            standalone::device("userdata").and_then(|device| skyward_block::size_bytes(&device)).unwrap_or(0)
        } else {
            system.areas.get("userdata").map(|area| area.size - HEADER).unwrap_or(0)
        };
        let mut may_restore_recovery = false;
        if !primary && system.ready && *group != deployment.active {
            match has_recovery_restore_files(system) {
                Ok(found) => may_restore_recovery = found,
                Err(error) => {
                    let _ = skyward_sys::kmsg(&format!("Multi-Android: could not inspect ROM recovery restore files: {error:#}"));
                }
            }
        }
        groups.push(skyward_ui::app::MultiAndroidGroup {
            id: system.id,
            slot: (*group).into(),
            label: system.label.clone(),
            active: *group == deployment.active,
            primary,
            ready: primary || system.ready,
            may_restore_recovery,
            data_bytes,
        });
    }
    Ok(groups)
}

pub(crate) fn rename(id: [u8; 16], label: &str) -> Result<()> {
    let label = checked_label(label)?;
    let mut deployment = load_manifest()?.context("multi-Android is not set up")?;
    let target = deployment.group_of(id).context("multi-Android group changed")?;
    deployment.systems.get_mut(&target).context("missing group record")?.label = label;
    save_manifest(&deployment)
}

pub(crate) fn manage(
    cfg: &skyward_config::DeviceConfig,
    id: [u8; 16],
    delete: bool,
    mut progress: impl FnMut(skyward_ui::app::MultiAndroidProgress),
) -> Result<()> {
    use skyward_ui::app::MultiAndroidProgress::Stage;
    progress(Stage(0));
    ensure!(multi_android_supported(cfg), "multi-Android requires A-only Raphael");
    ensure!(load_journal()?.is_none(), "a multi-Android switch is pending; restart Recovery");
    let mut deployment = load_manifest()?.context("multi-Android is not set up")?;
    let target = deployment.group_of(id).context("multi-Android group changed")?;
    ensure!(target != deployment.active, "select an inactive system");
    if delete || target != Group::A {
        check_data()?;
    } else {
        ensure!(!legacy_layout_present()?, "an older partition-group multi-Android layout is present");
    }
    let system = deployment.systems.get(&target).context("missing multi-Android group record")?;
    ensure!(system.ready, "the system is not completely installed");
    if !delete {
        let mut report = |event: InstallEvent| {
            if let InstallEvent::Progress(stage) = event {
                progress(stage);
            }
        };
        return switch_to(&mut deployment, target, &mut report);
    }
    ensure!(target != Group::A, "the primary system cannot be deleted");
    let system = deployment.systems.remove(&target).expect("checked above");
    let outcome = (|| -> Result<()> {
        for (role, area) in &system.areas {
            area.remove().with_context(|| format!("delete the {role} area"))?;
        }
        remove_folder(&group_folder(target))?;
        if deployment.secondary_count() == 0 {
            remove_manifest()?;
            remove_folder(&group_folder(Group::A))?;
            remove_folder(Path::new(FOLDER))?;
        } else {
            save_manifest(&deployment)?;
        }
        Ok(())
    })();
    if let Err(error) = outcome {
        // Put the record back so the group can still be seen and deleted.
        deployment.systems.insert(target, system);
        let _ = save_manifest(&deployment);
        return Err(error);
    }
    progress(Stage(4));
    Ok(())
}

pub(crate) fn update(
    cfg: &skyward_config::DeviceConfig, id: [u8; 16], package: &Path,
    options: skyward_ui::app::MultiAndroidOptions, report: &mut dyn FnMut(InstallEvent),
) -> Result<()> {
    use skyward_ui::app::MultiAndroidProgress::{Image, Stage};
    use InstallEvent::{Output, Progress};
    report(Progress(Stage(0)));
    ensure!(multi_android_supported(cfg), "multi-Android requires A-only Raphael");
    let label = checked_label(&options.label)?;
    check_data()?;
    ensure!(load_journal()?.is_none(), "a multi-Android switch is pending; restart Recovery");
    let mut deployment = load_manifest()?.context("multi-Android is not set up")?;
    let target = deployment.group_of(id).context("multi-Android group changed")?;
    ensure!(target != deployment.active && target != Group::A, "select an inactive secondary system");
    let boot = boot_partitions()?;
    let primary_boot = open_boot_partitions(false)?;
    let mut rom = open_rom(package)?;
    {
        let system = deployment.systems.get(&target).context("missing group record")?;
        if let Rom::Images { zip, sizes, retrofit } = &mut rom {
            for note in check_boot_images(zip, &boot, &primary_boot).context("Boot images")? {
                report(Output(note));
            }
            for (index, name) in ROM_ROLES.into_iter().enumerate() {
                let Some(area) = system.areas.get(name) else {
                    if name == "cust" && zip.has_cust_image() {
                        anyhow::bail!("the target group has no cust area for the ROM's cust image; recreate the group");
                    }
                    continue;
                };
                let bytes = area.size - HEADER;
                if let Some(&required) = sizes.get(index) {
                    ensure!(required <= bytes, "target {name} needs {required} bytes but has {bytes}; recreate the group to change its partition sizes");
                    ensure!(!*retrofit || required == bytes, "retrofit {name} must match its complete {bytes}-byte backing");
                } else {
                    check_cust(zip, bytes).context("ROM cust image")?;
                }
            }
        }
    }
    let firmware = deployment.firmware.clone();
    // The group is not usable while its content is being replaced.
    deployment.systems.get_mut(&target).context("missing group record")?.ready = false;
    save_manifest(&deployment)?;
    let folder = group_folder(target);
    let total = ROM_ROLES.len() + BOOT_ROLES.len();
    let replaced = (|| -> Result<System> {
        let mut system = deployment.systems.get(&target).context("missing group record")?.clone();
        match &mut rom {
            Rom::Images { zip, retrofit, .. } => {
                let mapped = map_group(&system.areas, true)?;
                let outcome = (|| -> Result<()> {
                    for (index, role) in ROM_ROLES.into_iter().enumerate() {
                        let Some(area) = system.areas.get(role) else { continue };
                        let capacity = area.size - HEADER;
                        report(Progress(Image { name: role, index, total }));
                        let file = mapped.file(role)?;
                        if role == "cust" && zip.is_static_ota() && !zip.has_cust_image() {
                            zero_range(&file, 0, capacity).context("initialize secondary CUST")?;
                        } else {
                            write_rom_image(zip, role, &file, 0, capacity).with_context(|| format!("write {role}"))?;
                        }
                    }
                    let capacities = rom_capacities(&system)?;
                    verify_rom(*retrofit, |index, offset, bytes| {
                        let file = mapped.read_file(ROM_ROLES[index])?;
                        file.read_exact_at(bytes, offset)?;
                        Ok(())
                    }, capacities)?;
                    for role in &firmware {
                        let Some(area) = system.areas.get(role) else { continue };
                        let capacity = area.size - HEADER;
                        let file = mapped.file(role)?;
                        if write_firmware_image(zip, role, &file, 0, capacity)? {
                            report(Output(format!("Wrote the ROM's {role} into the group")));
                        }
                    }
                    let raws = read_zip_boot(zip, &boot, &primary_boot, report)?;
                    let prefix = read_area_prefix(&mapped, "system", ROM_PREFIX as u64)?;
                    let (fstab, legacy_sar, system_filesystem) = boot_layout(&raws[0], &prefix).context("read the ROM's first-stage fstab")?;
                    system.legacy_sar = legacy_sar;
                    system.system_filesystem = system_filesystem;
                    system.fstab = fstab;
                    store_boot_set(&folder, &mut system, &raws)?;
                    Ok(())
                })();
                let closed = mapped.close();
                outcome?;
                closed?;
                refresh_areas(&mut system.areas)?;
            }
            Rom::Script => {
                // An update keeps the group's own Data. The installer sees
                // it as userdata like a fresh install does.
                let files = system.boot.clone().context("the group's boot images are missing")?;
                let mapped = map_group(&system.areas, true)?;
                let mut work = BootWork::create(&folder, &boot, |index, role, file| {
                    let image = files.get(role).context("missing boot image record")?;
                    let raw = load_boot_image(&folder, role, image)?;
                    write_image(&mut raw.as_slice(), raw.len() as u64, file, 0, boot[index].bytes)
                        .with_context(|| format!("prepare {} for the installer", boot[index].name))?;
                    Ok(())
                })?;
                let outcome = (|| -> Result<()> {
                    let mut nodes = Vec::new();
                    for role in system.areas.keys() {
                        nodes.push(skyward_install::isolated::Node { name: role.clone(), device: mapped.path(role)?.to_path_buf() });
                    }
                    nodes.extend(work.nodes());
                    report(Progress(Stage(2)));
                    let firmware_changes = run_installer(package, nodes, Slices::default(), report)?;
                    report_firmware(firmware_changes, report);
                    Ok(())
                })();
                let closed = mapped.close();
                let detached = work.detach();
                outcome?;
                closed?;
                detached?;
                refresh_areas(&mut system.areas)?;
                let retrofit = group_is_retrofit(&system)?;
                verify_group_rom(&system, retrofit).context("check what the installer wrote")?;
                let raws = check_work_boot(&work, &boot, &primary_boot, report)?;
                work.remove_files()?;
                let prefix = read_area_prefix_open(&system.areas, "system", ROM_PREFIX as u64)?;
                let (fstab, legacy_sar, system_filesystem) = boot_layout(&raws[0], &prefix).context("read the ROM's first-stage fstab")?;
                system.legacy_sar = legacy_sar;
                system.system_filesystem = system_filesystem;
                system.fstab = fstab;
                store_boot_set(&folder, &mut system, &raws)?;
            }
        }
        system.label = label;
        system.ready = true;
        Ok(system)
    })();
    let system = match replaced {
        Ok(system) => system,
        Err(error) => {
            // The group stays marked not ready; it can be updated again or deleted.
            let _ = save_manifest(&deployment);
            return Err(error);
        }
    };
    deployment.systems.insert(target, system);
    save_manifest(&deployment)?;
    if options.activate {
        switch_to(&mut deployment, target, report).context("ROM installed; could not set it as the boot system")?;
    } else {
        report(Progress(Stage(4)));
    }
    Ok(())
}
