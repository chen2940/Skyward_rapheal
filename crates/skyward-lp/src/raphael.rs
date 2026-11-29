//! Validation shared by the Raphael retrofit mount and image writers.
use crate::{ATTR_READONLY, Extent, Metadata};
use anyhow::{Context, Result, ensure};

pub fn validate(md: &Metadata, capacities: [u64; 2]) -> Result<()> {
    let [system, vendor] = md.block_devices.as_slice() else {
        anyhow::bail!("Raphael retrofit requires exactly two LP backing devices");
    };
    ensure!(system.partition_name == "system" && vendor.partition_name == "vendor" && md.header_flags == 0,
        "unexpected Raphael retrofit backing devices or LP flags");
    for (device, capacity) in md.block_devices.iter().zip(capacities) {
        // This community table can describe less space than the corresponding GPT entries.
        ensure!(device.size <= capacity, "LP backing device {} exceeds its GPT capacity", device.partition_name);
    }
    let mut ranges = [Vec::new(), Vec::new()];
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
    for name in ["system", "vendor"] {
        ensure!(md.partition(name).is_some_and(|part| !part.extents.is_empty()), "missing logical {name}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BlockDevice, Geometry, Group, Partition};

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
