//! Shared firmware that a ROM installer writes while it installs into a
//! secondary group.
//!
//! The installer sees each writable shared partition as a device-mapper
//! snapshot whose changes live in a sparse file on Recovery's RAM-backed
//! `/tmp`. Its writes succeed but never reach the partition. Once it has
//! finished, the snapshots are compared with the partitions underneath. Only
//! partitions whose contents changed are kept, as complete images in RAM.
//! The user then decides whether they are written: before writing, the old
//! contents are saved, then the new image is written and read back.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use skyward_block::{devnum, dm, loopdev, mount};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const CHUNK: usize = 1 << 20;
/// Captured images and their manifest, kept in RAM until the user decides.
pub(crate) const STAGE: &str = "/tmp/skyward-firmware";
const MANIFEST: &str = "manifest.json";
/// Total size of all images a single install may stage in RAM.
const STAGE_LIMIT: u64 = 768 << 20;
/// Recovery keeps this much RAM free while staging.
const MEMORY_RESERVE: u64 = 384 << 20;
/// Where the old contents of written firmware are saved, on primary Data's
/// shared storage when it is open, else on Cache.
const BACKUP_DIRECTORY: &str = "Skyward/firmware-backup";

pub(crate) use crate::raphael::firmware_policy::{Access, access, boot_chain, usage};

/// One shared partition as the installer sees it.
pub(crate) struct Captured {
    pub name: String,
    base: PathBuf,
    bytes: u64,
    cow: PathBuf,
    loop_device: PathBuf,
    mapping: String,
    pub node: PathBuf,
}

/// Every snapshot made for one installer run. Dropping it removes them.
#[derive(Default)]
pub(crate) struct Capture {
    pub parts: Vec<Captured>,
    directory: Option<tempfile::TempDir>,
}

fn snapshot_free_space(directory: &Path) -> Result<u64> {
    let memory = fs::read_to_string("/proc/meminfo")?;
    let available = memory.lines().find_map(|line| line.strip_prefix("MemAvailable:"))
        .and_then(|value| value.split_whitespace().next()).context("available recovery memory is unknown")?
        .parse::<u64>()?.saturating_mul(1024);
    Ok(available.saturating_sub(MEMORY_RESERVE).min(mount::space(directory)?.available))
}

impl Capture {
    /// Offer `device` to the installer as `name`, its writes captured.
    pub fn add(&mut self, index: usize, name: &str, device: &Path) -> Result<PathBuf> {
        if self.directory.is_none() {
            self.directory = Some(tempfile::Builder::new().prefix("skyward-capture-").tempdir_in("/tmp")?);
        }
        let directory = self.directory.as_ref().unwrap().path();
        let bytes = skyward_block::size_bytes(device)?;
        ensure!(bytes >= 512 && bytes.is_multiple_of(512), "unexpected size of {name}");
        // Sparse: grows only by what the installer writes, plus the
        // snapshot's own exception table.
        let cow = directory.join(format!("{index}.cow"));
        let file = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&cow)?;
        file.set_len(bytes + bytes / 64 + (4 << 20))?;
        drop(file);
        let loop_device = loopdev::attach_rw(&cow, 0, 0)?;
        let mapping = format!("skyward-fw{index}");
        let made = dm::create(&mapping, &[dm::Target::Snapshot {
            sectors: bytes / 512, base: devnum(device)?, cow: devnum(&loop_device)?, merge: false, overflow: true,
        }], false);
        let node = match made {
            Ok(node) => node,
            Err(error) => {
                let _ = loopdev::detach(&loop_device);
                return Err(error);
            }
        };
        self.parts.push(Captured {
            name: name.to_owned(), base: device.to_owned(), bytes, cow, loop_device, mapping, node: node.clone(),
        });
        Ok(node)
    }

    /// Room the snapshots may still grow by. An installer that writes more
    /// than this overflows a snapshot, which then fails its writes.
    pub fn headroom(&self) -> Result<u64> {
        self.directory.as_ref().map_or(Ok(u64::MAX), |directory| snapshot_free_space(directory.path()))
    }

    /// Keep the partitions the installer changed, as images in [`STAGE`],
    /// and drop the snapshots. Unchanged partitions are left out.
    pub fn finish(self, report: &mut dyn FnMut(String)) -> Result<Option<Manifest>> {
        let mut changed = Vec::new();
        for part in &self.parts {
            let status = dm::table_status(&part.mapping)?;
            let [line] = status.as_slice() else { anyhow::bail!("unexpected snapshot table for {}", part.name) };
            ensure!(!line.text.contains("Invalid") && !line.text.contains("Overflow"),
                "the installer wrote more to {} than Recovery could hold ({})", part.name, line.text.trim());
            let (allocated, metadata) = usage(&line.text).with_context(|| format!("read the snapshot of {}", part.name))?;
            if allocated == metadata {
                continue;
            }
            let node = File::open(&part.node)?;
            let base = File::open(&part.base)?;
            if same(&node, &base, part.bytes)? {
                continue;
            }
            changed.push(part);
        }
        if changed.is_empty() {
            return Ok(None);
        }
        let total = changed.iter().map(|part| part.bytes).sum::<u64>();
        ensure!(total <= STAGE_LIMIT, "the installer changed {} MiB of shared firmware, more than Recovery stages ({} MiB)",
            total >> 20, STAGE_LIMIT >> 20);
        let _ = fs::remove_dir_all(STAGE);
        fs::create_dir(STAGE)?;
        let mut entries = Vec::new();
        for part in changed {
            // The images are written next to the snapshots in RAM; free
            // each snapshot right after copying it.
            ensure!(snapshot_free_space(Path::new(STAGE))? >= part.bytes,
                "not enough recovery memory to stage {} ({} MiB)", part.name, part.bytes >> 20);
            let image = Path::new(STAGE).join(format!("{}.img", part.name));
            let sha256 = copy(&File::open(&part.node)?, &image, part.bytes)?;
            let old_sha256 = hash(&File::open(&part.base)?, part.bytes)?;
            report(format!("Captured {} ({} KiB) written by the installer", part.name, part.bytes >> 10));
            entries.push(Entry { name: part.name.clone(), bytes: part.bytes, sha256, old_sha256, boot_chain: boot_chain(&part.name) });
        }
        self.close()?;
        let manifest = Manifest { entries };
        save_manifest(&manifest)?;
        Ok(Some(manifest))
    }

    pub fn close(mut self) -> Result<()> {
        self.release()
    }

    fn release(&mut self) -> Result<()> {
        let mut failed = Vec::new();
        for part in self.parts.drain(..).rev() {
            if let Err(error) = dm::remove(&part.mapping) {
                failed.push(format!("{}: {error:#}", part.name));
                continue;
            }
            if let Err(error) = loopdev::detach(&part.loop_device) {
                failed.push(format!("{}: {error:#}", part.name));
            }
            let _ = fs::remove_file(&part.cow);
        }
        self.directory = None;
        ensure!(failed.is_empty(), "release firmware snapshots: {}", failed.join("; "));
        Ok(())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

fn same(left: &File, right: &File, bytes: u64) -> Result<bool> {
    let (mut a, mut b) = (vec![0; CHUNK], vec![0; CHUNK]);
    let mut at = 0;
    while at < bytes {
        let count = (bytes - at).min(CHUNK as u64) as usize;
        left.read_exact_at(&mut a[..count], at)?;
        right.read_exact_at(&mut b[..count], at)?;
        if a[..count] != b[..count] {
            return Ok(false);
        }
        at += count as u64;
    }
    Ok(true)
}

fn hash(file: &File, bytes: u64) -> Result<[u8; 32]> {
    let mut digest = Sha256::new();
    let mut buffer = vec![0; CHUNK];
    let mut at = 0;
    while at < bytes {
        let count = (bytes - at).min(CHUNK as u64) as usize;
        file.read_exact_at(&mut buffer[..count], at)?;
        digest.update(&buffer[..count]);
        at += count as u64;
    }
    Ok(digest.finalize().into())
}

fn copy(source: &File, to: &Path, bytes: u64) -> Result<[u8; 32]> {
    let mut out = OpenOptions::new().write(true).create_new(true).mode(0o600).open(to)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0; CHUNK];
    let mut at = 0;
    while at < bytes {
        let count = (bytes - at).min(CHUNK as u64) as usize;
        source.read_exact_at(&mut buffer[..count], at)?;
        digest.update(&buffer[..count]);
        out.write_all(&buffer[..count])?;
        at += count as u64;
    }
    out.sync_all()?;
    Ok(digest.finalize().into())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub name: String,
    pub bytes: u64,
    pub sha256: [u8; 32],
    /// What the partition held when the installer ran. Applying refuses
    /// if the partition has changed since.
    pub old_sha256: [u8; 32],
    pub boot_chain: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub entries: Vec<Entry>,
}

fn save_manifest(manifest: &Manifest) -> Result<()> {
    let path = Path::new(STAGE).join(MANIFEST);
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
    file.write_all(&serde_json::to_vec(manifest)?)?;
    file.sync_all()?;
    Ok(())
}

pub(crate) fn pending() -> Result<Option<Manifest>> {
    match fs::read(Path::new(STAGE).join(MANIFEST)) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn discard() -> Result<()> {
    match fs::remove_dir_all(STAGE) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Where the old firmware goes: a new folder under shared storage when
/// primary Data is open, else under Cache.
fn backup_directory() -> Result<PathBuf> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
    for root in [skyward_crypto::data::SDCARD, "/cache"] {
        let root = Path::new(root);
        if mount::visible(root)?.is_some_and(|visible| !visible.read_only) {
            let directory = root.join(BACKUP_DIRECTORY).join(stamp.to_string());
            fs::create_dir_all(&directory)?;
            return Ok(directory);
        }
    }
    anyhow::bail!("open internal storage or Cache to keep a copy of the firmware being replaced")
}

/// Write the staged firmware to the shared partitions. Every partition is
/// checked against what the installer saw, its old contents saved and
/// verified, then the new image written and read back.
pub(crate) fn apply(report: &mut dyn FnMut(String)) -> Result<()> {
    let manifest = pending()?.context("no captured firmware is waiting")?;
    ensure!(crate::raphael_layout::battery_ready()?, "at least 40% battery is required to write firmware");
    let mut targets = Vec::new();
    for entry in &manifest.entries {
        ensure!(access(&entry.name) == Access::Capture, "{} cannot be written from a secondary install", entry.name);
        let device = crate::standalone::device(&entry.name)?;
        ensure!(skyward_block::size_bytes(&device)? == entry.bytes, "{} changed size since the installer ran", entry.name);
        ensure!(hash(&File::open(&device)?, entry.bytes)? == entry.old_sha256, "{} changed since the installer ran", entry.name);
        let image = Path::new(STAGE).join(format!("{}.img", entry.name));
        ensure!(hash(&File::open(&image)?, entry.bytes)? == entry.sha256, "the staged {} image is damaged", entry.name);
        targets.push((entry, device, image));
    }
    let backup = backup_directory()?;
    for (entry, device, _) in &targets {
        let saved = backup.join(format!("{}.img", entry.name));
        ensure!(copy(&File::open(device)?, &saved, entry.bytes)? == entry.old_sha256, "the backup of {} did not verify", entry.name);
    }
    let mut sums = String::new();
    for (entry, _, _) in &targets {
        sums.push_str(&format!("{}  {}.img\n", hex::encode(entry.old_sha256), entry.name));
    }
    fs::write(backup.join("SHA256SUMS"), sums)?;
    File::open(&backup)?.sync_all()?;
    report(format!("Saved the current firmware to {}", backup.display()));
    // Backups before primaries: the boot ROM falls back to *bak copies, so
    // a failure part-way leaves one consistent set to boot from.
    let mut order: Vec<_> = targets.iter().collect();
    order.sort_by_key(|(entry, _, _)| !entry.name.ends_with("bak"));
    for (entry, device, image) in order {
        for point in mount::points_of(devnum(device)?)? {
            crate::raphael_unmount::unmount(&point).with_context(|| format!("release {} before writing it", entry.name))?;
        }
        let target = crate::raphael_layout::claim(device)?;
        let mut source = File::open(image)?;
        let mut buffer = vec![0; CHUNK];
        let mut at = 0;
        while at < entry.bytes {
            let count = (entry.bytes - at).min(CHUNK as u64) as usize;
            source.read_exact(&mut buffer[..count])?;
            target.write_all_at(&buffer[..count], at)?;
            at += count as u64;
        }
        target.sync_all()?;
        drop(target);
        ensure!(hash(&File::open(device)?, entry.bytes)? == entry.sha256,
            "{} did not read back after writing; restore it from {}", entry.name, backup.display());
        report(format!("Wrote and verified {}", entry.name));
    }
    discard()
}
