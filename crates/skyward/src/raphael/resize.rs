use crate::raphael_gpt::{self, Gpt, Profile, TransactionState};
use crate::{raphael_layout, standalone};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use skyward_block::{devnum, mount, size_bytes};
use skyward_sys::{Power, bcb};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub(crate) mod multi_system;
mod ice_ext4;

const ARGUMENT: &str = "--skyward-raphael-gpt-pending-v1";
const CACHE: &str = "/cache";
const JOURNAL: &str = ".skyward-raphael-gpt-v1";
const MAGIC: &[u8; 8] = b"SKYRGPT1";
const MAX_JOURNAL: u64 = 96 * 1024;
const OEM_DATA_TYPE: u8 = 1 << 2;
const STATIC_SWITCH: u8 = 1 << 3;
const RESTORE_STOCK: u8 = 1 << 4;

struct Disk {
    path: PathBuf,
    sector: u64,
    bytes: u64,
}

fn read_number(path: &Path) -> Result<u64> {
    Ok(fs::read_to_string(path)?.trim().parse()?)
}

fn sys_partition(path: &Path) -> Result<PathBuf> {
    let (major, minor) = devnum(path)?;
    let sys = fs::canonicalize(format!("/sys/dev/block/{major}:{minor}"))?;
    ensure!(sys.join("partition").is_file(), "{} is not a physical UFS partition", path.display());
    Ok(sys)
}

impl Disk {
    fn from_partition(name: &str) -> Result<Self> {
        let sys = sys_partition(&standalone::device(name)?)?;
        let parent = sys.parent().context("UFS partition has no parent disk")?;
        let path = Path::new("/dev/block").join(parent.file_name().context("UFS disk has no name")?);
        let (major, minor) = devnum(&path)?;
        ensure!(fs::canonicalize(format!("/sys/dev/block/{major}:{minor}"))? == parent
            && !parent.join("partition").exists(), "UFS parent mismatch for {name}");
        let sector = read_number(&parent.join("queue/logical_block_size"))?;
        let bytes = size_bytes(&path)?;
        Ok(Self { path, sector, bytes })
    }

    fn open(&self, write: bool) -> Result<File> {
        OpenOptions::new().read(true).write(write).custom_flags(libc::O_NOFOLLOW).open(&self.path)
            .with_context(|| format!("open UFS disk {}", self.path.display()))
    }

    fn verify(&self, gpt: &Gpt, name: &str) -> Result<()> {
        let part = standalone::device(name)?;
        let sys = sys_partition(&part)?;
        let start = read_number(&sys.join("start"))?.checked_mul(512).context("partition start overflow")?;
        let end = start.checked_add(size_bytes(&part)?).context("partition end overflow")?;
        ensure!(sys.parent().and_then(Path::file_name) == self.path.file_name() && (start, end) == gpt.range(name)?,
            "kernel and GPT do not agree on {name}");
        Ok(())
    }
}

fn disks() -> Result<[Disk; 2]> {
    let data = Disk::from_partition("cache")?;
    // Boot stays on the OS LUN even when a custom layout moves Vendor to the Data LUN.
    let os = Disk::from_partition("boot")?;
    ensure!(data.path != os.path, "Raphael data and original system must be on different UFS LUNs");
    Ok([data, os])
}

pub(crate) fn stock_restore_status() -> Result<(u64, bool)> {
    let disks = disks()?;
    let bytes = disks[0].bytes;
    let original = tables(&disks)?;
    let already_stock = raphael_gpt::stock_restore_plan(&original)?.is_none();
    if already_stock {
        verify_static_kernel(&disks, &original)?;
    }
    Ok((bytes, already_stock))
}

pub(crate) fn stock_restore_available() -> Result<bool> {
    let (bytes, already_stock) = stock_restore_status()?;
    Ok(!already_stock && raphael_gpt::stock_capacity(bytes).is_some())
}

fn claim_restore_parts(disks: &[Disk; 2]) -> Result<Vec<File>> {
    let mut claims = Vec::new();
    for (disk, limit) in disks.iter().zip([disks[0].bytes, raphael_gpt::STOCK_OS_END]) {
        let (major, minor) = devnum(&disk.path)?;
        for entry in fs::read_dir(format!("/sys/dev/block/{major}:{minor}"))? {
            let entry = entry?;
            let sysfs = entry.path();
            if !sysfs.join("partition").is_file() { continue; }
            let start = read_number(&sysfs.join("start"))?.checked_mul(512).context("partition start overflow")?;
            let path = Path::new("/dev/block").join(entry.file_name());
            let end = start.checked_add(size_bytes(&path)?).context("partition end overflow")?;
            if start < limit && end > raphael_gpt::STOCK_AREA_START {
                ensure!(sys_partition(&path)? == sysfs.canonicalize()?, "unexpected block device {}", path.display());
                claims.push(raphael_layout::claim(&path)?);
            }
        }
    }
    Ok(claims)
}

fn tables(disks: &[Disk; 2]) -> Result<[Gpt; 2]> {
    let read = |disk: &Disk| Gpt::read(&disk.open(false)?, disk.sector, disk.bytes);
    Ok([read(&disks[0])?, read(&disks[1])?])
}

pub(crate) fn multi_android_supported(cfg: &skyward_config::DeviceConfig) -> bool {
    cfg.raphael_image() && cfg.device.codename == "raphael" && a_only()
}

fn a_only() -> bool {
    ["ro.boot.slot_suffix", "ro.boot.slot"].into_iter().all(|key| {
        skyward_sys::prop(key).is_none_or(|value| value.trim().is_empty())
    })
}

pub(crate) fn multi_android_groups() -> Result<(Vec<skyward_ui::app::MultiAndroidGroup>, bool)> {
    ensure!(a_only(), "multi-Android partition groups require A-only Raphael");
    let disks = disks()?;
    let before = tables(&disks)?;
    let groups = multi_system::installed_groups(&disks, &before)?;
    verify_unchanged(&disks, &before)?;
    let managed = !groups.is_empty();
    Ok((groups, managed))
}

fn verify_unchanged(disks: &[Disk; 2], before: &[Gpt; 2]) -> Result<()> {
    ensure!(tables(disks)?.iter().zip(before).all(|(left, right)| left.same(right)), "GPT changed during inspection");
    Ok(())
}

fn multi_android_layout(secondary_data_gib: u64, rom_bytes: Option<[u64; 2]>) -> Result<([Disk; 2], [Gpt; 2], raphael_gpt::multi_android::Plan, u64)> {
    use crate::raphael_gpt::multi_android;
    use std::collections::BTreeSet;

    ensure!(a_only(), "the multi-Android planner requires A-only Raphael");
    let disks = disks()?;
    let before = tables(&disks)?;
    let mut live = BTreeSet::new();
    let required: BTreeSet<_> = multi_android::live_roles().collect();
    let expected = required.iter().copied().chain(multi_android::optional_boot()).collect::<BTreeSet<_>>();
    for device in fs::read_dir("/sys/class/block")? {
        let device = device?;
        if !device.path().join("partition").is_file() {
            continue;
        }
        let uevent = fs::read_to_string(device.path().join("uevent"))?;
        let Some(label) = uevent.lines().find_map(|line| line.strip_prefix("PARTNAME=")) else { continue };
        let name = label.to_ascii_lowercase();
        if multi_android::reserved_name(&name) {
            ensure!(label == name && live.insert(name.clone()) && (before[0].contains(&name)? != before[1].contains(&name)?),
                "unexpected or duplicate multi-Android partition {label}");
        }
        ensure!(name != "super", "the Raphael planner expects a system/vendor layout");
        if expected.contains(name.as_str()) {
            ensure!(label == name && live.insert(name), "ambiguous kernel partition label {label}");
        }
    }
    multi_system::ensure_primary(&disks, &before)?;
    for name in expected {
        let on_data = before[0].contains(name)?;
        let on_os = before[1].contains(name)?;
        if !required.contains(name) && !live.contains(name) && !on_data && !on_os {
            continue;
        }
        ensure!(live.contains(name) && on_data != on_os, "missing or duplicate GPT partition {name}");
        let index = usize::from(!on_data);
        disks[index].verify(&before[index], name)?;
    }

    let data = standalone::device("userdata")?;
    let ext4_bytes = skyward_block::probe::ext4_size(&data, 0)?
        .context("userdata has no directly readable ext4 superblock; this layout has no supported shrink plan")?;
    ensure!(ext4_bytes <= size_bytes(&data)?, "ext4 extends beyond userdata");
    let plan = multi_android::plan(&before, secondary_data_gib, rom_bytes)?;
    Ok((disks, before, plan, ext4_bytes))
}

pub(crate) fn multi_android_preflight(path: &Path, secondary_data_gib: u64) -> Result<skyward_ui::app::MultiAndroidCapacity> {
    multi_system::preflight(path, secondary_data_gib)
}

pub(crate) fn multi_android_plan(secondary_data_gib: u64) -> Result<serde_json::Value> {
    use crate::raphael_gpt::multi_android;

    let (disks, before, plan, ext4_bytes) = multi_android_layout(secondary_data_gib, None)?;
    let switched = multi_android::activate(&plan.provisioned, plan.target)?;
    let restored = multi_android::activate(&plan.provisioned, multi_android::Group::A)?;
    ensure!(restored.iter().zip(&plan.provisioned).all(|(left, right)| left.same(right)), "GPT rename preview does not round-trip");
    let [data_disk, os_disk] = disks.each_ref().map(|disk| disk.path.to_str().context("UFS disk path is not UTF-8"));
    let mut report = plan.report(&before, &switched, [data_disk?, os_disk?])?;
    report["primary_ext4_bytes"] = ext4_bytes.into();
    report["ext4_shrink_required"] = (ext4_bytes > plan.primary_data_bytes).into();
    report["shrink_eligibility"] = "requires offline preflight".into();
    verify_unchanged(&disks, &before)?;
    Ok(report)
}

fn verify_kernel(disks: &[Disk; 2], tables: &[Gpt; 2], profile: Profile) -> Result<()> {
    for (name, index) in [("cust", 0), ("userdata", 0), ("vendor", 1), ("system", usize::from(!profile.system)), ("cache", 0)] {
        disks[index].verify(&tables[index], name)?;
    }
    Ok(())
}

fn verify_static_kernel(disks: &[Disk; 2], tables: &[Gpt; 2]) -> Result<()> {
    for (name, index) in [("cust", 0), ("userdata", 0), ("cache", 0), ("boot", 1)] {
        ensure!(!tables[1 - index].contains(name)?, "duplicate GPT partition {name}");
        disks[index].verify(&tables[index], name)?;
    }
    for name in ["system", "vendor"] {
        let on_data = tables[0].contains(name)?;
        ensure!(on_data != tables[1].contains(name)?, "missing or duplicate GPT partition {name}");
        let index = usize::from(!on_data);
        disks[index].verify(&tables[index], name)?;
    }
    Ok(())
}

fn wait_for_kernel(mut verify: impl FnMut() -> Result<()>) -> Result<()> {
    for _ in 0..25 {
        if verify().is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    verify()
}

pub(crate) fn choices() -> Result<(Profile, [bool; 4])> {
    let disks = disks()?;
    let tables = tables(&disks)?;
    let profile = raphael_gpt::inspect(&tables[0], &tables[1])?;
    verify_kernel(&disks, &tables, profile)?;
    let available = std::array::from_fn(|mask| {
        let changes = [(mask & 1 != 0).then_some(profile.system), (mask & 2 != 0).then_some(profile.cust)];
        profile.resize(changes).and_then(|target| raphael_gpt::plan(&tables[0], &tables[1], target)).is_ok()
    });
    Ok((profile, available))
}

fn unmount_cache(directory: &Path) -> Result<()> {
    for attempt in 0..10 {
        match mount::umount(directory) {
            Ok(()) => return Ok(()),
            Err(error) if attempt + 1 < 10 && error.chain().any(|cause| {
                cause.downcast_ref::<std::io::Error>().is_some_and(|io| io.raw_os_error() == Some(libc::EBUSY))
            }) => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!()
}

fn with_cache<T>(action: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    static CACHE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = CACHE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let device = standalone::device("cache")?;
    let directory = Path::new(CACHE);
    fs::create_dir_all(directory)?;
    ensure!(fs::canonicalize(directory)? == directory, "cache mountpoint is not direct");
    let mounted = mount::visible(directory)?;
    let restore_ro = if let Some(visible) = mounted {
        ensure!(visible.device == devnum(&device)? && visible.root == Path::new("/")
            && visible.filesystem == "ext4", "GPT journal requires the original cache partition");
        if !visible.read_only {
            return action(directory);
        }
        unmount_cache(directory)?;
        true
    } else {
        ensure!(mount::points_of(devnum(&device)?)?.is_empty(), "cache is in use at another mountpoint");
        false
    };
    mount::mount(&device, directory, "ext4", &["nodev".into(), "nosuid".into(), "noexec".into()])?;
    let result = action(directory);
    let unmount = unmount_cache(directory);
    if restore_ro && unmount.is_ok() {
        let _ = mount::mount_ro(&device, directory);
    }
    match result {
        Ok(value) => { unmount?; Ok(value) }
        Err(error) => Err(error),
    }
}

struct Journal {
    original: [Gpt; 2],
    target: Option<Profile>,
    dynamic: bool,
    reset_cust: bool,
    oem_data_type: bool,
    restore_stock: bool,
}

impl Journal {
    fn save(&self) -> Result<()> {
        let mut bytes = Vec::from(MAGIC.as_slice());
        let flags = u8::from(self.dynamic) | (u8::from(self.reset_cust) << 1)
            | if self.oem_data_type { OEM_DATA_TYPE } else { 0 }
            | if self.restore_stock { RESTORE_STOCK } else if self.target.is_none() { STATIC_SWITCH } else { 0 };
        let (system, cust) = self.target.map_or((false, false), |target| (target.system, target.cust));
        bytes.extend([u8::from(system), u8::from(cust), flags]);
        for table in &self.original {
            for backup in [false, true] {
                let image = table.copy_bytes(backup);
                bytes.extend((image.len() as u32).to_le_bytes());
                bytes.extend(image);
            }
        }
        bytes.extend(Sha256::digest(&bytes));
        with_cache(|directory| {
            let mut temporary = tempfile::Builder::new().prefix(".skyward-gpt-").tempfile_in(directory)?;
            temporary.write_all(&bytes)?;
            temporary.as_file().sync_all()?;
            temporary.persist(directory.join(JOURNAL))?;
            File::open(directory)?.sync_all()?;
            Ok(())
        })
    }

    fn load(disks: &[Disk; 2]) -> Result<Self> {
        let bytes = with_cache(|directory| {
            let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(directory.join(JOURNAL))?;
            ensure!(file.metadata()?.is_file(), "GPT journal is not a regular file");
            let mut bytes = Vec::new();
            file.take(MAX_JOURNAL + 1).read_to_end(&mut bytes)?;
            Ok(bytes)
        })?;
        ensure!(bytes.len() >= 43 && bytes.len() as u64 <= MAX_JOURNAL && &bytes[..8] == MAGIC
            && bytes[8..10].iter().all(|&byte| byte <= 1) && bytes[10] <= 31, "invalid Raphael GPT journal");
        let (contents, hash) = bytes.split_at(bytes.len() - 32);
        ensure!(&Sha256::digest(contents)[..] == hash, "damaged Raphael GPT journal");
        let mut tail = &contents[11..];
        let mut take = |disk: &Disk| -> Result<Gpt> {
            let mut length = [0; 4];
            tail.read_exact(&mut length)?;
            let length = u32::from_le_bytes(length) as usize;
            ensure!(length <= tail.len(), "truncated GPT journal table");
            let (primary, remaining) = tail.split_at(length);
            let table = Gpt::from_backup(primary, disk.sector, disk.bytes)?;
            tail = remaining;
            let mut length = [0; 4];
            tail.read_exact(&mut length)?;
            let length = u32::from_le_bytes(length) as usize;
            ensure!(length <= tail.len() && table.copy_bytes(true) == tail[..length], "saved backup GPT does not match primary GPT");
            tail = &tail[length..];
            Ok(table)
        };
        let original = [take(&disks[0])?, take(&disks[1])?];
        ensure!(tail.is_empty(), "unexpected trailing GPT journal data");
        let target = Profile { system: bytes[8] != 0, cust: bytes[9] != 0 };
        let dynamic = bytes[10] & 1 != 0;
        let reset_cust = bytes[10] & 2 != 0;
        let oem_data_type = bytes[10] & OEM_DATA_TYPE != 0;
        let restore_stock = bytes[10] & RESTORE_STOCK != 0;
        ensure!(!dynamic || !oem_data_type, "unexpected static userdata type in a dynamic GPT journal");
        let target = if restore_stock {
            ensure!(bytes[10] == RESTORE_STOCK && !target.system && !target.cust, "invalid stock GPT restore journal");
            None
        } else if bytes[10] & STATIC_SWITCH != 0 {
            ensure!(!dynamic && !target.system && !target.cust && oem_data_type, "invalid Raphael static switch journal");
            None
        } else {
            let previous = raphael_gpt::inspect(&original[0], &original[1])?;
            ensure!(previous != target, "unexpected unchanged Raphael journal target");
            Some(target)
        };
        Ok(Self { original, target, dynamic, reset_cust, oem_data_type, restore_stock })
    }
}

pub(crate) fn pending(message: &bcb::Bcb) -> bool {
    message.command == "boot-recovery" && message.args.iter().any(|arg| arg == ARGUMENT)
}

pub(crate) fn start(current: &skyward_config::DeviceConfig, dynamic: bool, changes: [Option<bool>; 2], mut stage: impl FnMut(usize)) -> Result<()> {
    stage(0);
    ensure!(current.raphael_dual_layout, "Raphael dual-layout Recovery is required");
    let disks = disks()?;
    let original = tables(&disks)?;
    let previous = raphael_gpt::inspect(&original[0], &original[1])?;
    verify_kernel(&disks, &original, previous)?;
    let target = previous.resize(changes)?;
    let mut next = raphael_gpt::plan(&original[0], &original[1], target)?;
    let mut oem_data_type = false;
    if !dynamic && let Some(corrected) = raphael_gpt::plan_static_switch(&next)? {
        next = corrected;
        oem_data_type = true;
    }
    raphael_layout::target_header(dynamic, target.backings(&next)?)?;
    skyward_block::tools::find(if dynamic { "make_f2fs" } else { "mke2fs" })?;
    if standalone::present("metadata")? { skyward_block::tools::find("mke2fs")?; }
    let reset_cust = raphael_layout::release(current)?;
    let claims = ["cust", "userdata", "system", "vendor"].map(|name| {
        raphael_layout::claim(&standalone::device(name)?)
    });
    let [cust, data, system, vendor] = claims;
    let _claims = [cust?, data?, system?, vendor?];
    let confirmed = tables(&disks)?;
    ensure!(confirmed.iter().zip(&original).all(|(current, expected)| current.same(expected)), "Raphael GPT changed during preparation");
    let journal = Journal { original, target: Some(target), dynamic, reset_cust, oem_data_type, restore_stock: false };
    commit(&disks, &next, &journal, &target.write_order(), stage)
}

pub(crate) fn switch_to_static(current: &skyward_config::DeviceConfig, stage: impl FnMut(usize)) -> Result<()> {
    let disks = disks()?;
    let original = tables(&disks)?;
    verify_static_kernel(&disks, &original)?;
    let next = raphael_gpt::plan_static_switch(&original)?;
    skyward_block::tools::find("mke2fs")?;
    let reset_cust = raphael_layout::release(current)?;
    let Some(next) = next else { return raphael_layout::initialize(false, reset_cust, stage); };
    let claims = ["userdata", "system", "vendor"].map(|name| raphael_layout::claim(&standalone::device(name)?));
    let [data, system, vendor] = claims;
    let _claims = [data?, system?, vendor?];
    let confirmed = tables(&disks)?;
    ensure!(confirmed.iter().zip(&original).all(|(live, saved)| live.same(saved)), "Raphael GPT changed during preparation");
    verify_static_kernel(&disks, &confirmed)?;
    let journal = Journal { original, target: None, dynamic: false, reset_cust, oem_data_type: true, restore_stock: false };
    commit(&disks, &next, &journal, &[0], stage)
}

pub(crate) fn restore_stock(current: &skyward_config::DeviceConfig, bytes: u64, capacity: u16, mut stage: impl FnMut(usize)) -> Result<bool> {
    stage(0);
    ensure!(current.raphael_dual_layout && current.device.codename == "raphael", "Raphael dual-layout Recovery is required");
    let disks = disks()?;
    ensure!(bytes == disks[0].bytes && raphael_gpt::stock_capacity_matches(bytes, capacity), "selected capacity does not match the physical UFS disk");
    let original = tables(&disks)?;
    let Some(next) = raphael_gpt::stock_restore_plan(&original)? else {
        verify_static_kernel(&disks, &original)?;
        return Ok(false);
    };
    ensure!(raphael_layout::battery_ready()?, "at least 40% battery is required to restore the partition table");
    for (name, index) in [("misc", 0), ("cache", 0), ("metadata", 0), ("boot", 1), ("vbmeta", 1)] {
        disks[index].verify(&original[index], name)?;
    }
    skyward_block::tools::find("mke2fs")?;
    if current.raphael_retrofit {
        crate::retrofit::release_for_install()?;
    } else {
        crate::standalone::release_script_mounts(None)?;
    }
    if standalone::present("userdata")? {
        crate::raphael_unmount::release_data()?;
    } else {
        use skyward_crypto::data::{MAPPED, OLD_USERDATA};
        ensure!(mount::visible(Path::new("/data"))?.is_none() && mount::visible(Path::new("/sdcard"))?.is_none()
            && skyward_block::dm::status(MAPPED)?.is_none() && skyward_block::dm::status(OLD_USERDATA)?.is_none(), "release Data before restoring the GPT");
    }
    let _claims = claim_restore_parts(&disks)?;
    let confirmed = tables(&disks)?;
    ensure!(confirmed.iter().zip(&original).all(|(live, saved)| live.same(saved)), "Raphael GPT changed during preparation");
    let journal = Journal { original, target: None, dynamic: false, reset_cust: false, oem_data_type: false, restore_stock: true };
    commit(&disks, &next, &journal, &[1, 0], stage)?;
    Ok(true)
}

fn commit(disks: &[Disk; 2], next: &[Gpt; 2], journal: &Journal, order: &[usize], mut stage: impl FnMut(usize)) -> Result<()> {
    let misc = bcb::misc();
    ensure!(!pending(&bcb::read(&misc)?), "another Raphael GPT operation is pending");
    stage(3);
    journal.save()?;
    let request = bcb::Bcb { command: "boot-recovery".into(), args: vec![ARGUMENT.into()] };
    bcb::write(&misc, &request)?;
    ensure!(bcb::read(&misc)? == request, "pending GPT operation could not be verified in misc");
    for &index in order {
        if !next[index].same(&journal.original[index]) {
            next[index].write_from(&disks[index].open(true)?, &journal.original[index])
                .context("commit GPT; restart Recovery to resume or restore the saved tables")?;
        }
    }
    stage(4);
    Ok(())
}

pub(crate) fn resume() -> Result<bool> {
    let disks = disks()?;
    let journal = Journal::load(&disks)?;
    if journal.restore_stock { return resume_stock(&disks, &journal.original); }
    let Some(target) = journal.target else { return resume_static_switch(&disks, &journal); };
    let previous = raphael_gpt::inspect(&journal.original[0], &journal.original[1])?;
    let mut next = raphael_gpt::plan(&journal.original[0], &journal.original[1], target)?;
    if journal.oem_data_type {
        next = raphael_gpt::plan_static_switch(&next)?.context("could not reproduce saved Raphael userdata type change")?;
    }
    let files = [disks[0].open(false)?, disks[1].open(false)?];
    let state = raphael_gpt::transaction_state([&files[0], &files[1]], &journal.original, &next)?;
    if state == TransactionState::Target {
        wait_for_kernel(|| verify_kernel(&disks, &next, target))?;
        skyward_sys::kmsg("Raphael GPT: verified new kernel boundaries; initializing target partitions")?;
        raphael_layout::initialize(journal.dynamic, journal.reset_cust || previous.cust != target.cust, |_| {})?;
        skyward_sys::kmsg("Raphael GPT: finished initialization; keeping the prior GPT copies in cache")?;
        return Ok(false);
    }
    if state == TransactionState::Original {
        wait_for_kernel(|| verify_kernel(&disks, &journal.original, previous))?;
        skyward_sys::kmsg("Raphael GPT: operation not committed; original layout verified")?;
        return Ok(false);
    }
    for index in previous.write_order() {
        journal.original[index].write(&disks[index].open(true)?)?;
    }
    skyward_sys::kmsg("Raphael GPT: interrupted commit; restored original GPT, restarting Recovery")?;
    skyward_sys::power(Power::Recovery)?;
    Ok(true)
}

fn resume_stock(disks: &[Disk; 2], original: &[Gpt; 2]) -> Result<bool> {
    let next = raphael_gpt::plan_stock(original)?;
    let files = [disks[0].open(false)?, disks[1].open(false)?];
    match raphael_gpt::transaction_state([&files[0], &files[1]], original, &next)? {
        TransactionState::Target => {
            wait_for_kernel(|| verify_kernel(disks, &next, Profile { system: false, cust: false }))?;
            raphael_layout::initialize(false, true, |_| {})?;
            Ok(false)
        }
        TransactionState::Original => Ok(false),
        TransactionState::Interrupted => {
            for index in [0, 1] {
                original[index].write_from(&disks[index].open(true)?, &next[index])?;
            }
            skyward_sys::power(Power::Recovery)?;
            Ok(true)
        }
    }
}

fn resume_static_switch(disks: &[Disk; 2], journal: &Journal) -> Result<bool> {
    let next = raphael_gpt::plan_static_switch(&journal.original)?.context("missing saved Raphael userdata type change")?;
    let files = [disks[0].open(false)?, disks[1].open(false)?];
    // This transaction never writes the OS LUN; require it to be intact before doing any further work.
    ensure!(Gpt::read(&files[1], disks[1].sector, disks[1].bytes)?.same(&journal.original[1]), "Raphael OS GPT changed during the static switch");
    match raphael_gpt::transaction_state([&files[0], &files[1]], &journal.original, &next)? {
        TransactionState::Target => {
            wait_for_kernel(|| verify_static_kernel(disks, &next))?;
            skyward_sys::kmsg("Raphael GPT: verified OEM userdata type; initializing static layout")?;
            raphael_layout::initialize(false, journal.reset_cust, |_| {})?;
            Ok(false)
        }
        TransactionState::Original => {
            wait_for_kernel(|| verify_static_kernel(disks, &journal.original))?;
            skyward_sys::kmsg("Raphael GPT: static switch not committed; original GPT verified")?;
            Ok(false)
        }
        TransactionState::Interrupted => {
            journal.original[0].write(&disks[0].open(true)?)?;
            skyward_sys::kmsg("Raphael GPT: interrupted static switch; restored original Data GPT")?;
            skyward_sys::power(Power::Recovery)?;
            Ok(true)
        }
    }
}
