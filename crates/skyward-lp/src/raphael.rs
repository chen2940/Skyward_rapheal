//! Validation shared by the Raphael retrofit mount and image writers.
use crate::{ATTR_READONLY, BlockDevice, Extent, Geometry, Group, Metadata};
use anyhow::{Context, Result, ensure};

const MIB: u64 = 1 << 20;
pub const LEGACY_CAPACITIES: [u64; 2] = [3584 * MIB, 1536 * MIB];
pub const EXPANDED_CAPACITIES: [u64; 2] = [6144 * MIB, 5120 * MIB];
pub const BOOTSTRAP_BYTES: usize = 1 << 20;
pub const STANDARD_WAITING: &[u8] = b"SKYWARD-RAPHAEL-STANDARD-WAITING-v1\0";

fn empty_layout(capacities: [u64; 2]) -> Result<Metadata> {
    ensure!(matches!(capacities, LEGACY_CAPACITIES | EXPANDED_CAPACITIES), "unsupported Raphael physical layout");
    Ok(Metadata {
        geometry: Geometry { metadata_max_size: 65_536, metadata_slot_count: 2, logical_block_size: 4096 },
        major_version: 10,
        minor_version: 0,
        header_flags: 0,
        block_devices: ["system", "vendor"].into_iter().zip(capacities).map(|(name, size)| BlockDevice {
            partition_name: name.into(), first_logical_sector: 2048, alignment: MIB as u32, alignment_offset: 0, size,
        }).collect(),
        groups: vec![Group { name: "default".into(), maximum_size: 0 }],
        partitions: Vec::new(),
        damaged: Vec::new(),
    })
}

pub fn is_empty_layout(metadata: &Metadata, capacities: [u64; 2]) -> bool {
    empty_layout(capacities).is_ok_and(|empty| *metadata == empty)
}

pub fn bootstrap(capacities: [u64; 2]) -> Result<Vec<u8>> {
    let table = empty_layout(capacities)?;
    crate::check(&table, capacities[0])?;
    let mut header = vec![0; BOOTSTRAP_BYTES];
    let geometry = table.geometry.encode();
    let blob = crate::serialize(&table)?;
    let mut place = |offset: u64, bytes: &[u8]| {
        let start = offset as usize;
        header[start..start + bytes.len()].copy_from_slice(bytes);
    };
    for offset in [crate::RESERVED_BYTES, crate::RESERVED_BYTES + crate::GEOMETRY_SIZE] {
        place(offset, &geometry);
    }
    for slot in 0..table.geometry.metadata_slot_count {
        place(table.geometry.primary_offset(slot), &blob);
        place(table.geometry.backup_offset(slot), &blob);
    }
    Ok(header)
}

pub fn legacy_backing_sizes(md: &Metadata) -> bool {
    matches!(md.block_devices.as_slice(), [system, vendor]
        if md.header_flags == 0 && system.partition_name == "system" && vendor.partition_name == "vendor"
            && [system.size, vendor.size] == LEGACY_CAPACITIES)
}

pub fn expand_legacy_backing_sizes(md: &Metadata, capacities: [u64; 2]) -> Result<Option<Metadata>> {
    ensure!(capacities == EXPANDED_CAPACITIES, "unsupported Raphael expansion for a legacy dynamic OTA");
    validate_extents(md, &capacities)?;
    if md.block_devices.iter().map(|device| device.size).eq(capacities) {
        return Ok(None);
    }
    ensure!(legacy_backing_sizes(md), "unexpected Raphael LP backing sizes for a legacy dynamic OTA");
    let mut expanded = md.clone();
    for (device, capacity) in expanded.block_devices.iter_mut().zip(capacities) {
        device.size = capacity;
    }
    validate_extents(&expanded, &capacities)?;
    Ok(Some(expanded))
}

pub fn validate(md: &Metadata, capacities: [u64; 2]) -> Result<()> {
    validate_installed(md, &capacities)
}

pub fn installed_backing_names(md: &Metadata) -> Result<&'static [&'static str]> {
    let names: &[&str] = match md.block_devices.len() {
        2 => &["system", "vendor"],
        3 => &["system", "vendor", "cust"],
        _ => anyhow::bail!("Raphael retrofit requires system, vendor, and optionally cust"),
    };
    ensure!(md.header_flags == 0 && md.block_devices.iter().map(|device| device.partition_name.as_str()).eq(names.iter().copied()),
        "unexpected Raphael retrofit backing devices or LP flags");
    Ok(names)
}

pub fn validate_installed(md: &Metadata, capacities: &[u64]) -> Result<()> {
    validate_extents(md, capacities)?;
    for name in ["system", "vendor"] {
        ensure!(md.partition(name).is_some_and(|part| !part.extents.is_empty()), "missing logical {name}");
    }
    Ok(())
}

pub fn expanded_legacy_ota_changes(primary: &Metadata, secondary: &Metadata, capacities: [u64; 2]) -> Result<[Option<Metadata>; 2]> {
    ensure!(primary.geometry.metadata_slot_count == 2 && primary.geometry.logical_block_size == 4096 && primary.damaged.is_empty(),
        "unexpected Raphael LP geometry or damaged primary table");
    if is_empty_layout(primary, capacities) {
        ensure!(is_empty_layout(secondary, capacities), "Raphael empty LP slots do not match");
        return Ok([None, None]);
    }
    validate(primary, capacities)?;
    ensure!(secondary.geometry == primary.geometry && secondary.damaged.is_empty(), "unexpected or damaged Raphael secondary LP table");
    Ok([
        expand_legacy_backing_sizes(primary, capacities).context("plan primary Raphael LP update")?,
        expand_legacy_backing_sizes(secondary, capacities).context("plan secondary Raphael LP update")?,
    ])
}

fn validate_extents(md: &Metadata, capacities: &[u64]) -> Result<()> {
    let names = installed_backing_names(md)?;
    ensure!(names.len() == capacities.len(), "Raphael LP backing count does not match the physical devices");
    for (device, &capacity) in md.block_devices.iter().zip(capacities) {
        // This community table can describe less space than the corresponding GPT entries.
        ensure!(device.size <= capacity, "LP backing device {} exceeds its GPT capacity", device.partition_name);
    }
    let mut ranges = vec![Vec::new(); capacities.len()];
    let mut names = std::collections::BTreeSet::new();
    for part in &md.partitions {
        ensure!(names.insert(&part.name) && part.attributes & !ATTR_READONLY == 0,
            "unexpected LP attributes or duplicate name for {}", part.name);
        for extent in &part.extents {
            ensure!(extent.sectors() > 0, "empty extent for {}", part.name);
            if let Extent::Linear { sectors, device, sector } = *extent {
                let backing = md.block_devices.get(device).context("unknown LP backing device")?;
                ensure!(sector >= backing.first_logical_sector
                    && sector.checked_add(sectors).is_some_and(|end| end <= backing.size / 512),
                    "{} has an extent outside {}", part.name, backing.partition_name);
                ranges[device].push((sector, sector + sectors));
            }
        }
    }
    for spans in &mut ranges {
        spans.sort_unstable();
        ensure!(spans.windows(2).all(|pair| pair[0].1 <= pair[1].0), "Raphael logical extents overlap");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Partition;

    #[test]
    fn installed_three_device_table_checks_cust_without_opening_the_write_path() -> Result<()> {
        let mut metadata = empty_layout(LEGACY_CAPACITIES)?;
        let [system, vendor] = LEGACY_CAPACITIES;
        let capacities = [system, vendor, 1024 * MIB];
        metadata.block_devices.push(BlockDevice {
            partition_name: "cust".into(), first_logical_sector: 2048, alignment: MIB as u32,
            alignment_offset: 0, size: capacities[2],
        });
        metadata.partitions = ["system", "vendor", "product", "odm", "system_ext"].into_iter().enumerate().map(|(index, name)| {
            Partition { name: name.into(), attributes: ATTR_READONLY, group: 0, extents: vec![
                Extent::Linear { sectors: 2048, device: index % 2, sector: (1 + index as u64) * 2048 },
            ] }
        }).collect();

        assert_eq!(installed_backing_names(&metadata)?, ["system", "vendor", "cust"]);
        validate_installed(&metadata, &capacities)?;
        assert!(validate(&metadata, LEGACY_CAPACITIES).is_err());
        assert!(expand_legacy_backing_sizes(&metadata, EXPANDED_CAPACITIES).is_err());
        assert!(validate_installed(&metadata, &[system, vendor]).is_err());
        assert!(validate_installed(&metadata, &[system, vendor, capacities[2] - 512]).is_err());

        metadata.partitions[2].extents.push(Extent::Linear { sectors: 2048, device: 2, sector: 2048 });
        validate_installed(&metadata, &capacities)?;
        let mut invalid = metadata.clone();
        invalid.block_devices[2].partition_name = "userdata".into();
        assert!(validate_installed(&invalid, &capacities).is_err());
        invalid = metadata.clone();
        invalid.block_devices.swap(0, 1);
        assert!(validate_installed(&invalid, &capacities).is_err());
        invalid = metadata.clone();
        invalid.partitions[3].extents.push(Extent::Linear { sectors: 2048, device: 2, sector: 2048 });
        assert!(validate_installed(&invalid, &capacities).is_err());
        metadata.partitions[2].extents[1] = Extent::Linear { sectors: 8, device: 2, sector: capacities[2] / 512 - 1 };
        assert!(validate_installed(&metadata, &capacities).is_err());
        Ok(())
    }

    #[test]
    fn bootstrap_has_two_complete_slots_on_both_layouts() {
        use std::os::unix::fs::FileExt;

        let path = std::env::temp_dir().join(format!("skyward-raphael-bootstrap-{}", std::process::id()));
        let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        for capacities in [LEGACY_CAPACITIES, EXPANDED_CAPACITIES] {
            let prefix = bootstrap(capacities).unwrap();
            file.write_all_at(&prefix, 0).unwrap();
            for slot in 0..2 {
                let installed = crate::read_from(&file, slot).unwrap();
                assert!(is_empty_layout(&installed, capacities));
                assert!(validate(&installed, capacities).is_err());
                assert_eq!(crate::read_with(|offset, len| Ok(prefix[offset as usize..offset as usize + len].to_vec()), slot).unwrap(), installed);
            }
            file.write_all_at(&[0; 4], crate::RESERVED_BYTES).unwrap();
            let damaged = crate::read_from(&file, 0).unwrap();
            assert!(!is_empty_layout(&damaged, capacities));
        }
        assert!(bootstrap([EXPANDED_CAPACITIES[0], LEGACY_CAPACITIES[1]]).is_err());
    }

    #[test]
    fn expanding_backings_preserves_existing_extents_and_allows_package_requested_sizes() {
        let original = Metadata {
            geometry: Geometry { metadata_max_size: 65_536, metadata_slot_count: 2, logical_block_size: 4096 },
            major_version: 10,
            minor_version: 0,
            header_flags: 0,
            block_devices: ["system", "vendor"].into_iter().zip(LEGACY_CAPACITIES).map(|(name, size)| BlockDevice {
                partition_name: name.into(), first_logical_sector: 2048, alignment: 1_048_576,
                alignment_offset: 0, size,
            }).collect(),
            groups: vec![Group { name: "raphael_dynamic_partitions".into(), maximum_size: 5_364_514_816 }],
            partitions: ["system", "vendor"].into_iter().enumerate().map(|(device, name)| Partition {
                name: name.into(), attributes: ATTR_READONLY, group: 0,
                extents: vec![Extent::Linear { sectors: 2048, device, sector: 2048 }],
            }).collect(),
            damaged: Vec::new(),
        };
        let expanded = expand_legacy_backing_sizes(&original, EXPANDED_CAPACITIES).unwrap().unwrap();
        let mut compare = expanded.clone();
        for (device, size) in compare.block_devices.iter_mut().zip(LEGACY_CAPACITIES) {
            device.size = size;
        }
        assert_eq!(compare, original);
        assert!(expand_legacy_backing_sizes(&expanded, EXPANDED_CAPACITIES).unwrap().is_none());
        assert!(expand_legacy_backing_sizes(&original, [EXPANDED_CAPACITIES[0], LEGACY_CAPACITIES[1]]).is_err());

        let mut secondary = original.clone();
        for partition in &mut secondary.partitions {
            partition.extents.clear();
        }
        assert!(validate(&secondary, EXPANDED_CAPACITIES).is_err());
        let resized_secondary = expand_legacy_backing_sizes(&secondary, EXPANDED_CAPACITIES).unwrap().unwrap();
        assert_eq!(resized_secondary.partitions, secondary.partitions);
        assert_eq!(expanded_legacy_ota_changes(&original, &secondary, EXPANDED_CAPACITIES).unwrap(),
            [Some(expanded.clone()), Some(resized_secondary.clone())]);
        assert_eq!(expanded_legacy_ota_changes(&expanded, &resized_secondary, EXPANDED_CAPACITIES).unwrap(), [None, None]);
        let mut damaged_secondary = secondary.clone();
        damaged_secondary.damaged.push("primary slot 1".into());
        assert!(expanded_legacy_ota_changes(&original, &damaged_secondary, EXPANDED_CAPACITIES).is_err());
        secondary.geometry.metadata_slot_count = 1;
        assert!(expanded_legacy_ota_changes(&original, &secondary, EXPANDED_CAPACITIES).is_err());

        let mut requested = expanded;
        let sizes = [("system", 4_496_007_168), ("vendor", 775_163_904), ("odm", 28_672)];
        requested.partitions = sizes.iter().map(|&(name, _)| Partition {
            name: name.into(), attributes: ATTR_READONLY, group: 0, extents: vec![],
        }).collect();
        for (name, bytes) in sizes {
            requested.resize(name, bytes).unwrap();
            assert_eq!(requested.partition(name).unwrap().bytes(), bytes);
        }
        validate(&requested, EXPANDED_CAPACITIES).unwrap();
    }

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
