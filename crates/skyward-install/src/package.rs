//! What arrives over sideload: an A/B update package, a zip with an
//! install script, a partition image, a system to install beside the
//! installed one, or something this recovery cannot install; and whether
//! an update package may go on this phone, checked the way Android's
//! recovery checks it.

use crate::image::{self, Image};
use crate::Refusal;
#[cfg(feature = "ab")]
use anyhow::bail;
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use zip::read::{ArchiveOffset, Config};
#[cfg(any(feature = "ab", test))]
use zip::CompressionMethod;
use zip::ZipArchive;

#[cfg(any(target_os = "android", test))]
mod raphael;
#[cfg(any(target_os = "android", test))]
pub(crate) use raphael::RetrofitScript;

#[cfg(any(feature = "ab", test))]
const PAYLOAD: &str = "payload.bin";
#[cfg(any(feature = "ab", test))]
const PROPERTIES: &str = "payload_properties.txt";
#[cfg(any(feature = "ab", target_os = "android", test))]
const METADATA: &str = "META-INF/com/android/metadata";
/// The install script of a zip that installs itself.
pub const UPDATE_BINARY: &str = "META-INF/com/google/android/update-binary";
#[cfg(any(target_os = "android", test))]
const UPDATER_SCRIPT: &str = "META-INF/com/google/android/updater-script";
#[cfg(any(target_os = "android", test))]
const MAX_UPDATER_SCRIPT: u64 = 1 << 20;

#[cfg(test)]
pub(crate) fn retrofit_script<R: Read + Seek>(file: R) -> Result<RetrofitScript> {
    let mut zip = open_zip(file).context("read the installer ZIP directory")?;
    raphael::identify(&mut zip)
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn raphael_script<R: Read + Seek>(file: R) -> Result<(bool, RetrofitScript)> {
    let mut zip = open_zip(file).context("read the installer ZIP directory")?;
    let dynamic = raphael::has_dynamic_ops(&zip);
    if let Some(template) = raphael::cust_pool(&mut zip).context("prepare Raphael system/vendor/cust pool from the ZIP")? {
        return Ok((true, RetrofitScript::CustPool(template)));
    }
    let hints = raphael::identify(&mut zip).unwrap_or_else(|error| {
        let _ = skyward_sys::kmsg(&format!("install: optional Raphael ZIP preparation not recognized: {error:#}"));
        RetrofitScript::Ordinary
    });
    Ok((dynamic, hints))
}

/// What a zip starts with.
const ZIP_MAGIC: &[u8] = b"PK\x03\x04";

/// Bound directory recovery scans on truncated or malformed installers. The
/// limit counts bytes examined, not the ZIP size or its seek distances.
const ZIP_DIRECTORY_BUDGET: usize = 32 * 1024 * 1024;

pub(crate) struct InstallerZipReader<R> {
    file: R,
    remaining: Arc<AtomicUsize>,
}

impl<R: Read> Read for InstallerZipReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let remaining = self.remaining.load(Ordering::Relaxed);
        if remaining == usize::MAX {
            return self.file.read(out);
        }
        if !out.is_empty() && remaining == 0 {
            return Err(io::Error::other("installer ZIP directory read limit exceeded"));
        }
        let requested = out.len().min(remaining);
        let count = self.file.read(&mut out[..requested])?;
        self.remaining.store(remaining - count, Ordering::Relaxed);
        Ok(count)
    }
}

impl<R: Seek> Seek for InstallerZipReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

/// Installer ZIPs start at byte zero. Their payload can occupy several GiB,
/// but opening the directory should only read the directory and nearby data.
pub(crate) fn open_zip<R: Read + Seek>(file: R) -> Result<ZipArchive<InstallerZipReader<R>>> {
    let remaining = Arc::new(AtomicUsize::new(ZIP_DIRECTORY_BUDGET));
    let reader = InstallerZipReader { file, remaining: Arc::clone(&remaining) };
    let config = Config { archive_offset: ArchiveOffset::Known(0) };
    let zip = ZipArchive::with_config(config, reader)?;
    remaining.store(usize::MAX, Ordering::Relaxed);
    Ok(zip)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Package {
    #[cfg(feature = "ab")]
    Update(Update),
    /// A file that is no zip: an image, of a kind what it holds tells, or
    /// of none this recovery knows.
    Image(Image),
    /// A zip that installs itself by running the script inside it.
    Script,
    /// A system to install beside the installed one.
    #[cfg(feature = "ab")]
    System(skyward_systems::package::Contents),
    Unknown,
}

/// An A/B update package: the payload update_engine applies, where it
/// starts in the zip, and the package's own description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub payload_offset: u64,
    pub payload_size: u64,
    /// payload_properties.txt, handed to update_engine as its headers.
    pub properties: String,
    pub metadata: Metadata,
}

impl Update {
    /// The version the package installs, as its build names it.
    pub fn version(&self) -> Option<&str> {
        self.metadata.get("post-build-incremental")
    }

    /// Whether the system it installs needs all user data erased before it
    /// starts, as the package says in its description or in what it hands
    /// update_engine.
    pub fn wipes(&self) -> bool {
        self.metadata.get("ota-wipe") == Some("yes") || self.properties.lines().any(|l| l.trim() == "POWERWASH=1")
    }
}

/// The package's META-INF/com/android/metadata: one `key=value` a line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata(BTreeMap<String, String>);

impl Metadata {
    pub fn parse(text: &str) -> Metadata {
        Metadata(
            text.lines()
                .filter_map(|line| line.split_once('='))
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                .collect(),
        )
    }

    /// A value, unless it is missing or empty.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str).filter(|v| !v.is_empty())
    }
}

/// Tell what `file` holds from its first bytes and, for a zip, its
/// directory.
pub fn identify<R: Read + Seek>(file: R) -> Result<Package> {
    identify_for(file, false)
}

pub(crate) fn identify_for<R: Read + Seek>(mut file: R, retrofit: bool) -> Result<Package> {
    let mut head = Vec::with_capacity(ZIP_MAGIC.len());
    (&mut file).take(ZIP_MAGIC.len() as u64).read_to_end(&mut head).context("read the package's first bytes")?;
    if head != ZIP_MAGIC {
        let len = file.seek(SeekFrom::End(0)).context("find the package's size")?;
        return image::open_for_install(&mut file, len).map(Package::Image);
    }
    file.seek(SeekFrom::Start(0)).context("rewind the package")?;
    let mut zip = open_zip(file).context("read the zip directory")?;
    if retrofit || !cfg!(feature = "ab") {
        return if zip.index_for_name(UPDATE_BINARY).is_some() {
            let entry = zip.by_name(UPDATE_BINARY).context("open the install script")?;
            anyhow::ensure!(entry.is_file() && !entry.is_symlink() && entry.size() > 0, "invalid {UPDATE_BINARY}");
            Ok(Package::Script)
        } else {
            Ok(Package::Unknown)
        };
    }
    #[cfg(feature = "ab")]
    if zip.index_for_name(PAYLOAD).is_some() {
        return update(&mut zip).map(Package::Update);
    }
    #[cfg(feature = "ab")]
    if skyward_systems::package::is_system(&zip) {
        return skyward_systems::package::read(&mut zip).map(Package::System);
    }
    if zip.index_for_name(UPDATE_BINARY).is_some() {
        return Ok(Package::Script);
    }
    Ok(Package::Unknown)
}

#[cfg(feature = "ab")]
fn update<R: Read + Seek>(zip: &mut ZipArchive<R>) -> Result<Update> {
    let properties = text(zip, PROPERTIES)?;
    let metadata = Metadata::parse(&text(zip, METADATA)?);
    let payload = zip.by_name(PAYLOAD).context("open payload.bin")?;
    // update_engine reads the payload straight out of the zip, so it has
    // to be stored as is.
    if payload.compression() != CompressionMethod::Stored {
        bail!("payload.bin is compressed ({:?})", payload.compression());
    }
    let payload_offset = payload.data_start().context("payload.bin has no data offset")?;
    Ok(Update { payload_offset, payload_size: payload.size(), properties, metadata })
}

#[cfg(feature = "ab")]
fn text<R: Read + Seek>(zip: &mut ZipArchive<R>, name: &str) -> Result<String> {
    let mut entry = zip.by_name(name).with_context(|| format!("open {name}"))?;
    let mut s = String::new();
    entry.read_to_string(&mut s).with_context(|| format!("read {name}"))?;
    Ok(s)
}

/// What the phone is, and the system installed on it now when its
/// partitions could be read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Phone {
    /// ro.product.device
    pub device: String,
    /// ro.serialno
    pub serial: String,
    pub installed: Option<Build>,
}

/// The installed system, from its build.prop files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    /// ro.build.date.utc
    pub timestamp: i64,
    /// ro.build.version.security_patch, as yyyy-mm-dd
    pub security_patch: String,
}

/// Whether `update` may go on `phone`.
pub fn check(update: &Update, phone: &Phone) -> Result<(), Refusal> {
    let m = &update.metadata;
    let kind = m.get("ota-type").unwrap_or_default();
    if kind != "AB" {
        return Err(Refusal::NotAb(kind.to_string()));
    }
    let devices = m.get("pre-device").unwrap_or_default();
    if !listed(&phone.device, devices) {
        return Err(Refusal::OtherDevice(devices.to_string()));
    }
    if let Some(serials) = m.get("serialno")
        && !listed(&phone.serial, serials)
    {
        return Err(Refusal::OtherSerial);
    }
    if m.get("pre-build").is_some() || m.get("pre-build-incremental").is_some() {
        return Err(Refusal::Incremental);
    }
    let Some(build) = &phone.installed else { return Ok(()) };
    // A full package may install the version already there again; going
    // back needs a package made for the build it leaves, an incremental
    // one.
    let timestamp = m.get("post-timestamp").and_then(|t| t.parse().ok()).unwrap_or(0);
    if timestamp < build.timestamp {
        return Err(Refusal::Older { package: timestamp, installed: build.timestamp });
    }
    // Patch levels are yyyy-mm-dd, so they order as text. Data that is
    // erased before the older system starts is never read under it.
    if let Some(patch) = m.get("post-security-patch-level") {
        let allowed = m.get("spl-downgrade") == Some("yes") || m.get("ota-downgrade") == Some("yes") || update.wipes();
        if patch < build.security_patch.as_str() && !allowed {
            return Err(Refusal::OlderPatch { package: patch.to_string(), installed: build.security_patch.clone() });
        }
    }
    Ok(())
}

/// Whether `name` is one of the `|`-separated names in `list`.
fn listed(name: &str, list: &str) -> bool {
    list.split('|').any(|n| n.trim() == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    const METADATA_TEXT: &str = "\
ota-property-files=payload_metadata.bin:2365:94208,payload.bin:2365:7103041280,payload_properties.txt:7103043714:154,metadata:69:637,metadata.pb:773:1529
ota-required-cache=0
ota-type=AB
post-build=Xiaomi/ishtar/ishtar:16/BP2A.250605.031.A3/OS3.0.306.0.WMACNXM:user/release-keys
post-build-incremental=OS3.0.306.0.WMACNXM
post-sdk-level=36
post-security-patch-level=2026-06-01
post-timestamp=1781000000
pre-device=ishtar
";

    const PROPERTIES_TEXT: &str = "\
FILE_HASH=7yP3vJ8M1qfAeMIuSv8Bq6P8xHkZ8eCwI0G2vC9q8Y4=
FILE_SIZE=4096
METADATA_HASH=sV9V3cOa1f8T5Nn+Yt0e8b1wqM3k9yvX2hR6J4iQ7nI=
METADATA_SIZE=1024
";

    fn phone() -> Phone {
        Phone {
            device: "ishtar".into(),
            serial: "2674dc3e".into(),
            installed: Some(Build { timestamp: 1_778_243_655, security_patch: "2026-04-01".into() }),
        }
    }

    fn update_with(metadata: &str, properties: &str) -> Update {
        Update { payload_offset: 0, payload_size: 0, properties: properties.into(), metadata: Metadata::parse(metadata) }
    }

    fn zip_with(entries: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data, method) in entries {
            w.start_file(*name, SimpleFileOptions::default().compression_method(*method)).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn a_full_package_for_this_phone_is_accepted() {
        assert_eq!(check(&update_with(METADATA_TEXT, PROPERTIES_TEXT), &phone()), Ok(()));
    }

    #[test]
    fn the_same_build_may_be_installed_again() {
        let same = METADATA_TEXT.replace("1781000000", "1778243655");
        assert_eq!(check(&update_with(&same, PROPERTIES_TEXT), &phone()), Ok(()));
    }

    #[test]
    fn packages_for_other_phones_are_refused() {
        let other = METADATA_TEXT.replace("pre-device=ishtar", "pre-device=nezha");
        assert_eq!(check(&update_with(&other, PROPERTIES_TEXT), &phone()), Err(Refusal::OtherDevice("nezha".into())));
        let listed = METADATA_TEXT.replace("pre-device=ishtar", "pre-device=nezha|ishtar");
        assert_eq!(check(&update_with(&listed, PROPERTIES_TEXT), &phone()), Ok(()));
        let serial = format!("{METADATA_TEXT}serialno=abc|def\n");
        assert_eq!(check(&update_with(&serial, PROPERTIES_TEXT), &phone()), Err(Refusal::OtherSerial));
        let ours = format!("{METADATA_TEXT}serialno=abc|2674dc3e\n");
        assert_eq!(check(&update_with(&ours, PROPERTIES_TEXT), &phone()), Ok(()));
        let block = METADATA_TEXT.replace("ota-type=AB", "ota-type=BLOCK");
        assert_eq!(check(&update_with(&block, PROPERTIES_TEXT), &phone()), Err(Refusal::NotAb("BLOCK".into())));
    }

    #[test]
    fn incremental_and_older_packages_are_refused() {
        let incremental = format!(
            "{METADATA_TEXT}pre-build=Xiaomi/ishtar/ishtar:16/X/OS3.0.305.0.WMACNXM:user/release-keys\npre-build-incremental=OS3.0.305.0.WMACNXM\n"
        );
        assert_eq!(check(&update_with(&incremental, PROPERTIES_TEXT), &phone()), Err(Refusal::Incremental));
        let older = METADATA_TEXT.replace("1781000000", "1770000000");
        assert_eq!(
            check(&update_with(&older, PROPERTIES_TEXT), &phone()),
            Err(Refusal::Older { package: 1_770_000_000, installed: 1_778_243_655 })
        );
        let patch = METADATA_TEXT.replace("2026-06-01", "2026-03-01");
        assert_eq!(
            check(&update_with(&patch, PROPERTIES_TEXT), &phone()),
            Err(Refusal::OlderPatch { package: "2026-03-01".into(), installed: "2026-04-01".into() })
        );
        let allowed = format!("{}spl-downgrade=yes\n", METADATA_TEXT.replace("2026-06-01", "2026-03-01"));
        assert_eq!(check(&update_with(&allowed, PROPERTIES_TEXT), &phone()), Ok(()));
    }

    #[test]
    fn a_package_may_ask_for_all_user_data_to_be_erased_either_way() {
        let plain = update_with(METADATA_TEXT, PROPERTIES_TEXT);
        assert!(!plain.wipes());
        let powerwash = update_with(METADATA_TEXT, &format!("{PROPERTIES_TEXT}POWERWASH=1\n"));
        assert!(powerwash.wipes());
        assert_eq!(check(&powerwash, &phone()), Ok(()), "erasing is asked of the user, not refused");
        let wipe = update_with(&format!("{METADATA_TEXT}ota-wipe=yes\n"), PROPERTIES_TEXT);
        assert!(wipe.wipes());
        assert!(!update_with(METADATA_TEXT, &format!("{PROPERTIES_TEXT}POWERWASH=0\n")).wipes());
        let older_patch = format!("{}ota-wipe=yes\n", METADATA_TEXT.replace("2026-06-01", "2026-03-01"));
        assert_eq!(check(&update_with(&older_patch, PROPERTIES_TEXT), &phone()), Ok(()), "the data it could not read is erased");
    }

    #[test]
    fn without_an_installed_system_only_the_package_itself_is_checked() {
        let older = METADATA_TEXT.replace("1781000000", "1770000000");
        let bare = Phone { installed: None, ..phone() };
        assert_eq!(check(&update_with(&older, PROPERTIES_TEXT), &bare), Ok(()));
    }

    #[test]
    fn retrofit_accepts_script_zips_by_their_meta_inf_entry() {
        let stored = CompressionMethod::Stored;
        let binary = (UPDATE_BINARY, &b"#!/sbin/sh"[..], stored);
        let stock = (UPDATER_SCRIPT, &b"block_image_update(\"/dev/block/by-name/system\", ...);"[..], stored);
        let dynamic = (UPDATER_SCRIPT, &br#"assert(update_dynamic_partitions(package_extract_file("image/dynamic_partitions_op_list")));
            block_image_update(map_partition("system"), ...);"#[..], stored);
        let table = ("image/dynamic_partitions_op_list", &b"remove_all_groups"[..], stored);
        let transfer = ("image/system.transfer.list", &b"4\n0\n0\n0\n"[..], stored);
        let image = ("system.img", &b"image"[..], stored);
        let unrelated = ("subsystem.img", &b"image"[..], stored);
        let incidental_payload = (PAYLOAD, &b"not an A/B update"[..], stored);
        let empty = (UPDATE_BINARY, &b""[..], stored);
        for (entries, accepted) in [
            (vec![binary], true),
            (vec![binary, unrelated], true),
            (vec![binary, stock], true),
            (vec![binary, transfer], true),
            (vec![binary, image, incidental_payload], true),
            (vec![binary, dynamic, transfer], true),
            (vec![binary, dynamic, table, transfer], true),
            (vec![stock], false),
            (vec![incidental_payload], false),
            (vec![empty], false),
        ] {
            assert_eq!(matches!(identify_for(Cursor::new(zip_with(&entries)), true), Ok(Package::Script)), accepted);
        }
    }

    #[test]
    fn retrofit_preserves_the_logical_system_for_magisk_and_its_modules() {
        let stored = CompressionMethod::Stored;
        let binary = (UPDATE_BINARY, &b"#!/sbin/sh"[..], stored);
        let marker = (UPDATER_SCRIPT, &b"#MAGISK\r\n"[..], stored);
        let patcher = ("assets/boot_patch.sh", &b""[..], stored);
        let helpers = ("assets/util_functions.sh", &b""[..], stored);
        let module = ("module.prop", &b"id=test\n"[..], stored);
        for (entries, expected) in [
            (vec![binary, marker, patcher, helpers], RetrofitScript::Magisk),
            (vec![binary, marker, module], RetrofitScript::Magisk),
            (vec![binary, marker], RetrofitScript::Ordinary),
            (vec![binary, module], RetrofitScript::Ordinary),
        ] {
            assert_eq!(retrofit_script(Cursor::new(zip_with(&entries))).unwrap(), expected);
            assert_eq!(raphael_script(Cursor::new(zip_with(&entries))).unwrap(), (false, expected));
        }
    }

    #[test]
    fn dynamic_ops_name_is_required_and_sufficient_for_the_dynamic_label() {
        let stored = CompressionMethod::Stored;
        let binary = (UPDATE_BINARY, &b"#!/sbin/sh\nexit 0\n"[..], stored);
        let helper = ("install/bin/flash_super_dummy.sh", &b"custom helper"[..], stored);
        for (name, expected) in [
            ("dynamic_partitions_op_list", true),
            ("arbitrary/nested/dynamic_partitions_op_list", true),
            ("arbitrary/dynamic_partitions_op_list.bak", false),
            ("arbitrary/dynamic_partitions_op_list/", false),
        ] {
            let bytes = zip_with(&[binary, helper, (name, b"unrecognized operations", stored)]);
            assert_eq!(identify_for(Cursor::new(&bytes), true).unwrap(), Package::Script);
            assert_eq!(raphael_script(Cursor::new(&bytes)).unwrap(), (expected, RetrofitScript::Ordinary));
        }
    }

    #[test]
    #[ignore = "requires locally supplied Magisk 23.0 and 31.1 archives"]
    fn original_magisk_archives_use_the_raphael_compatibility_path() -> Result<()> {
        let directory = std::env::var_os("SKYWARD_MAGISK_ZIP_DIR").context("set SKYWARD_MAGISK_ZIP_DIR")?;
        for name in ["Magisk-v23.0.zip", "Magisk-v31.1.zip"] {
            let path = std::path::Path::new(&directory).join(name);
            let file = std::fs::File::open(&path).with_context(|| format!("open {}", path.display()))?;
            assert!(matches!(identify_for(file.try_clone()?, true)?, Package::Script), "{name}");
            let script = retrofit_script(file)?;
            assert_eq!(script, RetrofitScript::Magisk, "{name}");
            let error = script.check_waiting_for_rom(true).expect_err("a pending layout cannot install Magisk");
            assert!(error.to_string().contains("install it before add-ons"), "{name}: {error}");
            script.check_waiting_for_rom(false)?;
            script.check_profile(true, false)?;
            script.check_profile(false, true)?;
        }
        Ok(())
    }

    #[test]
    fn a_utf8_installer_ignores_a_stale_unicode_path_extra_field() {
        use std::io::Write;
        use zip::write::FullFileOptions;

        // A valid UTF-8 name is authoritative even if an archiver left a
        // redundant Info-ZIP field with an out-of-date filename checksum.
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut options = FullFileOptions::default().compression_method(CompressionMethod::Stored);
        options.add_extra_field(0x7075, b"\x01\x00\x00\x00\x00old-name", true).unwrap();
        let name = "测试.txt";
        writer.start_file(name, options).unwrap();
        writer.write_all(b"hello").unwrap();
        writer.start_file(UPDATE_BINARY, SimpleFileOptions::default()).unwrap();
        writer.write_all(b"#!/sbin/sh\n").unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        assert_eq!(identify(Cursor::new(&bytes)).unwrap(), Package::Script);
        let mut zip = open_zip(Cursor::new(bytes)).unwrap();
        let mut text = String::new();
        zip.by_name(name).unwrap().read_to_string(&mut text).unwrap();
        assert_eq!(text, "hello");
    }

    #[test]
    fn a_missing_installer_directory_cannot_scan_the_entire_zip() {
        use std::io::Write;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(ZIP_MAGIC).unwrap();
        file.set_len(5 * 1024 * 1024 * 1024).unwrap();
        file.rewind().unwrap();
        let remaining = Arc::new(AtomicUsize::new(8 * 1024));
        let reader = InstallerZipReader { file, remaining: Arc::clone(&remaining) };
        let config = Config { archive_offset: ArchiveOffset::Known(0) };
        assert!(ZipArchive::with_config(config, reader).is_err());
        assert_eq!(remaining.load(Ordering::Relaxed), 0);
    }

    #[test]
    #[cfg(feature = "ab")]
    fn an_update_zip_gives_where_its_stored_payload_starts() {
        let payload = b"CrAU\0\0\0\0\0\0\0\x02rest of the payload";
        let bytes = zip_with(&[
            ("payload.bin", payload, CompressionMethod::Stored),
            ("payload_properties.txt", PROPERTIES_TEXT.as_bytes(), CompressionMethod::Stored),
            ("META-INF/com/android/metadata", METADATA_TEXT.as_bytes(), CompressionMethod::Deflated),
        ]);
        let Package::Update(u) = identify(Cursor::new(&bytes)).unwrap() else { panic!("an update package") };
        let at = u.payload_offset as usize;
        assert_eq!(&bytes[at..at + payload.len()], payload);
        assert_eq!(u.payload_size, payload.len() as u64);
        assert_eq!(u.properties, PROPERTIES_TEXT);
        assert_eq!(u.version(), Some("OS3.0.306.0.WMACNXM"));
    }

    #[test]
    fn script_zips_compressed_payloads_and_other_files_are_told_apart() {
        let script = zip_with(&[("META-INF/com/google/android/update-binary", b"#!/sbin/sh\n", CompressionMethod::Deflated)]);
        assert_eq!(identify(Cursor::new(script)).unwrap(), Package::Script);
        let squeezed = zip_with(&[
            ("payload.bin", &[7u8; 4096], CompressionMethod::Deflated),
            ("payload_properties.txt", PROPERTIES_TEXT.as_bytes(), CompressionMethod::Stored),
            ("META-INF/com/android/metadata", METADATA_TEXT.as_bytes(), CompressionMethod::Stored),
        ]);
        #[cfg(feature = "ab")]
        assert!(identify(Cursor::new(squeezed)).is_err());
        #[cfg(not(feature = "ab"))]
        assert_eq!(identify(Cursor::new(squeezed)).unwrap(), Package::Unknown);
        let other = zip_with(&[("readme.txt", b"hello", CompressionMethod::Stored)]);
        assert_eq!(identify(Cursor::new(other)).unwrap(), Package::Unknown);
        let text = Image { kind: image::ImageKind::Other, layout: image::Layout::whole(14) };
        assert_eq!(identify(Cursor::new(b"just some text".to_vec())).unwrap(), Package::Image(text), "no zip, and nothing an image is known by");
        assert_eq!(identify(Cursor::new(Vec::new())).unwrap(), Package::Image(Image { kind: image::ImageKind::Other, layout: image::Layout::whole(0) }));
    }

    #[cfg(not(feature = "ab"))]
    #[test]
    fn raphael_runs_the_installer_even_with_incidental_payload_or_system_metadata() {
        let stored = CompressionMethod::Stored;
        let script = (UPDATE_BINARY, &b"#!/sbin/sh\n"[..], stored);
        for entries in [
            vec![script, (PAYLOAD, &b"CrAU"[..], stored), (PROPERTIES, &b"FILE_SIZE=4"[..], stored)],
            vec![script, ("system.toml", &b"id = 'other'"[..], stored)],
        ] {
            let bytes = zip_with(&entries);
            for retrofit in [false, true] {
                assert_eq!(identify_for(Cursor::new(&bytes), retrofit).unwrap(), Package::Script);
            }
        }
    }
}
