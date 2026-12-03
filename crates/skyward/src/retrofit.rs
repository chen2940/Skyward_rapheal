//! Recovery support for the community Raphael single-slot retrofit.
#[cfg(target_os = "android")]
use anyhow::{Context, Result, ensure};
#[cfg(target_os = "android")]
use skyward_lp::{Extent, Metadata};

#[cfg(target_os = "android")]
const POINTS: [(&str, &str); 5] = [
    ("system", "/system_root"),
    ("vendor", "/vendor"),
    ("product", "/product"),
    ("odm", "/odm"),
    ("system_ext", "/system_ext"),
];

#[cfg(target_os = "android")]
mod android {
    use super::*;
    use skyward_block::{devnum, dm, mount, size_bytes};
    use skyward_lp::raphael;
    use std::fs::{File, OpenOptions};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};

    struct Layout {
        metadata: Metadata,
        devices: [(u32, u32); 2],
    }

    fn layout() -> Result<Layout> {
        ensure!(skyward_block::slot_suffix()?.is_none(), "Raphael retrofit requires unslotted boot");
        for name in ["super", "boot_a", "boot_b", "system_a", "system_b"] {
            ensure!(!crate::standalone::present(name)?, "{name} indicates a different partition layout");
        }
        let system = crate::standalone::device("system")?;
        let vendor = crate::standalone::device("vendor")?;
        let devices = [devnum(&system)?, devnum(&vendor)?];
        ensure!(devices[0] != devices[1], "Raphael retrofit backing devices must be distinct");
        // liblp reserves two metadata slots on this layout. Only slot 0 holds the installed system.
        let metadata = skyward_lp::read(&system, 0).context("read Raphael retrofit LP metadata from physical system")?;
        let capacities = [size_bytes(&system)?, size_bytes(&vendor)?];
        if !raphael::is_empty_layout(&metadata, capacities) {
            raphael::validate(&metadata, capacities)?;
        }
        Ok(Layout { metadata, devices })
    }

    fn pinned(name: &str) -> bool {
        matches!(name, "vendor" | "odm")
    }

    fn mapping(name: &str) -> String {
        format!("skyward-retrofit-{name}")
    }

    // Only these ordinary physical filesystems are valid here. In particular
    // `system` and `vendor` are backing devices, not format targets.
    pub const PHYSICAL: [(&str, &str, &str); 3] = [
        ("data", "/data", "userdata"),
        ("metadata", "/metadata", "metadata"),
        ("cache", "/cache", "cache"),
    ];

    pub fn physical_entries(name: &str) -> Result<Vec<skyward_block::fstab::Entry>> {
        use skyward_block::fstab;
        let (_, point, partition) = PHYSICAL.iter().find(|(known, _, _)| *known == name)
            .context("unknown Raphael physical filesystem")?;
        let mut entries = fstab::read(point)?;
        if entries.is_empty() && name == "metadata" {
            // The reference recovery lists a physical ext4 metadata partition
            // even if this ROM's vendor fstab omits it.
            let table = std::fs::read_to_string("/system/etc/recovery.fstab").context("read the Raphael recovery fstab")?;
            entries.extend(fstab::entries(&table).into_iter()
                .filter(|entry| entry.mount_point == *point && entry.filesystem == "ext4"));
        }
        if !entries.is_empty() {
            let expected = devnum(&crate::standalone::device(partition)?)?;
            for entry in &entries {
                ensure!(devnum(Path::new(&fstab::device(entry)?))? == expected,
                    "fstab entry for {point} does not point to physical {partition}");
            }
        }
        Ok(entries)
    }

    pub fn rows() -> Result<Vec<skyward_ui::app::MountRow>> {
        let layout = layout()?;
        let holders = mount::holders()?;
        let mut rows = Vec::new();
        for (name, point) in POINTS {
            if !layout.metadata.partition(name).is_some_and(|part| !part.extents.is_empty()) {
                continue;
            }
            let shown = mount::visible(Path::new(point))?;
            let mut using = shown.as_ref().and_then(|visible| holders.get(&visible.device)).cloned().unwrap_or_default();
            if let Some(visible) = &shown
                && (pinned(name) || dm::status(&mapping(name))? != Some(visible.device) || !visible.read_only)
            {
                using.insert("recovery".into());
            }
            rows.push(skyward_ui::app::MountRow {
                base: name.into(), point: point.into(), mounted: shown.is_some(), holders: using.into_iter().collect(),
            });
        }
        for (name, point, _) in PHYSICAL {
            if physical_entries(name)?.is_empty() {
                continue;
            }
            let shown = mount::visible(Path::new(point))?;
            let mut using = shown.as_ref().and_then(|visible| holders.get(&visible.device)).cloned().unwrap_or_default();
            if shown.is_some() && name != "cache" {
                using.insert("recovery".into());
            }
            rows.push(skyward_ui::app::MountRow {
                base: name.into(), point: point.into(), mounted: shown.is_some(), holders: using.into_iter().collect(),
            });
        }
        Ok(rows)
    }

    pub fn filesystem_rows() -> Result<Vec<skyward_ui::app::FsRow>> {
        let layout = layout()?;
        let mut rows = Vec::new();
        for (name, point) in POINTS {
            let Some(partition) = layout.metadata.partition(name).filter(|part| !part.extents.is_empty()) else { continue };
            let filesystem = match mount::visible(Path::new(point))? {
                Some(visible) if visible.read_only && visible.root == Path::new("/")
                    && dm::status(&mapping(name))? == Some(visible.device) => Some(visible.filesystem),
                _ => None,
            };
            rows.push(skyward_ui::app::FsRow {
                name: name.into(), mount_point: point.into(), filesystem, size: partition.bytes(), others: Vec::new(), inspect_only: true,
            });
        }
        Ok(rows)
    }

    pub fn backup_devices(boot: bool, system: bool, efs: bool) -> Result<Vec<(skyward_backup::Part, &'static str, PathBuf)>> {
        layout()?;
        // Copy the two backing partitions in full, including the LP metadata.
        crate::standalone::physical_backup_devices(boot, system, efs)
    }

    pub fn release_for_install(firmware: Option<&str>) -> Result<()> {
        layout()?;
        let mount_ids = mount::mount_ids()?;
        let firmware = firmware.map(skyward_block::fstab::installed_partition).transpose()?.flatten();
        let firmware_point = firmware.as_ref().map(|entry| Path::new(&entry.mount_point));
        let mut mappings = Vec::new();
        for (name, point) in POINTS {
            let point = Path::new(point);
            let name = mapping(name);
            let device = dm::status(&name)?;
            let visible = mount::visible(point)?;
            if let Some(mount) = &visible {
                ensure!(Some(mount.device) == device && mount.read_only && mount.root == Path::new("/"),
                    "unexpected mount at {}", point.display());
            }
            if let Some(device) = device {
                let points = mount::points_of(device)?;
                ensure!(points.iter().all(|mounted| mounted == point) && points.len() <= 1,
                    "{name} is mounted outside its expected directory or is stacked");
                mappings.push((name, point, visible.is_some()));
            }
        }
        // The modem filesystem can be mounted below /vendor, with a bind at /firmware.
        // Refuse any other child mount before changing the recovery's mount table.
        for (_, child) in &mount_ids {
            if mappings.iter().any(|(_, point, mounted)| *mounted && child != point && child.starts_with(point)) {
                ensure!(Some(child.as_path()) == firmware_point, "unexpected child mount at {}", child.display());
            }
        }
        release_install_firmware(firmware.as_ref())?;
        for (name, point, mounted) in mappings.into_iter().rev() {
            if mounted {
                mount::umount(point)?;
            }
            dm::remove(&name)?;
        }
        Ok(())
    }

    pub fn release_install_firmware(firmware: Option<&skyward_block::fstab::Entry>) -> Result<Option<PathBuf>> {
        let mount_ids = mount::mount_ids()?;
        if let Some(entry) = firmware
            && let Some(visible) = mount::visible(Path::new(&entry.mount_point))?
        {
            let point = Path::new(&entry.mount_point);
            let shown = Path::new(crate::FIRMWARE_SHOWN);
            let modem_path = PathBuf::from(skyward_block::fstab::device(entry)?);
            let modem = devnum(&modem_path)?;
            ensure!(visible.device == modem && visible.root == Path::new("/"), "unexpected mount at {}", point.display());
            for target in [point, shown] {
                ensure!(mount_ids.iter().filter(|(_, path)| path == target).count() <= 1, "stacked mount at {}", target.display());
            }
            if shown != point && let Some(bind) = mount::visible(shown)? {
                ensure!(bind.device == modem && bind.root == visible.root, "unexpected mount at {}", shown.display());
                mount::umount(shown)?;
            }
            mount::umount(point)?;
            return Ok(Some(modem_path));
        }
        Ok(None)
    }

    fn legacy_ota_devices() -> Result<([PathBuf; 2], [u64; 2])> {
        use skyward_lp::raphael::{EXPANDED_CAPACITIES, LEGACY_CAPACITIES};
        for name in ["super", "boot_a", "boot_b", "system_a", "system_b"] {
            ensure!(!crate::standalone::present(name)?, "{name} indicates a different partition layout");
        }
        let system = crate::standalone::device("system")?.canonicalize()?;
        let vendor = crate::standalone::device("vendor")?.canonicalize()?;
        ensure!(devnum(&system)? != devnum(&vendor)?, "Raphael system and vendor refer to the same backing device");
        let capacities = [size_bytes(&system)?, size_bytes(&vendor)?];
        if capacities != LEGACY_CAPACITIES {
            ensure!(capacities == EXPANDED_CAPACITIES && crate::raphael_keys::is_expanded_layout()?,
                "legacy dynamic OTA: unrecognized Raphael expansion layout (system {} bytes, vendor {} bytes)", capacities[0], capacities[1]);
            ensure!(crate::raphael_keys::old_userdata_targets()?.is_none(), "legacy dynamic OTA would overlap old userdata");
        }
        Ok(([system, vendor], capacities))
    }

    fn expanded_legacy_ota_changes(system: &File, capacities: [u64; 2]) -> Result<[Option<Metadata>; 2]> {
        let primary = skyward_lp::read_from(system, 0).context("read primary Raphael LP table")?;
        let secondary = skyward_lp::read_from(system, 1).context("read secondary Raphael LP table")?;
        raphael::expanded_legacy_ota_changes(&primary, &secondary, capacities)
    }

    pub fn check_legacy_ota() -> Result<[u64; 2]> {
        let ([system, _], capacities) = legacy_ota_devices()?;
        if capacities == raphael::EXPANDED_CAPACITIES {
            expanded_legacy_ota_changes(&File::open(system)?, capacities)
                .context("validate existing Raphael LP tables for expanded dynamic installation")?;
        }
        Ok(capacities)
    }

    pub fn prepare_legacy_ota() -> Result<()> {
        let ([system, vendor], capacities) = legacy_ota_devices()?;
        if capacities == raphael::LEGACY_CAPACITIES {
            return Ok(());
        }
        for device in [&system, &vendor] {
            ensure!(mount::points_of(devnum(device)?)?.is_empty(), "{} is still mounted", device.display());
        }
        let mut system = OpenOptions::new().read(true).write(true).custom_flags(libc::O_EXCL).open(&system)
            .context("claim physical system for LP metadata update")?;
        let _vendor = OpenOptions::new().read(true).custom_flags(libc::O_EXCL).open(&vendor)
            .context("claim physical vendor for LP metadata update")?;
        let changes = expanded_legacy_ota_changes(&system, capacities)?;
        for (slot, change) in changes.into_iter().enumerate() {
            let slot = slot as u32;
            if let Some(updated) = change {
                skyward_lp::write_to(&mut system, &updated, &[slot])?;
                ensure!(skyward_lp::read_from(&system, slot)? == updated, "Raphael LP slot {slot} did not read back as written");
            }
        }
        skyward_sys::kmsg("install: Raphael legacy OTA LP backing sizes match physical system and vendor")?;
        Ok(())
    }

    pub fn prepare_script_system() -> Result<skyward_install::RaphaelSystem> {
        let point = Path::new("/system_root");
        if mount::visible(point)?.is_none() {
            change("system", true)?;
        }
        let visible = mount::visible(point)?.context("logical system is not mounted")?;
        let name = mapping("system");
        let logical = Path::new("/dev/block/mapper").join(&name);
        let backing = std::fs::canonicalize(crate::standalone::device("system")?)?;
        let number = devnum(&logical)?;
        ensure!(visible.device == number && visible.read_only && visible.root == Path::new("/")
            && dm::status(&name)? == Some(number) && devnum(&backing)? != number && skyward_block::read_only(&logical)?,
            "system is not a Raphael read-only logical partition");
        Ok(skyward_install::RaphaelSystem { logical, backing })
    }

    pub fn prepare_info_partitions() -> Result<()> {
        let layout = layout()?;
        for (name, point) in POINTS.into_iter().filter(|(name, _)| !pinned(name)) {
            if layout.metadata.partition(name).is_some_and(|part| !part.extents.is_empty())
                && mount::visible(Path::new(point))?.is_none()
                && let Err(error) = change(name, true)
            {
                skyward_sys::kmsg(&format!("Raphael {name} is unavailable for system information: {error:#}"))?;
            }
        }
        Ok(())
    }

    pub fn prepare_fstab_partitions() -> Result<()> {
        let layout = layout()?;
        // The ramdisk's /odm/etc points into /vendor/odm. Some vendors point
        // back to /odm, so mount its logical partition before reading fstab.
        for (name, point) in POINTS.into_iter().filter(|(name, _)| pinned(name)) {
            if !layout.metadata.partition(name).is_some_and(|part| !part.extents.is_empty()) {
                continue;
            }
            if let Some(visible) = mount::visible(Path::new(point))? {
                ensure!(dm::status(&mapping(name))? == Some(visible.device)
                    && visible.read_only && visible.root == Path::new("/"),
                    "unexpected mount on {point}");
            } else {
                change(name, true)?;
            }
        }
        Ok(())
    }

    fn change_physical(name: &str, mounting: bool) -> Result<()> {
        use skyward_block::{fstab, probe};
        ensure!(name != "data", "open userdata through the decryption page");
        let entries = physical_entries(name)?;
        let first = entries.first().context("the ROM does not list this filesystem")?;
        let point = Path::new(&first.mount_point);
        let device = PathBuf::from(fstab::device(first)?);
        let number = devnum(&device)?;
        if let Some(visible) = mount::visible(point)? {
            ensure!(visible.device == number && visible.root == Path::new("/")
                && mount::points_of(number)? == [point], "unexpected mount at {}", point.display());
            if mounting {
                return Ok(());
            }
            ensure!(name == "cache", "{} is reserved for recovery", point.display());
            return mount::umount(point);
        }
        ensure!(mounting, "partition is not mounted");
        ensure!(mount::points_of(number)?.is_empty(), "{} is mounted elsewhere", device.display());
        let filesystem = probe::filesystem(&device)?.context("no filesystem found")?;
        let entry = entries.iter().find(|entry| entry.filesystem == filesystem)
            .context("current filesystem is not listed in the ROM's fstab")?;
        std::fs::create_dir_all(point).with_context(|| format!("make {}", point.display()))?;
        if name == "metadata" && !fstab::read(first.mount_point.as_str())?.iter().any(|e| e.filesystem == filesystem) {
            ensure!(filesystem == "ext4", "unsupported metadata filesystem");
            return mount::mount(&device, point, &filesystem, &["ro".into(), "noload".into()]);
        }
        mount::mount(&device, point, &filesystem, &entry.options)
    }

    pub fn change(name: &str, mounting: bool) -> Result<()> {
        if PHYSICAL.iter().any(|(known, _, _)| *known == name) {
            return change_physical(name, mounting);
        }
        let (_, point) = POINTS.iter().find(|(part, _)| *part == name).context("unknown Raphael logical mount")?;
        let point = Path::new(point);
        let dm_name = mapping(name);
        let visible = mount::visible(point)?;
        if !mounting {
            ensure!(!pinned(name), "{} is reserved for recovery", point.display());
            let visible = visible.context("partition is not mounted")?;
            ensure!(dm::status(&dm_name)? == Some(visible.device) && visible.read_only && visible.root == Path::new("/"),
                "partition is not a Skyward read-only logical mount");
            mount::umount(point)?;
            return dm::remove(&dm_name);
        }
        ensure!(visible.is_none(), "{} is already mounted", point.display());
        let layout = layout()?;
        let part = layout.metadata.partition(name).filter(|part| !part.extents.is_empty())
            .with_context(|| format!("missing logical {name}"))?;
        let targets: Vec<_> = part.extents.iter().map(|extent| match *extent {
            Extent::Linear { sectors, device, sector } => dm::Target::Linear { sectors, device: layout.devices[device], offset: sector },
            Extent::Zero { sectors } => dm::Target::Zero { sectors },
        }).collect();
        std::fs::create_dir_all(point)?;
        ensure!(std::fs::canonicalize(point)? == point, "{} is not a direct directory", point.display());
        // A failed unmap (for example, a temporary open fd) can be retried on the next mount.
        if dm::status(&dm_name)?.is_some() {
            dm::remove(&dm_name)?;
        }
        let mapped = dm::create(&dm_name, &targets, true)?;
        let result = mount::mount(&mapped, point, "ext4", &["ro".into(), "noload".into(), "nodev".into(), "nosuid".into()])
            .or_else(|ext4| mount::mount(&mapped, point, "erofs", &["ro".into(), "nodev".into(), "nosuid".into()])
                .with_context(|| format!("ext4 mount also failed: {ext4:#}")));
        if result.is_err() {
            match dm::remove(&dm_name) {
                Ok(()) => result,
                Err(cleanup) => result.context(format!("removing {dm_name} after mount failure also failed: {cleanup:#}")),
            }
        } else {
            result
        }
    }

    #[cfg(test)]
    fn isolate_test_mounts() -> Result<()> {
        // Every thread must inherit the namespace: the mount reader uses /proc/self/mountinfo.
        ensure!(std::fs::read_link("/proc/self/ns/mnt")? != std::fs::read_link("/proc/1/ns/mnt")?,
            "the test needs a private mount namespace (unshare -m)");
        let flags = libc::MS_REC | libc::MS_PRIVATE;
        if unsafe { libc::mount(std::ptr::null(), c"/".as_ptr(), std::ptr::null(), flags, std::ptr::null()) } != 0 {
            return Err(std::io::Error::last_os_error()).context("stop propagating test mounts");
        }
        Ok(())
    }

    #[test]
    #[ignore = "run through unshare -m as root on Raphael hardware"]
    fn live_read_only_mounts() -> Result<()> {
        isolate_test_mounts()?;
        let metadata = layout()?.metadata;
        for (name, point) in POINTS {
            if !metadata.partition(name).is_some_and(|part| !part.extents.is_empty()) {
                continue;
            }
            let point = Path::new(point);
            let already_mounted = mount::visible(point)?.is_some();
            if !already_mounted {
                change(name, true).with_context(|| format!("mount logical {name}"))?;
            }
            let check = (|| -> Result<()> {
                let shown = mount::visible(point)?.context("the mount is missing")?;
                ensure!(shown.read_only && dm::readonly(&mapping(name))?, "{name} is writable");
                println!("{name}: {} on {}", shown.filesystem, point.display());
                std::fs::read_dir(point)?.next().transpose()?;
                Ok(())
            })();
            if !already_mounted {
                if pinned(name) {
                    mount::umount(point)?;
                    dm::remove(&mapping(name))?;
                } else {
                    change(name, false)?;
                }
            }
            check?;
        }
        Ok(())
    }

    #[test]
    #[ignore = "run through unshare -m as root on the Raphael retrofit with unencrypted userdata"]
    fn live_open_plain_storage() -> Result<()> {
        isolate_test_mounts()?;
        let pinned_mounts: Vec<_> = POINTS.into_iter().filter(|(name, _)| pinned(name))
            .filter_map(|(name, point)| match mount::visible(Path::new(point)) {
                Ok(None) => Some(Ok((name, Path::new(point)))),
                Ok(Some(_)) => None,
                Err(error) => Some(Err(error)),
            }).collect::<Result<_>>()?;
        let result = (|| -> Result<()> {
            prepare_fstab_partitions()?;
            let entry = skyward_block::fstab::read("/data")?.into_iter()
                .find(|entry| entry.filesystem == "f2fs").context("missing F2FS userdata in fstab")?;
            ensure!(!skyward_crypto::data::keyed()?, "this test requires unencrypted userdata");
            let point = Path::new("/data");
            ensure!(mount::visible(point)?.is_none(), "the test requires unmounted userdata");
            let source = skyward_block::fstab::device(&entry)?;
            let mut options = entry.options;
            options.retain(|option| option != "rw");
            options.extend(["ro".into(), "norecovery".into()]);
            mount::mount(Path::new(&source), point, "f2fs", &options)?;
            let opening = crate::decrypt::open_data(false, true, false).map_err(anyhow::Error::msg)?;
            ensure!(opening.closed.is_empty(), "some users remain locked");
            ensure!(mount::visible(Path::new("/sdcard"))?.is_some_and(|visible| visible.read_only),
                "shared storage is not mounted read-only");
            Ok(())
        })();
        for point in [Path::new("/sdcard"), Path::new("/data")] {
            if mount::visible(point)?.is_some_and(|visible| visible.read_only) {
                mount::umount(point)?;
            }
        }
        for (name, point) in pinned_mounts.into_iter().rev() {
            if mount::visible(point)?.is_some() {
                mount::umount(point)?;
                dm::remove(&mapping(name))?;
            }
        }
        result
    }
}

#[cfg(target_os = "android")]
pub use android::{backup_devices, change, check_legacy_ota, filesystem_rows, physical_entries, prepare_fstab_partitions, prepare_info_partitions, prepare_legacy_ota, prepare_script_system, release_for_install, release_install_firmware, rows};
