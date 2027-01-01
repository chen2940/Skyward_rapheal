//! Identifies script ZIPs and partition images for the Raphael installer.

use crate::image::{self, Image};
use anyhow::{Context, Result};
#[cfg(any(target_os = "android", test))]
use anyhow::ensure;
use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use zip::read::{ArchiveOffset, Config};
#[cfg(test)]
use zip::CompressionMethod;
use zip::ZipArchive;

#[cfg(any(target_os = "android", test))]
mod raphael;
#[cfg(any(target_os = "android", test))]
pub(crate) use raphael::RetrofitScript;
#[cfg(target_os = "android")]
pub(crate) use raphael::check_static as check_raphael_static;
#[cfg(any(target_os = "android", test))]
pub(crate) use raphael::ScriptRequirements;

#[cfg(test)]
const PAYLOAD: &str = "payload.bin";
#[cfg(test)]
const PROPERTIES: &str = "payload_properties.txt";
#[cfg(any(target_os = "android", test))]
const METADATA: &str = "META-INF/com/android/metadata";
/// The install script of a zip that installs itself.
pub const UPDATE_BINARY: &str = "META-INF/com/google/android/update-binary";
#[cfg(any(target_os = "android", test))]
const UPDATER_SCRIPT: &str = "META-INF/com/google/android/updater-script";
#[cfg(any(target_os = "android", test))]
const MAX_UPDATER_SCRIPT: u64 = 1 << 20;

#[cfg(test)]
pub(crate) fn raphael_script_requirements<R: Read + Seek>(file: R) -> Result<ScriptRequirements> {
    inspect_script_requirements(&mut open_zip(file).context("read the installer ZIP directory")?)
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn inspect_script_requirements<R: Read + Seek>(zip: &mut ZipArchive<R>) -> Result<ScriptRequirements> {
    raphael::script_requirements(zip)
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn uses_block_ota<R: Read + Seek>(zip: &ZipArchive<R>) -> bool {
    // Full OTAs can create a stash directory even when ota-required-cache=0
    // and the transfer lists have no stash commands.
    zip.index_for_name(UPDATER_SCRIPT).is_some()
        && zip.file_names().flatten().any(|name| {
            let Some(prefix) = name.strip_suffix(".transfer.list") else { return false };
            [".new.dat", ".new.dat.br", ".patch.dat"].iter()
                .any(|suffix| zip.index_for_name(&format!("{prefix}{suffix}")).is_some())
        })
}

#[cfg(test)]
pub(crate) fn retrofit_script<R: Read + Seek>(file: R) -> Result<RetrofitScript> {
    let mut zip = open_zip(file).context("read the installer ZIP directory")?;
    raphael::identify(&mut zip)
}

#[cfg(test)]
pub(crate) fn raphael_script<R: Read + Seek>(file: R) -> Result<(bool, RetrofitScript)> {
    inspect_script(&mut open_zip(file).context("read the installer ZIP directory")?)
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn inspect_script<R: Read + Seek>(zip: &mut ZipArchive<R>) -> Result<(bool, RetrofitScript)> {
    let dynamic = raphael::has_dynamic_ops(zip);
    if let Some(template) = raphael::cust_pool(zip).context("prepare Raphael system/vendor/cust pool from the ZIP")? {
        return Ok((true, RetrofitScript::CustPool(template)));
    }
    let hints = raphael::identify(zip).unwrap_or_else(|error| {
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

/// How a partition image is packed inside a ROM ZIP, beyond the ZIP's own
/// compression.
#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Codec {
    Raw,
    Gzip,
    Brotli,
    Zstd,
    Xz,
    Lz4,
}

#[cfg(any(target_os = "android", test))]
const CODECS: [(&str, Codec); 6] =
    [("", Codec::Raw), (".gz", Codec::Gzip), (".br", Codec::Brotli), (".zst", Codec::Zstd), (".xz", Codec::Xz), (".lz4", Codec::Lz4)];

/// Directories ROM builders put whole-partition images in. MIUI static OTAs
/// also keep boot images in `firmware-update/`, next to firmware that is
/// never installed into a secondary group.
#[cfg(any(target_os = "android", test))]
const IMAGE_DIRECTORIES: [&str; 3] = ["", "images/", "IMAGES/"];

/// One partition image: a single member, or members `NAME.00`, `NAME.01`,
/// ... whose contents concatenate into one stream before decoding.
#[cfg(any(target_os = "android", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct ImageSource {
    members: Vec<(usize, String)>,
    codec: Codec,
    split: bool,
}

#[cfg(any(target_os = "android", test))]
fn find_image<R: Read + Seek>(zip: &ZipArchive<R>, static_ota: bool, name: &str) -> Option<ImageSource> {
    let directories = IMAGE_DIRECTORIES.iter().copied().chain(static_ota.then_some("firmware-update/"));
    for directory in directories {
        for (suffix, codec) in CODECS {
            let base = format!("{directory}{name}{suffix}");
            if let Some(index) = zip.index_for_name(&base) {
                return Some(ImageSource { members: vec![(index, base)], codec, split: false });
            }
            if codec == Codec::Raw {
                continue;
            }
            for width in [2, 3] {
                let mut members = Vec::new();
                while let Some(index) = zip.index_for_name(&format!("{base}.{:0width$}", members.len())) {
                    members.push((index, format!("{base}.{:0width$}", members.len())));
                }
                if !members.is_empty() {
                    return Some(ImageSource { members, codec, split: true });
                }
            }
        }
    }
    None
}

/// Reads members stored without ZIP compression one after another. Each read
/// reopens the member at its offset, so no entry borrow outlives a call.
#[cfg(any(target_os = "android", test))]
struct StoredMembers<'a, R> {
    zip: &'a mut ZipArchive<InstallerZipReader<R>>,
    members: Vec<(usize, u64)>,
    at: usize,
    offset: u64,
}

#[cfg(any(target_os = "android", test))]
impl<R: Read + Seek> Read for StoredMembers<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while let Some(&(index, size)) = self.members.get(self.at) {
            if self.offset == size {
                self.at += 1;
                self.offset = 0;
                continue;
            }
            if buffer.is_empty() {
                return Ok(0);
            }
            let mut member = self.zip.by_index_seek(index).map_err(io::Error::other)?;
            member.seek(SeekFrom::Start(self.offset))?;
            let count = (&mut member).take(size - self.offset).read(buffer)?;
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.offset += count as u64;
            return Ok(count);
        }
        Ok(0)
    }
}

#[cfg(any(target_os = "android", test))]
fn decoder<'a>(codec: Codec, input: Box<dyn Read + 'a>) -> Result<Box<dyn Read + 'a>> {
    const BUFFER: usize = 1 << 20;
    Ok(match codec {
        Codec::Raw => input,
        Codec::Gzip => Box::new(flate2::bufread::MultiGzDecoder::new(io::BufReader::with_capacity(BUFFER, input))),
        Codec::Brotli => Box::new(brotli_decompressor::Decompressor::new(input, 1 << 16)),
        Codec::Zstd => Box::new(zstd::stream::read::Decoder::with_buffer(io::BufReader::with_capacity(BUFFER, input))?),
        Codec::Xz => Box::new(liblzma::read::XzDecoder::new_multi_decoder(input)),
        Codec::Lz4 => Box::new(lz4_flex::frame::FrameDecoder::new(input)),
    })
}

/// True when the ZIP can be installed by running its own installer inside
/// a block-device view of one secondary group: it has an update-binary, does
/// not carry an A/B payload or a dynamic partition operation list, and does
/// not edit or restore partition tables.
#[cfg(any(target_os = "android", test))]
pub fn check_multi_android_script<R: Read + Seek>(file: R) -> Result<()> {
    let mut zip = open_zip(file).context("open the ROM ZIP")?;
    ensure!(matches!(identify_zip(&mut zip)?, Package::Script), "the ZIP has no installer and no complete partition images");
    ensure!(zip.index_for_name("payload.bin").is_none(), "A/B OTA payloads have no isolated partition target");
    ensure!(!raphael::has_dynamic_ops(&zip), "dynamic partition installers cannot run inside a secondary group");
    let requirements = raphael::script_requirements(&mut zip)?;
    ensure!(!requirements.edits_gpt && !requirements.raw_disk_restore,
        "the installer rewrites partition tables, which a secondary group cannot isolate");
    Ok(())
}

#[cfg(any(target_os = "android", test))]
pub struct MultiAndroidImages<R> {
    zip: ZipArchive<InstallerZipReader<R>>,
    transfers: Option<[raphael::Transfer; 2]>,
    decoded: BTreeMap<String, u64>,
}

#[cfg(any(target_os = "android", test))]
impl<R: Read + Seek> MultiAndroidImages<R> {
    pub fn open(file: R) -> Result<Self> {
        let mut zip = open_zip(file).context("open the ROM image ZIP")?;
        ensure!(zip.index_for_name("payload.bin").is_none(), "A/B OTA payloads have no isolated partition target");
        ensure!(!raphael::has_dynamic_ops(&zip), "dynamic OTA ZIPs need complete physical backing images for multi-Android");
        let transfers = raphael::has_static_transfers(&zip).then(|| raphael::isolated_static_transfers(&mut zip)).transpose()?;
        // A ZIP with its own installer still qualifies when it ships whole
        // System and Vendor images: those are written directly, its script
        // is not run.
        let images = ["system.img", "vendor.img"].iter().all(|name| find_image(&zip, false, name).is_some());
        ensure!(transfers.is_some() || images || zip.index_for_name(UPDATE_BINARY).is_none(),
            "use a full static Raphael OTA or a ZIP with complete partition images");
        Ok(Self { zip, transfers, decoded: BTreeMap::new() })
    }

    pub fn is_static_ota(&self) -> bool {
        self.transfers.is_some()
    }

    pub fn static_transfer_sizes(&self) -> Option<[u64; 2]> {
        self.transfers.as_ref().map(|transfers| transfers.each_ref().map(|transfer| transfer.bytes))
    }

    fn source(&self, name: &str) -> Option<ImageSource> {
        find_image(&self.zip, self.is_static_ota(), name)
    }

    pub fn has_cust_image(&self) -> bool {
        self.source("cust.img").is_some()
    }

    /// The members holding an image, for logs and error messages.
    pub fn image_members(&self, name: &str) -> Option<Vec<String>> {
        self.source(name).map(|source| source.members.into_iter().map(|(_, member)| member).collect())
    }

    fn encoded(&mut self, source: &ImageSource) -> Result<Box<dyn Read + '_>> {
        if let ([(index, _)], false) = (source.members.as_slice(), source.split) {
            return Ok(Box::new(self.zip.by_index(*index)?));
        }
        let mut members = Vec::new();
        for (index, member) in &source.members {
            let entry = self.zip.by_index(*index)?;
            ensure!(entry.compression() == zip::CompressionMethod::Stored, "split image part {member} must be stored without ZIP compression");
            ensure!(entry.is_file() && !entry.is_symlink(), "invalid split image part {member}");
            members.push((*index, entry.size()));
        }
        Ok(Box::new(StoredMembers { zip: &mut self.zip, members, at: 0, offset: 0 }))
    }

    /// The decoded length of a packed image. Gzip members stored without
    /// ZIP compression carry it in their trailers. Other codecs are decoded
    /// once to count it. Installation still checks the exact length.
    fn decoded_size(&mut self, source: &ImageSource) -> Result<u64> {
        let key = source.members[0].1.clone();
        if let Some(&bytes) = self.decoded.get(&key) {
            return Ok(bytes);
        }
        let mut trailers = Some(0u64);
        if source.codec == Codec::Gzip {
            for (index, _) in &source.members {
                let Ok(mut member) = self.zip.by_index_seek(*index) else { trailers = None; break };
                let size = member.size();
                if size < 18 {
                    trailers = None;
                    break;
                }
                // A trailer only describes its own part when the part is a
                // complete gzip member rather than a byte range of one.
                let mut magic = [0; 3];
                member.read_exact(&mut magic)?;
                if magic != [0x1f, 0x8b, 0x08] {
                    trailers = None;
                    break;
                }
                member.seek(SeekFrom::End(-4))?;
                let mut isize = [0; 4];
                member.read_exact(&mut isize)?;
                trailers = trailers.map(|total| total + u64::from(u32::from_le_bytes(isize)));
            }
        } else {
            trailers = None;
        }
        let bytes = match trailers {
            Some(bytes) => bytes,
            None => {
                let codec = source.codec;
                let mut decoded = decoder(codec, self.encoded(source)?)?;
                io::copy(&mut decoded, &mut io::sink()).with_context(|| format!("decode {key} to measure it"))?
            }
        };
        self.decoded.insert(key, bytes);
        Ok(bytes)
    }

    /// Reads a full static OTA's new data in transfer-list order. Ranges
    /// are disjoint, but may target offsets in any order.
    pub fn with_transfer(&mut self, name: &str, limit: u64, action: impl FnOnce(&mut dyn Read, &[(u64, u64)]) -> Result<()>) -> Result<()> {
        let transfers = self.transfers.as_ref().context("missing static OTA transfer lists")?;
        let transfer = match name {
            "system" => &transfers[0],
            "vendor" => &transfers[1],
            _ => anyhow::bail!("no static OTA transfer list for {name}"),
        };
        ensure!(transfer.bytes <= limit, "{name} needs {} bytes, partition has {limit} bytes", transfer.bytes);
        let mut data = self.zip.by_name(&transfer.member)?;
        let ranges = transfer.new_ranges().collect::<Vec<_>>();
        let run = |input: &mut dyn Read| -> Result<()> {
            action(input, &ranges)?;
            let mut extra = [0; 1];
            // Brotli's adapter checks buffered trailing input on the second EOF read.
            ensure!(input.read(&mut extra)? == 0 && input.read(&mut extra)? == 0,
                "transfer data exceeds the declared new ranges");
            Ok(())
        };
        if transfer.brotli {
            run(&mut brotli_decompressor::Decompressor::new(&mut data, 64 << 10))
        } else {
            run(&mut data)
        }.with_context(|| format!("decode {name} from {}", transfer.member))?;
        ensure!(data.read(&mut [0; 1])? == 0, "trailing bytes in {}", transfer.member);
        Ok(())
    }

    pub fn with_image<T>(&mut self, name: &str, limit: u64, action: impl FnOnce(&mut dyn Read, u64) -> Result<T>) -> Result<T> {
        let source = self.source(name).with_context(|| format!("missing ROM image {name}"))?;
        for (index, member) in &source.members {
            let entry = self.zip.by_index(*index)?;
            ensure!(entry.is_file() && !entry.is_symlink(), "invalid image type for {member}");
        }
        let bytes = if source.codec == Codec::Raw {
            self.zip.by_index(source.members[0].0)?.size()
        } else {
            let bytes = self.decoded_size(&source)?;
            if source.codec == Codec::Gzip {
                // Gzip trailers keep the length modulo 4 GiB. A filesystem
                // that claims more than that is measured by decoding it.
                let mut head = [0; 4096];
                let complete = decoder(source.codec, self.encoded(&source)?)?.read_exact(&mut head).is_ok();
                let claimed = if complete {
                    skyward_block::probe::android_filesystem(head[1024..].try_into()?)?.map(|(_, bytes)| bytes)
                } else {
                    None
                };
                if claimed.is_some_and(|claimed| claimed > bytes) {
                    self.decoded.remove(&source.members[0].1);
                    let codec = source.codec;
                    let measured = io::copy(&mut decoder(codec, self.encoded(&source)?)?, &mut io::sink())
                        .with_context(|| format!("decode {name} to measure it"))?;
                    self.decoded.insert(source.members[0].1.clone(), measured);
                    measured
                } else {
                    bytes
                }
            } else {
                bytes
            }
        };
        ensure!(bytes >= 4, "invalid image size for {name}");
        let codec = source.codec;
        let mut image = decoder(codec, self.encoded(&source)?)?;
        let mut prefix = [0; 4];
        image.read_exact(&mut prefix)?;
        let mut checked = prefix.as_slice().chain(image);
        let read = || {
            if prefix == android_sparse_image::HEADER_MAGIC.to_le_bytes() {
                ensure!(matches!(name, "system.img" | "vendor.img" | "cust.img"), "{name} must be a raw boot image");
                let mut sparse = crate::image::sparse_stream::SparseStream::open(checked, bytes)?;
                let expanded = sparse.size();
                ensure!(expanded <= limit, "{name} expands to {expanded} bytes, partition has {limit} bytes");
                return action(&mut sparse, expanded);
            }
            ensure!(bytes <= limit, "{name} needs {bytes} bytes, partition has {limit} bytes");
            action(&mut checked, bytes)
        };
        read().with_context(|| format!("read {name}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Package {
    /// A file that is no zip: an image, of a kind what it holds tells, or
    /// of none this recovery knows.
    Image(Image),
    /// A zip that installs itself by running the script inside it.
    Script,
    Unknown,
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
    identify_open(file).map(|(package, _)| package)
}

/// Keep the directory and reader when the caller will inspect or extract
/// the updater. This also keeps all of those reads on the same FUSE view.
pub(crate) fn identify_open<R: Read + Seek>(mut file: R) -> Result<(Package, Option<ZipArchive<InstallerZipReader<R>>>)> {
    let mut head = Vec::with_capacity(ZIP_MAGIC.len());
    (&mut file).take(ZIP_MAGIC.len() as u64).read_to_end(&mut head).context("read the package's first bytes")?;
    if head != ZIP_MAGIC {
        let len = file.seek(SeekFrom::End(0)).context("find the package's size")?;
        let image = image::open_for_install(&mut file, len)?;
        return Ok((Package::Image(image), None));
    }
    file.seek(SeekFrom::Start(0)).context("rewind the package")?;
    let mut zip = open_zip(file).context("read the zip directory")?;
    let package = identify_zip(&mut zip)?;
    let archive = matches!(package, Package::Script).then_some(zip);
    Ok((package, archive))
}

fn identify_zip<R: Read + Seek>(zip: &mut ZipArchive<R>) -> Result<Package> {
    if zip.index_for_name(UPDATE_BINARY).is_none() {
        return Ok(Package::Unknown);
    }
    let entry = zip.by_name(UPDATE_BINARY).context("open the install script")?;
    anyhow::ensure!(entry.is_file() && !entry.is_symlink() && entry.size() > 0, "invalid {UPDATE_BINARY}");
    Ok(Package::Script)
}

/// Device properties checked against a recovery wipe request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Phone {
    /// ro.product.device
    pub device: String,
    /// ro.serialno
    pub serial: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    #[test]
    fn one_script_archive_can_be_classified_checked_and_read() -> Result<()> {
        let binary = b"#!/sbin/sh\ncommand -v twrp >/dev/null || fail Missing\n";
        let bytes = zip_with(&[(UPDATE_BINARY, binary, CompressionMethod::Deflated)]);
        let (package, archive) = identify_open(Cursor::new(bytes))?;
        assert!(matches!(package, Package::Script));
        let mut archive = archive.expect("script archive");
        assert!(inspect_script_requirements(&mut archive)?.twrp);
        assert_eq!(inspect_script(&mut archive)?, (false, RetrofitScript::Ordinary));
        let mut extracted = Vec::new();
        archive.by_name(UPDATE_BINARY)?.read_to_end(&mut extracted)?;
        assert_eq!(extracted, binary);
        Ok(())
    }

    #[test]
    fn kernel_updaters_use_the_ordinary_zip_install_path() -> Result<()> {
        let stored = CompressionMethod::Stored;
        let binary = (UPDATE_BINARY, b"#!/sbin/sh".as_slice(), stored);
        let script = (UPDATER_SCRIPT, b"#FLASHAFTERUPDATEV2\n# AK_BASE_VERSION=20241217\n".as_slice(), stored);
        let control = ("anykernel.sh", b"kernel.string=test".as_slice(), stored);
        let core = ("tools/ak3-core.sh", b"# core".as_slice(), stored);
        let inspect = |entries: &[(&str, &[u8], CompressionMethod)]| raphael_script(Cursor::new(zip_with(entries)));
        assert_eq!(inspect(&[binary, script, control, core])?, (false, RetrofitScript::Ordinary));
        assert_eq!(inspect(&[binary, script, control])?, (false, RetrofitScript::Ordinary));
        Ok(())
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
    fn multi_android_streams_bounded_raw_images() -> Result<()> {
        let member = ("system.img", b"physical raw backing image".as_slice(), CompressionMethod::Deflated);
        let mut rom = MultiAndroidImages::open(Cursor::new(zip_with(&[member])))?;
        assert!(rom.with_image("system.img", 8, |_, _| Ok(())).is_err());
        let image = rom.with_image("system.img", 128, |input, length| {
            let mut read = Vec::new();
            input.read_to_end(&mut read)?;
            assert_eq!(read.len() as u64, length);
            Ok(read)
        })?;
        assert_eq!(image, member.1);
        let sparse = android_sparse_image::HEADER_MAGIC.to_le_bytes();
        let mut rom = MultiAndroidImages::open(Cursor::new(zip_with(&[("system.img", &sparse, member.2)])))?;
        assert!(rom.with_image("system.img", 128, |_, _| Ok(())).is_err());
        assert!(MultiAndroidImages::open(Cursor::new(zip_with(&[member, (UPDATE_BINARY, b"updater", member.2)]))).is_err());
        Ok(())
    }

    #[test]
    fn multi_android_streams_sparse_zip_members_and_checks_the_expanded_size() -> Result<()> {
        use android_sparse_image::{ChunkHeader, ChunkType, DEFAULT_BLOCKSIZE, FileHeader};

        let raw = [0xa5; 4096];
        let pattern = [1, 2, 3, 4];
        let mut expected = raw.to_vec();
        expected.extend(pattern.repeat(1024));
        expected.extend([0; 4096]);
        let checksum = crc32fast::hash(&expected);
        let header = FileHeader { block_size: DEFAULT_BLOCKSIZE, blocks: 3, chunks: 4, checksum };
        let crc_chunk = ChunkHeader { chunk_type: ChunkType::Crc32, chunk_size: 0, total_size: 16 };
        let sparse = [
            header.to_bytes().as_slice(),
            &ChunkHeader::new_raw(1, DEFAULT_BLOCKSIZE)?.to_bytes(), &raw,
            &ChunkHeader::new_fill(1).to_bytes(), &pattern,
            &ChunkHeader::new_dontcare(1).to_bytes(),
            &crc_chunk.to_bytes(), &checksum.to_le_bytes(),
        ].concat();
        let zip = |name, bytes| MultiAndroidImages::open(Cursor::new(zip_with(&[(name, bytes, CompressionMethod::Deflated)])));
        let name = "system.img";
        let size = expected.len() as u64;
        let mut rom = zip(name, &sparse)?;
        assert!(rom.with_image::<()>(name, size - 1, |_, _| panic!("oversized image reached the reader")).is_err());
        rom.with_image(name, size, |input, expanded| {
            assert_eq!(expanded, size);
            let mut actual = Vec::new();
            let mut buffer = [0; 137];
            loop {
                let count = input.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                actual.extend_from_slice(&buffer[..count]);
            }
            assert_eq!(actual, expected);
            Ok(())
        })?;
        assert!(zip("boot.img", &sparse)?.with_image("boot.img", size, |_, _| Ok(())).is_err());

        let mut bad_crc = sparse.clone();
        *bad_crc.last_mut().unwrap() ^= 1;
        let mut trailing = sparse.clone();
        trailing.push(0);
        let mut bad_chunk = sparse.clone();
        let first_chunk = header.to_bytes().len();
        bad_chunk[first_chunk..first_chunk + 12].copy_from_slice(&ChunkHeader::new_dontcare(4).to_bytes());
        for malformed in [bad_crc.as_slice(), trailing.as_slice(), bad_chunk.as_slice(), &sparse[..sparse.len() - 1]] {
            let mut rom = zip(name, malformed)?;
            assert!(rom.with_image(name, size, |input, _| Ok(std::io::copy(input, &mut std::io::sink())?)).is_err());
        }
        Ok(())
    }

    #[test]
    fn multi_android_reads_split_gzip_and_nested_compressed_images() -> Result<()> {
        use std::io::Write as _;
        let stored = CompressionMethod::Stored;
        let system: Vec<u8> = (0..(3 << 16)).map(|at| (at % 251) as u8).collect();
        let vendor: Vec<u8> = (0..(1 << 16)).map(|at| (at % 13) as u8).collect();
        let gzip = |bytes: &[u8]| {
            let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(bytes).unwrap();
            encoder.finish().unwrap()
        };
        let parts = [gzip(&system[..1 << 16]), gzip(&system[1 << 16..])];
        let vendor_zstd = zstd::encode_all(vendor.as_slice(), 3)?;
        let entries = [
            (UPDATE_BINARY, b"#!/sbin/sh\n".as_slice(), stored),
            ("system.img.gz.00", parts[0].as_slice(), stored),
            ("system.img.gz.01", parts[1].as_slice(), stored),
            ("images/vendor.img.zst", vendor_zstd.as_slice(), CompressionMethod::Deflated),
            ("boot.img", b"ANDROID!boot".as_slice(), CompressionMethod::Deflated),
        ];
        let mut rom = MultiAndroidImages::open(Cursor::new(zip_with(&entries)))?;
        assert_eq!(rom.image_members("system.img").unwrap(), ["system.img.gz.00", "system.img.gz.01"]);
        let read = |rom: &mut MultiAndroidImages<_>, name, limit| rom.with_image(name, limit, |input, bytes| {
            let mut all = Vec::new();
            input.read_to_end(&mut all)?;
            assert_eq!(all.len() as u64, bytes);
            Ok(all)
        });
        assert_eq!(read(&mut rom, "system.img", system.len() as u64)?, system);
        assert!(read(&mut rom, "system.img", system.len() as u64 - 1).is_err());
        assert_eq!(read(&mut rom, "vendor.img", vendor.len() as u64)?, vendor);
        assert_eq!(read(&mut rom, "boot.img", 64)?, b"ANDROID!boot");

        // Script-only packages still need their installer to run.
        let script = [entries[0], entries[4]];
        assert!(MultiAndroidImages::open(Cursor::new(zip_with(&script))).is_err());
        check_multi_android_script(Cursor::new(zip_with(&script)))?;
        let gpt = (UPDATE_BINARY, b"#!/sbin/sh\nsgdisk --delete=5 /dev/block/sda\n".as_slice(), stored);
        assert!(check_multi_android_script(Cursor::new(zip_with(&[gpt]))).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires a locally available split-gzip ROM ZIP such as the OriginOS 7 Raphael package"]
    fn local_split_gzip_rom_reports_its_images() -> Result<()> {
        let path = std::env::var_os("SKYWARD_SPLIT_GZIP_ROM").context("set SKYWARD_SPLIT_GZIP_ROM")?;
        let mut rom = MultiAndroidImages::open(std::io::BufReader::new(std::fs::File::open(path)?))?;
        for name in ["system.img", "vendor.img", "boot.img", "dtbo.img", "vbmeta.img"] {
            let members = rom.image_members(name).with_context(|| format!("missing {name}"))?;
            let (bytes, head) = rom.with_image(name, u64::MAX, |input, bytes| {
                let mut head = vec![0; 8192];
                input.read_exact(&mut head)?;
                Ok((bytes, head))
            })?;
            if name == "system.img" {
                // A retrofit ROM's first backing starts with LP geometry, a
                // static one with its filesystem.
                let filesystem = skyward_block::probe::android_filesystem(head[1024..4096].try_into()?)?;
                assert!(filesystem.is_some_and(|(_, size)| size <= bytes) || skyward_lp::is_geometry(&head[4096..]),
                    "{name}: {filesystem:?} in {bytes}");
            }
            eprintln!("{name}: {bytes} bytes from {members:?}");
        }
        Ok(())
    }

    #[test]
    fn multi_android_rejects_split_parts_that_the_zip_compressed() {
        let deflated = CompressionMethod::Deflated;
        let entries = [("system.img.gz.00", b"\x1f\x8b".as_slice(), deflated), ("vendor.img", b"vendor-image".as_slice(), deflated)];
        let mut rom = MultiAndroidImages::open(Cursor::new(zip_with(&entries))).unwrap();
        assert!(rom.with_image("system.img", 1 << 20, |_, _| Ok(())).is_err());
    }

    #[test]
    fn multi_android_accepts_full_static_system_vendor_transfer_images() -> Result<()> {
        let stored = CompressionMethod::Stored;
        let script = (UPDATER_SCRIPT, &br#"
            block_image_update("/dev/block/bootdevice/by-name/system", package_extract_file("system.transfer.list"), "system.new.dat", "system.patch.dat");
            block_image_update("/dev/block/by-name/vendor", package_extract_file("vendor.transfer.list"), "vendor.new.dat.br", "vendor.patch.dat");
        "#[..], stored);
        let metadata = (METADATA, &b"pre-device=raphael,raphaelin\n"[..], stored);
        let system_list = ("system.transfer.list", &b"4\n3\n0\n0\nnew 2,2,3\nzero 2,1,2\nnew 2,0,1\n"[..], stored);
        let vendor_list = ("vendor.transfer.list", &b"4\n1\n0\n0\nnew 2,0,1\nerase 2,3,4\n"[..], stored);
        let system_bytes = [[7; 4096], [8; 4096]].concat();
        let system_data = ("system.new.dat", system_bytes.as_slice(), stored);
        let vendor_data = ("vendor.new.dat.br", &b"\x1f\xff\x0f\xf8\x25\x12\xe2\xb1\x40\x20\xf7\x00\x00"[..], stored);
        let boot = ("firmware-update/dtbo.img", &b"dtbo image"[..], stored);
        let mut entries = [script, metadata, system_list, vendor_list, system_data, vendor_data, boot];
        let mut rom = MultiAndroidImages::open(Cursor::new(zip_with(&entries)))?;
        assert!(rom.is_static_ota());
        assert_eq!(rom.static_transfer_sizes(), Some([12288, 16384]));
        assert!(rom.with_transfer("vendor", 16383, |_, _| panic!("oversized image reached writer")).is_err());
        let mut system = [0; 12288];
        rom.with_transfer("system", 12288, |input, ranges| {
            assert_eq!(ranges, &[(8192, 12288), (0, 4096)]);
            for &(start, end) in ranges {
                input.read_exact(&mut system[start as usize..end as usize])?;
            }
            Ok(())
        })?;
        assert_eq!(&system[..4096], &[8; 4096]);
        assert_eq!(&system[4096..8192], &[0; 4096]);
        assert_eq!(&system[8192..], &[7; 4096]);
        rom.with_transfer("vendor", 16384, |input, ranges| {
            assert_eq!(ranges, &[(0, 4096)]);
            let mut bytes = [0; 4096];
            input.read_exact(&mut bytes)?;
            assert_eq!(bytes, [9; 4096]);
            Ok(())
        })?;
        assert_eq!(rom.with_image("dtbo.img", 10, |_, bytes| Ok(bytes))?, 10);
        entries[5].1 = &vendor_data.1[..8];
        let mut truncated = MultiAndroidImages::open(Cursor::new(zip_with(&entries)))?;
        assert!(truncated.with_transfer("vendor", 16384, |input, _| Ok(input.read_exact(&mut [0; 4096])?)).is_err());
        entries[2].1 = b"4\n3\n0\n0\nnew 2,2,3\nzero 2,2,3\nnew 2,0,1\n";
        assert!(MultiAndroidImages::open(Cursor::new(zip_with(&entries))).is_err());
        Ok(())
    }

    #[test]
    fn multi_android_reports_nested_dynamic_ota() {
        let stored = CompressionMethod::Stored;
        let entries = [
            (UPDATE_BINARY, &b"updater"[..], stored),
            ("image/dynamic_partitions_op_list", &b"remove_all_groups"[..], stored),
            ("image/system.transfer.list", &b"4\n0\n0\n0\n"[..], stored),
        ];
        let error = MultiAndroidImages::open(Cursor::new(zip_with(&entries))).err().unwrap();
        assert!(error.to_string().contains("dynamic OTA"), "{error:#}");
    }

    #[test]
    #[ignore = "requires a locally available static Raphael OTA ZIP"]
    fn local_static_ota_streams_system_and_vendor() -> Result<()> {
        let path = std::env::var_os("SKYWARD_STATIC_OTA").context("set SKYWARD_STATIC_OTA")?;
        let mut rom = MultiAndroidImages::open(std::io::BufReader::new(std::fs::File::open(path)?))?;
        let sizes = rom.static_transfer_sizes().context("expected a static OTA")?;
        for (name, bytes) in ["system", "vendor"].into_iter().zip(sizes) {
            rom.with_transfer(name, bytes, |input, ranges| {
                let mut prefix = [0; 4096];
                for &(start, end) in ranges {
                    let mut chunk = input.take(end - start);
                    if start == 0 {
                        chunk.read_exact(&mut prefix)?;
                    }
                    io::copy(&mut chunk, &mut io::sink())?;
                    assert_eq!(chunk.limit(), 0, "truncated {name} extent at {start}");
                }
                let filesystem: &[u8; 3072] = prefix[1024..].try_into().unwrap();
                assert!(skyward_block::probe::android_filesystem(filesystem)?.is_some_and(|(_, size)| size <= bytes), "{name}");
                eprintln!("{name}: {bytes} bytes");
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn full_block_ota_uses_cache_even_with_no_stash_blocks() -> Result<()> {
        let stored = CompressionMethod::Stored;
        let binary = (UPDATE_BINARY, &b"updater"[..], stored);
        let script = (UPDATER_SCRIPT, &b"block_image_update(...)"[..], stored);
        let metadata = (METADATA, &b"ota-required-cache=0\nota-type=BLOCK\n"[..], stored);
        let transfer = ("images/vendor.transfer.list", &b"4\n180\n0\n0\n"[..], stored);
        for payload in ["images/vendor.new.dat.br", "images/vendor.new.dat", "images/vendor.patch.dat"] {
            let zip = zip_with(&[binary, script, metadata, transfer, (payload, b"", stored)]);
            assert!(uses_block_ota(&open_zip(Cursor::new(zip))?), "{payload}");
        }
        for entries in [vec![binary], vec![binary, script], vec![binary, script, transfer],
            vec![binary, transfer, ("images/vendor.new.dat", b"", stored)]] {
            assert!(!uses_block_ota(&open_zip(Cursor::new(zip_with(&entries)))?));
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires the locally available original MIUI OTA ZIPs, opened read-only"]
    fn official_miui_block_otas() -> Result<()> {
        use crate::signature::{self, Verdict};
        use std::{fs::File, io::BufReader, path::PathBuf};

        let root = PathBuf::from(std::env::var_os("SKYWARD_RAPHAEL_ROM_DIR").context("set SKYWARD_RAPHAEL_ROM_DIR")?);
        let keys = signature::raphael_keys()?;
        for name in ["miui_RAPHAELS_V10.4.1.0.PFKCNXM_ff9fc7e2a8_9.0.zip", "miui_RAPHAEL_V12.5.6.0.RFKCNXM_f5fe3b4a6f_11.0.zip"] {
            let path = root.join(name);
            let open = || File::open(&path).map(|file| BufReader::with_capacity(1 << 16, file));
            assert!(uses_block_ota(&open_zip(open()?)?), "{name}");
            let (dynamic, script) = raphael_script(open()?)?;
            assert!(!dynamic && matches!(script, RetrofitScript::Static(_)), "{name}: {script:?}");
            assert_eq!(signature::verify(open()?, std::fs::metadata(&path)?.len(), &keys, |_, _| true)?, Verdict::Signed, "{name}");
        }
        Ok(())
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
            assert_eq!(matches!(identify(Cursor::new(zip_with(&entries))), Ok(Package::Script)), accepted);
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
            assert_eq!(identify(Cursor::new(&bytes)).unwrap(), Package::Script);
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
            assert!(matches!(identify(file.try_clone()?)?, Package::Script), "{name}");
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
    fn script_zips_compressed_payloads_and_other_files_are_told_apart() {
        let script = zip_with(&[("META-INF/com/google/android/update-binary", b"#!/sbin/sh\n", CompressionMethod::Deflated)]);
        assert_eq!(identify(Cursor::new(script)).unwrap(), Package::Script);
        let squeezed = zip_with(&[
            ("payload.bin", &[7u8; 4096], CompressionMethod::Deflated),
            ("payload_properties.txt", b"FILE_SIZE=16", CompressionMethod::Stored),
            ("META-INF/com/android/metadata", b"ota-type=AB", CompressionMethod::Stored),
        ]);
        assert_eq!(identify(Cursor::new(squeezed)).unwrap(), Package::Unknown);
        let other = zip_with(&[("readme.txt", b"hello", CompressionMethod::Stored)]);
        assert_eq!(identify(Cursor::new(other)).unwrap(), Package::Unknown);
        let text = Image { kind: image::ImageKind::Other, layout: image::Layout::whole(14) };
        assert_eq!(identify(Cursor::new(b"just some text".to_vec())).unwrap(), Package::Image(text), "no zip, and nothing an image is known by");
        assert_eq!(identify(Cursor::new(Vec::new())).unwrap(), Package::Image(Image { kind: image::ImageKind::Other, layout: image::Layout::whole(0) }));
    }

    #[test]
    fn raphael_runs_the_installer_even_with_incidental_payload_or_system_metadata() {
        let stored = CompressionMethod::Stored;
        let script = (UPDATE_BINARY, &b"#!/sbin/sh\n"[..], stored);
        for entries in [
            vec![script, (PAYLOAD, &b"CrAU"[..], stored), (PROPERTIES, &b"FILE_SIZE=4"[..], stored)],
            vec![script, ("system.toml", &b"id = 'other'"[..], stored)],
        ] {
            let bytes = zip_with(&entries);
            assert_eq!(identify(Cursor::new(&bytes)).unwrap(), Package::Script);
        }
    }
}
