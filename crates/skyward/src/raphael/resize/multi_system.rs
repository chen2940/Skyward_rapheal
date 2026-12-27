use super::{Disk, Gpt, a_only, disks, multi_android_layout, tables, verify_unchanged, wait_for_kernel, with_cache};
use crate::raphael_gpt::{TransactionState, multi_android, transaction_state};
use multi_android::Group;
use crate::{raphael_layout, standalone};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use skyward_block::{devnum, dm, erase, fstab, mount, probe, tools};
use skyward_install::package::MultiAndroidImages;
use skyward_sys::{Power, bcb};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::unix::{fs::{FileExt, OpenOptionsExt}, io::AsRawFd};
use std::path::Path;

const ARGUMENT: &str = "--skyward-multi-android-pending-v2";
const DEPLOYMENT: &str = ".skyward-multi-android-layout-v2";
const JOURNAL: &str = ".skyward-multi-android-pending-v2";
const CHUNK: usize = 1 << 20;
const RECORD_LIMIT: u64 = 1 << 20;
const BOOT_ROLES: [&str; 3] = ["boot", "dtbo", "vbmeta"];
const ROM_ROLES: [&str; 3] = ["system", "vendor", "cust"];
const ROM_PREFIX: usize = 8192 + 4;
const ICE_TAIL: u64 = 16 << 10;
const DATA_SNAPSHOT: &str = "skyward-multi-data";
const DATA_COW: &str = ".skyward-multi-data-cow";
const DATA_COW_DEFAULT: u64 = 128 << 20;
const DATA_COW_MIN: u64 = 64 << 20;
const DATA_COW_MAX: u64 = 192 << 20;
const DATA_COW_RESERVE: u64 = 32 << 20;
const DATA_SHRINK_HEADROOM: u64 = 512 << 20;

pub(crate) enum InstallEvent {
    Progress(skyward_ui::app::MultiAndroidProgress),
    Output(String),
}

type Hash = [u8; 32];
type SavedGpt = [Vec<u8>; 2];

#[derive(Serialize, Deserialize)]
struct Deployment {
    stock: SavedGpt,
    primary: SavedGpt,
    systems: BTreeMap<Group, System>,
    data_tail: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct System {
    label: String,
    hashes: Option<Vec<Hash>>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum Change {
    Install { target: Group, activate: bool },
    Activate { from: Group, to: Group },
    Delete { target: Group },
}

#[derive(Serialize, Deserialize)]
struct Journal {
    change: Change,
    from: SavedGpt,
    to: SavedGpt,
    deployment: Deployment,
    reclaimed: bool,
    data_merge: Option<u64>,
    #[serde(default)]
    data_cow_bytes: Option<u64>,
}

struct BootPartition {
    name: &'static str,
    lun: usize,
    bytes: u64,
    relative: u64,
}

struct Layout {
    stock: [Gpt; 2],
    primary: [Gpt; 2],
    boot: Vec<BootPartition>,
}

fn same(left: &[Gpt; 2], right: &[Gpt; 2]) -> bool {
    left.iter().zip(right).all(|(left, right)| left.same(right))
}

impl Deployment {
    fn layout(&self, disks: &[Disk; 2]) -> Result<Layout> {
        let stock = read_saved(disks, &self.stock)?;
        let primary = read_saved(disks, &self.primary)?;
        let boot = boot_partitions(&stock)?;
        let groups = multi_android::groups(&primary, Group::A, |_, _| Ok(()))?;
        ensure!(groups.len() == self.systems.len(), "installed groups disagree with saved GPT");
        for group in groups {
            let slot = Group::try_from(group.slot).map_err(anyhow::Error::msg)?;
            let system = self.systems.get(&slot).context("missing system record")?;
            let (start, end) = primary[0].range(&slot.bank())?;
            let bytes: u64 = boot.iter().map(|role| role.bytes).sum();
            ensure!(bytes <= end - start, "boot images exceed snapshot partition");
            ensure!(system.hashes.as_ref().is_none_or(|hashes| hashes.len() == boot.len()), "boot snapshot count disagrees with GPT");
        }
        Ok(Layout { stock, primary, boot })
    }

    fn active(&self, layout: &Layout, live: &[Gpt; 2]) -> Result<Group> {
        multi_android::active_group(&layout.primary, live, self.systems.keys().copied())
    }

    fn hashes(&self, group: Group) -> Result<&[Hash]> {
        self.systems.get(&group).and_then(|system| system.hashes.as_deref()).context("system boot images are incomplete")
    }
}

fn read_saved(disks: &[Disk; 2], saved: &SavedGpt) -> Result<[Gpt; 2]> {
    let get = |index: usize| Gpt::from_backup(&saved[index], disks[index].sector, disks[index].bytes);
    Ok([get(0)?, get(1)?])
}

fn saved(tables: &[Gpt; 2]) -> SavedGpt {
    tables.each_ref().map(|table| table.copy_bytes(false))
}

fn boot_partitions(stock: &[Gpt; 2]) -> Result<Vec<BootPartition>> {
    let mut offset = 0u64;
    let mut boot = Vec::new();
    for name in BOOT_ROLES.into_iter().chain(multi_android::optional_boot()) {
        let on_data = stock[0].contains(name)?;
        let on_os = stock[1].contains(name)?;
        ensure!(!(on_data && on_os), "duplicate boot partition {name}");
        if !on_data && !on_os && !BOOT_ROLES.contains(&name) {
            continue;
        }
        let lun = usize::from(!on_data);
        let (first, last) = stock[lun].range(name)?;
        let bytes = last - first;
        boot.push(BootPartition { name, lun, bytes, relative: offset });
        offset = offset.checked_add(bytes).context("boot snapshot overflow")?;
    }
    Ok(boot)
}

fn save(name: &str, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    let hash = Sha256::digest(&bytes);
    ensure!(bytes.len() as u64 + 32 <= RECORD_LIMIT, "multi-Android journal is too large");
    with_cache(|directory| {
        let mut file = tempfile::Builder::new().prefix(".skyward-multi-android-").tempfile_in(directory)?;
        file.write_all(&hash)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist(directory.join(name))?;
        File::open(directory)?.sync_all()?;
        Ok(())
    })
}

fn load<T: DeserializeOwned>(name: &str) -> Result<Option<T>> {
    with_cache(|directory| {
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(directory.join(name)) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        ensure!(file.metadata()?.is_file(), "invalid multi-Android journal file");
        let mut bytes = Vec::new();
        file.take(RECORD_LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() >= 32 && bytes.len() as u64 <= RECORD_LIMIT, "invalid multi-Android journal size");
        let (hash, contents) = bytes.split_at(32);
        ensure!(hash == &Sha256::digest(contents)[..], "multi-Android journal checksum mismatch");
        Ok(Some(serde_json::from_slice(contents)?))
    })
}

fn remove(name: &str) -> Result<()> {
    with_cache(|directory| {
        match fs::remove_file(directory.join(name)) {
            Ok(()) => File::open(directory)?.sync_all()?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    })
}

pub(crate) fn pending(message: &bcb::Bcb) -> bool {
    message.args.iter().any(|arg| arg == ARGUMENT)
}

pub(crate) fn layout_present() -> Result<bool> {
    Ok(standalone::present(&Group::A.bank())? || standalone::present("skyward_txn")?)
}

pub(crate) fn verified_layout() -> Result<bool> {
    if !standalone::present(&Group::A.bank())? { return Ok(false); }
    let Some(deployment) = load::<Deployment>(DEPLOYMENT)? else { return Ok(false); };
    let disks = disks()?;
    let live = tables(&disks)?;
    let layout = deployment.layout(&disks)?;
    let active = deployment.active(&layout, &live)?;
    verified_groups(&disks, &live, active)?;
    verify_unchanged(&disks, &live)?;
    Ok(true)
}

fn arm(journal: &Journal) -> Result<()> {
    let misc = bcb::misc();
    let previous = bcb::read(&misc)?;
    ensure!(previous.command.is_empty() && previous.args.is_empty(), "another boot request is pending");
    save(JOURNAL, journal)?;
    let request = bcb::Bcb { command: "boot-recovery".into(), args: vec![ARGUMENT.into()] };
    bcb::write(&misc, &request)?;
    ensure!(bcb::read(&misc)? == request, "could not verify the recovery boot request");
    Ok(())
}

fn disarm() -> Result<()> {
    bcb::clear(&bcb::misc())?;
    remove(JOURNAL)
}

fn run_fsck(device: &Path) -> Result<()> {
    let check = tools::find("e2fsck")?;
    let result = check.run(&["-fn".into(), "-E".into(), "no_optimize_extents".into(), tools::path(device)?])?;
    ensure!(result.status == 0, "userdata check failed (exit {}): {}", result.status, result.said.trim());
    Ok(())
}

fn prepare_resize(device: &Path) -> Result<()> {
    let e2fsck = tools::find("e2fsck")?;
    let path = tools::path(device)?;
    let preen = e2fsck.run(&["-fp".into(), "-E".into(), "no_optimize_extents".into(), path.clone()])?;
    if matches!(preen.status, 0 | 1) {
        return Ok(());
    }
    ensure!(preen.status == 4, "userdata preen failed (exit {}): {}", preen.status, preen.said.trim());
    let repair = e2fsck.run(&["-fy".into(), "-E".into(), "no_optimize_extents".into(), path])?;
    ensure!(matches!(repair.status, 0 | 1), "userdata repair failed (exit {}): {}", repair.status, repair.said.trim());
    Ok(())
}

fn shrink(device: &Path, bytes: u64, report: &mut dyn FnMut(InstallEvent)) -> Result<()> {
    let actual = probe::ext4_size(device, 0)?.context("userdata is not directly readable ext4")?;
    if actual > bytes {
        prepare_resize(device)?;
        let result = tools::find("resize2fs")?.run(&[tools::path(device)?, format!("{}K", bytes / 1024)])?;
        ensure!(result.status == 0, "resize2fs failed (exit {}): {}", result.status, result.said.trim());
        report(InstallEvent::Output(result.said));
        run_fsck(device)?;
    }
    ensure!(probe::ext4_size(device, 0)?.is_some_and(|size| size <= bytes), "userdata extends past its planned GPT boundary");
    Ok(())
}

fn check_data(device: &Path) -> Result<u64> {
    let actual = probe::ext4_size(device, 0)?.context("userdata has no directly readable ext4 filesystem")?;
    let capacity = skyward_block::size_bytes(device)?;
    let tail = capacity.checked_sub(actual).context("ext4 extends beyond the userdata partition")?;
    let entries = skyward_block::fstab::read("/data")?;
    ensure!(entries.iter().any(|entry| entry.filesystem == "ext4" && Path::new(&entry.device).file_name() == Some("userdata".as_ref())),
        "userdata has no compatible installed ext4 fstab entry");
    let flags: Vec<_> = entries.iter().filter(|entry| entry.filesystem == "ext4").flat_map(|entry| &entry.extras).filter(|extra| {
        ["encryptable", "forceencrypt", "forcefdeorfbe", "fileencryption", "metadata_encryption", "keydirectory", "length"]
            .iter().any(|key| extra.split('=').next() == Some(*key))
    }).map(String::as_str).collect();
    let encrypted = probe::ext4_has_file_encryption(device)?;
    let ice = flags.iter().any(|flag| matches!(*flag, "fileencryption=ice" | "fileencryption=ice,wrappedkey"))
        && flags.iter().all(|flag| matches!(*flag, "fileencryption=ice" | "fileencryption=ice,wrappedkey" | "length=-16384"));
    if ice && encrypted && tail == ICE_TAIL {
        super::ice_ext4::Filesystem::open(device)?;
        ensure!(dm::target_version("snapshot")?.is_some() && dm::target_version("snapshot-merge")?.is_some(),
            "legacy ICE resize requires persistent snapshot support in recovery");
    } else if !flags.is_empty() || encrypted || tail != 0 {
        let mut reasons = Vec::new();
        if !flags.is_empty() {
            reasons.push(format!("fstab declares {}", flags.join(", ")));
        }
        if encrypted {
            reasons.push("ext4 has the fscrypt encryption feature".into());
        }
        if tail != 0 {
            reasons.push(format!("{tail} bytes remain outside ext4"));
        }
        anyhow::bail!("offline shrink is unsupported ({})", reasons.join(", "));
    }
    for tool in ["resize2fs", "e2fsck", "mke2fs"] {
        ensure!(tools::find(tool)?.libraries.is_empty(), "{tool} must be available in the recovery ramdisk");
    }
    Ok(tail)
}

fn with_data_snapshot<T>(data: &Path, cow: &Path, cow_bytes: u64, merge: bool, action: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    ensure!(dm::status(DATA_SNAPSHOT)?.is_none(), "a primary Data snapshot is already active");
    ensure!(mount::points_of(devnum(data)?)?.is_empty(), "unmount primary Data before resizing");
    let base = devnum(data)?;
    let sectors = skyward_block::size_bytes(data)? / 512;
    let loop_device = skyward_block::loopdev::attach_rw(cow, 0, cow_bytes)?;
    let result = (|| {
        let target = dm::Target::Snapshot { sectors, base, cow: devnum(&loop_device)?, merge, overflow: false };
        let path = dm::create(DATA_SNAPSHOT, &[target], false)?;
        let result = action(&path);
        let removed = dm::remove(DATA_SNAPSHOT);
        match result {
            Ok(value) => { removed?; Ok(value) }
            Err(error) => { removed?; Err(error) }
        }
    })();
    let detached = skyward_block::loopdev::detach(&loop_device);
    match result {
        Ok(value) => { detached?; Ok(value) }
        Err(error) => { detached?; Err(error) }
    }
}

fn snapshot_usage() -> Result<(u64, u64)> {
    let table = dm::table_status(DATA_SNAPSHOT)?;
    let [target] = table.as_slice() else { anyhow::bail!("unexpected primary Data snapshot table") };
    let mut words = target.text.split_whitespace();
    let (allocated, capacity) = words.next().and_then(|usage| usage.split_once('/'))
        .with_context(|| format!("primary Data snapshot is unusable ({})", target.text))?;
    let allocated = allocated.parse::<u64>()?;
    let capacity = capacity.parse::<u64>()?;
    let metadata = words.next().context("missing primary Data snapshot metadata size")?.parse::<u64>()?;
    ensure!(metadata != 0 && metadata <= allocated && allocated <= capacity && words.next().is_none(),
        "invalid primary Data snapshot usage");
    Ok((allocated, metadata))
}

fn finish_data_merge(data: &Path, journal: &mut Journal) -> Result<()> {
    let Some(expected) = journal.data_merge else { return Ok(()) };
    let cow_bytes = journal.data_cow_bytes.unwrap_or(DATA_COW_DEFAULT);
    with_cache(|directory| {
        let cow = directory.join(DATA_COW);
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&cow)?;
        ensure!(file.metadata()?.is_file() && file.metadata()?.len() == cow_bytes,
            "primary Data snapshot backing has changed");
        with_data_snapshot(data, &cow, cow_bytes, true, |path| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
            loop {
                let (allocated, metadata) = snapshot_usage()?;
                if allocated == metadata {
                    File::open(path)?.sync_all()?;
                    return Ok(());
                }
                ensure!(std::time::Instant::now() < deadline, "primary Data snapshot merge is still pending");
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        })?;
        sync_image(&File::open(data)?, 0, skyward_block::size_bytes(data)?)?;
        ensure!(probe::ext4_size(data, 0)? == Some(expected), "merged primary Data does not match the verified size");
        run_fsck(data)?;
        journal.data_merge = None;
        journal.data_cow_bytes = None;
        save(JOURNAL, journal)?;
        fs::remove_file(cow)?;
        File::open(directory)?.sync_all()?;
        Ok(())
    })
}

fn resize_ice(
    data: &Path, journal: &mut Journal, old_limit: u64, new_limit: u64, report: &mut dyn FnMut(InstallEvent),
) -> Result<()> {
    let tail = journal.deployment.data_tail;
    let expected = new_limit.checked_sub(tail).context("primary Data is too short")?;
    let old_end = old_limit.checked_sub(tail).context("primary Data is too short")?;
    let device_bytes = skyward_block::size_bytes(data)?;
    ensure!(tail == ICE_TAIL && old_limit <= device_bytes && new_limit <= device_bytes && expected.is_multiple_of(4096),
        "invalid legacy ICE resize boundaries");
    ensure!(probe::ext4_size(data, 0)? == Some(old_end), "primary ICE Data size or tail changed");
    let mut footer = vec![0; tail as usize];
    File::open(data)?.read_exact_at(&mut footer, old_end)?;
    with_cache(|directory| {
        let cow = directory.join(DATA_COW);
        match fs::remove_file(&cow) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let available = mount::space(directory)?.available.saturating_sub(DATA_COW_RESERVE);
        let cow_bytes = (available.min(DATA_COW_MAX) / (1 << 20)) * (1 << 20);
        ensure!(cow_bytes >= DATA_COW_MIN,
            "not enough free space in /cache for legacy ICE resize snapshot (need at least {} MiB)", DATA_COW_MIN >> 20);
        let file = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&cow)?;
        let allocated = unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, cow_bytes as libc::off_t) };
        ensure!(allocated == 0, "reserve primary Data snapshot in cache: {}", io::Error::from_raw_os_error(allocated));
        let resized = with_data_snapshot(data, &cow, cow_bytes, false, |path| {
            prepare_resize(path)?;
            run_fsck(path)?;
            let identity = super::ice_ext4::Filesystem::open(path)?.identity()?;
            let result = tools::find("resize2fs")?.run(&[tools::path(path)?, format!("{}K", expected / 1024)])?;
            ensure!(result.status == 0, "legacy ICE resize failed (exit {}): {}", result.status, result.said.trim());
            report(InstallEvent::Output(result.said));
            ensure!(probe::ext4_size(path, 0)? == Some(expected), "legacy ICE resize did not reach the planned boundary");
            run_fsck(path)?;
            ensure!(super::ice_ext4::Filesystem::open(path)?.identity()? == identity,
                "resize changed legacy ICE file placement or encryption policies; no changes were committed");
            let snapshot = OpenOptions::new().write(true).open(path)?;
            snapshot.write_all_at(&footer, expected)?;
            snapshot.sync_all()?;
            snapshot_usage()?;
            Ok(())
        });
        if let Err(error) = resized {
            fs::remove_file(&cow)?;
            return Err(error);
        }
        file.sync_all()?;
        File::open(directory)?.sync_all()?;
        journal.data_merge = Some(expected);
        journal.data_cow_bytes = Some(cow_bytes);
        save(JOURNAL, journal)?;
        Ok(())
    })?;
    finish_data_merge(data, journal)?;
    let mut readback = vec![0; footer.len()];
    File::open(data)?.read_exact_at(&mut readback, expected)?;
    ensure!(readback == footer, "primary ICE Data tail failed verification");
    Ok(())
}

fn grow_primary(device: &Path) -> Result<()> {
    let actual = probe::ext4_size(device, 0)?.context("userdata is not directly readable ext4")?;
    let capacity = skyward_block::size_bytes(device)?;
    ensure!(actual <= capacity, "userdata exceeds its recovered GPT partition");
    if actual < capacity {
        run_fsck(device)?;
        prepare_resize(device)?;
        let result = tools::find("resize2fs")?.run(&[tools::path(device)?])?;
        ensure!(result.status == 0, "could not re-expand userdata (exit {}): {}", result.status, result.said.trim());
        run_fsck(device)?;
    }
    Ok(())
}

fn release(cfg: &skyward_config::DeviceConfig) -> Result<()> {
    ensure!(a_only() && cfg.raphael_image() && cfg.device.codename == "raphael", "multi-Android requires A-only Raphael");
    ensure!(raphael_layout::battery_ready()?, "at least 40% battery is required");
    if cfg.raphael_retrofit {
        crate::retrofit::release_for_install()?;
        if standalone::present("cust")? {
            let cust = standalone::device("cust")?;
            crate::raphael_unmount::release_physical("cust", devnum(&cust)?, None)?;
        }
    } else {
        standalone::release_for_multi_android()?;
    }
    crate::raphael_unmount::release_data()?;
    for name in ["metadata", "cache"] {
        if standalone::present(name)? {
            let device = standalone::device(name)?;
            crate::raphael_unmount::release_physical(name, devnum(&device)?, None)?;
        }
    }
    Ok(())
}

fn digest(file: &File, offset: u64, length: u64) -> Result<Hash> {
    let mut hash = Sha256::new();
    let mut bytes = vec![0; CHUNK];
    hash_extent(file, offset, length, &mut bytes, &mut hash)?;
    Ok(hash.finalize().into())
}

fn hash_extent(file: &File, offset: u64, length: u64, bytes: &mut [u8], hash: &mut Sha256) -> Result<()> {
    let mut at = 0;
    while at < length {
        let count = (length - at).min(bytes.len() as u64) as usize;
        file.read_exact_at(&mut bytes[..count], offset + at)?;
        hash.update(&bytes[..count]);
        at += count as u64;
    }
    Ok(())
}

fn sync_image(file: &File, offset: u64, capacity: u64) -> Result<()> {
    file.sync_all()?;
    let status = unsafe { libc::posix_fadvise(file.as_raw_fd(), offset as libc::off_t, capacity as libc::off_t, libc::POSIX_FADV_DONTNEED) };
    ensure!(status == 0, "drop cached pages before image readback: {}", std::io::Error::from_raw_os_error(status));
    Ok(())
}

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
    for &(start, end) in ranges.iter().chain(&gaps) {
        hash_extent(file, offset + start, end - start, &mut buffer, &mut readback)?;
    }
    ensure!(readback.finalize() == hash.finalize(), "static OTA image failed readback verification");
    Ok(())
}

fn wipe_range(file: &File, start: u64, end: u64) -> Result<()> {
    let length = end.checked_sub(start).context("invalid wipe range")?;
    ensure!(length >= CHUNK as u64 * 2, "partition too short to initialize");
    let range = [start, length];
    ensure!(unsafe { libc::ioctl(file.as_raw_fd(), 0x1277, range.as_ptr()) } == 0,
        "discard new partition: {}", std::io::Error::last_os_error());
    let zeros = vec![0; CHUNK];
    file.write_all_at(&zeros, start)?;
    file.write_all_at(&zeros, end - CHUNK as u64)?;
    file.sync_all()?;
    Ok(())
}

fn checked_boot_header(name: &str, source: &mut dyn Read, bytes: u64, primary: &File) -> Result<Vec<u8>> {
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
    if name.starts_with("vbmeta") {
        let mut original = [0; 256];
        primary.read_exact_at(&mut original, 0)?;
        ensure!(original.starts_with(magic), "unrecognized primary {name}");
        for (system, image) in [("secondary ROM", header.as_slice()), ("primary system", original.as_slice())] {
            let flags = u32::from_be_bytes(image[120..124].try_into()?);
            ensure!(flags == 0, "{system} {name} has unsupported AVB flags ({flags:#x})");
            ensure!(image[28..32] != [0; 4], "{system} {name} is unsigned");
        }
        ensure!(header[112..120] == original[112..120] && header[124..128] == original[124..128],
            "{name} rollback index or location differs between ROMs");
    }
    Ok(header)
}

fn apply_gpt(disks: &[Disk; 2], from: &[Gpt; 2], to: &[Gpt; 2]) -> Result<()> {
    for index in [1, 0] {
        to[index].write_from(&disks[index].open(true)?, &from[index])?;
    }
    Ok(())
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

fn with_partition_slice<T>(name: &str, parent: &Path, range: (u64, u64), readonly: bool, action: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    let (start, end) = range;
    ensure!(start < end && start.is_multiple_of(512) && end.is_multiple_of(512), "invalid secondary partition slice");
    ensure!(end <= skyward_block::size_bytes(parent)?, "secondary partition slice exceeds its backing device");
    let target = dm::Target::Linear { sectors: (end - start) / 512, device: devnum(parent)?, offset: start / 512 };
    let path = dm::create(name, &[target], readonly)?;
    let result = (|| {
        ensure!(skyward_block::size_bytes(&path)? == end - start && dm::readonly(name)? == readonly,
            "unexpected secondary partition slice geometry or permissions");
        action(&path)
    })();
    let closed = dm::remove(name).with_context(|| format!("release secondary partition slice {name}"));
    match (result, closed) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Err(cleanup)) => Err(error.context(format!("{cleanup:#}"))),
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}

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

fn has_recovery_restore_files(group: Group) -> Result<bool> {
    let name = group.parked_name("system");
    let device = standalone::device(&name)?;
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

fn initialize_static_data(parent: &Path, vendor: (u64, u64), userdata: (u64, u64)) -> Result<()> {
    let entry = with_partition_slice("skyward-multi-vendor", parent, vendor, true, static_data_entry)?;
    let Some(entry) = entry else { return Ok(()) };
    let entries = std::slice::from_ref(&entry);
    let legacy_ice = skyward_crypto::encryption::legacy_qti_ice(entries) && entry.filesystem == "ext4";
    ensure!(legacy_ice || skyward_crypto::encryption::plain_data(entries)?,
        "secondary Data requires a ROM-managed encrypted format or legacy ICE ext4");
    with_partition_slice("skyward-multi-data", parent, userdata, false, |device| {
        if legacy_ice {
            erase::RaphaelIceExt4::prepare(device)?.make()?;
        } else {
            erase::make_no_discard(device, &entry.filesystem, &entry.extras, false)?;
        }
        File::open(device)?.sync_all()?;
        ensure!(probe::filesystem(device)?.as_deref() == Some(entry.filesystem.as_str()),
            "formatted secondary Data did not read back as {}", entry.filesystem);
        Ok(())
    })
}

#[cfg(test)]
#[test]
#[ignore = "requires an Android Recovery and a scratch loop device holding an ext4 Vendor fixture"]
fn initializes_legacy_ice_secondary_data_in_its_slice() -> Result<()> {
    let parent = std::env::var_os("SKYWARD_MULTI_ANDROID_TEST_LOOP").context("set SKYWARD_MULTI_ANDROID_TEST_LOOP")?;
    let parent = Path::new(&parent);
    let (major, _) = devnum(parent)?;
    ensure!(major == 7, "the test requires a scratch loop device");
    let vendor_end = 32 << 20;
    let data_start = 64 << 20;
    let data_end = skyward_block::size_bytes(parent)? - (32 << 20);
    let backing = File::open(parent)?;
    let before = digest(&backing, 0, data_start)?;
    let after = digest(&backing, data_end, 32 << 20)?;
    initialize_static_data(parent, (0, vendor_end), (data_start, data_end))?;
    sync_image(&backing, 0, data_end + (32 << 20))?;
    let actual = probe::ext4_size(parent, data_start)?;
    ensure!(actual == Some(data_end - data_start - (16 << 10)), "unexpected MIUI ext4 size {actual:?} in {}-byte slice", data_end - data_start);
    ensure!(digest(&backing, 0, data_start)? == before && digest(&backing, data_end, 32 << 20)? == after,
        "secondary formatter wrote outside its slice");
    Ok(())
}

fn package_file(path: &Path) -> Result<File> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)
        .with_context(|| format!("open ROM package {}", path.display()))?;
    ensure!(file.metadata()?.is_file(), "the ROM package must be a regular file");
    Ok(file)
}

fn open_package(path: &Path) -> Result<MultiAndroidImages<File>> {
    MultiAndroidImages::open(package_file(path)?)
}

fn stage_package(mut source: File) -> Result<File> {
    let directory = Path::new("/tmp");
    let size = source.metadata()?.len();
    let memory = fs::read_to_string("/proc/meminfo")?;
    let available = memory.lines().find_map(|line| line.strip_prefix("MemAvailable:"))
        .and_then(|value| value.split_whitespace().next()).context("available recovery memory is unknown")?
        .parse::<u64>()?.saturating_mul(1024);
    let reserve = 256 << 20;
    ensure!(size <= available.saturating_sub(reserve) && size <= mount::space(directory)?.available.saturating_sub(reserve),
        "not enough recovery memory to stage this ROM from internal storage; move the ZIP to USB storage");
    let mut staged = tempfile::tempfile_in(directory)?;
    ensure!(io::copy(&mut Read::by_ref(&mut source).take(size), &mut staged)? == size
        && source.read(&mut [0; 1])? == 0, "ROM ZIP size changed while staging");
    staged.rewind()?;
    Ok(staged)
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
        return wipe_range(file, offset, offset + capacity).context("initialize secondary CUST");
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

fn check_boot_images(zip: &mut MultiAndroidImages<File>, boot: &[BootPartition], primary: &[File]) -> Result<()> {
    for (role, primary) in boot.iter().zip(primary) {
        zip.with_image(&format!("{}.img", role.name), role.bytes, |image, bytes| {
            checked_boot_header(role.name, image, bytes, primary).map(|_| ())
        })?;
    }
    Ok(())
}

fn check_primary_fit(device: &Path, planned_bytes: u64, data_tail: u64) -> Result<()> {
    let used = probe::ext4_used_bytes(device, 0)?.context("userdata has no directly readable ext4 filesystem")?;
    let required = used.checked_add(data_tail)
        .and_then(|bytes| bytes.checked_add(DATA_SHRINK_HEADROOM))
        .context("primary Data capacity calculation overflow")?;
    ensure!(planned_bytes >= required,
        "primary Data needs at least {:.2} GiB for existing files and metadata headroom, but only {:.2} GiB would remain",
        required as f64 / (1u64 << 30) as f64, planned_bytes as f64 / (1u64 << 30) as f64);
    if data_tail == ICE_TAIL {
        let max_ice_end = super::ice_ext4::Filesystem::open(device)?.max_encrypted_end_bytes()?;
        let ice_required = max_ice_end.checked_add(data_tail)
            .context("primary ICE Data capacity calculation overflow")?;
        ensure!(planned_bytes >= ice_required,
            "primary Data has legacy ICE encrypted files placed up to {:.2} GiB that cannot be relocated, so at least {:.2} GiB must remain (planned {:.2} GiB)",
            max_ice_end as f64 / (1u64 << 30) as f64,
            ice_required as f64 / (1u64 << 30) as f64,
            planned_bytes as f64 / (1u64 << 30) as f64);
    }
    Ok(())
}

fn check_min_resize_size(device: &Path, target_fs_bytes: u64) -> Result<()> {
    let result = tools::find("resize2fs")?.run(&["-P".into(), tools::path(device)?])?;
    if result.status != 0 {
        return Ok(());
    }
    let Some(blocks) = result.said.lines().find_map(|line| {
        line.rsplit_once(':').and_then(|(_, value)| value.trim().parse::<u64>().ok())
    }) else {
        return Ok(());
    };
    let min_bytes = blocks.checked_mul(4096).context("minimum ext4 size overflow")?;
    ensure!(min_bytes <= target_fs_bytes,
        "primary Data requires at least {:.2} GiB to shrink safely, but only {:.2} GiB is planned",
        min_bytes as f64 / (1u64 << 30) as f64, target_fs_bytes as f64 / (1u64 << 30) as f64);
    Ok(())
}

pub(super) fn preflight(path: &Path, secondary_gib: u64) -> Result<skyward_ui::app::MultiAndroidCapacity> {
    let data = standalone::device("userdata").and_then(|device| Ok((check_data(&device)?, device))).context("Primary Data");
    let package = preflight_package(path, secondary_gib);
    match (package, data) {
        (Ok(capacity), Ok((tail, device))) => {
            check_primary_fit(&device, capacity.primary_after, tail).context("Primary Data")?;
            Ok(capacity)
        }
        (Err(package), Err(data)) => anyhow::bail!("{package:#}\n{data:#}"),
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}

fn preflight_package(path: &Path, secondary_gib: u64) -> Result<skyward_ui::app::MultiAndroidCapacity> {
    let mut zip = open_package(path).context("ROM package")?;
    let (sizes, _) = inspect_rom(&mut zip).context("ROM system/vendor images")?;
    let (disks, stock, plan, _) = multi_android_layout(secondary_gib, Some(sizes)).context("Partition layout")?;
    let (start, end) = plan.provisioned[0].range(&plan.target.parked_name("cust"))?;
    check_cust(&mut zip, end - start).context("ROM cust image")?;
    let boot = boot_partitions(&stock)?;
    let primary = open_boot_images(&disks, &stock, &boot, false)?;
    check_boot_images(&mut zip, &boot, &primary).context("Boot images")?;
    let (start, end) = stock[0].range("userdata")?;
    verify_unchanged(&disks, &stock)?;
    Ok(skyward_ui::app::MultiAndroidCapacity {
        primary_before: end - start,
        primary_after: plan.primary_data_bytes,
        transaction_bytes: plan.transaction_bytes,
        slot: plan.target.into(),
    })
}

pub(crate) fn install(
    cfg: &skyward_config::DeviceConfig,
    package: &Path,
    from_data: bool,
    secondary_gib: u64,
    options: skyward_ui::app::MultiAndroidOptions,
    report: &mut dyn FnMut(InstallEvent),
) -> Result<()> {
    use skyward_ui::app::MultiAndroidProgress::{Image, Stage};
    use InstallEvent::{Output, Progress};
    report(Progress(Stage(0)));
    let mut zip = open_package(package)?;
    let (sizes, retrofit) = inspect_rom(&mut zip)?;
    let (disks, live, plan, _) = multi_android_layout(secondary_gib, Some(sizes))?;
    let boot = boot_partitions(&live)?;
    let data = standalone::device("userdata")?;
    let data_tail = check_data(&data).context("Primary Data")?;
    check_primary_fit(&data, plan.primary_data_bytes, data_tail).context("Primary Data")?;
    let previous = primary_deployment(&disks, &live)?;
    let first = previous.is_none();
    let (data_start, data_end) = live[0].range("userdata")?;
    let capacity = |name: &str| -> Result<(u64, u64)> {
        let (start, end) = plan.provisioned[0].range(name)?;
        ensure!(start >= data_start + plan.primary_data_bytes && end <= data_end, "new partition {name} is outside the freed Data tail");
        Ok((start - data_start, end - data_start))
    };
    let target = plan.target;
    let target_capacity = |role| capacity(&target.parked_name(role));
    let target_bank = capacity(&target.bank())?.0;
    let primary_bank = first.then(|| capacity(&Group::A.bank()).map(|range| range.0)).transpose()?;
    let mut metadata_image = tempfile::NamedTempFile::new_in(skyward_sys::RUN)?;
    let (metadata_start, metadata_end) = target_capacity("metadata")?;
    let metadata_size = metadata_end - metadata_start;
    ensure!(metadata_size <= 64 << 20, "unexpectedly large metadata partition");
    let format = tools::find("mke2fs")?;
    ensure!(format.libraries.is_empty(), "mke2fs must be available in the recovery ramdisk");
    metadata_image.as_file().set_len(metadata_size)?;
    let result = format.run(&["-F".into(), "-t".into(), "ext4".into(), tools::path(metadata_image.path())?])?;
    ensure!(result.status == 0, "could not prepare secondary metadata: {}", result.said.trim());
    report(Output(result.said));
    let (start, end) = target_capacity("cust")?;
    check_cust(&mut zip, end - start)?;
    let primary = open_boot_images(&disks, &live, &boot, false)?;
    if let Some(previous) = &previous {
        ensure!(previous.data_tail == data_tail, "primary Data encryption changed after creating the groups");
        let hashes = previous.hashes(Group::A)?;
        ensure!(current_boot(&primary, &boot, hashes)?, "active boot images changed outside multi-Android");
        verify_bank(&open_bank(&disks, &live, Group::A)?, &boot, hashes)?;
    }
    check_boot_images(&mut zip, &boot, &primary)?;
    if from_data {
        report(Output("Staging the ROM before unmounting primary Data".into()));
        drop(zip);
        zip = MultiAndroidImages::open(stage_package(package_file(package)?)?)?;
        ensure!(inspect_rom(&mut zip)? == (sizes, retrofit), "ROM layout changed while staging");
        check_cust(&mut zip, end - start)?;
        check_boot_images(&mut zip, &boot, &primary)?;
    }
    release(cfg)?;
    report(Progress(skyward_ui::app::MultiAndroidProgress::CheckData));
    let target_fs_bytes = plan.primary_data_bytes.checked_sub(data_tail).context("primary Data is too short")?;
    check_min_resize_size(&data, target_fs_bytes).context("Check primary Data minimum size before resizing")?;
    report(Progress(Stage(1)));
    verify_unchanged(&disks, &live)?;
    let mut deployment = previous.unwrap_or_else(|| Deployment {
        stock: saved(&live), primary: saved(&live), systems: BTreeMap::from([(Group::A, System::default())]), data_tail,
    });
    deployment.primary = saved(&plan.provisioned);
    ensure!(deployment.systems.insert(target, System { label: checked_label(&options.label)?, hashes: None }).is_none(),
        "target group already exists");
    let mut journal = Journal {
        change: Change::Install { target, activate: options.activate },
        from: saved(&live),
        to: saved(&plan.provisioned),
        reclaimed: false,
        data_merge: None,
        data_cow_bytes: None,
        deployment,
    };
    let initial_ext4 = probe::ext4_size(&data, 0)?;
    arm(&journal)?;
    let resize = if data_tail == 0 {
        shrink(&data, plan.primary_data_bytes, report)
    } else {
        let size = skyward_block::size_bytes(&data)?;
        resize_ice(&data, &mut journal, size, plan.primary_data_bytes, report)
    };
    if let Err(error) = resize {
        if journal.data_merge.is_none() && probe::ext4_size(&data, 0).ok().flatten() == initial_ext4 {
            let _ = disarm();
        }
        return Err(error);
    }
    let data_path = data;
    let data = raphael_layout::claim(&data_path)?;
    verify_unchanged(&disks, &live)?;
    report(Progress(Stage(2)));
    for name in ["userdata", "metadata"] {
        let (start, end) = target_capacity(name)?;
        wipe_range(&data, start, end)?;
    }
    write_image(&mut metadata_image, metadata_size, &data, metadata_start, metadata_size)?;
    let total = ROM_ROLES.len() + boot.len();
    for (index, name) in ROM_ROLES.into_iter().enumerate() {
        report(Progress(Image { name, index, total }));
        let (start, end) = target_capacity(name)?;
        write_rom_image(&mut zip, name, &data, start, end - start).with_context(|| format!("write {name}"))?;
    }
    let ranges = [target_capacity("system")?, target_capacity("vendor")?, target_capacity("cust")?];
    verify_rom(retrofit, |index, offset, bytes| data.read_exact_at(bytes, ranges[index].0 + offset).map_err(Into::into),
        ranges.map(|(start, end)| end - start))?;
    let mut primary_hashes = Vec::new();
    let mut hashes = Vec::new();
    for (index, (role, mut primary)) in boot.iter().zip(primary).enumerate() {
        report(Progress(Image { name: role.name, index: ROM_ROLES.len() + index, total }));
        if let Some(offset) = primary_bank {
            primary_hashes.push(write_image(&mut primary, role.bytes, &data, offset + role.relative, role.bytes)?);
        }
        hashes.push(zip.with_image(&format!("{}.img", role.name), role.bytes, |source, bytes| {
            let header = checked_boot_header(role.name, source, bytes, &primary)?;
            write_image(&mut header.as_slice().chain(source), bytes, &data, target_bank + role.relative, role.bytes)
        })?);
    }
    drop(data);
    if !retrofit {
        report(Output("Initializing secondary Data for the target ROM".into()));
        initialize_static_data(&data_path, target_capacity("vendor")?, target_capacity("userdata")?).context("Initialize secondary Data")?;
    }
    if first {
        journal.deployment.systems.get_mut(&Group::A).unwrap().hashes = Some(primary_hashes);
    }
    journal.deployment.systems.get_mut(&target).unwrap().hashes = Some(hashes);
    save(JOURNAL, &journal)?;
    report(Progress(Stage(3)));
    verify_unchanged(&disks, &live)?;
    apply_gpt(&disks, &live, &plan.provisioned)?;
    report(Progress(Stage(4)));
    Ok(())
}

fn verified_groups(disks: &[Disk; 2], current: &[Gpt; 2], active: Group) -> Result<Vec<skyward_ui::app::MultiAndroidGroup>> {
    multi_android::groups(current, active, |lun, name| disks[lun].verify(&current[lun], name))
}

fn primary_deployment(disks: &[Disk; 2], current: &[Gpt; 2]) -> Result<Option<Deployment>> {
    let Some(deployment) = load::<Deployment>(DEPLOYMENT)? else {
        ensure!(!layout_present()?, "multi-Android installation requires a clean GPT or its saved group record");
        ensure!(verified_groups(disks, current, Group::A)?.is_empty(), "multi-Android installation record is missing");
        return Ok(None);
    };
    let layout = deployment.layout(disks)?;
    ensure!(same(current, &layout.primary), "activate the primary system before changing group allocation");
    verified_groups(disks, current, Group::A)?;
    Ok(Some(deployment))
}

pub(super) fn ensure_primary(disks: &[Disk; 2], current: &[Gpt; 2]) -> Result<()> {
    primary_deployment(disks, current).map(|_| ())
}

pub(super) fn installed_groups(disks: &[Disk; 2], current: &[Gpt; 2]) -> Result<Vec<skyward_ui::app::MultiAndroidGroup>> {
    let Some(deployment) = load::<Deployment>(DEPLOYMENT)? else {
        ensure!(!layout_present()?, "multi-Android installation record is missing");
        let groups = verified_groups(disks, current, Group::A)?;
        ensure!(groups.is_empty(), "multi-Android installation record is missing");
        return Ok(groups);
    };
    let layout = deployment.layout(disks)?;
    let active = deployment.active(&layout, current)?;
    let mut groups = verified_groups(disks, current, active)?;
    for group in &mut groups {
        let slot = Group::try_from(group.slot).map_err(anyhow::Error::msg)?;
        let system = &deployment.systems[&slot];
        group.label = system.label.clone();
        group.ready = system.hashes.is_some();
        if group.ready && !group.active {
            match has_recovery_restore_files(slot) {
                Ok(found) => group.may_restore_recovery = found,
                Err(error) => {
                    let _ = skyward_sys::kmsg(&format!("Multi-Android: could not inspect ROM recovery restore files: {error:#}"));
                }
            }
        }
    }
    Ok(groups)
}

fn checked_label(label: &str) -> Result<String> {
    let label = label.trim();
    ensure!(label.chars().count() <= 40 && !label.chars().any(char::is_control), "invalid multi-Android label");
    Ok(label.to_owned())
}

fn find_group(disks: &[Disk; 2], current: &[Gpt; 2], active: Group, id: [u8; 16]) -> Result<Group> {
    let group = verified_groups(disks, current, active)?.into_iter().find(|group| group.id == id)
        .context("multi-Android group changed")?;
    Group::try_from(group.slot).map_err(anyhow::Error::msg)
}

pub(crate) fn rename(id: [u8; 16], label: &str) -> Result<()> {
    let disks = disks()?;
    let current = tables(&disks)?;
    let mut deployment = load::<Deployment>(DEPLOYMENT)?.context("multi-Android installation record is missing")?;
    let layout = deployment.layout(&disks)?;
    let active = deployment.active(&layout, &current)?;
    let target = find_group(&disks, &current, active, id)?;
    deployment.systems.get_mut(&target).context("missing group record")?.label = checked_label(label)?;
    verify_unchanged(&disks, &current)?;
    save(DEPLOYMENT, &deployment)
}

fn open_bank(disks: &[Disk; 2], current: &[Gpt; 2], group: Group) -> Result<File> {
    let name = group.bank();
    disks[0].verify(&current[0], &name)?;
    Ok(File::open(standalone::device(&name)?)?)
}

fn open_boot_images(disks: &[Disk; 2], tables: &[Gpt; 2], boot: &[BootPartition], write: bool) -> Result<Vec<File>> {
    boot.iter().map(|role| {
        disks[role.lun].verify(&tables[role.lun], role.name)?;
        let path = standalone::device(role.name)?;
        if write { raphael_layout::claim(&path) } else { Ok(File::open(path)?) }
    }).collect()
}

fn verify_bank(bank: &File, boot: &[BootPartition], hashes: &[Hash]) -> Result<()> {
    ensure!(boot.len() == hashes.len(), "invalid boot snapshot count");
    for (role, hash) in boot.iter().zip(hashes) {
        ensure!(digest(bank, role.relative, role.bytes)? == *hash, "saved {} image failed verification", role.name);
    }
    Ok(())
}

fn current_boot(files: &[File], boot: &[BootPartition], hashes: &[Hash]) -> Result<bool> {
    ensure!(files.len() == boot.len() && boot.len() == hashes.len(), "invalid boot image count");
    for ((role, file), hash) in boot.iter().zip(files).zip(hashes) {
        if digest(file, 0, role.bytes)? != *hash {
            return Ok(false);
        }
    }
    Ok(true)
}

fn restore_boot(bank: &File, files: &[File], boot: &[BootPartition], hashes: &[Hash]) -> Result<()> {
    use std::io::SeekFrom;
    for ((role, device), expected) in boot.iter().zip(files).zip(hashes) {
        let mut bank = bank.try_clone()?;
        bank.seek(SeekFrom::Start(role.relative))?;
        let hash = write_image(&mut bank.take(role.bytes), role.bytes, device, 0, role.bytes)?;
        ensure!(hash == *expected, "restored {} image differs from its snapshot", role.name);
    }
    Ok(())
}

fn activate(
    disks: &[Disk; 2], live: &[Gpt; 2], deployment: Deployment, from: Group, target: Group,
    recovering_install: bool, mut progress: impl FnMut(skyward_ui::app::MultiAndroidProgress),
) -> Result<()> {
    use skyward_ui::app::MultiAndroidProgress::Stage;
    let layout = deployment.layout(disks)?;
    ensure!(deployment.active(&layout, live)? == from && target != from, "invalid activation transition");
    let next = multi_android::activate(&layout.primary, target)?;
    let files = open_boot_images(disks, live, &layout.boot, true)?;
    ensure!(current_boot(&files, &layout.boot, deployment.hashes(from)?)?, "active boot images changed outside multi-Android");
    verify_bank(&open_bank(disks, live, from)?, &layout.boot, deployment.hashes(from)?)?;
    let bank = open_bank(disks, live, target)?;
    verify_bank(&bank, &layout.boot, deployment.hashes(target)?)?;
    verify_unchanged(disks, live)?;
    let journal = Journal {
        change: Change::Activate { from, to: target }, from: saved(live), to: saved(&next),
        deployment, reclaimed: false, data_merge: None, data_cow_bytes: None,
    };
    if recovering_install {
        save(JOURNAL, &journal)?;
    } else {
        arm(&journal)?;
    }
    progress(Stage(2));
    restore_boot(&bank, &files, &layout.boot, journal.deployment.hashes(target)?)?;
    progress(Stage(3));
    apply_gpt(disks, live, &next)?;
    progress(Stage(4));
    Ok(())
}

pub(crate) fn manage(
    cfg: &skyward_config::DeviceConfig,
    id: [u8; 16],
    delete: bool,
    mut progress: impl FnMut(skyward_ui::app::MultiAndroidProgress),
) -> Result<()> {
    use skyward_ui::app::MultiAndroidProgress::Stage;
    progress(Stage(0));
    let disks = disks()?;
    let live = tables(&disks)?;
    let deployment = load::<Deployment>(DEPLOYMENT)?.context("multi-Android installation record is missing")?;
    let layout = deployment.layout(&disks)?;
    let active = deployment.active(&layout, &live)?;
    let target = find_group(&disks, &live, active, id)?;
    ensure!(target != active, "select an inactive system");
    ensure!(!delete || active == Group::A, "activate the primary system before deleting a group");
    release(cfg)?;
    if !delete {
        return activate(&disks, &live, deployment, active, target, false, progress);
    }
    let files = open_boot_images(&disks, &live, &layout.boot, false)?;
    ensure!(current_boot(&files, &layout.boot, deployment.hashes(active)?)?, "active boot images changed outside multi-Android");
    let (next, _) = multi_android::delete_group(&layout.stock, &layout.primary, target)?;
    verify_unchanged(&disks, &live)?;
    let journal = Journal {
        change: Change::Delete { target }, from: saved(&live), to: saved(&next), deployment,
        reclaimed: false, data_merge: None, data_cow_bytes: None,
    };
    arm(&journal)?;
    progress(Stage(3));
    apply_gpt(&disks, &live, &next)?;
    progress(Stage(4));
    Ok(())
}

pub(crate) fn update(
    cfg: &skyward_config::DeviceConfig, id: [u8; 16], package: &Path,
    options: skyward_ui::app::MultiAndroidOptions, report: &mut dyn FnMut(InstallEvent),
) -> Result<()> {
    use skyward_ui::app::MultiAndroidProgress::{Image, Stage};
    use InstallEvent::Progress;
    report(Progress(Stage(0)));
    ensure!(super::multi_android_supported(cfg), "multi-Android requires A-only Raphael");
    let label = checked_label(&options.label)?;
    let mut zip = open_package(package)?;
    let (sizes, retrofit) = inspect_rom(&mut zip)?;
    let disks = disks()?;
    let live = tables(&disks)?;
    let mut deployment = load::<Deployment>(DEPLOYMENT)?.context("missing installation record")?;
    let layout = deployment.layout(&disks)?;
    let active = deployment.active(&layout, &live)?;
    let target = find_group(&disks, &live, active, id)?;
    ensure!(target != active && target != Group::A, "select an inactive secondary system");
    let boot = open_boot_images(&disks, &live, &layout.boot, false)?;
    let hashes = deployment.hashes(active)?;
    ensure!(current_boot(&boot, &layout.boot, hashes)?, "active boot images changed outside multi-Android");
    verify_bank(&open_bank(&disks, &live, active)?, &layout.boot, hashes)?;
    check_boot_images(&mut zip, &layout.boot, &boot)?;
    let mut backings = Vec::new();
    for (index, name) in ROM_ROLES.into_iter().enumerate() {
        let parked = target.parked_name(name);
        let (start, end) = live[0].range(&parked)?;
        let bytes = end - start;
        if let Some(&required) = sizes.get(index) {
            ensure!(required <= bytes, "target {name} needs {required} bytes but has {bytes}; recreate the group to change its partition sizes");
            ensure!(!retrofit || required == bytes, "retrofit {name} must match its complete {bytes}-byte backing");
        } else {
            check_cust(&mut zip, bytes)?;
        }
        disks[0].verify(&live[0], &parked)?;
        let device = standalone::device(&parked)?;
        for point in mount::points_of(devnum(&device)?)? {
            crate::raphael_unmount::unmount(&point)?;
        }
        let file = raphael_layout::claim(&device)?;
        backings.push((file, bytes));
    }
    disks[0].verify(&live[0], &target.bank())?;
    let bank_device = standalone::device(&target.bank())?;
    for point in mount::points_of(devnum(&bank_device)?)? {
        crate::raphael_unmount::unmount(&point)?;
    }
    let bank = raphael_layout::claim(&bank_device)?;
    verify_unchanged(&disks, &live)?;
    deployment.systems.get_mut(&target).unwrap().hashes = None;
    save(DEPLOYMENT, &deployment)?;
    let total = ROM_ROLES.len() + layout.boot.len();
    for (index, (name, (file, limit))) in ROM_ROLES.into_iter().zip(&backings).enumerate() {
        report(Progress(Image { name, index, total }));
        write_rom_image(&mut zip, name, file, 0, *limit).with_context(|| format!("write {name}"))?;
    }
    verify_rom(retrofit, |index, offset, bytes| backings[index].0.read_exact_at(bytes, offset).map_err(Into::into),
        [backings[0].1, backings[1].1, backings[2].1])?;
    let mut hashes = Vec::new();
    for (index, (role, current)) in layout.boot.iter().zip(&boot).enumerate() {
        report(Progress(Image { name: role.name, index: ROM_ROLES.len() + index, total }));
        hashes.push(zip.with_image(&format!("{}.img", role.name), role.bytes, |image, bytes| {
            let header = checked_boot_header(role.name, image, bytes, current)?;
            write_image(&mut header.as_slice().chain(image), bytes, &bank, role.relative, role.bytes)
        })?);
    }
    verify_unchanged(&disks, &live)?;
    let system = deployment.systems.get_mut(&target).unwrap();
    system.label = label;
    system.hashes = Some(hashes);
    save(DEPLOYMENT, &deployment)?;
    if options.activate {
        drop((zip, backings, bank, boot));
        release(cfg)?;
        activate(&disks, &live, deployment, active, target, false, |stage| report(Progress(stage)))
            .context("ROM installed; could not set it as the boot system")?;
    } else {
        report(Progress(Stage(4)));
    }
    Ok(())
}

pub(crate) fn resume() -> Result<bool> {
    let disks = disks()?;
    let mut journal = load::<Journal>(JOURNAL)?.context("pending multi-Android journal is missing")?;
    let layout = journal.deployment.layout(&disks)?;
    let from = read_saved(&disks, &journal.from)?;
    let to = read_saved(&disks, &journal.to)?;
    let change = journal.change;
    let files = [disks[0].open(false)?, disks[1].open(false)?];
    let state = transaction_state([&files[0], &files[1]], &from, &to)?;
    if journal.data_merge.is_some() {
        let table = match (change, &state) {
            (Change::Install { .. }, TransactionState::Original) => &from,
            (Change::Delete { .. }, TransactionState::Target) => &to,
            _ => anyhow::bail!("primary Data snapshot does not belong to this GPT state"),
        };
        wait_for_kernel(|| disks[0].verify(&table[0], "userdata"))?;
        finish_data_merge(&standalone::device("userdata")?, &mut journal)?;
    }
    if let Change::Activate { from: source, to: target } = change {
        if state == TransactionState::Target {
            wait_for_kernel(|| verified_groups(&disks, &to, target).map(|_| ()))?;
            let boot = open_boot_images(&disks, &to, &layout.boot, false)?;
            if current_boot(&boot, &layout.boot, journal.deployment.hashes(target)?)? {
                return Ok(false);
            }
        }
        let bank = open_bank(&disks, &from, source)?;
        let hashes = journal.deployment.hashes(source)?;
        verify_bank(&bank, &layout.boot, hashes)?;
        let boot = open_boot_images(&disks, &from, &layout.boot, true)?;
        restore_boot(&bank, &boot, &layout.boot, hashes)?;
    }
    if state == TransactionState::Interrupted || (state == TransactionState::Target && matches!(change, Change::Activate { .. })) {
        apply_gpt(&disks, &to, &from)?;
        skyward_sys::power(Power::Recovery)?;
        return Ok(true);
    }
    match (change, state) {
        (Change::Install { target, activate: after_install }, TransactionState::Target) => {
            wait_for_kernel(|| verified_groups(&disks, &to, Group::A).map(|_| ()))?;
            for group in [Group::A, target] {
                let bank = open_bank(&disks, &to, group)?;
                verify_bank(&bank, &layout.boot, journal.deployment.hashes(group)?)?;
            }
            let files = open_boot_images(&disks, &to, &layout.boot, false)?;
            ensure!(current_boot(&files, &layout.boot, journal.deployment.hashes(Group::A)?)?, "primary boot images no longer match their snapshots");
            drop(files);
            save(DEPLOYMENT, &journal.deployment)?;
            if after_install {
                activate(&disks, &to, journal.deployment, Group::A, target, true, |_| ())?;
                skyward_sys::power(Power::Recovery)?;
                return Ok(true);
            }
        }
        (Change::Install { .. }, TransactionState::Original) => {
            wait_for_kernel(|| disks[0].verify(&from[0], "userdata"))?;
            recover_primary(&standalone::device("userdata")?, &mut journal, to[0].range("userdata")?, from[0].range("userdata")?)?;
        }
        (Change::Delete { target }, TransactionState::Target) => {
            let (expected, removed) = multi_android::delete_group(&layout.stock, &layout.primary, target)?;
            ensure!(same(&to, &expected), "invalid deletion target GPT");
            wait_for_kernel(|| disks[0].verify(&to[0], "userdata"))?;
            let data = standalone::device("userdata")?;
            let old = from[0].range("userdata")?;
            let new = to[0].range("userdata")?;
            if !journal.reclaimed {
                ensure!(probe::ext4_size(&data, 0)?.is_some_and(|size| size <= old.1 - old.0), "primary Data changed during group deletion");
                let disk = disks[0].open(true)?;
                for (start, end) in removed {
                    wipe_range(&disk, start, end)?;
                }
                journal.reclaimed = true;
                save(JOURNAL, &journal)?;
            }
            if old != new {
                recover_primary(&data, &mut journal, old, new)?;
            }
            journal.deployment.systems.remove(&target);
            if journal.deployment.systems.len() == 1 {
                remove(DEPLOYMENT)?;
            } else {
                journal.deployment.primary = saved(&to);
                save(DEPLOYMENT, &journal.deployment)?;
            }
        }
        _ => {}
    }
    Ok(false)
}

fn recover_primary(data: &Path, journal: &mut Journal, shortened: (u64, u64), original: (u64, u64)) -> Result<()> {
    let tail = journal.deployment.data_tail;
    if tail == 0 {
        return grow_primary(data);
    }
    ensure!(shortened.0 == original.0 && shortened.1 < original.1, "invalid primary Data recovery boundaries");
    let capacity = original.1 - original.0;
    let actual = probe::ext4_size(data, 0)?.context("primary ICE Data has no readable ext4")?;
    if Some(actual) == capacity.checked_sub(tail) {
        return Ok(());
    }
    resize_ice(data, journal, shortened.1 - shortened.0, capacity, &mut |_| {})
}
