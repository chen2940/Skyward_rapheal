use crate::avb;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use skyward_bootimg::{BootImage, Ramdisk};
use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::Path;

const SIZE: usize = 64 << 20;
const TEST154: &str = "4bf9079c29a2c3284d5e6d9a4a7c94e7f0635aa5859f176930e62b6dd2abfdcd";
const DISPLAY: &str = "Skyward for Raphael 0.5.2.raphael.test154 (ramdisk 1)";
const VALIDATED_TEST154: &str = "57c723b049168af1d49eafaf127e085f781c2b151c3e65b4d37fe7d74ad1e576";
const TEST155_VERSION: &str = "0.5.2.raphael.test155";
const TEST155_UBUNTU_FIX: &str = "17626c4359799883b7b440a1780cf35a3b73895daf43a2addd83f495608b4f66";
const ICE_KERNEL: &str = "a2409a4613b8792a6642c8bd153257bbd185e9749f57eec6794c1b214ad6bedc";
const JAIL: &str = "system/bin/skyward-aera-browser-jail";
const LEGACY_METADATA: [&str; 8] = [
    "ramdisk-files.txt",
    "ramdisk-files.sha256sum",
    "system/bin/me.twrp.twrpapp.apk",
    "system/bin/privapp-permissions-twrpapp.xml",
    "system/bin/bash_twrp-timestamp",
    "system/bin/nano_twrp-timestamp",
    "system/bin/tzdata_twrp-timestamp",
    "twrp_ramdisk-timestamp",
];

pub(super) fn pack(reference: &Path, jail: &Path, compact: bool, prune_legacy_metadata: bool, out: &Path) -> Result<()> {
    repack(reference, TEST154, compact, out, |rd| {
        let props = rd.find("prop.default").context("missing prop.default")?;
        let props = recovery_properties(std::str::from_utf8(&props.data)?)?;
        rd.replace("prop.default", props.into_bytes())?;
        rd.add(JAIL, 0o755, fs::read(jail).context("read the built AERA browser launcher")?)?;
        if prune_legacy_metadata {
            remove_legacy_metadata(rd);
        }
        Ok(())
    })
}

pub(super) fn pack_test155(reference: &Path, binary: &Path, out: &Path) -> Result<()> {
    let binary = recovery_binary(binary, TEST155_VERSION)?;
    repack(reference, VALIDATED_TEST154, true, out, |rd| set_release(rd, DISPLAY, TEST155_VERSION, binary))
}

pub(super) fn pack_ice_release(reference: &Path, binary: &Path, artifacts: &Path, version: &str, out: &Path) -> Result<()> {
    let binary = recovery_binary(binary, version)?;
    let (bytes, mut image) = read_reference(reference, TEST155_UBUNTU_FIX)?;
    let kernel_hash = hex::encode(Sha256::digest(fs::read(artifacts.join("Image.gz"))?));
    ensure!(kernel_hash == ICE_KERNEL, "expected the sealed legacy ICE kernel");
    crate::raphael_kernel::replace_payload(&mut image, artifacts)?;
    let mut rd = Ramdisk::decode(&image.ramdisk)?;
    set_release(&mut rd, &format!("Skyward for Raphael {TEST155_VERSION}"), version, binary)?;
    image.ramdisk = rd.encode_lzma_compact()?;
    write_image(&bytes, &image, out)
}

fn recovery_binary(binary: &Path, version: &str) -> Result<Vec<u8>> {
    let binary = fs::read(binary).context("read the built Raphael Recovery binary")?;
    ensure!(binary.starts_with(b"\x7fELF\x02\x01\x01") && binary.get(18..20) == Some(&[0xb7, 0]), "expected a little-endian ARM64 Recovery executable");
    ensure!(binary.windows(version.len()).any(|part| part == version.as_bytes()), "Recovery binary was not built with {version}");
    Ok(binary)
}

fn set_release(rd: &mut Ramdisk, previous: &str, version: &str, binary: Vec<u8>) -> Result<()> {
    let props = rd.find("prop.default").context("missing prop.default")?;
    let props = release_properties(std::str::from_utf8(&props.data)?, previous, version)?;
    rd.replace("prop.default", props.into_bytes())?;
    rd.replace(skyward_config::ramdisk::RECOVERY, binary)
}

fn read_reference(reference: &Path, expected_hash: &str) -> Result<(Vec<u8>, BootImage)> {
    ensure!(fs::metadata(reference)?.len() == SIZE as u64, "expected a 64 MiB recovery reference");
    let bytes = fs::read(reference)?;
    ensure!(hex::encode(Sha256::digest(&bytes)) == expected_hash, "unexpected Raphael reference SHA-256");
    let image = BootImage::parse_recovery(&bytes)?;
    Ok((bytes, image))
}

fn repack(reference: &Path, expected_hash: &str, compact: bool, out: &Path, edit: impl FnOnce(&mut Ramdisk) -> Result<()>) -> Result<()> {
    let (bytes, mut image) = read_reference(reference, expected_hash)?;
    let mut rd = Ramdisk::decode(&image.ramdisk)?;
    edit(&mut rd)?;
    image.ramdisk = if compact { rd.encode_lzma_compact()? } else { rd.encode_like(&image.ramdisk)? };
    write_image(&bytes, &image, out)
}

fn write_image(reference: &[u8], image: &BootImage, out: &Path) -> Result<()> {
    let rollback = avb::stock_rollback_index(Cursor::new(reference), SIZE)?;
    let properties = avb::stock_boot_properties(Cursor::new(reference), SIZE)?;
    let payload = image.to_bytes()?;
    let bytes = avb::footed(&payload, "recovery", SIZE, &Sha256::digest(&payload), &properties, rollback)?;
    let mut file = File::create_new(out).with_context(|| format!("create {}", out.display()))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(())
}

fn remove_legacy_metadata(rd: &mut Ramdisk) {
    rd.entries.retain(|entry| !LEGACY_METADATA.contains(&entry.name.as_str()));
}

fn release_properties(props: &str, previous: &str, version: &str) -> Result<String> {
    let mut out = String::with_capacity(props.len());
    let mut found = false;
    for line in props.split_inclusive('\n') {
        if let Some(value) = line.strip_prefix("ro.build.display.id=") {
            let old_id = value.trim_end_matches(['\r', '\n']);
            ensure!(!found && old_id == previous, "unexpected Raphael display property");
            out.push_str(&format!("ro.build.display.id=Skyward for Raphael {version}"));
            out.push_str(&value[old_id.len()..]);
            found = true;
        } else {
            out.push_str(line);
        }
    }
    ensure!(found, "missing Raphael display property");
    Ok(out)
}

fn recovery_properties(props: &str) -> Result<String> {
    let mut out = String::with_capacity(props.len());
    let mut display_count = 0;
    for line in props.split_inclusive('\n') {
        let Some((key, value)) = line.trim_end_matches(['\r', '\n']).split_once('=') else {
            out.push_str(line);
            continue;
        };
        // Only relabel the inherited recovery build; leave hardware selectors,
        // versions and the installed ROM's separately mounted properties alone.
        if key == "ro.build.display.id" && value.starts_with("twrp_raphael-") {
            out.push_str(&format!("{key}={DISPLAY}\n"));
            display_count += 1;
        } else if matches!(key, "ro.build.flavor" | "ro.build.description") && value.starts_with("twrp_raphael-")
            || (key.starts_with("ro.product.") && key.ends_with(".name") && value == "twrp_raphael")
            || (key.starts_with("ro.") && key.ends_with(".build.fingerprint") && value.starts_with("Xiaomi/twrp_raphael/raphael:"))
        {
            out.push_str(&line.replace("twrp_raphael", "skyward_raphael"));
        } else {
            out.push_str(line);
        }
    }
    ensure!(display_count == 1, "expected one inherited recovery build ID");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test155_replaces_only_the_verified_display_property() -> Result<()> {
        let props = format!("# {DISPLAY}\r\nro.build.display.id={DISPLAY}\r\nro.product.device=raphael");
        let expected = format!("# {DISPLAY}\r\nro.build.display.id=Skyward for Raphael {TEST155_VERSION}\r\nro.product.device=raphael");
        let edit = |text| release_properties(text, DISPLAY, TEST155_VERSION);
        assert_eq!(edit(&props)?, expected);
        assert!(edit("ro.build.display.id=MIUI\n").is_err());
        assert!(edit(&format!("{props}\nro.build.display.id={DISPLAY}\n")).is_err());
        Ok(())
    }

    #[test]
    fn prunes_only_audited_legacy_metadata() -> Result<()> {
        let mut rd = Ramdisk { entries: Vec::new() };
        let preserved = ["system/bin/bash", "system/bin/nano", "system/bin/sh", "system/bin/twrp",
            "system/bin/skyward-ffmpeg", "system/bin/skyward-ffprobe", "system/etc/terminfo/x/xterm-256color",
            "system/lib64/libexfat_twrp.so", JAIL, "ramdisk-files.txt.keep"];
        for path in preserved {
            rd.add(path, 0o644, path.as_bytes().to_vec())?;
        }
        let original = rd.archive()?;
        for path in LEGACY_METADATA {
            rd.add(path, 0o644, Vec::new())?;
        }
        remove_legacy_metadata(&mut rd);
        assert_eq!(rd.archive()?, original);
        Ok(())
    }

    #[test]
    fn rebrands_recovery_without_rewriting_rom_or_hardware_properties() {
        let props = "# comment\nro.build.display.id=twrp_raphael-eng old\nro.product.vendor.name=twrp_raphael\nro.vendor.build.fingerprint=Xiaomi/twrp_raphael/raphael:99.87.36/test/keys\nro.build.flavor=twrp_raphael-eng\nro.product.device=raphael\nro.hardware=qcom\nro.vendor.build.security_patch=2021-10-01\nro.test.value=twrp_raphael\n";
        let out = recovery_properties(props).unwrap();
        assert_eq!(out, format!("# comment\nro.build.display.id={DISPLAY}\nro.product.vendor.name=skyward_raphael\nro.vendor.build.fingerprint=Xiaomi/skyward_raphael/raphael:99.87.36/test/keys\nro.build.flavor=skyward_raphael-eng\nro.product.device=raphael\nro.hardware=qcom\nro.vendor.build.security_patch=2021-10-01\nro.test.value=twrp_raphael\n"));
        assert!(recovery_properties("ro.build.display.id=MIUI\n").is_err());
    }
}
