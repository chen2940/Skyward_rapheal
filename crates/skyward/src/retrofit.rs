//! Read-only views of the community Raphael single-slot retrofit.
use anyhow::{Context, Result, ensure};
use skyward_lp::{Extent, Metadata};

#[cfg(target_os = "android")]
const POINTS: [(&str, &str); 5] = [
    ("system", "/system_root"),
    ("vendor", "/vendor"),
    ("product", "/product"),
    ("odm", "/odm"),
    ("system_ext", "/system_ext"),
];

fn validate(md: &Metadata, capacities: [u64; 2]) -> Result<()> {
    let [system, vendor] = md.block_devices.as_slice() else {
        anyhow::bail!("Raphael retrofit requires exactly two LP backing devices");
    };
    ensure!(system.partition_name == "system" && vendor.partition_name == "vendor" && md.header_flags == 0,
        "unexpected Raphael retrofit backing devices or LP flags");
    for (device, capacity) in md.block_devices.iter().zip(capacities) {
        // This community table can describe less space than the corresponding GPT entries.
        ensure!(device.size <= capacity, "LP backing device {} exceeds its GPT capacity", device.partition_name);
    }
    let mut names = std::collections::BTreeSet::new();
    for part in &md.partitions {
        ensure!(names.insert(&part.name) && part.attributes & !skyward_lp::ATTR_READONLY == 0,
            "unexpected LP attributes or duplicate name for {}", part.name);
        for extent in &part.extents {
            ensure!(extent.sectors() > 0, "empty extent for {}", part.name);
            if let Extent::Linear { sectors, device, sector } = *extent {
                let backing = md.block_devices.get(device).context("unknown LP backing device")?;
                ensure!(sector >= backing.first_logical_sector
                    && sector.checked_add(sectors).is_some_and(|end| end <= backing.size / 512),
                    "{} has an extent outside {}", part.name, backing.partition_name);
            }
        }
    }
    for name in ["system", "vendor"] {
        ensure!(md.partition(name).is_some_and(|part| !part.extents.is_empty()), "missing logical {name}");
    }
    Ok(())
}

#[cfg(target_os = "android")]
mod android {
    use super::*;
    use skyward_block::{devnum, dm, mount, size_bytes};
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
        validate(&metadata, [size_bytes(&system)?, size_bytes(&vendor)?])?;
        Ok(Layout { metadata, devices })
    }

    fn pinned(name: &str) -> bool {
        matches!(name, "vendor" | "odm")
    }

    fn mapping(name: &str) -> String {
        format!("skyward-retrofit-{name}")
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
        Ok(rows)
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

    pub fn change(name: &str, mounting: bool) -> Result<()> {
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
        ensure!(std::fs::canonicalize(point)? == PathBuf::from(point), "{} is not a direct directory", point.display());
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
            let opening = crate::decrypt::open_data(false).map_err(anyhow::Error::msg)?;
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
pub use android::{change, prepare_fstab_partitions, rows};

#[cfg(test)]
mod tests {
    use super::*;
    use skyward_lp::{ATTR_READONLY, BlockDevice, Geometry, Group, Partition};

    #[test]
    fn accepts_unslotted_metadata_under_gpt_capacity_but_rejects_out_of_range_extents() {
        let mut metadata = Metadata {
            geometry: Geometry { metadata_max_size: 65_536, metadata_slot_count: 2, logical_block_size: 4096 },
            major_version: 10,
            minor_version: 0,
            header_flags: 0,
            block_devices: ["system", "vendor"].into_iter().map(|name| BlockDevice {
                partition_name: name.into(), first_logical_sector: 2048, alignment: 1_048_576,
                alignment_offset: 0, size: 4 * 1_048_576,
            }).collect(),
            groups: vec![Group { name: "default".into(), maximum_size: 0 }],
            partitions: ["system", "vendor"].into_iter().enumerate().map(|(device, name)| Partition {
                name: name.into(), attributes: ATTR_READONLY, group: 0,
                extents: vec![Extent::Linear { sectors: 2048, device, sector: 2048 }],
            }).collect(),
            damaged: Vec::new(),
        };
        let capacities = [6 * 1_048_576, 5 * 1_048_576];
        assert!(validate(&metadata, capacities).is_ok());
        assert!(validate(&metadata, [capacities[0], 2 * 1_048_576]).is_err());
        metadata.partitions[1].extents[0] = Extent::Linear { sectors: 8, device: 1, sector: 8190 };
        assert!(validate(&metadata, capacities).is_err());
    }
}
