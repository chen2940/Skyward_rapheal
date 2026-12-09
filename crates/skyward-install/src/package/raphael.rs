use super::{MAX_UPDATER_SCRIPT, UPDATER_SCRIPT};
use anyhow::{Context, Result, bail, ensure};
use skyward_lp::{Metadata, raphael};
#[cfg(test)]
use skyward_lp::{ATTR_READONLY, Group, Partition};
use std::io::{Read, Seek};
use zip::ZipArchive;

const BLOCK: u64 = 4096;
const OP_LIST: &str = "dynamic_partitions_op_list";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RetrofitScript {
    Ordinary,
    Magisk,
    Dynamic(Dynamic),
    CustPool(Metadata),
    LegacyCustResize,
    Static([u64; 2]),
}

#[cfg(test)]
impl RetrofitScript {
    pub(crate) fn check_waiting_for_rom(&self, waiting: bool) -> Result<()> {
        ensure!(!waiting || matches!(self, Self::Dynamic(_) | Self::CustPool(_) | Self::Static(_)),
            "Raphael is waiting for a full ROM matching the selected layout; install it before add-ons");
        Ok(())
    }

    pub(crate) fn check_profile(&self, dynamic: bool, standard: bool) -> Result<()> {
        match self {
            Self::Dynamic(_) | Self::CustPool(_) => ensure!(dynamic, "this Raphael ROM needs the dynamic Recovery profile and an existing retrofit layout"),
            Self::Static(_) => ensure!(standard, "this Raphael ROM requires the standard Recovery and physical system/vendor partitions"),
            Self::Ordinary | Self::Magisk | Self::LegacyCustResize => {}
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Dynamic {
    pub(crate) group: String,
    pub(crate) limit: u64,
    pub(crate) partitions: Vec<(String, u64)>,
    pub(crate) cust_bytes: Option<u64>,
    pub(crate) install_scratch: Option<u64>,
}

pub(super) fn has_dynamic_ops<R: Read + Seek>(zip: &ZipArchive<R>) -> bool {
    zip.file_names().flatten().any(|name| name.rsplit('/').next() == Some(OP_LIST))
}

fn read<R: Read + Seek>(zip: &mut ZipArchive<R>, name: &str, limit: u64) -> Result<Vec<u8>> {
    let mut entry = zip.by_name(name).with_context(|| format!("open {name}"))?;
    ensure!(entry.is_file() && !entry.is_symlink() && entry.size() <= limit, "invalid or oversized {name}");
    let mut bytes = Vec::new();
    (&mut entry).take(limit + 1).read_to_end(&mut bytes).with_context(|| format!("read {name}"))?;
    ensure!(bytes.len() as u64 == entry.size(), "wrong length for {name}");
    Ok(bytes)
}

pub(super) fn cust_pool<R: Read + Seek>(zip: &mut ZipArchive<R>) -> Result<Option<Metadata>> {
    const TEMPLATE: &str = "unsparse_super_empty.img";
    if zip.index_for_name(OP_LIST).is_none() || zip.index_for_name(TEMPLATE).is_none() || zip.index_for_name(UPDATER_SCRIPT).is_none() {
        return Ok(None);
    }
    let script = read(zip, UPDATER_SCRIPT, MAX_UPDATER_SCRIPT)?;
    let call = format!("update_dynamic_partitions(package_extract_file(\"{OP_LIST}\"),package_extract_file(\"{TEMPLATE}\"))");
    let uses_template = String::from_utf8_lossy(&script).lines().filter(|line| !line.trim_start().starts_with('#'))
        .flat_map(str::chars).filter(|ch| !ch.is_ascii_whitespace()).collect::<String>().contains(&call);
    if !uses_template {
        return Ok(None);
    }
    let template = skyward_lp::read_image_bytes(&read(zip, TEMPLATE, 1 << 20)?)?;
    if !template.block_devices.iter().map(|device| device.partition_name.as_str()).eq(["system", "vendor", "cust"]) {
        return Ok(None);
    }
    raphael::validate_cust_pool_template(&template)?;
    Ok(Some(template))
}

pub(super) fn identify<R: Read + Seek>(zip: &mut ZipArchive<R>) -> Result<RetrofitScript> {
    if ["sgdisk", "vbmeta.img", UPDATER_SCRIPT, super::UPDATE_BINARY].into_iter().all(|name| zip.index_for_name(name).is_some()) {
        let binary = zip.by_name(super::UPDATE_BINARY)?;
        let small = binary.size() <= 64 << 10;
        drop(binary);
        if small {
            let bytes = read(zip, super::UPDATE_BINARY, 64 << 10)?;
            let script = String::from_utf8_lossy(&bytes);
            if script.starts_with("#!") && ["/dev/block/sda", "--delete=30", "--delete=31", "--change-name=30:cust",
                "--change-name=31:userdata", "+8G"].into_iter().all(|token| script.contains(token)) {
                return Ok(RetrofitScript::LegacyCustResize);
            }
        }
    }
    let script = if zip.index_for_name(UPDATER_SCRIPT).is_some() {
        String::from_utf8_lossy(&read(zip, UPDATER_SCRIPT, MAX_UPDATER_SCRIPT)?).into_owned()
    } else {
        String::new()
    };
    let mut op_lists = Vec::new();
    for name in zip.file_names() {
        let name = name?;
        if name.rsplit('/').next() == Some(OP_LIST) {
            op_lists.push(name.into_owned());
        }
    }
    if !op_lists.is_empty() {
        let [ops] = op_lists.as_slice() else { bail!("expected exactly one Raphael dynamic partition operation list") };
        let prefix = ops.strip_suffix(OP_LIST).expect("matched the operation list basename");
        ensure!(script.contains(&format!("update_dynamic_partitions(package_extract_file(\"{ops}\"))")),
            "the updater does not use the recognized Raphael operation list");
        let dummy = read(zip, &format!("{prefix}super_dummy.img"), 1 << 20)?;
        let template = skyward_lp::read_with(|offset, size| {
            let start = usize::try_from(offset)?;
            let end = start.checked_add(size).context("invalid LP template offset")?;
            Ok(dummy.get(start..end).context("truncated LP template")?.to_vec())
        }, 0)?;
        ensure!(raphael::legacy_backing_sizes(&template), "unsupported Raphael dynamic backing template");
        let mut plan = dynamic(&read(zip, ops, 64 << 10)?)?;
        for (name, size) in &plan.partitions {
            let end = transfer(zip, &format!("{prefix}{name}"))?;
            ensure!(end <= *size, "{name} transfer list writes through byte {end}, beyond its {size}-byte logical partition");
        }
        let compact: String = script.chars().filter(|ch| !ch.is_ascii_whitespace()).collect();
        let names = zip.file_names().map(|name| name.map(|name| name.into_owned())).collect::<Result<Vec<_>, _>>()?;
        for name in names {
            let base = name.rsplit('/').next().unwrap_or_default();
            if matches!(base, "cust.img" | "cust2.img") && ["/dev/block/bootdevice/by-name/cust", "/dev/block/by-name/cust"].iter()
                .any(|destination| compact.contains(&format!("package_extract_file(\"{name}\",\"{destination}\")"))) {
                let entry = zip.by_name(&name)?;
                ensure!(entry.is_file() && !entry.is_symlink() && entry.size() > 0, "invalid Raphael CUST image");
                plan.cust_bytes = Some(plan.cust_bytes.unwrap_or(0).max(entry.size()));
            }
        }
        if prefix == "super/" {
            let cust = "install/firmware-update/cust.img";
            ensure!(script.contains("package_extract_dir(\"install\", \"/tmp/install\")")
                && script.contains(&format!("package_extract_file(\"{cust}\", \"/dev/block/bootdevice/by-name/cust\")")),
                "unrecognized Raphael super ROM scratch or physical CUST write");
            let entry = zip.by_name(cust)?;
            ensure!(entry.is_file() && !entry.is_symlink() && entry.size() > 0, "invalid Raphael CUST image");
            plan.cust_bytes = Some(plan.cust_bytes.unwrap_or(0).max(entry.size()));
            drop(entry);
            let mut bytes = 0u64;
            for index in 0..zip.len() {
                let entry = zip.by_index(index)?;
                if entry.name()?.starts_with("install/") {
                    ensure!(!entry.is_symlink() && entry.enclosed_name().is_some(), "unsafe Raphael install staging path");
                    bytes = bytes.checked_add(entry.size()).context("Raphael install scratch size overflow")?;
                }
            }
            plan.install_scratch = Some(bytes);
        }
        return Ok(RetrofitScript::Dynamic(plan));
    }
    if ["system", "vendor"].iter().any(|name| zip.index_for_name(&format!("{name}.transfer.list")).is_some()) {
        if zip.index_for_name(super::METADATA).is_some() {
            let metadata = read(zip, super::METADATA, 64 << 10)?;
            let metadata = std::str::from_utf8(&metadata)?;
            ensure!(metadata.lines().any(|line| line == "pre-device=raphael"), "static OTA metadata does not name Raphael");
        }
        for name in ["system", "vendor"] {
            ensure!(script.contains(&format!("block_image_update(\"/dev/block/bootdevice/by-name/{name}\", package_extract_file(\"{name}.transfer.list\")")),
                "the updater does not use the recognized Raphael physical {name} transfer list");
        }
        return Ok(RetrofitScript::Static([transfer(zip, "system")?, transfer(zip, "vendor")?]));
    }
    let magisk = script.lines().next().is_some_and(|line| line.trim() == "#MAGISK")
        && (zip.index_for_name("module.prop").is_some()
            || (zip.index_for_name("assets/boot_patch.sh").is_some()
                && zip.index_for_name("assets/util_functions.sh").is_some()));
    Ok(if magisk { RetrofitScript::Magisk } else { RetrofitScript::Ordinary })
}

fn dynamic(bytes: &[u8]) -> Result<Dynamic> {
    let mut lines = std::str::from_utf8(bytes)?.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#'));
    ensure!(lines.next() == Some("remove_all_groups"), "only full Raphael dynamic ROMs are supported");
    let header: Vec<_> = lines.next().context("missing Raphael dynamic group")?.split_whitespace().collect();
    let ["add_group", group, limit] = header.as_slice() else { bail!("expected a single Raphael dynamic group") };
    ensure!(matches!(*group, "raphael_dynamic_partitions" | "qti_dynamic_partitions"), "unrecognized Raphael dynamic group {group}");
    let limit: u64 = limit.parse().context("invalid Raphael dynamic group capacity")?;
    ensure!(limit > 0 && limit.is_multiple_of(BLOCK) && limit <= raphael::EXPANDED_CAPACITIES.iter().sum(),
        "invalid Raphael dynamic group capacity {limit}");
    let mut added = Vec::new();
    let mut partitions = Vec::new();
    let mut used = 0u64;
    for line in lines {
        let words: Vec<_> = line.split_whitespace().collect();
        match words.as_slice() {
            ["add", name, dest] if dest == group && partitions.is_empty() => {
                ensure!(matches!(*name, "system" | "vendor" | "odm" | "product" | "system_ext") && !added.contains(name),
                    "unknown or duplicate Raphael logical partition {name}");
                added.push(*name);
            }
            ["resize", name, size] if added.contains(name) && !partitions.iter().any(|(other, _)| other == name) => {
                let size: u64 = size.parse().context("invalid Raphael partition size")?;
                ensure!(size > 0 && size.is_multiple_of(BLOCK), "invalid size for Raphael logical {name}: {size}");
                used = used.checked_add(size).context("Raphael logical partition size overflow")?;
                ensure!(used <= limit, "Raphael logical partitions exceed their group capacity");
                partitions.push((name.to_string(), size));
            }
            _ => bail!("unsupported Raphael dynamic operation: {line}"),
        }
    }
    ensure!(added.contains(&"system") && added.contains(&"vendor") && partitions.len() == added.len(),
        "incomplete Raphael logical partition sizes");
    Ok(Dynamic { group: group.to_string(), limit, partitions, cust_bytes: None, install_scratch: None })
}

#[cfg(test)]
impl Dynamic {
    fn check_allocation(&self, mut planned: Metadata) -> Result<Metadata> {
        planned.groups = vec![Group { name: self.group.clone(), maximum_size: self.limit }];
        planned.partitions.clear();
        for (name, size) in &self.partitions {
            planned.partitions.push(Partition { name: name.clone(), attributes: ATTR_READONLY, group: 0, extents: Vec::new() });
            planned.resize(name, *size).with_context(|| format!("Raphael logical {name}: need {size} bytes on this layout"))?;
        }
        Ok(planned)
    }

    pub(crate) fn check(&self, current: Metadata, capacities: [u64; 2]) -> Result<()> {
        let bootstrap = raphael::is_empty_layout(&current, capacities);
        if !bootstrap {
            raphael::validate(&current, capacities)?;
        }
        ensure!(current.geometry.metadata_slot_count == 2 && u64::from(current.geometry.logical_block_size) == BLOCK
            && current.damaged.is_empty(), "unexpected or damaged Raphael LP geometry");
        let planned = match capacities {
            raphael::LEGACY_CAPACITIES => {
                ensure!(raphael::legacy_backing_sizes(&current), "unrecognized Raphael legacy logical partition table");
                current
            }
            raphael::EXPANDED_CAPACITIES => raphael::expand_legacy_backing_sizes(&current, capacities)?.unwrap_or(current),
            _ => bail!("unsupported Raphael backing capacities: system {} bytes, vendor {} bytes", capacities[0], capacities[1]),
        };
        raphael::validate(&self.check_allocation(planned)?, capacities)
    }
}

#[cfg(test)]
fn check_static(required: [u64; 2], capacities: [u64; 2]) -> Result<()> {
    ensure!(matches!(capacities, raphael::LEGACY_CAPACITIES | raphael::EXPANDED_CAPACITIES),
        "unsupported Raphael backing capacities: system {} bytes, vendor {} bytes", capacities[0], capacities[1]);
    for ((name, required), capacity) in ["system", "vendor"].into_iter().zip(required).zip(capacities) {
        ensure!(required <= capacity, "Raphael physical {name}: ZIP addresses {required} bytes, device has only {capacity} bytes");
    }
    Ok(())
}

fn transfer<R: Read + Seek>(zip: &mut ZipArchive<R>, path: &str) -> Result<u64> {
    let list = format!("{path}.transfer.list");
    let bytes = read(zip, &list, 512 << 10)?;
    let mut lines = std::str::from_utf8(&bytes)?.lines();
    ensure!(matches!(lines.next(), Some("3" | "4")), "unsupported transfer list version: {list}");
    let total: u64 = lines.next().context("missing transfer block count")?.parse()?;
    ensure!(lines.next() == Some("0") && lines.next() == Some("0"), "incremental transfer lists are not supported: {list}");
    let mut end = 0u64;
    let mut new = 0u64;
    let mut zero = 0u64;
    for line in lines {
        let mut words = line.split_whitespace();
        let command = words.next().context("missing transfer command")?;
        ensure!(matches!(command, "new" | "zero" | "erase"), "unsupported transfer command {command}");
        let ranges: Vec<u64> = words.next().context("missing transfer ranges")?.split(',').map(str::parse).collect::<Result<_, _>>()?;
        ensure!(words.next().is_none() && ranges.len() >= 3 && ranges[0] == (ranges.len() - 1) as u64 && ranges[0].is_multiple_of(2),
            "invalid transfer ranges in {list}");
        for &[first, stop] in ranges[1..].as_chunks::<2>().0 {
            ensure!(first < stop, "empty or reversed transfer range in {list}");
            end = end.max(stop);
            let written = match command { "new" => &mut new, "zero" => &mut zero, _ => continue };
            *written = written.checked_add(stop - first).context("transfer count overflow")?;
        }
    }
    ensure!(new > 0 && new.checked_add(zero) == Some(total), "unexpected transfer block count for {path}");
    let raw = format!("{path}.new.dat");
    let compressed = format!("{path}.new.dat.br");
    let entry = match (zip.index_for_name(&raw), zip.index_for_name(&compressed)) {
        (Some(index), None) | (None, Some(index)) => zip.by_index(index)?,
        _ => bail!("expected exactly one transfer data stream for {path}"),
    };
    ensure!(entry.is_file() && !entry.is_symlink() && entry.size() > 0, "invalid transfer data for {path}");
    if entry.name()?.as_ref() == raw {
        ensure!(new.checked_mul(BLOCK) == Some(entry.size()), "wrong raw transfer data size for {path}");
    }
    end.checked_mul(BLOCK).context("transfer range byte overflow")
}

#[cfg(test)]
mod tests {
    use super::*;
    use skyward_lp::{BlockDevice, Extent, Geometry};

    fn fixture() -> Metadata {
        Metadata {
            geometry: Geometry { metadata_max_size: 65_536, metadata_slot_count: 2, logical_block_size: 4096 },
            major_version: 10,
            minor_version: 0,
            header_flags: 0,
            block_devices: ["system", "vendor"].into_iter().zip(raphael::LEGACY_CAPACITIES).map(|(name, size)| BlockDevice {
                partition_name: name.into(), first_logical_sector: 2048, alignment: 1_048_576, alignment_offset: 0, size,
            }).collect(),
            groups: vec![Group { name: "default".into(), maximum_size: 0 }],
            partitions: ["system", "vendor"].into_iter().enumerate().map(|(device, name)| Partition {
                name: name.into(), attributes: ATTR_READONLY, group: 0,
                extents: vec![Extent::Linear { sectors: 2048, device, sector: 2048 }],
            }).collect(),
            damaged: Vec::new(),
        }
    }

    #[test]
    #[ignore = "requires the original EvolutionX ZIP, opened read-only"]
    fn evolutionx_cust_pool_uses_the_original_zip() -> Result<()> {
        let root = std::env::var_os("SKYWARD_RAPHAEL_ROM_DIR").context("set SKYWARD_RAPHAEL_ROM_DIR")?;
        let path = std::path::PathBuf::from(root).join("EvolutionX-16.0-20260710-raphael-11.9-Official.zip");
        let open = || std::fs::File::open(&path).map(std::io::BufReader::new);
        let (dynamic_marker, preparation) = super::super::raphael_script(open()?)?;
        assert!(dynamic_marker);
        let RetrofitScript::CustPool(template) = preparation else { bail!("EvolutionX did not select the CUST pool") };
        let mut zip = super::super::open_zip(open()?)?;
        let plan = dynamic(&read(&mut zip, OP_LIST, 64 << 10)?)?;
        assert_eq!(plan.partitions.iter().map(|(_, bytes)| bytes).sum::<u64>(), 6_297_006_080);
        assert!(plan.check_allocation(fixture()).is_err());
        let allocated = plan.check_allocation(template.clone())?;
        raphael::validate_installed(&allocated, &raphael::CUST_POOL_CAPACITIES)?;
        assert!(allocated.partitions.iter().flat_map(|partition| &partition.extents)
            .any(|extent| matches!(extent, Extent::Linear { device: 2, .. })));
        for (name, expected_cust) in [("Raphael_MIUI14_3.8_by_KameYuki.zip", false), ("Raphael_ColorOS16.0.7.200.PLZ110_dynamic_Test16.zip", true)] {
            let package = path.with_file_name(name);
            let (true, RetrofitScript::Dynamic(legacy)) = super::super::raphael_script(std::io::BufReader::new(std::fs::File::open(package)?))? else {
                bail!("{name} did not select the independent CUST preparation");
            };
            assert_eq!(legacy.cust_bytes.is_some(), expected_cust, "{name}");
            let mut capacities = raphael::CUST_POOL_CAPACITIES;
            if expected_cust {
                capacities[2] = raphael::EXPANDED_CUST_BYTES;
            }
            let changes = raphael::independent_cust_ota_changes([&allocated, &allocated], capacities,
                &legacy.group, legacy.limit, &legacy.partitions)?;
            assert!(changes.clear_cust_header, "{name}");
            assert!(changes.tables.iter().all(|slot| slot.as_ref().is_some_and(|metadata| raphael::is_empty_layout(metadata, raphael::LEGACY_CAPACITIES))));
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires the original crDroid ZIP, opened read-only"]
    fn crdroid_cust_pool_uses_the_original_zip() -> Result<()> {
        let root = std::env::var_os("SKYWARD_RAPHAEL_ROM_DIR").context("set SKYWARD_RAPHAEL_ROM_DIR")?;
        let path = std::path::PathBuf::from(root).join("crDroidAndroid-16.0-20260831-raphael-v12.11.zip");
        let open = || std::fs::File::open(&path).map(std::io::BufReader::new);
        let (true, RetrofitScript::CustPool(template)) = super::super::raphael_script(open()?)? else {
            bail!("crDroid did not select the CUST pool");
        };
        let mut zip = super::super::open_zip(open()?)?;
        let allocated = dynamic(&read(&mut zip, OP_LIST, 64 << 10)?)?.check_allocation(template)?;
        raphael::validate_installed(&allocated, &raphael::CUST_POOL_CAPACITIES)
    }

    #[test]
    fn dynamic_rom_may_span_both_backing_devices_but_not_exceed_the_layout() {
        let plan = dynamic(b"remove_all_groups\nadd_group raphael_dynamic_partitions 5364514816\nadd system raphael_dynamic_partitions\nadd vendor raphael_dynamic_partitions\nresize system 3980472320\nresize vendor 692764672\n").unwrap();
        assert!(plan.check(fixture(), raphael::LEGACY_CAPACITIES).is_ok());
        assert!(plan.check(fixture(), raphael::EXPANDED_CAPACITIES).is_ok());
        assert!(plan.check(fixture(), [raphael::LEGACY_CAPACITIES[0], raphael::EXPANDED_CAPACITIES[1]]).is_err());
        let too_large = Dynamic { limit: 6 << 30, partitions: vec![("system".into(), 5 << 30), ("vendor".into(), 1 << 20)], ..plan };
        assert!(too_large.check(fixture(), raphael::LEGACY_CAPACITIES).is_err());
        assert!(too_large.check(fixture(), raphael::EXPANDED_CAPACITIES).is_ok());
        assert!(dynamic(b"remove_all_groups\nadd_group qti_dynamic_partitions 4096\nadd system qti_dynamic_partitions\nadd vendor qti_dynamic_partitions\nresize system 4096\nresize vendor 4096").is_err());
    }

    #[test]
    fn roms_require_matching_profiles() {
        let dynamic = RetrofitScript::Dynamic(dynamic(b"remove_all_groups\nadd_group qti_dynamic_partitions 8192\nadd system qti_dynamic_partitions\nadd vendor qti_dynamic_partitions\nresize system 4096\nresize vendor 4096").unwrap());
        let standard = RetrofitScript::Static([4096; 2]);
        assert!(dynamic.check_profile(true, false).is_ok());
        assert!(dynamic.check_profile(false, true).is_err());
        assert!(standard.check_profile(false, true).is_ok());
        assert!(standard.check_profile(true, false).is_err());
        for script in [dynamic, standard] {
            assert!(script.check_profile(false, false).is_err());
            assert!(script.check_waiting_for_rom(true).is_ok());
            assert!(script.check_waiting_for_rom(false).is_ok());
        }
        for script in [RetrofitScript::Ordinary, RetrofitScript::Magisk] {
            assert!(script.check_profile(true, false).is_ok());
            assert!(script.check_profile(false, true).is_ok());
            assert!(script.check_waiting_for_rom(false).is_ok());
            assert!(script.check_waiting_for_rom(true).is_err());
        }
    }

    #[test]
    fn static_rom_fits_only_recognized_layouts() {
        let bigger = [4 << 30, 1 << 30];
        assert!(check_static(bigger, raphael::LEGACY_CAPACITIES).is_err());
        assert!(check_static(bigger, raphael::EXPANDED_CAPACITIES).is_ok());
        assert!(check_static(bigger, [raphael::EXPANDED_CAPACITIES[0], raphael::LEGACY_CAPACITIES[1]]).is_err());
    }

    #[test]
    #[ignore = "requires the original Raphael ZIPs, opened read-only"]
    fn original_mindows_roms() {
        use std::fs::File;
        use std::io::BufReader;
        use std::path::PathBuf;

        let root = PathBuf::from(std::env::var_os("SKYWARD_RAPHAEL_ROM_DIR").expect("set SKYWARD_RAPHAEL_ROM_DIR"));
        let inspect = |name: &str| {
            let open = || BufReader::new(File::open(root.join(name)).unwrap());
            for retrofit in [false, true] {
                assert_eq!(super::super::identify_for(open(), retrofit).unwrap(), super::super::Package::Script, "{name}");
            }
            super::super::retrofit_script(open())
        };
        for name in ["Raphael_MIUI14_3.8_by_KameYuki.zip", "Raphael_HyperOS2_R8.7_KameYuki.zip", "Raphael_HyperOS4.0.0.16_V2.5_KameYuki.zip", "Raphael_ColorOS16.0.7.200.PLZ110_dynamic_Test16.zip"] {
            let input = BufReader::new(File::open(root.join(name)).unwrap());
            assert!(super::super::raphael_script(input).unwrap().0, "{name}");
            let script = inspect(name).unwrap_or_else(|error| panic!("{name}: {error:#}"));
            script.check_waiting_for_rom(true).unwrap();
            script.check_profile(true, false).unwrap();
            assert!(script.check_profile(false, true).is_err(), "{name}");
            let RetrofitScript::Dynamic(plan) = script else { panic!("not dynamic: {name}") };
            if name.contains("ColorOS") {
                assert_eq!(plan.cust_bytes, Some(3_859_906_560));
                assert!(plan.install_scratch.unwrap() > plan.cust_bytes.unwrap());
            }
            for capacities in [raphael::LEGACY_CAPACITIES, raphael::EXPANDED_CAPACITIES] {
                plan.check(fixture(), capacities).unwrap_or_else(|error| panic!("{name} on {capacities:?}: {error:#}"));
                let prefix = raphael::bootstrap(capacities).unwrap();
                let empty = skyward_lp::read_with(|offset, size| Ok(prefix[offset as usize..offset as usize + size].to_vec()), 0).unwrap();
                plan.check(empty.clone(), capacities).unwrap_or_else(|error| panic!("{name} on empty {capacities:?}: {error:#}"));
                let mut damaged = empty;
                damaged.damaged.push("slot checksum".into());
                assert!(plan.check(damaged, capacities).is_err());
            }
            let expanded = raphael::expand_legacy_backing_sizes(&fixture(), raphael::EXPANDED_CAPACITIES).unwrap().unwrap();
            plan.check(expanded, raphael::EXPANDED_CAPACITIES).unwrap();
        }
        for (name, fits_stock) in [("miui_RAPHAEL_V12.5.6.0.RFKCNXM_f5fe3b4a6f_11.0.zip", true), ("红米K20Pro_Flyme10-白日做梦第二版-By_wwrrj.zip", false)] {
            let script = inspect(name).unwrap_or_else(|error| panic!("{name}: {error:#}"));
            script.check_waiting_for_rom(true).unwrap();
            script.check_profile(false, true).unwrap();
            assert!(script.check_profile(true, false).is_err(), "{name}");
            let RetrofitScript::Static(required) = script else { panic!("not static: {name}") };
            assert_eq!(check_static(required, raphael::LEGACY_CAPACITIES).is_ok(), fits_stock, "{name}");
            check_static(required, raphael::EXPANDED_CAPACITIES).unwrap();
        }
        assert_eq!(inspect("K20PRO扩容SYSTEM至6GB.zip").unwrap(), RetrofitScript::Ordinary);
        assert_eq!(inspect("K20P扩容cust至8GB.zip").unwrap(), RetrofitScript::LegacyCustResize);
    }
}
