#[cfg(target_os = "android")]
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
const BLOCKED: [&str; 5] = ["super", "system_a", "system_b", "boot_a", "boot_b"];
const REQUIRED: [&str; 5] = ["boot", "recovery", "system", "vendor", "cache"];
const OPTIONS: [&str; 4] = ["ro", "noload", "nodev", "nosuid"];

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
    !cfg.device.ab && cfg.standalone_vendor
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
pub fn partitions() -> Result<Vec<Partition>> {
    check_layout()?;
    let table = fs::read_to_string(RECOVERY_FSTAB).with_context(|| format!("read {RECOVERY_FSTAB}"))?;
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

fn names_are_static(slot: Option<&str>, mut present: impl FnMut(&str) -> Result<bool>) -> Result<()> {
    ensure!(slot.is_none(), "read-only static partition management does not accept a boot slot");
    for name in BLOCKED {
        ensure!(!present(name)?, "{name} indicates a different partition layout");
    }
    for name in REQUIRED {
        ensure!(present(name)?, "the original layout requires the {name} partition");
    }
    Ok(())
}

#[cfg(target_os = "android")]
fn present(name: &str) -> Result<bool> {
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
    for geometry in [4096, 8192] {
        input.seek(SeekFrom::Start(geometry))?;
        input.read_exact(&mut magic)?;
        if u32::from_le_bytes(magic) == 0x616c_4467 {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(target_os = "android")]
fn check_layout() -> Result<()> {
    let slot = skyward_block::slot_suffix()?;
    names_are_static(slot.as_deref(), present)?;
    let mut seen = Vec::new();
    let cust = present("cust")?.then_some("cust");
    for name in REQUIRED.into_iter().chain(cust) {
        let path = device(name)?;
        let number = devnum(&path)?;
        ensure!(!seen.contains(&number), "two stock partition names reach the same device: {name}");
        seen.push(number);
        if matches!(name, "system" | "vendor") {
            ensure!(direct_ext4(File::open(&path)?)?, "{name} does not contain a direct ext4 filesystem; retrofit is not supported");
        }
    }
    Ok(())
}

/// The MIUI static groups offered for whole-partition backup. Cache, userdata
/// and device security partitions are outside this list.
#[cfg(any(target_os = "android", test))]
fn backup_names(boot: bool, system: bool, efs: bool) -> Vec<(skyward_backup::Part, &'static str)> {
    use skyward_backup::Part;
    [
        (boot, Part::Boot, &["boot", "recovery", "dtbo", "vbmeta"][..]),
        (system, Part::System, &["system", "vendor"][..]),
        (efs, Part::Efs, &["modemst1", "modemst2", "fsg", "fsc", "persist"][..]),
    ]
    .into_iter()
    .filter(|(selected, _, _)| *selected)
    .flat_map(|(_, part, names)| names.iter().map(move |&name| (part, name)))
    .collect()
}

#[cfg(target_os = "android")]
pub fn backup_devices(boot: bool, system: bool, efs: bool) -> Result<Vec<(skyward_backup::Part, &'static str, PathBuf)>> {
    partitions()?;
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
pub fn change(name: &str, mounting: bool) -> Result<()> {
    let part = partitions()?.into_iter().find(|part| part.name == name).context("this partition is not managed by the read-only mount page")?;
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
        let options = OPTIONS.map(str::to_string);
        mount::mount(&device, at, "ext4", &options)
    } else {
        ensure!(!part.pinned, "{name} is reserved for recovery and cannot be unmounted here");
        let visible = visible.context("the partition is not mounted here")?;
        ensure!(visible.device == number && visible.filesystem == "ext4" && visible.read_only && visible.root == Path::new("/"),
            "{} is not a read-only mount of the complete ext4 partition", at.display());
        mount::umount(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(names_are_static(None, stock).is_ok());
        assert!(names_are_static(Some("_a"), stock).is_err());
        for unexpected in BLOCKED {
            assert!(names_are_static(None, |name| Ok(REQUIRED.contains(&name) || name == unexpected)).is_err());
        }
        for missing in REQUIRED {
            assert!(names_are_static(None, |name| Ok(REQUIRED.contains(&name) && name != missing)).is_err());
        }
    }

    #[test]
    fn direct_ext4_is_checked_at_its_superblock() {
        let mut image = [0; 12288];
        assert!(!direct_ext4(std::io::Cursor::new(image)).unwrap());
        image[1080..1082].copy_from_slice(&[0x53, 0xef]);
        assert!(direct_ext4(std::io::Cursor::new(image)).unwrap());
        for geometry in [4096, 8192] {
            let mut mixed = image;
            mixed[geometry..geometry + 4].copy_from_slice(&0x616c_4467_u32.to_le_bytes());
            assert!(!direct_ext4(std::io::Cursor::new(mixed)).unwrap());
        }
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
