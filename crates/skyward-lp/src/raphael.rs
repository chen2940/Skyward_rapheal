//! Validation shared by the Raphael retrofit mount and image writers.
use crate::{ATTR_READONLY, BlockDevice, Extent, Geometry, Group, Metadata};
use anyhow::{Context, Result, ensure};

const MIB: u64 = 1 << 20;
const ALIGNMENT_768_KIB: u32 = 768 * 1024;
pub const LEGACY_CAPACITIES: [u64; 2] = [3584 * MIB, 1536 * MIB];
pub const EXPANDED_CAPACITIES: [u64; 2] = [6144 * MIB, 5120 * MIB];
pub const CUST_POOL_CAPACITIES: [u64; 3] = [LEGACY_CAPACITIES[0], LEGACY_CAPACITIES[1], 1024 * MIB];
pub const EXPANDED_CUST_BYTES: u64 = 8192 * MIB;
const STOCK_CUST_BYTES: u64 = CUST_POOL_CAPACITIES[2];
pub const BOOTSTRAP_BYTES: usize = 1 << 20;
pub const STANDARD_WAITING: &[u8] = b"SKYWARD-RAPHAEL-STANDARD-WAITING-v1\0";

fn empty_layout(capacities: [u64; 2]) -> Result<Metadata> {
    ensure!(capacities.into_iter().all(|size| size > MIB && size.is_multiple_of(4096)),
        "invalid Raphael physical backing capacity");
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

fn empty_cust_pool() -> Result<Metadata> {
    let mut table = empty_layout(LEGACY_CAPACITIES)?;
    table.block_devices.push(BlockDevice {
        partition_name: "cust".into(), first_logical_sector: 2048, alignment: MIB as u32,
        alignment_offset: 0, size: CUST_POOL_CAPACITIES[2],
    });
    Ok(table)
}

fn cust_pool_capacities(capacities: &[u64]) -> bool {
    matches!(capacities, &[system, vendor, cust] if [system, vendor] == LEGACY_CAPACITIES
        && matches!(cust, STOCK_CUST_BYTES | EXPANDED_CUST_BYTES))
}

pub fn is_empty_cust_pool(metadata: &Metadata, capacities: &[u64]) -> bool {
    cust_pool_capacities(capacities) && empty_cust_pool().is_ok_and(|empty| *metadata == empty)
}

pub fn validate_cust_pool_template(template: &Metadata) -> Result<()> {
    let expected = empty_cust_pool()?;
    ensure!(template.geometry == expected.geometry && template.block_devices == expected.block_devices
        && template.header_flags == 0 && template.damaged.is_empty(),
        "unsupported Raphael system/vendor/cust template geometry or backing devices");
    ensure!(template.partitions.iter().all(|partition| partition.extents.is_empty()), "Raphael CUST pool template is not empty");
    validate_extents(template, &CUST_POOL_CAPACITIES)
}

fn validate_cust_pool_backings(current: &Metadata, expected: &Metadata) -> Result<usize> {
    let count = installed_backing_names(current)?.len();
    ensure!(current.geometry == expected.geometry && current.damaged.is_empty(),
        "Raphael LP table is damaged or uses different metadata geometry");
    for (actual, expected) in current.block_devices.iter().zip(&expected.block_devices) {
        ensure!(actual.partition_name == expected.partition_name
            && actual.first_logical_sector == expected.first_logical_sector
            && actual.alignment_offset == expected.alignment_offset
            && actual.size == expected.size
            && (actual.alignment == expected.alignment
                || (matches!(actual.alignment, 8192 | ALIGNMENT_768_KIB) && u64::from(expected.alignment) == MIB)),
            "unexpected Raphael LP backing {actual:?}; template expects {expected:?}");
    }
    Ok(count)
}

pub fn cust_pool_ota_changes(primary: &Metadata, secondary: &Metadata, template: &Metadata,
    capacities: [u64; 3]) -> Result<[Option<Metadata>; 2]>
{
    validate_cust_pool_template(template)?;
    ensure!(cust_pool_capacities(&capacities),
        "Raphael CUST pool requires stock system/vendor and 1 GiB or 8 GiB physical cust; found {capacities:?}");
    let primary_count = installed_backing_names(primary)?.len();
    if !is_empty_layout(primary, LEGACY_CAPACITIES) && !is_empty_cust_pool(primary, &capacities) {
        validate_installed(primary, &capacities[..primary_count])?;
    }
    let plan = |current: &Metadata| -> Result<Option<Metadata>> {
        let count = validate_cust_pool_backings(current, template)?;
        validate_extents(current, &capacities[..count])?;
        if count == capacities.len() {
            return Ok(None);
        }
        let mut updated = current.clone();
        updated.block_devices.push(template.block_devices[count].clone());
        validate_extents(&updated, &capacities)?;
        Ok(Some(updated))
    };
    Ok([plan(primary).context("plan primary Raphael CUST LP update")?,
        plan(secondary).context("plan secondary Raphael CUST LP update")?])
}

pub struct IndependentCust {
    pub tables: [Option<Metadata>; 2],
    pub clear_cust_header: bool,
}

pub fn independent_cust_ota_changes(slots: [&Metadata; 2], capacities: [u64; 3],
    group: &str, limit: u64, partitions: &[(String, u64)]) -> Result<IndependentCust>
{
    let two = [capacities[0], capacities[1]];
    let mut empty = empty_layout(two)?;
    ensure!(cust_pool_capacities(&capacities), "unexpected physical capacities for leaving the Raphael CUST pool");
    let expected = empty_cust_pool()?;
    let mut uses_cust = false;
    let mut has_cust = false;
    for current in slots {
        let count = validate_cust_pool_backings(current, &expected).context("validate installed LP backings while leaving the CUST pool")?;
        validate_extents(current, &capacities[..count])?;
        has_cust |= count == 3;
        uses_cust |= current.partitions.iter().flat_map(|part| &part.extents)
            .any(|extent| matches!(extent, Extent::Linear { device: 2, .. }));
    }
    if !has_cust {
        return Ok(IndependentCust { tables: [None, None], clear_cust_header: false });
    }
    empty.groups.push(Group { name: group.into(), maximum_size: limit });
    for (name, size) in partitions {
        empty.partitions.push(crate::Partition { name: name.clone(), attributes: ATTR_READONLY, group: 1, extents: Vec::new() });
        empty.resize(name, *size).with_context(|| format!("logical {name} does not fit without the CUST backing"))?;
    }
    validate_installed(&empty, &two)?;
    let empty = empty_layout(two)?;
    let tables = slots.map(|current| {
        if uses_cust {
            return (*current != empty).then(|| empty.clone());
        }
        (current.block_devices.len() == 3).then(|| {
            let mut updated = current.clone();
            updated.block_devices.pop();
            updated
        })
    });
    Ok(IndependentCust { tables, clear_cust_header: uses_cust })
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

/// Build an empty 1 MiB LP metadata bootstrap header for a single virtual
/// `system` super backing device of `super_bytes` (used by multi-system
/// dynamic ROM containers inside `userdata`).
pub fn bootstrap_single_super(super_bytes: u64) -> Result<Vec<u8>> {
    ensure!(super_bytes >= 64 * MIB && super_bytes % MIB == 0, "virtual super size must be a multiple of 1 MiB (>= 64 MiB)");
    let table = Metadata {
        geometry: Geometry { metadata_max_size: 65_536, metadata_slot_count: 2, logical_block_size: 4096 },
        major_version: 10,
        minor_version: 0,
        header_flags: 0,
        block_devices: vec![BlockDevice {
            partition_name: "system".into(),
            first_logical_sector: 2048,
            alignment: MIB as u32,
            alignment_offset: 0,
            size: super_bytes,
        }],
        groups: vec![Group { name: "default".into(), maximum_size: 0 }],
        partitions: Vec::new(),
        damaged: Vec::new(),
    };
    crate::check(&table, super_bytes)?;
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

/// Simulate a full OTA's remove_all_groups/add/resize operations without
/// changing the GPT or claiming space outside the LP backing table.
pub fn check_legacy_ota_allocation(current: &Metadata, capacities: [u64; 2],
    group: &str, limit: u64, partitions: &[(String, u64)]) -> Result<()>
{
    ensure!(current.geometry.metadata_slot_count == 2 && current.geometry.logical_block_size == 4096
        && current.damaged.is_empty(), "unexpected or damaged Raphael LP geometry");
    if !is_empty_layout(current, capacities) {
        validate(current, capacities)?;
    }
    validate(&allocate_full_ota(current.clone(), group, limit, partitions)?, capacities)
}

pub fn allocate_full_ota(mut planned: Metadata, group: &str, limit: u64, partitions: &[(String, u64)]) -> Result<Metadata> {
    planned.groups = vec![Group { name: group.into(), maximum_size: limit }];
    planned.partitions.clear();
    for (name, size) in partitions {
        planned.partitions.push(crate::Partition { name: name.clone(), attributes: ATTR_READONLY,
            group: 0, extents: Vec::new() });
        planned.resize(name, *size).with_context(|| format!("Raphael logical {name}: need {size} bytes in the LP pool"))?;
    }
    Ok(planned)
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
    fn cust_pool_accepts_live_legacy_alignments_without_changing_extents() -> Result<()> {
        let template = empty_cust_pool()?;
        let secondary = template.clone();
        let mut primary = template.clone();
        for device in &mut primary.block_devices {
            device.alignment = 8192;
        }
        for (name, spans) in [
            ("system", &[(0, 2048, 2_477_688)][..]),
            ("vendor", &[(0, 2_479_744, 1_378_944)]),
            ("product", &[(0, 3_858_688, 3_481_344), (1, 2048, 2_670_232)]),
            ("odm", &[(1, 2_672_288, 1376)]),
            ("system_ext", &[(1, 2_673_664, 472_064), (2, 2048, 1_817_192)]),
        ] {
            primary.partitions.push(Partition { name: name.into(), attributes: ATTR_READONLY, group: 0,
                extents: spans.iter().map(|&(device, sector, sectors)| Extent::Linear { sectors, device, sector }).collect() });
        }
        let plan = |primary: &Metadata| cust_pool_ota_changes(primary, &secondary, &template, CUST_POOL_CAPACITIES);
        assert_eq!(plan(&primary)?, [None, None]);
        for device in &mut primary.block_devices {
            device.alignment = 786_432;
        }
        assert_eq!(plan(&primary)?, [None, None]);

        let mut invalid = primary.clone();
        invalid.block_devices[2].alignment = 4096;
        assert!(plan(&invalid).is_err());
        invalid = primary.clone();
        invalid.block_devices[2].alignment_offset = 4096;
        assert!(plan(&invalid).is_err());
        invalid = primary.clone();
        invalid.block_devices[2].first_logical_sector += 16;
        assert!(plan(&invalid).is_err());
        invalid = primary.clone();
        invalid.partitions.last_mut().unwrap().extents[1] = Extent::Linear { device: 2, sector: 2048, sectors: 4_194_304 };
        assert!(plan(&invalid).is_err());
        Ok(())
    }

    #[test]
    fn cust_pool_preparation_preserves_slot_layout_and_can_resume() -> Result<()> {
        use std::os::unix::fs::FileExt;

        let path = std::env::temp_dir().join(format!("skyward-raphael-cust-pool-{}", std::process::id()));
        let mut file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
        std::fs::remove_file(path)?;
        file.set_len(LEGACY_CAPACITIES[0])?;
        file.write_all_at(&bootstrap(LEGACY_CAPACITIES)?, 0)?;

        let secondary = crate::read_from(&file, 1)?;
        let mut primary = secondary.clone();
        primary.block_devices[0].alignment = 786_432;
        primary.block_devices[1].alignment = 8192;
        for (device, name) in ["system", "vendor"].into_iter().enumerate() {
            primary.partitions.push(Partition { name: name.into(), attributes: ATTR_READONLY, group: 0,
                extents: vec![Extent::Linear { sectors: 2048, device, sector: 2048 }] });
        }
        crate::write_to(&mut file, &primary, &[0])?;

        let template = empty_cust_pool()?;
        let [updated_primary, updated_secondary] = cust_pool_ota_changes(&primary, &secondary, &template, CUST_POOL_CAPACITIES)?;
        let updated_primary = updated_primary.unwrap();
        let updated_secondary = updated_secondary.unwrap();
        let mut original = updated_primary.clone();
        original.block_devices.pop();
        assert_eq!(original, primary);
        assert!(is_empty_cust_pool(&updated_secondary, &CUST_POOL_CAPACITIES));

        let mut wrong_template = template.clone();
        wrong_template.block_devices[2].alignment_offset = 4096;
        assert!(cust_pool_ota_changes(&primary, &secondary, &wrong_template, CUST_POOL_CAPACITIES).is_err());
        wrong_template = template.clone();
        wrong_template.block_devices[0].alignment = 786_432;
        assert!(cust_pool_ota_changes(&primary, &secondary, &wrong_template, CUST_POOL_CAPACITIES).is_err());
        let mut expanded = CUST_POOL_CAPACITIES;
        expanded[2] = EXPANDED_CUST_BYTES;
        assert_eq!(cust_pool_ota_changes(&primary, &secondary, &template, expanded)?,
            [Some(updated_primary.clone()), Some(updated_secondary.clone())]);
        let mut wrong_capacities = CUST_POOL_CAPACITIES;
        wrong_capacities[2] *= 4;
        assert!(cust_pool_ota_changes(&primary, &secondary, &template, wrong_capacities).is_err());
        let mut damaged = secondary.clone();
        damaged.damaged.push("primary slot 1".into());
        assert!(cust_pool_ota_changes(&primary, &damaged, &template, CUST_POOL_CAPACITIES).is_err());
        assert_eq!(crate::read_from(&file, 0)?, primary);
        assert_eq!(crate::read_from(&file, 1)?, secondary);

        crate::write_to(&mut file, &updated_primary, &[0])?;
        let after_primary = crate::read_from(&file, 0)?;
        let after_secondary = crate::read_from(&file, 1)?;
        assert_eq!(cust_pool_ota_changes(&after_primary, &after_secondary, &template, CUST_POOL_CAPACITIES)?,
            [None, Some(updated_secondary.clone())]);
        crate::write_to(&mut file, &updated_secondary, &[1])?;
        assert_eq!(cust_pool_ota_changes(&after_primary, &crate::read_from(&file, 1)?, &template, CUST_POOL_CAPACITIES)?, [None, None]);
        Ok(())
    }

    #[test]
    fn independent_cust_keeps_unused_rom_extents_and_resets_used_pool() -> Result<()> {
        use std::os::unix::fs::FileExt;

        let mut capacities = CUST_POOL_CAPACITIES;
        capacities[2] = EXPANDED_CUST_BYTES;
        let secondary = empty_cust_pool()?;
        let mut primary = secondary.clone();
        primary.block_devices[0].alignment = 786_432;
        let partitions = [("system".to_string(), 2 << 30), ("vendor".to_string(), 1 << 30)];
        for (device, (name, _)) in partitions.iter().enumerate() {
            primary.partitions.push(Partition { name: name.clone(), attributes: ATTR_READONLY, group: 0,
                extents: vec![Extent::Linear { sectors: 2048, device, sector: 2048 }] });
        }
        let plan = |primary: &Metadata, secondary: &Metadata, partitions: &[(String, u64)]| {
            independent_cust_ota_changes([primary, secondary], capacities, "full_rom", 6 << 30, partitions)
        };
        let unused = plan(&primary, &secondary, &partitions)?;
        assert!(!unused.clear_cust_header);
        let mut without_cust = primary.clone();
        without_cust.block_devices.pop();
        assert_eq!(unused.tables[0].as_ref(), Some(&without_cust));
        assert!(is_empty_layout(unused.tables[1].as_ref().unwrap(), LEGACY_CAPACITIES));

        primary.partitions[0].extents.push(Extent::Linear { sectors: 2048, device: 2, sector: 2048 });
        let mut damaged = secondary.clone();
        damaged.damaged.push("LP copy".into());
        assert!(plan(&primary, &damaged, &partitions).is_err());
        let too_large = [("system".into(), 5 << 30), ("vendor".into(), 1 << 30)];
        assert!(plan(&primary, &secondary, &too_large).is_err());
        let used = plan(&primary, &secondary, &partitions)?;
        assert!(used.clear_cust_header);

        let path = std::env::temp_dir().join(format!("skyward-raphael-independent-cust-{}", std::process::id()));
        let mut file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
        std::fs::remove_file(path)?;
        file.set_len(capacities[0])?;
        file.write_all_at(&bootstrap(LEGACY_CAPACITIES)?, 0)?;
        crate::write_to(&mut file, &primary, &[0])?;
        crate::write_to(&mut file, &secondary, &[1])?;
        let [Some(new_primary), Some(new_secondary)] = used.tables else { panic!("both slots need to change") };
        crate::write_to(&mut file, &new_secondary, &[1])?;
        let retry = plan(&crate::read_from(&file, 0)?, &crate::read_from(&file, 1)?, &partitions)?;
        assert_eq!(retry.tables, [Some(new_primary.clone()), None]);
        crate::write_to(&mut file, &new_primary, &[0])?;
        crate::verify_copies(&file, &new_primary)?;
        assert_eq!(plan(&new_primary, &new_secondary, &partitions)?.tables, [None, None]);
        let [Some(readded), _] = cust_pool_ota_changes(&new_primary, &new_secondary, &secondary, capacities)? else {
            panic!("CUST should be reusable without changing the expanded physical partition")
        };
        assert_eq!(readded.block_devices[2].size, STOCK_CUST_BYTES);
        assert!(is_empty_cust_pool(&readded, &capacities));
        Ok(())
    }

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
        for capacities in [LEGACY_CAPACITIES, EXPANDED_CAPACITIES, [5120 * MIB, 7168 * MIB]] {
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
        assert!(bootstrap([EXPANDED_CAPACITIES[0], MIB]).is_err());
        assert!(bootstrap([EXPANDED_CAPACITIES[0], LEGACY_CAPACITIES[1] - 1]).is_err());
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
