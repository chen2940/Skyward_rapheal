use crate::avb;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use skyward_bootimg::{BootImage, Ramdisk};
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

const SIZE: usize = 64 << 20;
/// Where the first program of secondary systems sits in the recovery
/// partition's free padding, past the boot image and its AVB metadata;
/// recovery reads it from there (`raphael::resize::multi_system`).
pub(super) const SYSTEM_INIT_OFFSET: u64 = 0x0340_0000;
const SYSTEM_INIT_MAGIC: &[u8; 16] = b"SKYWARD-SHIM-V1\0";
const SYSTEM_INIT_HEAD: u64 = 16 + 8 + 32;
const SYSTEM_INIT_LIMIT: u64 = 32 << 20;
const TEST154: &str = "4bf9079c29a2c3284d5e6d9a4a7c94e7f0635aa5859f176930e62b6dd2abfdcd";
const DISPLAY: &str = "Skyward for Raphael 0.5.2.raphael.test154 (ramdisk 1)";
const VALIDATED_TEST154: &str = "57c723b049168af1d49eafaf127e085f781c2b151c3e65b4d37fe7d74ad1e576";
const TEST155_VERSION: &str = "0.5.2.raphael.test155";
const TEST156_BASE: &str = "b59efb4de61eba534c37616fe2eb43f102721a8f00153bb6a842f225c2a150dd";
const RELEASE_BASE: &str = "dc281e42b23bf159d511755040a8127f39a38b38f3abb73679907f3f3d0903b1";
const RELEASE_BASE_DISPLAY: &str = "Skyward for Raphael 0.6.1.raphael.test272";
const TEST155_UBUNTU_FIX: &str = "17626c4359799883b7b440a1780cf35a3b73895daf43a2addd83f495608b4f66";
const ICE_KERNEL: &str = "a2409a4613b8792a6642c8bd153257bbd185e9749f57eec6794c1b214ad6bedc";
const JAIL: &str = "system/bin/skyward-aera-browser-jail";
const TINYPLAY: &str = "system/bin/skyward-tinyplay";
const DD: &str = "system/bin/dd";
const TOYBOX_LICENSE: &str = "skyward/toybox-dd-LICENSE.txt";
const RAPHAEL_MIUI11_SQE: &str = "a0e1b583f620fabe32729ce367959d1960638663244d7d0cfc21b9a5215a018b";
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

pub(super) fn pack_base(reference: &Path, artifacts: &Path, out: &Path) -> Result<()> {
    let (reference, mut image) = read_reference(reference, TEST156_BASE)?;
    crate::raphael_kernel::replace_payload(&mut image, artifacts)?;
    write_image(&reference, &image, out, None)
}

pub(super) fn pack_release(reference: &Path, sepolicy: &Path, binary: &Path, jail: &Path, tinyplay: Option<&Path>, toybox_dd: &Path, system_init: Option<&Path>, version: &str, build_number: std::num::NonZeroU64,
    test_gpu_firmware: Option<&Path>, test_rom_boot: Option<&Path>, out: &Path) -> Result<()> {
    ensure!(!version.is_empty() && version.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'.'),
        "invalid Raphael release version");
    if test_gpu_firmware.is_some() || test_rom_boot.is_some() {
        let revision = version.rsplit('.').next().and_then(|part| part.strip_prefix("test"));
        ensure!(revision.and_then(|n| n.parse::<u64>().ok()) == Some(build_number.get()),
            "GPU firmware and ROM boot overrides are only for local numbered test images");
    }
    let binary = recovery_binary(binary, version)?;
    let jail = fs::read(jail).context("read the built AERA browser launcher")?;
    ensure!(is_arm64_elf(&jail), "expected an ARM64 AERA launcher");
    let dd = fs::read(toybox_dd.join("dd")).context("read standalone Toybox dd")?;
    ensure!(is_arm64_elf(&dd), "expected standalone ARM64 Toybox dd");
    let dd_license = fs::read(toybox_dd.join("LICENSE")).context("read the Toybox license")?;
    let tinyplay = match tinyplay {
        Some(path) => {
            let bytes = fs::read(path).context("read the built Raphael PCM player")?;
            ensure!(is_arm64_elf(&bytes), "expected an ARM64 Raphael PCM player");
            Some(bytes)
        }
        None => None,
    };
    let (reference, mut image) = read_reference(reference, RELEASE_BASE)?;
    let build_properties = if let Some(rom_boot) = test_rom_boot {
        let mut boot = File::open(rom_boot).with_context(|| format!("open ROM boot {}", rom_boot.display()))?;
        let size = usize::try_from(boot.metadata()?.len())?;
        image.copy_recovery_version_from_rom_boot(&mut boot)?;
        Some(avb::rom_boot_properties(&mut boot, size).context("read AVB build properties from ROM boot")?)
    } else {
        None
    };
    let mut rd = Ramdisk::decode(&image.ramdisk)?;
    for path in ["prop.default", "sepolicy", skyward_config::ramdisk::RECOVERY, skyward_config::ramdisk::CONFIG, JAIL] {
        ensure!(rd.entries.iter().filter(|entry| entry.name == path).count() == 1,
            "expected exactly one ramdisk entry for {path}");
    }
    set_release(&mut rd, RELEASE_BASE_DISPLAY, version, binary)?;
    crate::link_recovery_cli(&mut rd)?;
    rd.replace("sepolicy", fs::read(sepolicy).context("read Raphael SELinux policy")?)?;
    let config = rd.find(skyward_config::ramdisk::CONFIG).context("missing Raphael device profile")?;
    let config = release_config(std::str::from_utf8(&config.data)?, build_number)?;
    rd.replace(skyward_config::ramdisk::CONFIG, config.into_bytes())?;
    rd.replace(JAIL, jail)?;
    if let Some(tinyplay) = tinyplay {
        rd.replace(TINYPLAY, tinyplay)?;
    }
    rd.entries.retain(|entry| entry.name != DD);
    rd.add(DD, 0o755, dd)?;
    rd.add(TOYBOX_LICENSE, 0o644, dd_license)?;
    // Target for a private installer mount table; ordinary recovery keeps it empty.
    rd.replace("system/etc/fstab", Vec::new())?;
    for path in ["init.recovery.qcom_decrypt.rc", "init.recovery.qcom_decrypt.fbe.rc"] {
        let init = rd.find(path).with_context(|| format!("missing {path}"))?;
        let init = guard_legacy_qsee_triggers(std::str::from_utf8(&init.data)?);
        rd.replace(path, init.into_bytes())?;
    }
    if let Some(firmware) = test_gpu_firmware {
        let firmware = fs::read(firmware).context("read the local Raphael SQE firmware")?;
        ensure!(hex::encode(Sha256::digest(&firmware)) == RAPHAEL_MIUI11_SQE, "unexpected Raphael Android 11 SQE firmware");
        // The recovery ueventd searches /etc/firmware before /vendor/firmware.
        // /etc is a symlink to /system/etc in the pinned ramdisk.
        rd.add("system/etc/firmware/a630_sqe.fw", 0o644, firmware)?;
    }
    image.ramdisk = rd.encode_lzma_compact()?;
    write_image(&reference, &image, out, build_properties)?;
    if let Some(system_init) = system_init {
        let bytes = fs::read(system_init).with_context(|| format!("read the built multi-system init {}", system_init.display()))?;
        embed_system_init(out, &bytes)?;
    }
    let packed = Ramdisk::decode(&BootImage::read_recovery(out)?.ramdisk)?;
    verify_entries(&rd, &packed)
}

/// Keeps the static first program of secondary systems in the recovery
/// partition's zero padding, outside the boot image and its AVB metadata.
fn embed_system_init(out: &Path, shim: &[u8]) -> Result<()> {
    ensure!(is_arm64_elf(shim), "expected a static ARM64 multi-system init");
    ensure!(shim.len() as u64 <= SYSTEM_INIT_LIMIT, "the multi-system init is too large");
    let mut file = OpenOptions::new().read(true).write(true).open(out).with_context(|| format!("open {}", out.display()))?;
    ensure!(file.metadata()?.len() == SIZE as u64, "expected a complete 64 MiB recovery image");
    let footer_at = SIZE as u64 - 64;
    let mut footer = [0u8; 64];
    file.read_exact_at(&mut footer, footer_at)?;
    ensure!(&footer[..4] == b"AVBf", "the packed image has no AVB footer");
    let vbmeta_offset = u64::from_be_bytes(footer[20..28].try_into().expect("8 bytes"));
    let vbmeta_size = u64::from_be_bytes(footer[28..36].try_into().expect("8 bytes"));
    let used = vbmeta_offset.checked_add(vbmeta_size).context("AVB metadata overflow")?.next_multiple_of(4096);
    ensure!(SYSTEM_INIT_OFFSET >= used, "the boot image ends at {used}, past where the multi-system init is kept");
    ensure!(SYSTEM_INIT_OFFSET + SYSTEM_INIT_HEAD + shim.len() as u64 <= footer_at, "the multi-system init does not fit the recovery partition");
    file.write_all_at(SYSTEM_INIT_MAGIC, SYSTEM_INIT_OFFSET)?;
    file.write_all_at(&(shim.len() as u64).to_le_bytes(), SYSTEM_INIT_OFFSET + 16)?;
    file.write_all_at(&Sha256::digest(shim), SYSTEM_INIT_OFFSET + 24)?;
    file.write_all_at(shim, SYSTEM_INIT_OFFSET + SYSTEM_INIT_HEAD)?;
    file.sync_all()?;
    let mut check = vec![0u8; shim.len()];
    file.read_exact_at(&mut check, SYSTEM_INIT_OFFSET + SYSTEM_INIT_HEAD)?;
    ensure!(check == shim, "the embedded multi-system init did not read back");
    Ok(())
}

fn guard_legacy_qsee_triggers(init: &str) -> String {
    let mut out = String::with_capacity(init.len());
    for line in init.split_inclusive('\n') {
        let action = line.trim_end_matches(['\r', '\n']);
        out.push_str(action);
        if (action.starts_with("on property:vendor.sys.listeners.registered=true")
            || action.starts_with("on property:sys.listeners.registered=true"))
            && !action.contains("property:crypto.ready=1")
        {
            out.push_str(" && property:crypto.ready=1");
        }
        out.push_str(&line[action.len()..]);
    }
    out
}

fn verify_entries(expected: &Ramdisk, actual: &Ramdisk) -> Result<()> {
    ensure!(expected.entries.len() == actual.entries.len(), "unexpected number of entries in the release ramdisk");
    for (expected, actual) in expected.entries.iter().zip(&actual.entries) {
        ensure!(expected == actual, "release ramdisk entry differs: expected {}, got {}", expected.name, actual.name);
    }
    Ok(())
}

fn release_config(config: &str, build_number: std::num::NonZeroU64) -> Result<String> {
    let mut config: toml::Table = toml::from_str(config).context("parse the pinned Raphael device profile")?;
    let display = config.get_mut("display").and_then(toml::Value::as_table_mut).context("missing display settings")?;
    ensure!(display.get("keep_kms_active").and_then(toml::Value::as_bool) == Some(true),
        "expected the pinned Raphael display workaround");
    let source = skyward_config::DeviceConfig::parse(include_str!("../../../devices/local/raphael-dynamic.toml"))?;
    display.insert("suspend_with_kms_active".into(), toml::Value::Boolean(source.display.suspend_with_kms_active));
    let build_number = i64::try_from(build_number.get()).context("Raphael build number cannot be stored in TOML")?;
    config.insert("raphael_ota_build".into(), toml::Value::Integer(build_number));
    let config = toml::to_string(&config)?;
    let parsed = skyward_config::DeviceConfig::parse(&config)?;
    ensure!(parsed.raphael_dual_layout && !parsed.display.can_suspend(true, true, false),
        "the dual-layout Raphael profile must not suspend while KMS is active");
    Ok(config)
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
    write_image(&bytes, &image, out, None)
}

fn recovery_binary(binary: &Path, version: &str) -> Result<Vec<u8>> {
    let binary = fs::read(binary).context("read the built Raphael Recovery binary")?;
    ensure!(is_arm64_elf(&binary), "expected a little-endian ARM64 Recovery executable");
    ensure!(binary.windows(version.len()).any(|part| part == version.as_bytes()), "Recovery binary was not built with {version}");
    Ok(binary)
}

fn is_arm64_elf(binary: &[u8]) -> bool {
    binary.starts_with(b"\x7fELF\x02\x01\x01") && binary.get(18..20) == Some(&[0xb7, 0])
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
    write_image(&bytes, &image, out, None)
}

fn write_image(reference: &[u8], image: &BootImage, out: &Path, build_properties: Option<Vec<u8>>) -> Result<()> {
    let rollback = avb::stock_rollback_index(Cursor::new(reference), SIZE)?;
    let properties = match build_properties {
        Some(properties) => properties,
        None => avb::stock_boot_properties(Cursor::new(reference), SIZE)?,
    };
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
    fn qsee_listener_readiness_only_starts_legacy_services_after_prepdecrypt() {
        let init = "on property:vendor.sys.listeners.registered=true\n    start gatekeeper-1-0-qti\n\
            on property:sys.listeners.registered=true && property:keymaster_ver=4.1\n    start keymaster-4-1-qti\n\
            on property:crypto.ready=1 && property:hwservicemanager.ready=true\n    start qseecomd\n";
        let expected = "on property:vendor.sys.listeners.registered=true && property:crypto.ready=1\n    start gatekeeper-1-0-qti\n\
            on property:sys.listeners.registered=true && property:keymaster_ver=4.1 && property:crypto.ready=1\n    start keymaster-4-1-qti\n\
            on property:crypto.ready=1 && property:hwservicemanager.ready=true\n    start qseecomd\n";
        assert_eq!(guard_legacy_qsee_triggers(init), expected);
        assert_eq!(guard_legacy_qsee_triggers(expected), expected);
    }

    #[test]
    fn release_disables_suspend_with_active_kms_without_replacing_the_pinned_profile() -> Result<()> {
        let source = include_str!("../../../devices/local/raphael-dynamic.toml");
        let profile = format!("raphael_dual_layout = true\nraphael_ota_build = 272\n{source}");
        let mut original: toml::Table = toml::from_str(&profile)?;
        original.get_mut("display").unwrap().as_table_mut().unwrap().remove("suspend_with_kms_active");
        let profile = toml::to_string(&original)?;
        let build_number = std::num::NonZeroU64::new(273).unwrap();
        let mut updated: toml::Table = toml::from_str(&release_config(&profile, build_number)?)?;
        assert_eq!(updated.get_mut("display").unwrap().as_table_mut().unwrap().remove("suspend_with_kms_active"),
            Some(toml::Value::Boolean(false)));
        assert_eq!(updated.remove("raphael_ota_build"), Some(toml::Value::Integer(273)));
        original.remove("raphael_ota_build");
        assert_eq!(updated, original);
        assert!(release_config(&profile.replace("keep_kms_active = true", "keep_kms_active = false"), build_number).is_err());
        Ok(())
    }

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
