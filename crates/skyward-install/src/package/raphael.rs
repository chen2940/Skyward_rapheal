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

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ScriptRequirements {
    pub(crate) twrp: bool,
    pub(crate) raw_disk_restore: bool,
    pub(crate) edits_gpt: bool,
}

pub(super) fn script_requirements<R: Read + Seek>(zip: &mut ZipArchive<R>) -> Result<ScriptRequirements> {
    const LIMIT: u64 = 64 << 10;
    let binary = zip.by_name(super::UPDATE_BINARY)?;
    if binary.size() > LIMIT || !binary.is_file() || binary.is_symlink() {
        return Ok(ScriptRequirements::default());
    }
    drop(binary);
    let bytes = read(zip, super::UPDATE_BINARY, LIMIT)?;
    let Ok(script) = std::str::from_utf8(&bytes) else { return Ok(ScriptRequirements::default()) };
    if !script.starts_with("#!") {
        return Ok(ScriptRequirements::default());
    }
    let twrp = script.lines().any(|line| {
        let line = line.trim();
        line.starts_with("command -v twrp >/dev/null || fail ")
            || line.starts_with("command -v twrp >/dev/null 2>&1 || fail ")
    });
    let edits_gpt = edits_gpt(script);
    // These files have .gz names, but contain raw GPT sectors. Only match
    // literal whole-LUN redirection of a matching raw GPT payload.
    let mut raw_disk_restore = false;
    for line in script.lines() {
        let Some((input, target)) = line.trim().split_once('>') else { continue };
        let Some(path) = input.trim().strip_prefix("cat /tmp/") else { continue };
        if !matches!(target.trim(), "/dev/block/sda" | "/dev/block/sde")
            || path.is_empty() || path.contains(['/', '\\']) || !path.as_bytes().iter().all(|&b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
            continue;
        }
        if let Ok(mut payload) = zip.by_name(path) {
            let mut prefix = [0; 4104];
            if payload.is_file() && !payload.is_symlink() && payload.size() >= prefix.len() as u64 {
                payload.read_exact(&mut prefix)?;
                raw_disk_restore |= [512, 4096].into_iter().any(|offset| &prefix[offset..offset + 8] == b"EFI PART");
            }
        }
    }
    Ok(ScriptRequirements { twrp, raw_disk_restore, edits_gpt })
}

fn edits_gpt(script: &str) -> bool {
    let script = script.replace("\\\n", " ");
    let active = || script.lines().filter(|line| !line.trim_start().starts_with('#'));
    let uses_tool = |line: &str, tool: &str| {
        line.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_').any(|word| word == tool)
    };
    let writes = |tool: &str, choices: &[&str]| {
        let aliases: Vec<_> = active().filter_map(|line| {
            let (name, value) = line.trim_start().split_once('=')?;
            (!name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                && uses_tool(value, tool)).then_some(name)
        }).collect();
        active().any(|line| {
            let words = line.split_whitespace().map(|word| word.trim_matches(['\'', '"', ';', '(', ')']));
            let uses_alias = words.clone().any(|word| word.strip_prefix('$')
                .is_some_and(|name| aliases.contains(&name.trim_matches(['{', '}']))));
            (uses_tool(line, tool) || uses_alias)
                && words.clone().any(|word| choices.contains(&word.split_once('=').map_or(word, |(option, _)| option)))
        })
    };
    writes("sgdisk", &["--delete", "--new", "--change-name", "--typecode", "--load-backup",
        "--zap", "--zap-all", "--resize-table", "--replicate", "--clear", "--move-second-header",
        "-d", "-n", "-c", "-t", "-l", "-z", "-Z", "-S", "-R", "-o", "-e"])
        || writes("parted", &["mklabel", "mkpart", "resizepart", "name", "rm", "set", "toggle"])
        || writes("sfdisk", &["--delete", "--append", "--part-label", "--part-type", "--part-uuid"])
        || (active().any(|line| uses_tool(line, "sfdisk")) && active().any(|line| line.trim() == "label: gpt"))
}

#[cfg(test)]
#[test]
fn detects_gpt_writes_without_package_specific_members() {
    for script in [
        "sgdisk --new=3:0:+1G /dev/block/sda",
        "tool=/tmp/sgdisk\n\"$tool\" -d 54 /dev/block/sde",
        "parted -s /dev/block/mmcblk0 mkpart system 2048s 8191s",
        "sfdisk /dev/block/sda <<EOF\nlabel: gpt\nEOF",
    ] {
        assert!(edits_gpt(script), "{script}");
    }
    for script in ["sgdisk --print /dev/block/sda\n[ -d /tmp ]", "# parted rm 1",
        "parted /dev/block/sda print\nrm -f /tmp/scan", "unzip -p /tmp/sgdisk"] {
        assert!(!edits_gpt(script), "{script}");
    }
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
            let edits_gpt = script.starts_with("#!")
                && script.contains("sgdisk")
                && ["/dev/block/sda", "/dev/block/sde"].iter().any(|disk| script.contains(disk))
                && script.contains("--delete=")
                && script.contains("--new")
                && script.contains("--change-name=");
            if edits_gpt {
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
    if has_static_transfers(zip) {
        let transfers = static_transfers(zip, &script)?;
        return Ok(RetrofitScript::Static(transfers.map(|transfer| transfer.bytes)));
    }
    let magisk = script.lines().next().is_some_and(|line| line.trim() == "#MAGISK")
        && (zip.index_for_name("module.prop").is_some()
            || (zip.index_for_name("assets/boot_patch.sh").is_some()
                && zip.index_for_name("assets/util_functions.sh").is_some()));
    Ok(if magisk { RetrofitScript::Magisk } else { RetrofitScript::Ordinary })
}

pub(super) fn has_static_transfers<R: Read + Seek>(zip: &ZipArchive<R>) -> bool {
    ["system.transfer.list", "vendor.transfer.list"].iter().any(|name| zip.index_for_name(name).is_some())
}

pub(super) fn isolated_static_transfers<R: Read + Seek>(zip: &mut ZipArchive<R>) -> Result<[Transfer; 2]> {
    let script = read(zip, UPDATER_SCRIPT, MAX_UPDATER_SCRIPT)?;
    let transfers = static_transfers(zip, std::str::from_utf8(&script)?)?;
    for transfer in &transfers {
        // Without a source image, each address may be assigned at most once.
        let mut ranges = transfer.ranges.clone();
        ranges.sort_unstable();
        ensure!(ranges.windows(2).all(|pair| pair[0].1 <= pair[1].0), "overlapping ranges in {}", transfer.member);
    }
    Ok(transfers)
}

fn static_transfers<R: Read + Seek>(zip: &mut ZipArchive<R>, script: &str) -> Result<[Transfer; 2]> {
    if zip.index_for_name(super::METADATA).is_some() {
        let metadata = read(zip, super::METADATA, 64 << 10)?;
        let metadata = super::Metadata::parse(std::str::from_utf8(&metadata)?);
        ensure!(metadata.get("pre-device").is_some_and(|devices| {
            devices.split([',', '|']).any(|device| device.trim() == "raphael")
        }), "static OTA metadata does not name Raphael");
    }
    let compact: String = script.lines().filter(|line| !line.trim_start().starts_with('#'))
        .flat_map(str::chars).filter(|ch| !ch.is_ascii_whitespace()).collect();
    for name in ["system", "vendor"] {
        ensure!(["/dev/block/bootdevice/by-name", "/dev/block/by-name"].iter().any(|dir| {
            compact.contains(&format!("block_image_update(\"{dir}/{name}\",package_extract_file(\"{name}.transfer.list\")"))
        }), "the updater does not use the recognized Raphael physical {name} transfer list");
    }
    Ok([parse_transfer(zip, "system")?, parse_transfer(zip, "vendor")?])
}

fn dynamic(bytes: &[u8]) -> Result<Dynamic> {
    let mut lines = std::str::from_utf8(bytes)?.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#'));
    ensure!(lines.next() == Some("remove_all_groups"), "only full Raphael dynamic ROMs are supported");
    let header: Vec<_> = lines.next().context("missing Raphael dynamic group")?.split_whitespace().collect();
    let ["add_group", group, limit] = header.as_slice() else { bail!("expected a single Raphael dynamic group") };
    ensure!(matches!(*group, "raphael_dynamic_partitions" | "qti_dynamic_partitions"), "unrecognized Raphael dynamic group {group}");
    let limit: u64 = limit.parse().context("invalid Raphael dynamic group capacity")?;
    ensure!(limit > 0 && limit.is_multiple_of(BLOCK),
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
    fn check_allocation(&self, current: Metadata) -> Result<Metadata> {
        raphael::allocate_full_ota(current, &self.group, self.limit, &self.partitions)
    }

    pub(crate) fn check(&self, current: Metadata, capacities: [u64; 2]) -> Result<()> {
        let planned = if capacities == raphael::EXPANDED_CAPACITIES {
            raphael::expand_legacy_backing_sizes(&current, capacities)?.unwrap_or(current)
        } else {
            current
        };
        raphael::check_legacy_ota_allocation(&planned, capacities, &self.group, self.limit, &self.partitions)
    }
}

pub(crate) fn check_static(required: [u64; 2], capacities: [u64; 2]) -> Result<()> {
    for ((name, required), capacity) in ["system", "vendor"].into_iter().zip(required).zip(capacities) {
        ensure!(required <= capacity,
            "Raphael physical {name}: ZIP needs {required} bytes, partition has {capacity} bytes (short by {} bytes)",
            required.saturating_sub(capacity));
    }
    Ok(())
}

fn transfer<R: Read + Seek>(zip: &mut ZipArchive<R>, path: &str) -> Result<u64> {
    Ok(parse_transfer(zip, path)?.bytes)
}

pub(super) struct Transfer {
    pub(super) bytes: u64,
    pub(super) member: String,
    pub(super) brotli: bool,
    ranges: Vec<(u64, u64, bool)>,
}

impl Transfer {
    pub(super) fn new_ranges(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.ranges.iter().filter_map(|&(start, end, new)| new.then_some((start, end)))
    }
}

fn parse_transfer<R: Read + Seek>(zip: &mut ZipArchive<R>, path: &str) -> Result<Transfer> {
    let list = format!("{path}.transfer.list");
    let bytes = read(zip, &list, 512 << 10)?;
    let mut lines = std::str::from_utf8(&bytes)?.lines();
    ensure!(matches!(lines.next(), Some("3" | "4")), "unsupported transfer list version: {list}");
    let total: u64 = lines.next().context("missing transfer block count")?.parse()?;
    ensure!(lines.next() == Some("0") && lines.next() == Some("0"), "incremental transfer lists are not supported: {list}");
    let mut end = 0u64;
    let mut new = 0u64;
    let mut zero = 0u64;
    let mut commands = Vec::new();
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
            let start = first.checked_mul(BLOCK).context("transfer range byte overflow")?;
            let end = stop.checked_mul(BLOCK).context("transfer range byte overflow")?;
            commands.push((start, end, command == "new"));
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
    let brotli = entry.name()?.as_ref() == compressed;
    if !brotli {
        ensure!(new.checked_mul(BLOCK) == Some(entry.size()), "wrong raw transfer data size for {path}");
    }
    let bytes = end.checked_mul(BLOCK).context("transfer range byte overflow")?;
    Ok(Transfer { bytes, member: if brotli { compressed } else { raw }, brotli, ranges: commands })
}

#[cfg(test)]
mod tests {
    use super::*;
    use skyward_lp::{BlockDevice, Extent, Geometry};

    #[test]
    fn shell_requirements_distinguish_real_gpt_payloads_and_required_commands() -> Result<()> {
        use std::io::{Cursor, Write};
        use zip::write::SimpleFileOptions;

        let inspect = |script: &str, payload: &[u8]| -> Result<ScriptRequirements> {
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            zip.start_file(super::super::UPDATE_BINARY, SimpleFileOptions::default())?;
            zip.write_all(script.as_bytes())?;
            zip.start_file("disk.img.gz", SimpleFileOptions::default())?;
            zip.write_all(payload)?;
            super::super::raphael_script_requirements(zip.finish()?)
        };
        let mut raw = vec![0; 8192];
        for offset in [512, 4096] {
            raw.fill(0);
            raw[offset..offset + 8].copy_from_slice(b"EFI PART");
            assert!(inspect("#!/sbin/sh\ncat /tmp/disk.img.gz > /dev/block/sda\n", &raw)?.raw_disk_restore);
        }
        assert!(!inspect("#!/sbin/sh\ncat /tmp/disk.img.gz >/dev/block/sda31\n", &raw)?.raw_disk_restore);
        assert!(!inspect("#!/sbin/sh\ncat /tmp/disk.img.gz >/dev/block/sda\n", &[0; 8192])?.raw_disk_restore);
        assert!(inspect("#!/system/bin/sh\ncommand -v twrp >/dev/null || fail 'Boot TWRP'\n", &[])?.twrp);
        assert!(!inspect("#!/system/bin/sh\n# command -v twrp >/dev/null || fail\nif command -v twrp; then true; fi\n", &[])?.twrp);
        Ok(())
    }

    #[test]
    #[ignore = "requires original ZIPs, opened read-only"]
    fn original_zip_shell_requirements() -> Result<()> {
        let base = std::path::PathBuf::from(std::env::var_os("SKYWARD_RAPHAEL_ROM_DIR").context("set SKYWARD_RAPHAEL_ROM_DIR")?);
        let downloads = std::path::PathBuf::from(std::env::var_os("SKYWARD_TEST_DOWNLOADS").context("set SKYWARD_TEST_DOWNLOADS")?);
        let inspect = |path| super::super::raphael_script_requirements(std::io::BufReader::new(std::fs::File::open(path)?));
        for name in ["Flyme_9.3.1.0A_raphael_Recovery.zip", "Raphael_Layout_5GiB_System_1p5GiB_Vendor_r2.zip"] {
            assert_eq!(inspect(downloads.join(name))?, ScriptRequirements { twrp: true, ..ScriptRequirements::default() }, "{name}");
        }
        for name in ["K20PRO还原官方分区(128GB).zip", "K20PRO还原官方分区(512GB).zip"] {
            assert_eq!(inspect(base.join(name))?, ScriptRequirements { raw_disk_restore: true, ..ScriptRequirements::default() }, "{name}");
        }
        for name in ["K20PRO还原官方分区（64GB).zip", "K20PRO还原官方分区(256GB).zip"] {
            let error = inspect(base.join(name)).expect_err("these archives declare the updater encrypted");
            assert!(error.to_string().contains("Password required"), "{name}: {error:#}");
        }
        for name in ["K20PRO扩容SYSTEM至6GB.zip", "K20P扩容cust至8GB.zip"] {
            assert_eq!(inspect(base.join(name))?, ScriptRequirements::default(), "{name}");
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires the original MIUI 10 ZIP, opened read-only"]
    fn miui_10_official_ota_signature_and_static_profile() -> Result<()> {
        use crate::signature::{self, Verdict};
        use std::{fs::File, io::BufReader, path::PathBuf};

        let root = std::env::var_os("SKYWARD_RAPHAEL_ROM_DIR").context("set SKYWARD_RAPHAEL_ROM_DIR")?;
        let path = PathBuf::from(root).join("miui_RAPHAELS_V10.4.1.0.PFKCNXM_ff9fc7e2a8_9.0.zip");
        let open = || File::open(&path).map(BufReader::new);
        assert!(matches!(super::super::identify(open()?)?, super::super::Package::Script));
        let (dynamic, script) = super::super::raphael_script(open()?)?;
        assert!(!dynamic);
        script.check_profile(false, true)?;
        script.check_waiting_for_rom(true)?;
        let RetrofitScript::Static(required) = script else { bail!("MIUI 10 did not select the static profile") };
        assert_eq!(required, raphael::LEGACY_CAPACITIES);
        check_static(required, raphael::LEGACY_CAPACITIES)?;
        let keys = signature::raphael_keys()?;
        let size = std::fs::metadata(&path)?.len();
        assert_eq!(signature::verify(open()?, size, &keys, |_, _| true)?, Verdict::Signed);
        Ok(())
    }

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
        assert!(plan.check(fixture(), [raphael::LEGACY_CAPACITIES[0], raphael::EXPANDED_CAPACITIES[1]]).is_ok());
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
    fn static_rom_uses_each_actual_capacity() -> Result<()> {
        let smaller = [3 << 30, 1 << 30];
        let flyme = [5 << 30, 1536 << 20];
        for capacities in [raphael::LEGACY_CAPACITIES, flyme, raphael::EXPANDED_CAPACITIES] {
            check_static(smaller, capacities)?;
        }
        check_static(flyme, flyme)?;
        assert!(check_static(flyme, raphael::LEGACY_CAPACITIES).unwrap_err().to_string().contains("physical system"));
        let error = check_static(flyme, [6 << 30, flyme[1] - BLOCK]).unwrap_err().to_string();
        assert!(error.contains("physical vendor") && error.contains("short by 4096 bytes"), "{error}");
        Ok(())
    }

    #[test]
    fn transfer_capacity_uses_the_highest_address_even_for_erase() -> Result<()> {
        use std::io::{Cursor, Write};
        use zip::write::SimpleFileOptions;

        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("system.transfer.list", SimpleFileOptions::default())?;
        zip.write_all(b"4\n2\n0\n0\nnew 2,3,4\nzero 2,200,201\nerase 2,4095,4096\n")?;
        zip.start_file("system.new.dat", SimpleFileOptions::default())?;
        zip.write_all(&[0; BLOCK as usize])?;
        let mut zip = ZipArchive::new(zip.finish()?)?;
        let required = transfer(&mut zip, "system")?;
        assert_eq!(required, 4096 * BLOCK);
        assert!(check_static([required, BLOCK], [required - BLOCK, 4 * BLOCK]).is_err());
        Ok(())
    }

    #[test]
    fn dynamic_rom_allocation_uses_lp_sizes_not_the_gpt_total() -> Result<()> {
        let capacities = [5 << 30, 2 << 30];
        let mut current = fixture();
        current.block_devices[0].size = 4 << 30;
        current.block_devices[1].size = 1536 << 20;
        let mut plan = Dynamic { group: "qti_dynamic_partitions".into(), limit: 12 << 30,
            partitions: vec![("system".into(), 4 << 30), ("vendor".into(), 1 << 30)],
            cust_bytes: None, install_scratch: None };
        plan.check(current.clone(), capacities)?;
        plan.partitions[1].1 = 2 << 30;
        assert!(plan.check(current.clone(), capacities).unwrap_err().to_string().contains("logical vendor"));
        plan.partitions[1].1 = 1 << 30;
        current.partitions[1].extents = current.partitions[0].extents.clone();
        assert!(plan.check(current, capacities).unwrap_err().to_string().contains("extents overlap"));
        Ok(())
    }

    #[test]
    #[ignore = "requires the original Flyme ZIP, opened read-only"]
    fn flyme_10_uses_actual_static_transfer_sizes() -> Result<()> {
        let path = std::env::var_os("SKYWARD_RAPHAEL_FLYME_ZIP").context("set SKYWARD_RAPHAEL_FLYME_ZIP")?;
        let (dynamic, script) = super::super::raphael_script(std::io::BufReader::new(std::fs::File::open(path)?))?;
        assert!(!dynamic);
        let RetrofitScript::Static(required) = script else { bail!("Flyme did not select the static profile") };
        assert_eq!(required, [4_206_424_064, 1_303_027_712]);
        check_static(required, required)?;
        assert!(check_static(required, raphael::LEGACY_CAPACITIES).is_err());
        Ok(())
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
            assert_eq!(super::super::identify(open()).unwrap(), super::super::Package::Script, "{name}");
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
        assert_eq!(inspect("K20PRO扩容SYSTEM至6GB.zip").unwrap(), RetrofitScript::LegacyCustResize);
        assert_eq!(inspect("K20P扩容cust至8GB.zip").unwrap(), RetrofitScript::LegacyCustResize);
    }
}
