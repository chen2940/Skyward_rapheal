#[cfg(any(target_os = "android", test))]
use anyhow::Context;
use anyhow::{Result, ensure};
use skyward_block::fstab;
#[cfg(target_os = "android")]
use skyward_block::{devnum, mount};
#[cfg(target_os = "android")]
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
#[cfg(target_os = "android")]
use std::path::PathBuf;

const LEGACY_BY_NAME: &str = "/dev/block/bootdevice/by-name";
#[cfg(target_os = "android")]
const RECOVERY_FSTAB: &str = "/system/etc/recovery.fstab";
#[cfg(target_os = "android")]
const RAPHAEL_STOCK_FSTAB: &str = "/skyward/raphael-stock.fstab";
const BLOCKED: [&str; 5] = ["super", "system_a", "system_b", "boot_a", "boot_b"];
const REQUIRED: [&str; 5] = ["boot", "recovery", "system", "vendor", "cache"];
const OPTIONS: [&str; 4] = ["ro", "noload", "nodev", "nosuid"];
#[cfg(any(target_os = "android", test))]
const EROFS_OPTIONS: [&str; 3] = ["ro", "nodev", "nosuid"];
#[cfg(any(target_os = "android", test))]
const F2FS_OPTIONS: [&str; 4] = ["ro", "norecovery", "nodev", "nosuid"];

pub(crate) fn rom_allows_power(waiting: bool, target: skyward_sys::Power) -> bool {
    !waiting || target != skyward_sys::Power::System
}

#[derive(Debug, PartialEq, Eq)]
pub struct Partition {
    pub name: &'static str,
    pub point: &'static str,
    pub pinned: bool,
}

const MOUNTS: [(&str, &str, &str, bool); 4] = [
    ("system", "/", "/system_root", false),
    ("vendor", "/vendor", "/vendor", true),
    ("cache", "/cache", "/cache", false),
    ("cust", "/cust", "/cust", false),
];

#[cfg(target_os = "android")]
pub fn enabled(cfg: &skyward_config::DeviceConfig) -> bool {
    cfg.standalone_vendor
}

fn from_fstab(text: &str) -> Result<Vec<Partition>> {
    let entries = fstab::entries(text);
    let mut partitions = Vec::new();
    for (name, stock_point, point, pinned) in MOUNTS {
        let mut found = entries.iter().filter(|entry| entry.mount_point == stock_point);
        let Some(entry) = found.next() else {
            ensure!(name == "cust", "the stock recovery fstab does not name {stock_point}");
            continue;
        };
        ensure!(found.next().is_none(), "more than one stock mount entry for {stock_point}");
        let source = Path::new(&entry.device);
        ensure!([skyward_block::BY_NAME, LEGACY_BY_NAME].iter().any(|dir| source == Path::new(dir).join(name)),
            "{stock_point} is not backed by the unslotted {name} block device");
        ensure!(entry.filesystem == "ext4" && !entry.extras.iter().any(|flag| matches!(flag.as_str(), "logical" | "slotselect" | "slotselect_other")),
            "{stock_point} is not a stock ext4 mount");
        partitions.push(Partition { name, point, pinned });
    }
    Ok(partitions)
}

#[cfg(target_os = "android")]
pub fn partitions(raphael: bool) -> Result<Vec<Partition>> {
    check_layout(raphael)?;
    let path = if raphael && Path::new(RAPHAEL_STOCK_FSTAB).try_exists()? { RAPHAEL_STOCK_FSTAB } else { RECOVERY_FSTAB };
    let table = fs::read_to_string(path).with_context(|| format!("read {path}"))?;
    let mut partitions = from_fstab(&table)?;
    if !present("cust")? {
        partitions.retain(|part| part.name != "cust");
    }
    Ok(partitions)
}

#[cfg(target_os = "android")]
fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("look for {}", path.display())),
    }
}

fn names_are_static(slot: Option<&str>, parked_groups: bool, mut present: impl FnMut(&str) -> Result<bool>) -> Result<()> {
    ensure!(slot.is_none(), "read-only static partition management does not accept a boot slot");
    for name in BLOCKED {
        if parked_groups && matches!(name, "system_a" | "system_b") {
            continue;
        }
        ensure!(!present(name)?, "{name} indicates a different partition layout");
    }
    for name in REQUIRED {
        ensure!(present(name)?, "the original layout requires the {name} partition");
    }
    Ok(())
}

#[cfg(target_os = "android")]
pub(crate) fn check_raphael_names() -> Result<()> {
    let slot = skyward_block::slot_suffix()?;
    let parked_groups = slot.is_none() && (present("system_a")? || present("system_b")?)
        && crate::raphael_resize::multi_system::verified_layout()?;
    names_are_static(slot.as_deref(), parked_groups, present)
}

#[cfg(target_os = "android")]
pub(crate) fn present(name: &str) -> Result<bool> {
    Ok(exists(&Path::new(skyward_block::BY_NAME).join(name))? || exists(&Path::new(LEGACY_BY_NAME).join(name))?)
}

#[cfg(target_os = "android")]
pub fn device(name: &str) -> Result<PathBuf> {
    let mut found = None;
    for dir in [skyward_block::BY_NAME, LEGACY_BY_NAME] {
        let path = Path::new(dir).join(name);
        if exists(&path)? {
            let number = devnum(&path)?;
            if let Some((_, other)) = &found {
                ensure!(number == *other, "the device links disagree on {name}");
            } else {
                found = Some((path, number));
            }
        }
    }
    found.map(|(path, _)| path).with_context(|| format!("no block device for {name}"))
}

fn direct_ext4(mut input: impl Read + Seek) -> Result<bool> {
    let mut magic = [0; 4];
    input.seek(SeekFrom::Start(1024 + 56))?;
    input.read_exact(&mut magic[..2])?;
    if magic[..2] != [0x53, 0xef] {
        return Ok(false);
    }
    Ok(!has_lp_geometry(input)?)
}

pub(crate) fn has_lp_geometry(mut input: impl Read + Seek) -> Result<bool> {
    let mut magic = [0; 4];
    for geometry in [4096, 8192] {
        input.seek(SeekFrom::Start(geometry))?;
        input.read_exact(&mut magic)?;
        if u32::from_le_bytes(magic) == 0x616c_4467 {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn allows_physical_filesystem(raphael: bool, name: &str, filesystem: &str) -> bool {
    filesystem == "ext4" || raphael && match filesystem {
        "erofs" => matches!(name, "system" | "vendor" | "cust" | "odm") || crate::raphael_parts::extra_filesystem(name),
        "f2fs" => matches!(name, "system" | "vendor" | "cust" | "odm" | "cache") || crate::raphael_parts::extra_filesystem(name),
        _ => false,
    }
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn physical_filesystem(name: &str, mut input: impl Read + Seek) -> Result<Option<(&'static str, u64)>> {
    ensure!(!has_lp_geometry(&mut input)?, "physical {name} holds dynamic partition metadata; refusing a direct mount");
    let mut sb = [0; 3072];
    input.seek(SeekFrom::Start(1024))?;
    input.read_exact(&mut sb)?;
    skyward_block::probe::android_filesystem(&sb).with_context(|| format!("probe the filesystem on {name}"))
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn physical_mount(raphael: bool, name: &str, input: impl Read + Seek, capacity: u64) -> Result<(&'static str, &'static [&'static str])> {
    let (filesystem, bytes) = physical_filesystem(name, input)?
        .ok_or_else(|| anyhow::anyhow!("{name} has no supported filesystem to mount"))?;
    ensure!(allows_physical_filesystem(raphael, name, filesystem), "{filesystem} is not supported for static {name}");
    ensure!(bytes <= capacity, "{name} {filesystem} needs {bytes} bytes but the partition only has {capacity}; install a matching ROM image");
    Ok((filesystem, match filesystem { "erofs" => &EROFS_OPTIONS, "f2fs" => &F2FS_OPTIONS, _ => &OPTIONS }))
}

#[cfg(target_os = "android")]
fn direct_raphael_rom(name: &str, input: impl Read + Seek, capacity: u64) -> Result<bool> {
    Ok(physical_filesystem(name, input)?.is_some_and(|(filesystem, bytes)| {
        allows_physical_filesystem(true, name, filesystem) && bytes <= capacity
    }))
}

#[cfg(any(test, target_os = "android"))]
fn detect_raphael_layout(
    lp_signature: bool, probe_lp: impl FnOnce() -> Result<()>, probe_stock: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    if lp_signature {
        probe_lp()?;
        return Ok(true);
    }
    probe_stock()?;
    Ok(false)
}

#[cfg(any(test, target_os = "android"))]
fn standard_rom_available(
    vendor: impl FnOnce() -> Result<bool>,
    system: impl FnOnce() -> Result<bool>,
    legacy_system: impl FnOnce() -> Result<bool>,
) -> Result<bool> {
    Ok(vendor()? && (system()? || legacy_system()?))
}

#[cfg(target_os = "android")]
pub(crate) fn raphael_rom_devices() -> Result<([PathBuf; 2], [u64; 2])> {
    check_raphael_names()?;
    let system = crate::raphael_parts::device("system")?;
    let vendor = crate::raphael_parts::device("vendor")?;
    ensure!(devnum(&system)? != devnum(&vendor)?, "Raphael system and vendor lead to the same device");
    let capacities = [skyward_block::size_bytes(&system)?, skyward_block::size_bytes(&vendor)?];
    ensure!(capacities.iter().all(|&bytes| bytes > 8192), "Raphael ROM partition is too small to probe");
    Ok(([system, vendor], capacities))
}

#[cfg(any(test, target_os = "android"))]
pub(crate) fn logical_rom_filesystem(extents: &[skyward_lp::Extent], backing: &[std::fs::File]) -> Result<Option<&'static str>> {
    use skyward_lp::{Extent, SECTOR_SIZE};
    use std::os::unix::fs::FileExt;

    let mut prefix = [0; 4096];
    let mut remaining = prefix.as_mut_slice();
    for extent in extents {
        let count = extent.sectors().saturating_mul(SECTOR_SIZE).min(remaining.len() as u64) as usize;
        let (segment, rest) = remaining.split_at_mut(count);
        if let Extent::Linear { device, sector, .. } = *extent {
            let source = backing.get(device).ok_or_else(|| anyhow::anyhow!("invalid Raphael LP backing device"))?;
            let offset = sector.checked_mul(SECTOR_SIZE).ok_or_else(|| anyhow::anyhow!("Raphael LP extent offset overflow"))?;
            source.read_exact_at(segment, offset)?;
        }
        remaining = rest;
        if remaining.is_empty() {
            let capacity = extents.iter().try_fold(0u64, |sum, extent| sum.checked_add(extent.sectors()))
                .and_then(|sectors| sectors.checked_mul(SECTOR_SIZE)).context("Raphael logical partition size overflow")?;
            return Ok(skyward_block::probe::android_filesystem(prefix[1024..].try_into()?)?
                .filter(|&(_, bytes)| bytes <= capacity).map(|(filesystem, _)| filesystem));
        }
    }
    Ok(None)
}

#[cfg(any(test, target_os = "android"))]
fn missing_dynamic_filesystem(metadata: &skyward_lp::Metadata, backing: &[std::fs::File]) -> Result<Option<&'static str>> {
    for name in ["system", "vendor"] {
        let Some(partition) = metadata.partition(name) else { return Ok(Some(name)) };
        if logical_rom_filesystem(&partition.extents, backing)?.is_none() {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

#[cfg(target_os = "android")]
pub fn select_raphael_layout(mut cfg: skyward_config::DeviceConfig) -> Result<skyward_config::DeviceConfig> {
    if !cfg.raphael_dual_layout {
        return Ok(cfg);
    }
    let (retrofit, waiting) = match probe_raphael_layout_for_recovery(standalone_wlan(&cfg)) {
        Ok(layout) => layout,
        Err(error) if cfg.device.codename == "raphael" && crate::raphael_resize::stock_restore_available().unwrap_or(false) => {
            skyward_sys::kmsg(&format!("Raphael ROM probe failed; stock GPT restoration is available: {error:#}"))?;
            (false, true)
        }
        Err(error) => return Err(error),
    };
    cfg.raphael_retrofit = retrofit;
    cfg.standalone_vendor = !retrofit;
    cfg.raphael_waiting_for_rom = waiting;
    skyward_sys::kmsg(if retrofit { "Raphael layout: dynamic" } else { "Raphael layout: standard" })?;
    Ok(cfg)
}

#[cfg(all(target_os = "android", test))]
pub(crate) fn probe_raphael_layout() -> Result<(bool, bool)> {
    probe_raphael_layout_for_recovery(false)
}

#[cfg(target_os = "android")]
fn standalone_wlan(cfg: &skyward_config::DeviceConfig) -> bool {
    cfg.wlan.as_ref().is_some_and(|wlan| wlan.raphael_standalone_radio)
}

#[cfg(target_os = "android")]
pub(crate) fn probe_raphael_layout_for_recovery(allow_unavailable_rom: bool) -> Result<(bool, bool)> {
    let ([system, vendor], capacities) = raphael_rom_devices()?;
    let mut input = File::open(&system)?;
    let lp_signature = has_lp_geometry(&mut input)?;
    let staged_standard = crate::raphael_layout::standard_waiting(&input)?;
    let mut staged_dynamic = false;
    let mut incomplete_dynamic = false;
    let mut incomplete_standard = false;
    let retrofit = detect_raphael_layout(lp_signature, || {
        let metadata = skyward_lp::read_from(&input, 0).context("read dynamic Raphael layout")?;
        if skyward_lp::raphael::is_empty_layout(&metadata, capacities) {
            crate::raphael_layout::verify_pending_dynamic(&input, capacities)
                .or_else(|_| skyward_lp::verify_copies(&input, &metadata))?;
            staged_dynamic = true;
        } else if metadata.partitions.is_empty() && crate::retrofit::is_pending_cust_pool(&metadata)? {
            staged_dynamic = true;
        } else {
            let backing = crate::retrofit::installed_backings(&metadata)?.into_iter()
                .map(|(path, _)| File::open(path)).collect::<std::io::Result<Vec<_>>>()?;
            if let Some(name) = missing_dynamic_filesystem(&metadata, &backing)
                .context("probe the logical Raphael ROM filesystems")?
            {
                skyward_sys::kmsg(&format!("Raphael dynamic ROM still pending: logical {name} has no filesystem signature"))?;
                incomplete_dynamic = true;
            }
        }
        Ok(())
    }, || {
        if staged_standard {
            return Ok(());
        }
        let available = standard_rom_available(
            || direct_raphael_rom("vendor", File::open(&vendor)?, capacities[1]),
            || direct_raphael_rom("system", &input, capacities[0]),
            || old_system_needed(&system),
        );
        if allow_unavailable_rom {
            incomplete_standard = !matches!(available, Ok(true));
            if incomplete_standard {
                match available {
                    Ok(false) => skyward_sys::kmsg("Raphael standard ROM unavailable; keeping independent recovery services available")?,
                    Err(error) => skyward_sys::kmsg(&format!("Raphael standard ROM probe failed; keeping independent recovery services available: {error:#}"))?,
                    Ok(true) => (),
                }
            }
            return Ok(());
        }
        ensure!(available?, "unrecognized standard Raphael system or vendor filesystem");
        Ok(())
    })?;
    let waiting = staged_standard || staged_dynamic;
    if waiting {
        crate::raphael_layout::verify_pending_vendor(&File::open(&vendor)?)?;
    }
    Ok((retrofit, waiting || incomplete_dynamic || incomplete_standard))
}

#[cfg(target_os = "android")]
pub fn rom_ready(cfg: &skyward_config::DeviceConfig) -> Result<bool> {
    if !cfg.raphael_waiting_for_rom && !cfg.raphael_retrofit {
        return Ok(true);
    }
    let (retrofit, waiting) = probe_raphael_layout_for_recovery(standalone_wlan(cfg))?;
    ensure!(retrofit == cfg.raphael_retrofit, "the installed ROM changed the Raphael layout");
    Ok(!waiting)
}

#[cfg(target_os = "android")]
fn static_devices(raphael: bool) -> Result<Vec<(&'static str, PathBuf)>> {
    if raphael {
        check_raphael_names()?;
    } else {
        names_are_static(skyward_block::slot_suffix()?.as_deref(), false, present)?;
    }
    let mut seen = Vec::new();
    let mut devices = Vec::new();
    let cust = present("cust")?.then_some("cust");
    for name in REQUIRED.into_iter().chain(cust) {
        let path = device(name)?;
        let number = devnum(&path)?;
        ensure!(!seen.contains(&number), "two stock partition names reach the same device: {name}");
        seen.push(number);
        devices.push((name, path));
    }
    Ok(devices)
}

#[cfg(target_os = "android")]
fn check_layout(raphael: bool) -> Result<()> {
    for (name, path) in static_devices(raphael)? {
        if matches!(name, "system" | "vendor") {
            let direct = if raphael {
                direct_raphael_rom(name, File::open(&path)?, skyward_block::size_bytes(&path)?)?
            } else {
                direct_ext4(File::open(&path)?)?
            };
            let expanded = name == "system" && raphael && crate::raphael_keys::is_expanded_layout()?;
            ensure!(direct || expanded, "{name} does not contain a supported direct filesystem; retrofit is not supported");
        }
    }
    Ok(())
}

#[cfg(target_os = "android")]
pub fn check_raphael_static_install() -> Result<[u64; 2]> {
    ensure!(!crate::raphael_resize::multi_system::layout_present()?, "install through the Multi-Android page");
    let ([system, vendor], capacities) = raphael_rom_devices()?;
    ensure!(!has_lp_geometry(&File::open(&system)?)?, "physical system still holds Raphael LP metadata; switch to the static layout first");
    ensure!(!has_lp_geometry(&File::open(&vendor)?)?, "physical vendor holds LP metadata");
    static_devices(true)?;
    ensure!(crate::raphael_keys::old_userdata_targets()?.is_none(), "a static ROM would overwrite the original userdata span");
    Ok(capacities)
}

#[cfg(target_os = "android")]
pub fn release_for_install() -> Result<()> {
    check_raphael_static_install()?;
    release_rom_mounts(None, true)
}

#[cfg(target_os = "android")]
pub fn release_for_multi_android() -> Result<()> {
    check_raphael_names()?;
    ensure!(crate::raphael_keys::old_userdata_targets()?.is_none(), "original userdata span is still active");
    release_rom_mounts(None, true)
}

#[cfg(target_os = "android")]
pub fn release_script_mounts(source: Option<&Path>) -> Result<()> {
    release_rom_mounts(source, false)
}

#[cfg(target_os = "android")]
fn release_rom_mounts(source: Option<&Path>, whole_rom: bool) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let source_device = source.map(|path| fs::metadata(path).map(|info| {
        let device = info.dev() as libc::dev_t;
        (libc::major(device) as u32, libc::minor(device) as u32)
    })).transpose().context("locate the install script's ZIP filesystem")?;
    let mut devices = Vec::new();
    for (name, expected) in [("system", "/system_root"), ("vendor", "/vendor"), ("cust", "/cust")] {
        if !present(name)? {
            continue;
        }
        let path = device(name)?;
        let number = devnum(&path)?;
        let point = Path::new(expected);
        let visible = mount::visible(point)?;
        let old = if name == "system" && let Some(visible) = &visible { old_system_loop(visible)? } else { None };
        let points = mount::points_of(number)?;
        ensure!(points.len() <= 1 && points.iter().all(|at| at == point), "{name} is mounted outside {expected}");
        if let Some(visible) = &visible {
            ensure!((visible.device == number || old.is_some()) && visible.root == Path::new("/"), "unexpected mount at {expected}");
            ensure!(source_device != Some(visible.device), "{name} contains the install ZIP; move it to Data or USB storage first");
        }
        if let Some(old) = &old {
            ensure!(mount::points_of(devnum(old)?)? == [point], "old system is mounted outside {expected}");
        }
        devices.push((path, point, visible.is_some(), old));
    }
    let points: Vec<_> = devices.iter().filter_map(|(_, point, mounted, _)| mounted.then_some(*point)).collect();
    if points.is_empty() && !whole_rom {
        return Ok(());
    }
    let modem = crate::raphael_unmount::prepare_rom(&points)?;
    for (_, point, mounted, old) in &devices {
        if *mounted {
            crate::raphael_unmount::unmount(point)?;
            if let Some(old) = old {
                detach_old_system(old)?;
            }
        }
    }
    use std::os::unix::fs::OpenOptionsExt;
    for path in devices.iter().filter(|(_, _, mounted, _)| whole_rom || *mounted)
        .map(|(path, _, _, _)| path).chain(modem.iter()) {
        fs::OpenOptions::new().read(true).custom_flags(libc::O_EXCL).open(path)
            .with_context(|| format!("{} is still in use; do not run the static installer", path.display()))?;
    }
    Ok(())
}

/// The MIUI static groups offered for whole-partition backup. Cache, userdata
/// and device security partitions are outside this list.
#[cfg(any(target_os = "android", test))]
pub(crate) fn backup_names(boot: bool, system: bool, efs: bool) -> Vec<(skyward_backup::Part, &'static str)> {
    use skyward_backup::Part;
    [
        (boot, Part::Boot, skyward_backup::RAPHAEL_BOOT),
        (system, Part::System, skyward_backup::RAPHAEL_SYSTEM),
        (efs, Part::Efs, skyward_backup::RAPHAEL_EFS),
    ]
    .into_iter()
    .filter(|(selected, _, _)| *selected)
    .flat_map(|(_, part, names)| names.iter().map(move |&name| (part, name)))
    .collect()
}

#[cfg(target_os = "android")]
pub fn backup_devices(raphael: bool, boot: bool, system: bool, efs: bool) -> Result<Vec<(skyward_backup::Part, &'static str, PathBuf)>> {
    if raphael && crate::raphael_layout::standard_waiting(&File::open(device("system")?)?)? {
        ensure!(!system, "install a standard Raphael ROM before backing up system and vendor");
        check_raphael_names()?;
    } else {
        partitions(raphael)?;
    }
    if system && raphael && crate::raphael_keys::old_userdata_targets()?.is_some() {
        anyhow::bail!("the system partition contains the beginning of old userdata and cannot be backed up as a system image");
    }
    physical_backup_devices(boot, system, efs)
}

#[cfg(target_os = "android")]
pub(crate) fn physical_backup_devices(boot: bool, system: bool, efs: bool) -> Result<Vec<(skyward_backup::Part, &'static str, PathBuf)>> {
    let mut seen = std::collections::BTreeSet::new();
    backup_names(boot, system, efs)
        .into_iter()
        .map(|(part, name)| {
            let path = device(name)?;
            let number = devnum(&path)?;
            ensure!(seen.insert(number), "two backup partitions reach the same block device: {name}");
            for point in mount::points_of(number)? {
                ensure!(mount::visible(&point)?.is_some_and(|m| m.device == number && m.read_only),
                    "{name} has a writable or obscured mount at {}", point.display());
            }
            Ok((part, name, path))
        })
        .collect()
}

#[cfg(target_os = "android")]
pub fn install_mounts() -> Result<skyward_install::RaphaelInstallMounts> {
    let mut mounts = skyward_install::RaphaelInstallMounts::default();
    for (name, point) in crate::retrofit::ROM_MOUNT_POINTS {
        if !present(name)? { continue; }
        let device = device(name)?.canonicalize()?;
        let Some((filesystem, bytes)) = physical_filesystem(name, File::open(&device)?)? else { continue };
        if !allows_physical_filesystem(true, name, filesystem) || bytes > skyward_block::size_bytes(&device)? { continue; }
        mounts.entries.push(skyward_install::RaphaelInstallMount { point, device, filesystem: filesystem.into() });
    }
    Ok(mounts)
}

#[cfg(target_os = "android")]
pub fn change(raphael: bool, name: &str, mounting: bool) -> Result<()> {
    let part = partitions(raphael)?.into_iter().find(|part| part.name == name).context("this partition is not managed by the read-only mount page")?;
    let device = device(name)?;
    let number = devnum(&device)?;
    let at = Path::new(part.point);
    let parent = at.parent().expect("a mount point is under the root");
    ensure!(fs::canonicalize(parent)? == parent, "{} is not a direct path", parent.display());
    if mounting && !exists(at)? {
        fs::create_dir(at).with_context(|| format!("make {}", at.display()))?;
    }
    ensure!(fs::canonicalize(at)? == at && at.is_dir(), "{} is not a direct directory", at.display());
    let visible = mount::visible(at)?;
    if mounting {
        ensure!(visible.is_none(), "{} is already mounted", at.display());
        ensure!(mount::points_of(number)?.is_empty(), "{name} is already mounted elsewhere");
        if raphael && name == "system" && old_system_needed(&device)? {
            mount_old_system(at, &OPTIONS.map(str::to_string))
        } else {
            let (filesystem, options) = physical_mount(raphael, name, File::open(&device)?, skyward_block::size_bytes(&device)?)
                .with_context(|| format!("check the filesystem on {name}"))?;
            let options = options.iter().map(|option| option.to_string()).collect::<Vec<_>>();
            mount::mount(&device, at, filesystem, &options).with_context(|| format!("mount {name} as read-only {filesystem}"))
        }
    } else {
        ensure!(!part.pinned, "{name} is reserved for recovery and cannot be unmounted here");
        let visible = visible.context("the partition is not mounted here")?;
        let old = if raphael && name == "system" { old_system_loop(&visible)? } else { None };
        ensure!((visible.device == number || old.is_some()) && allows_physical_filesystem(raphael, name, &visible.filesystem)
            && visible.read_only && visible.root == Path::new("/"),
            "{} is not a supported read-only mount of the complete partition", at.display());
        mount::umount(at)?;
        if let Some(loop_device) = old {
            detach_old_system(&loop_device)?;
        }
        Ok(())
    }
}

/// The relocated filesystem is only used while there is no mountable system
/// image at the current GPT location.
#[cfg(target_os = "android")]
pub fn old_system_needed(system: &Path) -> Result<bool> {
    let capacity = skyward_block::size_bytes(system)?;
    Ok(!direct_raphael_rom("system", File::open(system)?, capacity)?
        && crate::raphael_keys::resized_system_available()?)
}

#[cfg(target_os = "android")]
fn mount_old_system(at: &Path, options: &[String]) -> Result<()> {
    use crate::raphael_keys::{OLD_SYSTEM_LENGTH, OLD_SYSTEM_OFFSET, OLD_SYSTEM_VENDOR};
    let output = std::process::Command::new("/system/bin/losetup")
        .args(["-r", "-s", "-f", "-o", &OLD_SYSTEM_OFFSET.to_string(), "-S", &OLD_SYSTEM_LENGTH.to_string(), OLD_SYSTEM_VENDOR])
        .output().context("attach the relocated MIUI system")?;
    ensure!(output.status.success(), "attach the relocated MIUI system: {}", String::from_utf8_lossy(&output.stderr).trim());
    let loop_device = PathBuf::from(std::str::from_utf8(&output.stdout)?.trim());
    let mounted = (|| -> Result<()> {
        mount::mount(&loop_device, at, "ext4", options)?;
        let validated = (|| -> Result<()> {
            fn property(file: &Path, name: &str) -> Result<String> {
                let props = fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
                props.lines().find_map(|line| line.split_once('=').filter(|(key, _)| *key == name))
                    .map(|(_, value)| value.to_owned()).with_context(|| format!("{} has no {name}", file.display()))
            }
            let vendor = property(Path::new("/vendor/build.prop"), "ro.vendor.build.fingerprint")?;
            let system = property(&at.join("system/build.prop"), "ro.system.build.fingerprint")?;
            ensure!(vendor.starts_with("Xiaomi/raphael/raphael:11/") && vendor == system,
                "the relocated system is not the MIUI Android 11 build matching vendor");
            Ok(())
        })();
        if let Err(error) = validated {
            mount::umount(at).with_context(|| format!("{error:#}"))?;
            return Err(error);
        }
        Ok(())
    })();
    if let Err(error) = mounted {
        if let Err(cleanup) = detach_old_system(&loop_device) {
            return Err(error).context(format!("detach the relocated system: {cleanup:#}"));
        }
        return Err(error);
    }
    Ok(())
}

/// Recognize only a read-only loop view of the validated slice, so the mount
/// page can release it without ever detaching an unrelated loop device.
#[cfg(target_os = "android")]
pub fn old_system_loop(visible: &mount::Visible) -> Result<Option<PathBuf>> {
    use crate::raphael_keys::{OLD_SYSTEM_LENGTH, OLD_SYSTEM_OFFSET, OLD_SYSTEM_VENDOR};
    if !visible.read_only || visible.filesystem != "ext4" || visible.root != Path::new("/") {
        return Ok(None);
    }
    if skyward_block::loopdev::matches_read_only_slice(visible.device, Path::new(OLD_SYSTEM_VENDOR), OLD_SYSTEM_OFFSET, OLD_SYSTEM_LENGTH)? {
        let (major, minor) = visible.device;
        let sys = PathBuf::from(format!("/sys/dev/block/{major}:{minor}"));
        let uevent = fs::read_to_string(sys.join("uevent"))?;
        let name = uevent.lines().find_map(|line| line.strip_prefix("DEVNAME="))
            .context("the old-system loop has no device name")?;
        ensure!(name.strip_prefix("loop").is_some_and(|n| n.parse::<u32>().is_ok()), "unexpected loop device name {name}");
        let loop_device = Path::new("/dev/block").join(name);
        ensure!(devnum(&loop_device)? == visible.device, "unexpected loop device number");
        return Ok(Some(loop_device));
    }
    Ok(None)
}

#[cfg(target_os = "android")]
fn detach_old_system(device: &Path) -> Result<()> {
    let output = std::process::Command::new("/system/bin/losetup").arg("-d").arg(device)
        .output().with_context(|| format!("detach {}", device.display()))?;
    ensure!(output.status.success(), "detach {}: {}", device.display(), String::from_utf8_lossy(&output.stderr).trim());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_rom_filesystem_can_fit_a_nonstandard_capacity() -> Result<()> {
        let mut image = vec![0; 12288];
        let sb = &mut image[1024..2048];
        sb[4..8].copy_from_slice(&(5u32 << 20).to_le_bytes());
        sb[56..58].copy_from_slice(&[0x53, 0xef]);
        assert!(physical_mount(true, "system", std::io::Cursor::new(&image), 5376 << 20).is_ok());
        assert!(physical_mount(true, "system", std::io::Cursor::new(&image), (5 << 30) - 512).is_err());
        Ok(())
    }

    #[test]
    fn waiting_for_rom_blocks_only_system_reboot() {
        use skyward_sys::Power;

        assert!(!rom_allows_power(true, Power::System));
        assert!(rom_allows_power(false, Power::System));
        for target in [Power::Recovery, Power::Fastboot, Power::Bootloader, Power::Edl, Power::Off] {
            assert!(rom_allows_power(true, target), "{target:?}");
        }
    }

    #[test]
    fn allocated_dynamic_partitions_do_not_make_a_rom_ready() -> Result<()> {
        use skyward_lp::{Extent, Partition, SECTOR_SIZE, raphael};
        use std::os::unix::fs::FileExt;

        let system = tempfile::tempfile()?;
        let vendor = tempfile::tempfile()?;
        system.write_all_at(&raphael::bootstrap(raphael::LEGACY_CAPACITIES)?, 0)?;
        vendor.set_len(1024 * 1024)?;
        let mut metadata = skyward_lp::read_from(&system, 0)?;
        metadata.partitions = vec![
            Partition { name: "system".into(), attributes: 0, group: 0, extents: vec![
                Extent::Zero { sectors: 2 }, Extent::Linear { sectors: 1, device: 1, sector: 32 },
                Extent::Linear { sectors: 29, device: 0, sector: 2048 },
            ] },
            Partition { name: "vendor".into(), attributes: 0, group: 0, extents: vec![
                Extent::Linear { sectors: 8, device: 1, sector: 48 },
            ] },
        ];
        system.set_len(2 * 1024 * 1024)?;
        let backing = [system, vendor];
        assert_eq!(missing_dynamic_filesystem(&metadata, &backing)?, Some("system"));
        let mut sb = [0; 512];
        sb[..4].copy_from_slice(&[0xe2, 0xe1, 0xf5, 0xe0]);
        sb[0x0c] = 12;
        sb[0x24..0x28].copy_from_slice(&5u32.to_le_bytes());
        backing[1].write_all_at(&sb, 32 * SECTOR_SIZE)?;
        assert_eq!(missing_dynamic_filesystem(&metadata, &backing)?, Some("system"));
        sb[0x24..0x28].copy_from_slice(&4u32.to_le_bytes());
        backing[1].write_all_at(&sb, 32 * SECTOR_SIZE)?;
        assert_eq!(logical_rom_filesystem(&metadata.partitions[0].extents, &backing)?, Some("erofs"));
        assert_eq!(missing_dynamic_filesystem(&metadata, &backing)?, Some("vendor"));
        backing[1].write_all_at(&[0x53, 0xef], 48 * SECTOR_SIZE + 1080)?;
        backing[1].write_all_at(&4u32.to_le_bytes(), 48 * SECTOR_SIZE + 1028)?;
        assert_eq!(missing_dynamic_filesystem(&metadata, &backing)?, None);
        sb.fill(0);
        sb[..4].copy_from_slice(&[0x10, 0x20, 0xf5, 0xf2]);
        sb[0x10..0x14].copy_from_slice(&12u32.to_le_bytes());
        sb[0x24..0x2c].copy_from_slice(&4u64.to_le_bytes());
        backing[1].write_all_at(&sb, 32 * SECTOR_SIZE)?;
        assert_eq!(logical_rom_filesystem(&metadata.partitions[0].extents, &backing)?, Some("f2fs"));
        Ok(())
    }

    #[test]
    fn three_backing_layout_probes_filesystems_in_lp_source_order() -> Result<()> {
        use skyward_lp::{Extent, Partition, SECTOR_SIZE, raphael};
        use std::os::unix::fs::FileExt;

        let backing = [tempfile::tempfile()?, tempfile::tempfile()?, tempfile::tempfile()?];
        for file in &backing {
            file.set_len(2 * 1024 * 1024)?;
        }
        backing[0].write_all_at(&raphael::bootstrap(raphael::LEGACY_CAPACITIES)?, 0)?;
        let mut metadata = skyward_lp::read_from(&backing[0], 0)?;
        let mut cust = metadata.block_devices[1].clone();
        cust.partition_name = "cust".into();
        cust.size = 1 << 30;
        metadata.block_devices.push(cust);
        metadata.partitions = [("system", 0), ("vendor", 1)].into_iter().map(|(name, device)| Partition {
            name: name.into(), attributes: 0, group: 0, extents: vec![Extent::Linear { sectors: 8, device, sector: 2048 }],
        }).collect();
        let [system, vendor] = raphael::LEGACY_CAPACITIES;
        let capacities = [system, vendor, 1 << 30];
        for file in &backing[..2] {
            file.write_all_at(&[0xe2, 0xe1, 0xf5, 0xe0], 2048 * SECTOR_SIZE + 1024)?;
            file.write_all_at(&[12], 2048 * SECTOR_SIZE + 1024 + 0x0c)?;
            file.write_all_at(&1u32.to_le_bytes(), 2048 * SECTOR_SIZE + 1024 + 0x24)?;
        }
        raphael::validate_installed(&metadata, &capacities)?;
        assert_eq!(missing_dynamic_filesystem(&metadata, &backing)?, None);

        metadata.partitions[1].extents[0] = Extent::Linear { sectors: 8, device: 2, sector: 2048 };
        raphael::validate_installed(&metadata, &capacities)?;
        assert_eq!(missing_dynamic_filesystem(&metadata, &backing)?, Some("vendor"));
        backing[2].write_all_at(&[0x53, 0xef], 2048 * SECTOR_SIZE + 1080)?;
        backing[2].write_all_at(&4u32.to_le_bytes(), 2048 * SECTOR_SIZE + 1028)?;
        assert_eq!(missing_dynamic_filesystem(&metadata, &backing)?, None);
        Ok(())
    }

    #[test]
    fn a_stock_backup_contains_only_the_selected_static_groups() {
        use skyward_backup::Part;
        assert_eq!(backup_names(true, false, false), vec![(Part::Boot, "boot"), (Part::Boot, "recovery"), (Part::Boot, "dtbo"), (Part::Boot, "vbmeta")]);
        assert_eq!(backup_names(false, true, false), vec![(Part::System, "system"), (Part::System, "vendor")]);
        assert_eq!(backup_names(false, false, true).len(), 5);
        assert!(backup_names(false, false, false).is_empty());
    }

    const STOCK: &str = "\
        /dev/block/bootdevice/by-name/system / ext4 ro,barrier=1 wait,avb\n\
        /dev/block/bootdevice/by-name/vendor /vendor ext4 ro,barrier=1 wait,avb\n\
        /dev/block/bootdevice/by-name/cache /cache ext4 rw wait,check\n\
        /dev/block/bootdevice/by-name/cust /cust ext4 ro wait,check\n\
        /dev/block/bootdevice/by-name/userdata /data ext4 rw wait,encryptable=footer\n\
        /dev/block/bootdevice/by-name/boot /boot emmc defaults defaults\n";

    #[test]
    fn recognizes_only_the_expected_unslotted_names() {
        let stock = |name: &str| Ok(REQUIRED.contains(&name));
        assert!(names_are_static(None, false, stock).is_ok());
        assert!(names_are_static(Some("_a"), false, stock).is_err());
        for unexpected in BLOCKED {
            let present = |name: &str| Ok(REQUIRED.contains(&name) || name == unexpected);
            assert!(names_are_static(None, false, present).is_err());
            assert_eq!(names_are_static(None, true, present).is_ok(), matches!(unexpected, "system_a" | "system_b"));
            assert!(names_are_static(Some("_b"), true, present).is_err());
        }
        for missing in REQUIRED {
            assert!(names_are_static(None, false, |name| Ok(REQUIRED.contains(&name) && name != missing)).is_err());
        }
    }

    #[test]
    fn direct_ext4_is_checked_at_its_superblock() {
        let mut image = [0; 12288];
        assert!(!direct_ext4(std::io::Cursor::new(image)).unwrap());
        assert!(!has_lp_geometry(std::io::Cursor::new(image)).unwrap());
        image[1080..1082].copy_from_slice(&[0x53, 0xef]);
        assert!(direct_ext4(std::io::Cursor::new(image)).unwrap());
        for geometry in [4096, 8192] {
            let mut mixed = image;
            mixed[geometry..geometry + 4].copy_from_slice(&0x616c_4467_u32.to_le_bytes());
            assert!(!direct_ext4(std::io::Cursor::new(mixed)).unwrap());
            mixed[1080..1082].fill(0);
            assert!(has_lp_geometry(std::io::Cursor::new(mixed)).unwrap());
        }
    }

    #[test]
    fn standard_raphael_erofs_mounts_only_on_supported_partitions_and_if_it_fits() {
        let mut image = [0; 12288];
        image[1024..1028].copy_from_slice(&[0xe2, 0xe1, 0xf5, 0xe0]);
        image[1024 + 0x0c] = 12;
        image[1024 + 0x24..1024 + 0x28].copy_from_slice(&250_124u32.to_le_bytes());
        let probe = |raphael, name, capacity| physical_mount(raphael, name, std::io::Cursor::new(&image), capacity);
        assert_eq!(probe(true, "cust", 1 << 30).unwrap(), ("erofs", EROFS_OPTIONS.as_slice()));
        assert!(probe(true, "cust", 250_124 * 4096 - 1).unwrap_err().to_string().contains("only has"));
        assert_eq!(probe(true, "vendor", 1 << 30).unwrap(), ("erofs", EROFS_OPTIONS.as_slice()));
        assert_eq!(probe(true, "system", 1 << 30).unwrap(), ("erofs", EROFS_OPTIONS.as_slice()));
        assert!(probe(true, "cache", 1 << 30).is_err());
        assert!(probe(false, "cust", 1 << 30).is_err());
        image[1024 + 0x50] = 8;
        image[1024 + 0x56] = 1;
        assert!(physical_mount(true, "cust", std::io::Cursor::new(image), 1 << 30).is_err());
    }

    #[test]
    fn direct_mount_rejects_blank_conflicting_or_dynamic_headers() {
        let mut image = [0; 12288];
        assert!(physical_mount(true, "cust", std::io::Cursor::new(image), 1 << 30).is_err());
        image[1080..1082].copy_from_slice(&[0x53, 0xef]);
        image[1028..1032].copy_from_slice(&20u32.to_le_bytes());
        assert_eq!(physical_mount(true, "cust", std::io::Cursor::new(image), 1 << 30).unwrap(), ("ext4", OPTIONS.as_slice()));
        assert!(physical_mount(true, "cache", std::io::Cursor::new(image), 19 * 1024).is_err());
        let mut mixed = image;
        mixed[1024..1028].copy_from_slice(&[0xe2, 0xe1, 0xf5, 0xe0]);
        mixed[1024 + 0x0c] = 12;
        mixed[1024 + 0x24] = 8;
        assert!(format!("{:#}", physical_mount(true, "cust", std::io::Cursor::new(mixed), 1 << 30).unwrap_err()).contains("conflicting"));
        for offset in [4096, 8192] {
            let mut lp = image;
            lp[offset..offset + 4].copy_from_slice(&0x616c_4467u32.to_le_bytes());
            assert!(physical_mount(true, "cust", std::io::Cursor::new(lp), 1 << 30).unwrap_err().to_string().contains("dynamic partition metadata"));
        }
    }

    #[test]
    fn direct_f2fs_mount_validates_size_and_disables_recovery() {
        let mut image = [0; 12288];
        image[1024..1028].copy_from_slice(&[0x10, 0x20, 0xf5, 0xf2]);
        image[1040..1044].copy_from_slice(&12u32.to_le_bytes());
        image[1060..1068].copy_from_slice(&4096u64.to_le_bytes());
        let probe = |raphael, name, capacity| physical_mount(raphael, name, std::io::Cursor::new(&image), capacity);
        for name in ["system", "vendor", "cust", "odm", "cache"] {
            assert_eq!(probe(true, name, 16 << 20).unwrap(), ("f2fs", F2FS_OPTIONS.as_slice()));
        }
        assert!(probe(false, "system", 16 << 20).is_err());
        assert!(probe(true, "persist", 16 << 20).is_err());
        assert!(probe(true, "vendor", (16 << 20) - 1).unwrap_err().to_string().contains("only has"));
        image[1024 + 2185] = b'/';
        assert!(physical_mount(true, "vendor", std::io::Cursor::new(image), 16 << 20).is_err());
    }

    #[test]
    fn dynamic_signatures_never_fall_back_to_standard() {
        assert!(detect_raphael_layout(true, || Ok(()), || panic!("must not probe stock")).unwrap());
        assert!(!detect_raphael_layout(false, || panic!("must not probe LP"), || Ok(())).unwrap());
        assert!(detect_raphael_layout(true, || anyhow::bail!("damaged LP"), || panic!("must not probe stock")).is_err());
        assert!(detect_raphael_layout(false, || panic!("must not probe LP"), || anyhow::bail!("unknown filesystem")).is_err());
    }

    #[test]
    fn standard_rom_absence_does_not_need_an_old_system() {
        assert!(!standard_rom_available(|| Ok(false), || panic!("no vendor"), || panic!("no vendor")).unwrap());
        assert!(!standard_rom_available(|| Ok(true), || Ok(false), || Ok(false)).unwrap());
        assert!(standard_rom_available(|| Ok(true), || Ok(true), || panic!("no legacy probe")).unwrap());
        assert!(standard_rom_available(|| Ok(true), || Ok(false), || Ok(true)).unwrap());
    }

    #[test]
    fn mount_policy_does_not_expose_data_or_replay_the_journal() {
        let partitions = from_fstab(STOCK).unwrap();
        let listed: Vec<_> = partitions.iter().map(|part| (part.name, part.point)).collect();
        assert_eq!(listed, [("system", "/system_root"), ("vendor", "/vendor"), ("cache", "/cache"), ("cust", "/cust")]);
        assert!(partitions.iter().any(|part| part.name == "vendor" && part.pinned));
        let (flags, own) = skyward_block::mount::split_options(&OPTIONS.map(str::to_string));
        assert_eq!(flags & 1, 1);
        assert_eq!(own, "noload");
    }

    #[test]
    fn mismatched_or_ambiguous_fstab_does_not_supply_a_mount_target() {
        for alternative in [
            STOCK.replace("by-name/system /", "by-name/system_a /"),
            STOCK.replace("wait,avb", "wait,logical"),
            STOCK.replace("/vendor ext4", "/vendor f2fs"),
            format!("{STOCK}{}\n", STOCK.lines().next().unwrap()),
        ] {
            assert!(from_fstab(&alternative).is_err());
        }
    }
}
