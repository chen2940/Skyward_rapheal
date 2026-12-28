//! Recovery support for the community Raphael single-slot retrofit.
#[cfg(target_os = "android")]
use anyhow::{Context, Result, ensure};
#[cfg(target_os = "android")]
use skyward_lp::{Extent, Metadata};

#[cfg(target_os = "android")]
pub(crate) const ROM_MOUNT_POINTS: [(&str, &str); 5] = [
    ("system", "/system_root"),
    ("vendor", "/vendor"),
    ("product", "/product"),
    ("odm", "/odm"),
    ("system_ext", "/system_ext"),
];

#[cfg(any(test, target_os = "android"))]
fn is_script_mount(
    visible: &skyward_block::mount::Visible, logical: (u32, u32), backing: (u32, u32),
    mapped: Option<(u32, u32)>, device_read_only: bool,
) -> bool {
    visible.device == logical && visible.read_only && visible.root == std::path::Path::new("/")
        && mapped == Some(logical) && backing != logical && device_read_only
}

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
        devices: Vec<(u32, u32)>,
    }

    pub(crate) fn installed_backings(metadata: &Metadata) -> Result<Vec<(PathBuf, (u32, u32))>> {
        let mut numbers = std::collections::BTreeSet::new();
        let mut capacities = Vec::new();
        let mut backings = Vec::new();
        for name in raphael::installed_backing_names(metadata)? {
            let path = crate::raphael_parts::device(name)?;
            let number = devnum(&path)?;
            ensure!(numbers.insert(number), "Raphael backing device {name} aliases another backing device");
            capacities.push(size_bytes(&path)?);
            backings.push((path, number));
        }
        if !raphael::is_empty_cust_pool(metadata, &capacities) {
            raphael::validate_installed(metadata, &capacities)?;
        }
        Ok(backings)
    }

    pub(crate) fn system_backings() -> Result<&'static [&'static str]> {
        raphael::installed_backing_names(&layout()?.metadata)
    }

    fn layout() -> Result<Layout> {
        crate::standalone::check_raphael_names()?;
        let system = crate::standalone::device("system")?;
        let vendor = crate::standalone::device("vendor")?;
        let devices = [devnum(&system)?, devnum(&vendor)?];
        ensure!(devices[0] != devices[1], "Raphael retrofit backing devices must be distinct");
        // liblp reserves two metadata slots on this layout. Only slot 0 holds the installed system.
        let metadata = skyward_lp::read(&system, 0).context("read Raphael retrofit LP metadata from physical system")?;
        let capacities = [size_bytes(&system)?, size_bytes(&vendor)?];
        let devices = if raphael::is_empty_layout(&metadata, capacities) {
            devices.to_vec()
        } else {
            installed_backings(&metadata)?.into_iter().map(|(_, number)| number).collect()
        };
        Ok(Layout { metadata, devices })
    }

    fn pinned(name: &str) -> bool {
        matches!(name, "vendor" | "odm")
    }

    pub(crate) fn relabel_partitions() -> Result<Vec<(&'static str, &'static str)>> {
        let layout = layout()?;
        let mut partitions = Vec::new();
        for (name, point) in ROM_MOUNT_POINTS {
            if !layout.metadata.partition(name).is_some_and(|part| !part.extents.is_empty()) {
                continue;
            }
            let visible = mount::visible(Path::new(point))?
                .ok_or_else(|| crate::relabel::Unmounted(name.into()))?;
            ensure!(dm::status(&mapping(name))? == Some(visible.device)
                && visible.read_only && visible.root == Path::new("/"), "unexpected mount on {point}");
            partitions.push((name, point));
        }
        Ok(partitions)
    }

    fn mapping(name: &str) -> String {
        format!("skyward-retrofit-{name}")
    }

    pub(crate) fn independent_cust() -> Result<bool> {
        if !crate::standalone::present("cust")? { return Ok(false); }
        let number = devnum(crate::raphael_parts::device("cust")?)?;
        Ok(!layout()?.devices.contains(&number))
    }

    pub(crate) fn is_pending_cust_pool(metadata: &Metadata) -> Result<bool> {
        if raphael::installed_backing_names(metadata)?.len() != 3 {
            return Ok(false);
        }
        installed_backings(metadata)?;
        Ok(metadata.partitions.is_empty())
    }

    pub(crate) fn logical_images() -> Result<Vec<(&'static str, u64)>> {
        let layout = layout()?;
        Ok(ROM_MOUNT_POINTS.iter().filter_map(|&(name, _)| layout.metadata.partition(name)
            .filter(|part| part.bytes() > 0 && part.extents.iter().all(|extent| matches!(extent, Extent::Linear { .. })))
            .map(|part| (name, part.bytes()))).collect())
    }

    pub(crate) fn with_logical<T>(name: &str, write: bool, work: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
        ensure!(!write || crate::raphael_parts::logical_wipe(name), "{name} cannot be formatted or repaired");
        with_logical_kept(name, write, &Default::default(), work)
    }

    pub(crate) fn with_restore_logicals<T>(requested: &[(&str, u64)], mut mapped: std::collections::BTreeMap<String, PathBuf>,
        work: impl FnOnce(&std::collections::BTreeMap<String, PathBuf>) -> Result<T>) -> Result<T>
    {
        let Some((&(name, size), remaining)) = requested.split_first() else { return work(&mapped) };
        ensure!(skyward_backup::raphael_image_target(true, name) == Some(skyward_backup::RaphaelImageTarget::Logical),
            "{name} is not a Raphael logical restore target");
        let known = mapped.values().map(devnum).collect::<Result<std::collections::BTreeSet<_>>>()?;
        with_logical_kept(name, true, &known, |path| {
            ensure!(size_bytes(path)? == size, "{name} is not the size it was backed up at");
            ensure!(mapped.insert(name.to_owned(), path.to_owned()).is_none(), "duplicate logical restore target: {name}");
            with_restore_logicals(remaining, mapped, work)
        })
    }

    fn with_logical_kept<T>(name: &str, write: bool, kept: &std::collections::BTreeSet<(u32, u32)>,
        work: impl FnOnce(&Path) -> Result<T>) -> Result<T>
    {
        let (_, at) = ROM_MOUNT_POINTS.iter().find(|(known, _)| *known == name).context("unknown Raphael logical partition")?;
        let layout = layout()?;
        let part = layout.metadata.partition(name).filter(|part| !part.extents.is_empty()).context("logical partition is absent")?;
        if write {
            ensure!(layout.metadata.damaged.is_empty(), "repair the LP metadata before writing a logical partition");
            ensure!(dm::status(&mapping(name))?.is_none() && !mount::is_mount_point(Path::new(at))?, "unmount {name} first");
            ensure!(part.extents.iter().all(|extent| matches!(extent, Extent::Linear { .. })), "{name} has non-writable extents");
            let mut known = kept.clone();
            for (other, _) in ROM_MOUNT_POINTS {
                if let Some(device) = dm::status(&mapping(other))? { known.insert(device); }
            }
            for (major, minor) in &layout.devices {
                for holder in std::fs::read_dir(format!("/sys/dev/block/{major}:{minor}/holders"))? {
                    let number = std::fs::read_to_string(holder?.path().join("dev"))?;
                    let (major, minor) = number.trim().split_once(':').context("invalid holder device number")?;
                    ensure!(known.contains(&(major.parse()?, minor.parse()?)), "an unknown device still uses Raphael LP backing storage");
                }
            }
        }
        let targets: Vec<_> = part.extents.iter().map(|extent| match *extent {
            Extent::Linear { sectors, device, sector } => dm::Target::Linear { sectors, device: layout.devices[device], offset: sector },
            Extent::Zero { sectors } => dm::Target::Zero { sectors },
        }).collect();
        let temporary = format!("skyward-partwork-{name}");
        ensure!(dm::status(&temporary)?.is_none(), "{name} already has a partition operation in progress");
        let path = dm::create(&temporary, &targets, !write)?;
        let result = work(&path);
        let cleanup = dm::remove(&temporary);
        match (result, cleanup) {
            (Ok(value), Ok(())) => Ok(value),
            (Ok(_), Err(error)) | (Err(error), Ok(())) => Err(error),
            (Err(error), Err(cleanup)) => Err(error).context(format!("also failed to remove {temporary}: {cleanup:#}")),
        }
    }

    // Only these ordinary physical filesystems are valid here. In particular
    // `system` and `vendor` are backing devices, not format targets.
    pub const PHYSICAL: [(&str, &str, &str); 3] = [
        ("data", "/data", "userdata"),
        ("metadata", "/metadata", "metadata"),
        ("cache", "/cache", "cache"),
    ];

    pub fn physical_entries(name: &str) -> Result<Vec<skyward_block::fstab::Entry>> {
        if name == "cache" { standard_cache_entries() } else { physical_fstab_entries(name, true) }
    }

    pub fn physical_entries_without_fallback(name: &str) -> Result<Vec<skyward_block::fstab::Entry>> {
        physical_fstab_entries(name, false)
    }

    pub fn standard_cache_entries() -> Result<Vec<skyward_block::fstab::Entry>> {
        let mut entries = physical_fstab_entries("cache", false)?;
        if entries.is_empty() && crate::standalone::present("cache")? {
            let path = crate::raphael_parts::device("cache")?;
            entries.push(skyward_block::fstab::Entry {
                device: path.to_str().context("Raphael cache path is not UTF-8")?.into(), mount_point: "/cache".into(),
                filesystem: "ext4".into(), options: vec!["nosuid".into(), "nodev".into()], extras: vec!["formattable".into()],
            });
        }
        if !entries.iter().any(|entry| entry.filesystem == "f2fs")
            && let Some(ext4) = entries.iter().find(|entry| entry.filesystem == "ext4")
        {
            let mut f2fs = ext4.clone();
            f2fs.filesystem = "f2fs".into();
            f2fs.options = ["nosuid", "nodev", "noatime"].map(str::to_owned).to_vec();
            entries.push(f2fs);
        }
        if !entries.iter().any(|entry| entry.filesystem == "ext4")
            && let Some(f2fs) = entries.iter().find(|entry| entry.filesystem == "f2fs")
        {
            entries.push(skyward_block::fstab::Entry {
                device: f2fs.device.clone(), mount_point: f2fs.mount_point.clone(),
                filesystem: "ext4".into(), options: vec!["nosuid".into(), "nodev".into()],
                extras: vec!["formattable".into()],
            });
        }
        Ok(entries)
    }

    fn physical_fstab_entries(name: &str, recovery_fallback: bool) -> Result<Vec<skyward_block::fstab::Entry>> {
        use skyward_block::fstab;
        let (_, point, partition) = PHYSICAL.iter().find(|(known, _, _)| *known == name)
            .context("unknown Raphael physical filesystem")?;
        if name != "data" && !crate::standalone::present(partition)? {
            return Ok(Vec::new());
        }
        let mut entries = fstab::read(point)?;
        if entries.is_empty() && name == "metadata" && recovery_fallback {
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
        for (name, point) in ROM_MOUNT_POINTS {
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
        rows.extend(physical_rows()?);
        Ok(rows)
    }

    pub(crate) fn physical_rows() -> Result<Vec<skyward_ui::app::MountRow>> {
        let holders = mount::holders()?;
        let mut rows = Vec::new();
        for (name, point, _) in PHYSICAL {
            if physical_entries(name)?.is_empty() {
                continue;
            }
            let shown = mount::visible(Path::new(point))?;
            let mut using = shown.as_ref().and_then(|visible| holders.get(&visible.device)).cloned().unwrap_or_default();
            if shown.is_some() && !(name == "cache" || name == "metadata" && metadata_can_unmount()?) {
                using.insert("recovery".into());
            }
            rows.push(skyward_ui::app::MountRow {
                base: name.into(), point: point.into(), mounted: shown.is_some(), holders: using.into_iter().collect(),
            });
        }
        Ok(rows)
    }

    fn metadata_can_unmount() -> Result<bool> {
        Ok(mount::visible(Path::new("/data"))?.is_none())
    }

    pub fn filesystem_rows() -> Result<Vec<skyward_ui::app::FsRow>> {
        let layout = layout()?;
        if !ROM_MOUNT_POINTS.iter().any(|(name, _)| layout.metadata.partition(name).is_some_and(|part| !part.extents.is_empty())) {
            return Ok(Vec::new());
        }
        let backing = installed_backings(&layout.metadata)?.into_iter()
            .map(|(path, _)| File::open(path)).collect::<std::io::Result<Vec<_>>>()?;
        let mut rows = Vec::new();
        for (name, point) in ROM_MOUNT_POINTS {
            let Some(partition) = layout.metadata.partition(name).filter(|part| !part.extents.is_empty()) else { continue };
            let filesystem = match mount::visible(Path::new(point))? {
                Some(visible) if visible.read_only && visible.root == Path::new("/")
                    && dm::status(&mapping(name))? == Some(visible.device) => Some(visible.filesystem),
                _ => crate::standalone::logical_rom_filesystem(&partition.extents, &backing).unwrap_or_else(|error| {
                    let _ = skyward_sys::kmsg(&format!("could not identify logical {name}: {error:#}"));
                    None
                }).map(str::to_owned),
            };
            let wipe = layout.metadata.damaged.is_empty() && crate::raphael_parts::logical_wipe(name)
                && partition.extents.iter().all(|e| matches!(e, Extent::Linear { .. }));
            rows.push(skyward_ui::app::FsRow {
                name: name.into(), mount_point: point.into(), filesystem, size: partition.bytes(),
                others: if wipe { vec!["ext4".into()] } else { Vec::new() }, inspect_only: !wipe,
            });
        }
        Ok(rows)
    }

    pub fn backup_devices(boot: bool, system: bool, efs: bool) -> Result<Vec<(skyward_backup::Part, &'static str, PathBuf)>> {
        let names = system_backings()?;
        let mut devices = crate::standalone::physical_backup_devices(boot, system, efs)?;
        if system && names.contains(&"cust") {
            let path = crate::raphael_parts::device("cust")?;
            ensure!(mount::points_of(devnum(&path)?)?.is_empty(), "unmount physical cust before backing up LP storage");
            devices.push((skyward_backup::Part::System, "cust", path));
        }
        Ok(devices)
    }

    pub fn release_for_install() -> Result<()> {
        layout()?;
        let mut mappings = Vec::new();
        for (name, point) in ROM_MOUNT_POINTS {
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
        let points: Vec<_> = mappings.iter().filter_map(|(_, point, mounted)| mounted.then_some(*point)).collect();
        crate::raphael_unmount::prepare_rom(&points)?;
        for (name, point, mounted) in mappings.into_iter().rev() {
            if mounted {
                crate::raphael_unmount::unmount(point)?;
            }
            dm::remove(&name).with_context(|| format!("release Raphael mapping {name}"))?;
        }
        Ok(())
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

    fn legacy_ota_cust(plan: &skyward_install::RaphaelLegacyPool, pool_uses_cust: bool) -> Result<Option<PathBuf>> {
        if plan.cust_bytes.is_none() && !pool_uses_cust {
            return Ok(None);
        }
        let cust = crate::raphael_parts::device("cust")?;
        if let Some(required) = plan.cust_bytes {
            let capacity = size_bytes(&cust)?;
            ensure!(capacity >= required, "Raphael physical cust: ZIP needs {required} bytes, partition has {capacity} bytes (short by {} bytes)",
                required.saturating_sub(capacity));
        }
        Ok(Some(cust))
    }

    pub fn check_legacy_ota(plan: &skyward_install::RaphaelLegacyPool) -> Result<()> {
        let ([system, _], capacities) = crate::standalone::raphael_rom_devices()?;
        ensure!(crate::raphael_keys::old_userdata_targets()?.is_none(), "dynamic OTA would overlap old userdata");
        let system = File::open(system)?;
        let primary = skyward_lp::read_from(&system, 0)?;
        let secondary = skyward_lp::read_from(&system, 1);
        let pool_uses_cust = primary.block_devices.len() == 3
            || secondary.as_ref().is_ok_and(|slot| slot.block_devices.len() == 3);
        let cust = legacy_ota_cust(plan, pool_uses_cust)?;
        if pool_uses_cust {
            let capacity = size_bytes(cust.context("missing physical cust for the Raphael LP pool")?)?;
            raphael::independent_cust_ota_changes([&primary, &secondary?], [capacities[0], capacities[1], capacity],
                &plan.group, plan.limit, &plan.partitions)?;
            return Ok(());
        }
        let update = if capacities == raphael::EXPANDED_CAPACITIES && crate::raphael_keys::is_expanded_layout()? {
            let [primary_update, _] = raphael::expanded_legacy_ota_changes(&primary, &secondary?, capacities)?;
            primary_update
        } else {
            None
        };
        raphael::check_legacy_ota_allocation(update.as_ref().unwrap_or(&primary), capacities,
            &plan.group, plan.limit, &plan.partitions)
    }

    pub fn prepare_legacy_ota(plan: &skyward_install::RaphaelLegacyPool) -> Result<()> {
        check_legacy_ota(plan)?;
        let ([system, vendor], capacities) = crate::standalone::raphael_rom_devices()?;
        let active = skyward_lp::read(&system, 0)?;
        let pool_uses_cust = active.block_devices.len() == 3
            || skyward_lp::read(&system, 1).is_ok_and(|slot| slot.block_devices.len() == 3);
        let cust = legacy_ota_cust(plan, pool_uses_cust)?;
        if pool_uses_cust {
            let cust = cust.context("missing physical cust for the Raphael LP pool")?;
            return prepare_independent_cust([&system, &vendor, &cust], plan);
        }
        if let Some(cust) = cust.as_ref() {
            let _claim = claim_free_backing(cust)?;
        }
        if capacities != raphael::EXPANDED_CAPACITIES || !crate::raphael_keys::is_expanded_layout()? {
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

    fn claim_free_backing(path: &Path) -> Result<File> {
        let number = devnum(path)?;
        ensure!(mount::points_of(number)?.is_empty(), "{} is still mounted; unmount it before installing", path.display());
        let holders = format!("/sys/dev/block/{}:{}/holders", number.0, number.1);
        ensure!(std::fs::read_dir(holders)?.next().transpose()?.is_none(), "{} is held by another device", path.display());
        crate::raphael_layout::claim(path)
    }

    fn prepare_independent_cust(paths: [&Path; 3], plan: &skyward_install::RaphaelLegacyPool) -> Result<()> {
        use std::os::unix::fs::FileExt;
        let [system, vendor, cust] = paths;
        let numbers = paths.into_iter().map(devnum).collect::<Result<std::collections::BTreeSet<_>>>()?;
        ensure!(numbers.len() == paths.len(), "Raphael LP backing devices alias each other");
        let mut system_file = claim_free_backing(system)?;
        let _vendor = claim_free_backing(vendor)?;
        let cust_file = claim_free_backing(cust)?;
        let capacities = [size_bytes(system)?, size_bytes(vendor)?, size_bytes(cust)?];
        if let Some(required) = plan.cust_bytes {
            ensure!(capacities[2] >= required, "physical CUST capacity changed during preparation");
        }
        let primary = skyward_lp::read_from(&system_file, 0)?;
        let secondary = skyward_lp::read_from(&system_file, 1)?;
        let changes = raphael::independent_cust_ota_changes([&primary, &secondary], capacities, &plan.group, plan.limit, &plan.partitions)?;
        if changes.clear_cust_header {
            let zeros = vec![0; raphael::BOOTSTRAP_BYTES];
            cust_file.write_all_at(&zeros, 0).context("invalidate stale independent CUST filesystem after LP use")?;
            cust_file.sync_all()?;
            let mut readback = vec![0xff; zeros.len()];
            cust_file.read_exact_at(&mut readback, 0)?;
            ensure!(readback == zeros, "CUST header did not clear");
        }
        for (slot, change) in changes.tables.into_iter().enumerate().rev() {
            if let Some(updated) = change {
                skyward_lp::write_to(&mut system_file, &updated, &[slot as u32])?;
            }
        }
        let _ = skyward_sys::kmsg("install: Raphael LP uses system and vendor; physical cust is independent");
        Ok(())
    }

    pub fn prepare_cust_pool(template: &Metadata) -> Result<()> {
        let ([system, vendor], [system_size, vendor_size]) = legacy_ota_devices()?;
        for (name, path) in [("system", &system), ("vendor", &vendor)] {
            ensure!(devnum(crate::raphael_parts::device(name)?)? == devnum(path)?, "Raphael {name} changed during pool preparation");
        }
        let cust = crate::raphael_parts::device("cust")?.canonicalize()?;
        let capacities = [system_size, vendor_size, size_bytes(&cust)?];
        if capacities[2] == raphael::EXPANDED_CUST_BYTES {
            let profile = crate::raphael_resize::legacy_profile().context("verify expanded physical CUST GPT and kernel boundaries")?;
            ensure!(profile.cust && !profile.system, "unsupported expanded Raphael profile for CUST pool");
        }
        let paths = [&system, &vendor, &cust];
        let mut numbers = std::collections::BTreeSet::new();
        for path in paths {
            let number = devnum(path)?;
            ensure!(numbers.insert(number), "{} aliases another Raphael LP backing device", path.display());
            ensure!(mount::points_of(number)?.is_empty(), "{} is still mounted; unmount it before installing", path.display());
            let holders = format!("/sys/dev/block/{}:{}/holders", number.0, number.1);
            ensure!(std::fs::read_dir(holders)?.next().transpose()?.is_none(), "{} is held by another device", path.display());
        }
        let claim = |path: &Path| OpenOptions::new().read(true).write(true).custom_flags(libc::O_EXCL).open(path)
            .with_context(|| format!("claim {} for the Raphael LP pool update", path.display()));
        let mut system_file = claim(&system)?;
        let _vendor = claim(&vendor)?;
        let _cust = claim(&cust)?;
        let primary = skyward_lp::read_from(&system_file, 0).context("read primary Raphael LP table")?;
        let secondary = skyward_lp::read_from(&system_file, 1).context("read secondary Raphael LP table")?;
        let changes = raphael::cust_pool_ota_changes(&primary, &secondary, template, capacities)?;
        for (slot, change) in changes.into_iter().enumerate() {
            if let Some(updated) = change {
                let slot = slot as u32;
                skyward_lp::write_to(&mut system_file, &updated, &[slot])?;
                ensure!(skyward_lp::read_from(&system_file, slot)? == updated, "Raphael LP slot {slot} did not read back as written");
            }
        }
        let _ = skyward_sys::kmsg("install: Raphael LP pool is ready on physical system, vendor and cust");
        Ok(())
    }

    fn script_mount(partition: &str, point: &Path) -> Result<skyward_install::RaphaelSystem> {
        let visible = mount::visible(point)?.with_context(|| format!("logical {partition} is not mounted"))?;
        let name = mapping(partition);
        let logical = Path::new("/dev/block/mapper").join(&name);
        let backing = std::fs::canonicalize(crate::standalone::device(partition)?)?;
        ensure!(is_script_mount(&visible, devnum(&logical)?, devnum(&backing)?, dm::status(&name)?,
            skyward_block::read_only(&logical)?), "{partition} is not a Raphael read-only logical partition");
        Ok(skyward_install::RaphaelSystem { logical, backing })
    }

    pub fn prepare_script_system() -> Result<skyward_install::RaphaelSystem> {
        script_mount("vendor", Path::new("/vendor")).context("verify the dynamic ROM's vendor before patching Boot")?;
        let point = Path::new("/system_root");
        if mount::visible(point)?.is_none() {
            change("system", true)?;
        }
        script_mount("system", point)
    }

    pub fn install_mounts() -> Result<skyward_install::RaphaelInstallMounts> {
        let layout = layout()?;
        let mut mounts = skyward_install::RaphaelInstallMounts::default();
        for (name, point) in ROM_MOUNT_POINTS {
            let Some(part) = layout.metadata.partition(name).filter(|part| !part.extents.is_empty()) else { continue };
            let targets = part.extents.iter().map(|extent| match *extent {
                Extent::Linear { sectors, device, sector } => dm::Target::Linear { sectors, device: layout.devices[device], offset: sector },
                Extent::Zero { sectors } => dm::Target::Zero { sectors },
            }).collect::<Vec<_>>();
            let device = mounts.map_read_only(format!("skyward-install-{name}"), &targets)?;
            let Some((filesystem, bytes)) = crate::standalone::physical_filesystem(name, File::open(&device)?)? else { continue };
            if bytes > size_bytes(&device)? { continue; }
            mounts.entries.push(skyward_install::RaphaelInstallMount { point, device, filesystem: filesystem.into() });
        }
        Ok(mounts)
    }

    pub fn prepare_info_partitions() -> Result<()> {
        let layout = layout()?;
        for (name, point) in ROM_MOUNT_POINTS.into_iter().filter(|(name, _)| !pinned(name)) {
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
        for (name, point) in ROM_MOUNT_POINTS.into_iter().filter(|(name, _)| pinned(name)) {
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
            ensure!(name == "cache" || name == "metadata" && metadata_can_unmount()?, "{} is reserved for recovery", point.display());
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
        let (_, point) = ROM_MOUNT_POINTS.iter().find(|(part, _)| *part == name).context("unknown Raphael logical mount")?;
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
        let result = (|| {
            let (filesystem, options) = crate::standalone::physical_mount(true, name, File::open(&mapped)?, part.bytes())?;
            mount::mount(&mapped, point, filesystem, &options.iter().map(|&option| option.into()).collect::<Vec<_>>())
        })();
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
        for (name, point) in ROM_MOUNT_POINTS {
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
    #[ignore = "run on Raphael Android against isolated loopback fixtures"]
    fn live_probe_three_backings() -> Result<()> {
        isolate_test_mounts()?;
        let backings = installed_backings(&layout()?.metadata)?;
        ensure!(backings.len() == 3, "the test needs three Raphael backing devices");
        for (path, _) in backings {
            ensure!(path.canonicalize()?.file_name().is_some_and(|name| name.as_encoded_bytes().starts_with(b"loop"))
                && skyward_block::read_only(&path)?, "the test needs read-only loopback devices");
        }
        ensure!(crate::standalone::probe_raphael_layout()? == (true, false), "the fixture did not probe as an installed dynamic ROM");
        live_read_only_mounts()
    }

    #[test]
    #[ignore = "run through unshare -m as root on the Raphael retrofit with unencrypted userdata"]
    fn live_open_plain_storage() -> Result<()> {
        isolate_test_mounts()?;
        let pinned_mounts: Vec<_> = ROM_MOUNT_POINTS.into_iter().filter(|(name, _)| pinned(name))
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
pub use android::{backup_devices, change, filesystem_rows, install_mounts, physical_entries, physical_entries_without_fallback, prepare_cust_pool, prepare_fstab_partitions, prepare_info_partitions, prepare_legacy_ota, prepare_script_system, release_for_install, rows, standard_cache_entries};
#[cfg(target_os = "android")]
pub use android::check_legacy_ota;
#[cfg(target_os = "android")]
pub(crate) use android::{installed_backings, is_pending_cust_pool, system_backings};
#[cfg(target_os = "android")]
pub(crate) use android::{independent_cust, logical_images, with_logical, with_restore_logicals};
#[cfg(target_os = "android")]
pub(crate) use android::physical_rows;
#[cfg(target_os = "android")]
pub(crate) use android::relabel_partitions;

#[cfg(test)]
mod tests {
    use super::*;
    use skyward_block::mount::Visible;
    use std::path::PathBuf;

    #[test]
    fn magisk_requires_the_complete_read_only_logical_mount() {
        let logical = (253, 7);
        let backing = (259, 3);
        let mut visible = Visible { device: logical, filesystem: "erofs".into(), read_only: true, root: PathBuf::from("/") };
        assert!(is_script_mount(&visible, logical, backing, Some(logical), true));
        assert!(!is_script_mount(&visible, logical, backing, None, true));
        assert!(!is_script_mount(&visible, logical, logical, Some(logical), true));
        assert!(!is_script_mount(&visible, logical, backing, Some(logical), false));
        visible.device = backing;
        assert!(!is_script_mount(&visible, logical, backing, Some(logical), true));
        visible.device = logical;
        visible.read_only = false;
        assert!(!is_script_mount(&visible, logical, backing, Some(logical), true));
        visible.read_only = true;
        visible.root = PathBuf::from("/subtree");
        assert!(!is_script_mount(&visible, logical, backing, Some(logical), true));
    }
}
