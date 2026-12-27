//! Switch the OS boot payload without touching recovery or the partition table.

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use skyward_ui::app::BootProfile;
#[cfg(target_os = "android")]
use skyward_ui::app::BootCatalog;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_os = "android")]
use std::sync::{Arc, Mutex};

const NAMES: [&str; 2] = ["boot", "dtbo"];
const IMAGES: [&str; 2] = ["boot.img", "dtbo.img"];
const LIMITS: [u64; 2] = [128 << 20, 32 << 20];
const MANIFEST: &str = "SHA256SUMS";
const INDEX: &str = "index.json";
const MANAGED: &str = ".profiles";
const CONFIG_LIMIT: u64 = 64 << 10;
type Images = [Option<Vec<u8>>; 2];
type DigestBytes = [u8; 32];

#[cfg(target_os = "android")]
static INDEX_WRITE: Mutex<()> = Mutex::new(());

#[cfg(target_os = "android")]
fn partition(name: &str) -> PathBuf {
    Path::new(skyward_block::BY_NAME).join(name)
}

#[cfg(target_os = "android")]
pub fn supported(cfg: &skyward_config::DeviceConfig) -> bool {
    if !cfg.raphael_image() || cfg.device.codename != "raphael" {
        return false;
    }
    let mut seen = Vec::new();
    for name in ["boot", "dtbo", "recovery"] {
        let Ok(dev) = skyward_block::devnum(partition(name)) else { return false };
        if seen.contains(&dev) {
            return false;
        }
        seen.push(dev);
    }
    true
}

fn regular(path: &Path, limit: u64) -> Result<(File, u64)> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).with_context(|| format!("open {}", path.display()))?;
    let stat = file.metadata()?;
    ensure!(stat.is_file() && stat.len() > 0 && stat.len() <= limit, "invalid file size or type: {}", path.display());
    Ok((file, stat.len()))
}

fn manifest(dir: &Path) -> Result<[Option<DigestBytes>; 2]> {
    let (f, _) = regular(&dir.join(MANIFEST), 1024)?;
    let mut text = String::new();
    ensure!(f.take(1025).read_to_string(&mut text)? <= 1024, "oversized SHA256SUMS");
    let mut hashes = [None; 2];
    for line in text.lines() {
        let (hash, image) = line.split_once("  ").context("invalid SHA256SUMS entry")?;
        let index = IMAGES.iter().position(|&name| name == image).context("unexpected name in SHA256SUMS")?;
        ensure!(hashes[index].is_none(), "duplicate SHA256SUMS entry: {image}");
        let mut bytes = [0; 32];
        hex::decode_to_slice(hash, &mut bytes).context("invalid SHA-256 digest")?;
        hashes[index] = Some(bytes);
    }
    Ok(hashes)
}

fn inspect(dir: &Path) -> Result<(bool, Option<[Option<DigestBytes>; 2]>)> {
    ensure!(fs::symlink_metadata(dir)?.is_dir(), "invalid target directory");
    regular(&dir.join(IMAGES[0]), LIMITS[0])?;
    let exists = |name: &str| -> Result<bool> {
        match fs::symlink_metadata(dir.join(name)) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    };
    let dtbo = exists(IMAGES[1])?;
    if dtbo { regular(&dir.join(IMAGES[1]), LIMITS[1])?; }
    let hashes = if exists(MANIFEST)? {
        let hashes = manifest(dir)?;
        ensure!(hashes[0].is_some() && hashes[1].is_some() == dtbo, "SHA256SUMS does not match the supplied images");
        Some(hashes)
    } else {
        None
    };
    Ok((dtbo, hashes))
}

fn profile_name(name: &str) -> bool {
    use std::path::Component;
    let mut parts = Path::new(name).components();
    profile_label(name) && !name.starts_with('.') && !name.contains(['/', '\\'])
        && matches!(parts.next(), Some(Component::Normal(part)) if part == name) && parts.next().is_none()
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Index {
    current: Option<String>,
    last: Option<String>,
}

impl Index {
    fn read(root: &Path) -> Self {
        let value: Option<serde_json::Value> = regular(&root.join(INDEX), 4096).ok()
            .and_then(|(file, _)| serde_json::from_reader(file.take(4096)).ok());
        let Some(value) = value.filter(|value| value["version"] == 1) else { return Self::default() };
        let name = |key: &str| value[key].as_str().filter(|name| profile_label(name)).map(str::to_owned);
        Self { current: name("current"), last: name("last") }
    }

    fn save(&self, root: &Path) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer_pretty(&mut file, &serde_json::json!({
            "version": 1, "current": self.current, "last": self.last,
        }))?;
        writeln!(file)?;
        file.as_file().sync_all()?;
        file.persist(root.join(INDEX))?;
        File::open(root)?.sync_all()?;
        Ok(())
    }
}

struct Candidate {
    profile: BootProfile,
    hashes: Option<[Option<DigestBytes>; 2]>,
    paths: [Option<PathBuf>; 2],
}

struct Catalog {
    candidates: Vec<Candidate>,
    index_dir: PathBuf,
    demo: bool,
}

impl Catalog {
    fn selected(&self, profile: &BootProfile) -> Result<&Candidate> {
        self.candidates.iter().find(|candidate| candidate.profile == *profile)
            .context("profile changed; reopen the boot menu to review it")
    }
}

fn profile_label(name: &str) -> bool {
    !name.is_empty() && name.len() <= 255 && !name.chars().any(char::is_control)
}

fn data_image(data: &Path, path: &str, limit: u64) -> Result<PathBuf> {
    use std::path::Component;
    let relative = Path::new(path.strip_prefix("/data/").unwrap_or_else(|| path.trim_start_matches('/')));
    ensure!(!relative.as_os_str().is_empty() && relative.components().all(|p| matches!(p, Component::Normal(_))), "invalid image path");
    let path = data.join(relative);
    let resolved = path.canonicalize()?;
    ensure!(resolved.starts_with(data) && resolved == path, "image path crosses a symlink");
    regular(&resolved, limit)?;
    Ok(resolved)
}

fn setboot(data: &Path, stop: &AtomicBool) -> Result<Option<Catalog>> {
    let index_dir = data.join("setboot");
    match index_dir.symlink_metadata() {
        Ok(stat) => ensure!(stat.is_dir(), "invalid setboot directory"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let config = index_dir.join("file.txt");
    let file = match fs::symlink_metadata(&config) {
        Ok(meta) if meta.is_file() && meta.len() == 0 => None,
        Ok(_) => Some(regular(&config, CONFIG_LIMIT)?.0),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut text = String::new();
    if let Some(file) = file {
        ensure!(file.take(CONFIG_LIMIT + 1).read_to_string(&mut text)? as u64 <= CONFIG_LIMIT, "oversized setboot configuration");
    }
    let revision = Some(Sha256::digest(text.as_bytes()).into());
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut demo = false;
    for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if stop.load(Ordering::Relaxed) { break; }
        if line.is_empty() || line.starts_with(['#', ';']) { continue; }
        if line.contains('|') {
            let mut fields = line.split('|').map(str::trim);
            let name = fields.next().unwrap();
            let boot = fields.next().unwrap();
            let dtbo = fields.next().unwrap_or_default();
            if !profile_label(name) || candidates.iter().any(|c| c.profile.name == name) { continue; }
            let Ok(boot) = data_image(data, boot, LIMITS[0]) else { continue };
            let with_dtbo = !dtbo.is_empty();
            let dtbo = if with_dtbo {
                let Ok(path) = data_image(data, dtbo, LIMITS[1]) else { continue };
                Some(path)
            } else { None };
            candidates.push(Candidate { profile: BootProfile { name: name.into(), with_dtbo, revision }, hashes: None, paths: [Some(boot), dtbo] });
        } else {
            let (key, value) = line.split_once(['=', ':']).unwrap_or((line, "1"));
            if matches!(key.trim().to_ascii_lowercase().as_str(), "test" | "text" | "testmode" | "test_mode" | "demo") {
                demo = !matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false");
            }
        }
    }
    if demo { candidates.clear(); }
    Ok(Some(Catalog { candidates, index_dir, demo }))
}

fn catalog(data: &Path, legacy: &Path, stop: &AtomicBool) -> Result<Option<Catalog>> {
    let mut catalog = match setboot(data, stop)? {
        Some(catalog) => catalog,
        None => {
            let Some(candidates) = discover(legacy, stop)? else { return Ok(None) };
            Catalog { candidates, index_dir: legacy.to_owned(), demo: false }
        }
    };
    if !catalog.demo && let Some(managed) = discover(&legacy.join(MANAGED), stop)? {
        for candidate in managed {
            if !catalog.candidates.iter().any(|item| item.profile.name == candidate.profile.name) {
                catalog.candidates.push(candidate);
            }
        }
    }
    Ok(Some(catalog))
}

fn legacy_candidate(dir: &Path, name: String) -> Result<Candidate> {
    let (with_dtbo, hashes) = inspect(dir)?;
    let revision = hashes.map(|hashes| {
        let mut digest = Sha256::new();
        digest.update(b"Skyward boot profile v1\0");
        for hash in hashes.into_iter().flatten() {
            digest.update(hash);
        }
        digest.finalize().into()
    });
    Ok(Candidate { profile: BootProfile { name, with_dtbo, revision }, hashes,
        paths: [Some(dir.join(IMAGES[0])), with_dtbo.then(|| dir.join(IMAGES[1]))] })
}

fn save_profile(data: &Path, root: &Path, name: &str, mut files: [Option<(File, u64)>; 2],
    expected: [Option<DigestBytes>; 2],
) -> Result<PathBuf> {
    ensure!(profile_name(name), "invalid boot profile name {name:?}");
    ensure!(files[0].is_some(), "a boot profile needs boot.img");
    fs::create_dir_all(root)?;
    ensure!(fs::symlink_metadata(root)?.is_dir(), "invalid Boot directory");
    let existing = catalog(data, root, &AtomicBool::new(false))?.context("boot catalog is unavailable")?;
    ensure!(!existing.demo, "setboot demo mode is active");
    ensure!(!existing.candidates.iter().any(|item| item.profile.name == name), "boot profile {name:?} already exists");

    let managed = root.join(MANAGED);
    match fs::create_dir(&managed) {
        Ok(()) => File::open(root)?.sync_all()?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            ensure!(fs::symlink_metadata(&managed)?.is_dir(), "invalid boot profile directory");
        }
        Err(error) => return Err(error.into()),
    }
    let dest = managed.join(name);
    match fs::symlink_metadata(&dest) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
        Ok(_) => anyhow::bail!("boot profile {name:?} already exists"),
    }
    let stage = tempfile::Builder::new().prefix(".import-").tempdir_in(&managed)?;
    let mut manifest = File::create(stage.path().join(MANIFEST))?;
    for (index, input) in files.iter_mut().enumerate() {
        let Some((input, size)) = input else { continue };
        let image = IMAGES[index];
        let mut output = OpenOptions::new().read(true).write(true).create_new(true).open(stage.path().join(image))?;
        ensure!(io::copy(&mut input.take(*size), &mut output)? == *size, "short read: {image}");
        output.sync_all()?;
        let hash = read_back(&mut output, *size)?;
        let original = match expected[index] {
            Some(hash) => hash,
            None => read_back(input, *size)?,
        };
        ensure!(hash == original, "checksum mismatch: {image}");
        writeln!(manifest, "{}  {image}", hex::encode(hash))?;
    }
    manifest.sync_all()?;
    File::open(stage.path())?.sync_all()?;
    fs::rename(stage.path(), &dest).with_context(|| format!("publish boot profile {name:?}"))?;
    File::open(&managed)?.sync_all()?;
    Ok(dest)
}

fn import_profile(data: &Path, root: &Path, name: &str, source: &Path) -> Result<PathBuf> {
    let (with_dtbo, hashes) = inspect(source)?;
    let files = [Some(regular(&source.join(IMAGES[0]), LIMITS[0])?),
        with_dtbo.then(|| regular(&source.join(IMAGES[1]), LIMITS[1])).transpose()?];
    save_profile(data, root, name, files, hashes.unwrap_or_default())
}

#[cfg(target_os = "android")]
pub(crate) fn profile_command(root: &Path, command: crate::recovery_cli::BootProfileCommand) -> Result<String> {
    use crate::recovery_cli::BootProfileCommand;
    use std::fmt::Write as _;

    let data = Path::new("/data");
    let stop = AtomicBool::new(false);
    let path = match command {
        BootProfileCommand::List => {
            let Some(catalog) = catalog(data, root, &stop)? else { return Ok("No boot profiles".into()) };
            if catalog.candidates.is_empty() {
                return Ok("No boot profiles".into());
            }
            let (mut devices, sizes) = open_partitions(false)?;
            let index = Index::read(&catalog.index_dir);
            let current = identify(&catalog.candidates, &index, &mut devices, sizes, &stop)?;
            let mut output = format!("Current: {}\n", current.as_deref().unwrap_or("unknown"));
            for candidate in catalog.candidates {
                let payload = if candidate.profile.with_dtbo { "boot, dtbo" } else { "boot" };
                writeln!(output, "{}\t{payload}", candidate.profile.name)?;
            }
            return Ok(output.trim_end().to_owned());
        }
        BootProfileCommand::Import { name, directory } => import_profile(data, root, &name, &directory)?,
        BootProfileCommand::Save { name } => {
            let ([boot, dtbo], sizes) = open_partitions(false)?;
            ensure!(sizes == LIMITS, "unexpected Raphael boot/dtbo partition sizes");
            save_profile(data, root, &name, [Some((boot, sizes[0])), Some((dtbo, sizes[1]))], [None; 2])?
        }
    };
    Ok(path.display().to_string())
}

fn discover(root: &Path, stop: &AtomicBool) -> Result<Option<Vec<Candidate>>> {
    match fs::symlink_metadata(root) {
        Ok(stat) => ensure!(stat.is_dir(), "invalid Boot directory"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let mut candidates = Vec::new();
    for entry in fs::read_dir(root)? {
        if stop.load(Ordering::Relaxed) { return Ok(None); }
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else { continue };
        if !profile_name(&name) || !entry.file_type().is_ok_and(|kind| kind.is_dir()) { continue; }
        if let Ok(candidate) = legacy_candidate(&entry.path(), name) { candidates.push(candidate); }
    }
    candidates.sort_by(|a, b| a.profile.name.cmp(&b.profile.name));
    Ok(Some(candidates))
}

fn equal_prefix(
    candidate: &mut impl Read, live: &mut impl Read, mut remaining: u64,
    expected: Option<DigestBytes>, stop: &AtomicBool,
) -> Result<bool> {
    let (mut source, mut installed) = ([0; 64 << 10], [0; 64 << 10]);
    let mut digest = expected.map(|_| Sha256::new());
    while remaining != 0 && !stop.load(Ordering::Relaxed) {
        let n = remaining.min(source.len() as u64) as usize;
        if candidate.read_exact(&mut source[..n]).is_err() { return Ok(false); }
        live.read_exact(&mut installed[..n])?;
        if source[..n] != installed[..n] { return Ok(false); }
        if let Some(digest) = &mut digest { digest.update(&source[..n]); }
        remaining -= n as u64;
    }
    Ok(remaining == 0 && digest.is_none_or(|hash| Some(DigestBytes::from(hash.finalize())) == expected))
}

fn identify(
    candidates: &[Candidate], index: &Index,
    devices: &mut [File; 2], limits: [u64; 2], stop: &AtomicBool,
) -> Result<Option<String>> {
    let mut matching = Vec::new();
    let preferred = index.current.as_ref().or(index.last.as_ref());
    let recorded = candidates.iter().find(|c| Some(&c.profile.name) == preferred);
    for Candidate { profile: BootProfile { name, with_dtbo, .. }, hashes, paths } in
        recorded.into_iter().chain(candidates.iter().filter(|c| Some(&c.profile.name) != preferred))
    {
        if stop.load(Ordering::Relaxed) { return Ok(None); }
        let mut matched = true;
        for (i, path) in paths.iter().enumerate() {
            let Some(path) = path else { continue };
            let Ok((mut file, len)) = regular(path, limits[i]) else {
                matched = false;
                break;
            };
            devices[i].rewind()?;
            if !equal_prefix(&mut file, &mut devices[i], len, hashes.and_then(|h| h[i]), stop)? {
                matched = false;
                break;
            }
        }
        if matched {
            if Some(name) == preferred { return Ok(Some(name.clone())); }
            matching.push((name, *with_dtbo));
        }
    }
    let strongest = matching.iter().any(|(_, dtbo)| *dtbo);
    let mut best = matching.into_iter().filter(|(_, dtbo)| *dtbo == strongest);
    Ok(best.next().filter(|_| best.next().is_none()).map(|(name, _)| name.clone()))
}

fn load(candidate: &Candidate, limits: [u64; 2]) -> Result<Images> {
    let mut images = [None, None];
    for (index, (slot, path)) in images.iter_mut().zip(&candidate.paths).enumerate() {
        let Some(path) = path else { continue };
        let (file, len) = regular(path, limits[index])?;
        let mut image = Vec::new();
        image.try_reserve_exact(len as usize)?;
        file.take(len + 1).read_to_end(&mut image)?;
        ensure!(image.len() as u64 == len, "image size changed: {}", path.display());
        if let Some(hashes) = candidate.hashes {
            let digest: DigestBytes = Sha256::digest(&image).into();
            ensure!(hashes[index] == Some(digest), "checksum mismatch: {}", path.display());
        }
        *slot = Some(image);
    }
    Ok(images)
}

pub(crate) fn read_back(device: &mut File, len: u64) -> Result<[u8; 32]> {
    device.rewind()?;
    let mut bytes = device.take(len);
    let mut hasher = Sha256::new();
    ensure!(io::copy(&mut bytes, &mut hasher)? == len, "short partition read");
    Ok(hasher.finalize().into())
}

fn installed_images_match(devices: &mut [File; 2], images: &Images) -> Result<bool> {
    for (device, image) in devices.iter_mut().zip(images) {
        if let Some(image) = image {
            device.rewind()?;
            if !equal_prefix(&mut image.as_slice(), device, image.len() as u64, None, &AtomicBool::new(false))? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(crate) fn flash(device: &mut File, mut source: impl Read, len: u64, expected: [u8; 32]) -> Result<()> {
    device.seek(SeekFrom::Start(0))?;
    ensure!(io::copy(&mut source, device)? == len, "short partition write");
    device.sync_all()?;
    ensure!(read_back(device, len)? == expected, "partition read-back mismatch");
    Ok(())
}

#[cfg(target_os = "android")]
fn open_partitions(writable: bool) -> Result<([File; 2], [u64; 2])> {
    let paths = NAMES.map(partition);
    let sizes = [skyward_block::size_bytes(&paths[0])?, skyward_block::size_bytes(&paths[1])?];
    let open = |path| OpenOptions::new().read(true).write(writable).open(path);
    Ok(([open(&paths[0])?, open(&paths[1])?], sizes))
}

fn snapshot(devices: &mut [File; 2], sizes: [u64; 2], images: &Images, scratch: &Path) -> Result<(tempfile::TempDir, [Option<DigestBytes>; 2])> {
    let stage = tempfile::Builder::new().prefix("skyward-boot-rollback-").tempdir_in(scratch)?;
    let mut hashes = [None; 2];
    for (index, device) in devices.iter_mut().enumerate() {
        if images[index].is_none() { continue; }
        let mut backup = OpenOptions::new().read(true).write(true).create_new(true).open(stage.path().join(IMAGES[index]))?;
        device.rewind()?;
        ensure!(io::copy(&mut device.take(sizes[index]), &mut backup)? == sizes[index], "short snapshot: {}", NAMES[index]);
        let hash = read_back(device, sizes[index])?;
        ensure!(read_back(&mut backup, sizes[index])? == hash, "snapshot checksum mismatch: {}", NAMES[index]);
        hashes[index] = Some(hash);
    }
    Ok((stage, hashes))
}

/// The bool reports whether normal reboot must stay blocked after an error.
fn apply(devices: &mut [File; 2], sizes: [u64; 2], images: Images, backup: &Path,
    hashes: [Option<DigestBytes>; 2], mut write: impl FnMut(&mut File, &[u8]) -> Result<()>, finish: impl FnOnce() -> Result<()>,
) -> Result<(), (anyhow::Error, bool)> {
    // Put the boot payload last.
    let mut touched = Vec::new();
    let result = (|| {
        for index in [1, 0] {
            let Some(image) = &images[index] else { continue };
            touched.push(index);
            write(&mut devices[index], image).with_context(|| format!("write {}", NAMES[index]))?;
        }
        finish()
    })();
    let Err(error) = result else { return Ok(()) };
    let mut failed = Vec::new();
    for undo in touched {
        let restored = (|| {
            let hash = hashes[undo].context("missing rollback checksum")?;
            let (mut original, len) = regular(&backup.join(IMAGES[undo]), sizes[undo])?;
            ensure!(len == sizes[undo] && read_back(&mut original, len)? == hash, "invalid rollback image");
            original.rewind()?;
            flash(&mut devices[undo], original, len, hash)
        })();
        if let Err(cause) = restored {
            failed.push(format!("{}: {cause:#}", NAMES[undo]));
        }
    }
    Err(if failed.is_empty() {
        (error.context("boot switch failed; original partitions restored"), false)
    } else {
        (error.context(format!("rollback failed ({}); temporary originals: {}", failed.join("; "), backup.display())), true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_images() -> [Vec<u8>; 2] {
        let mut boot = vec![0; 8192];
        boot[..8].copy_from_slice(b"ANDROID!");
        boot[8..12].copy_from_slice(&8_u32.to_le_bytes());
        boot[36..40].copy_from_slice(&4096_u32.to_le_bytes());
        let mut dtbo = Vec::new();
        for i in [0xd7b7ab1e_u32, 104, 32, 32, 1, 32, 2048, 0, 40, 64, 0, 0, 0, 0, 0, 0, 0xd00dfeed, 40] {
            dtbo.extend(i.to_be_bytes());
        }
        dtbo.resize(104, 0);
        [boot, dtbo]
    }

    fn package(root: &Path, name: &str, images: &[Vec<u8>], checksums: bool) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir(&dir).unwrap();
        let mut sums = Vec::new();
        for (file, image) in IMAGES.into_iter().zip(images) {
            fs::write(dir.join(file), image).unwrap();
            writeln!(&mut sums, "{}  {file}", hex::encode(Sha256::digest(image))).unwrap();
        }
        if checksums { fs::write(dir.join(MANIFEST), sums).unwrap(); }
        dir
    }

    #[test]
    fn optional_dtbo_and_checksums_are_validated_when_supplied() {
        let root = tempfile::tempdir().unwrap();
        let images = test_images();
        let dir = package(root.path(), "Linux", &images, true);
        let candidate = legacy_candidate(&dir, "Linux".into()).unwrap();
        assert_eq!(load(&candidate, LIMITS).unwrap(), images.clone().map(Some));
        fs::write(dir.join(IMAGES[0]), [0; 8]).unwrap();
        assert!(load(&candidate, LIMITS).unwrap_err().to_string().contains("checksum mismatch"));
        fs::remove_file(dir.join(IMAGES[1])).unwrap();
        assert!(inspect(&dir).is_err());

        let boot_only = package(root.path(), "XNU", &images[..1], false);
        let candidate = legacy_candidate(&boot_only, "XNU".into()).unwrap();
        assert_eq!(load(&candidate, LIMITS).unwrap(), [Some(images[0].clone()), None]);
    }

    #[test]
    fn import_emits_a_verified_profile_alongside_setboot_and_rejects_partial_imports() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path().canonicalize()?;
        let root = data.join("Boot");
        let setboot = data.join("setboot");
        fs::create_dir(&setboot)?;
        fs::write(setboot.join("boot.img"), b"old")?;
        let config = setboot.join("file.txt");
        let settings = "Existing|setboot/boot.img\n";
        fs::write(&config, settings)?;
        let images = test_images();
        let source = package(&data, "incoming", &images, true);
        let dest = import_profile(&data, &root, "Secondary", &source)?;
        assert_eq!(fs::read_to_string(&config)?, settings);
        let stop = AtomicBool::new(false);
        let listed = catalog(&data, &root, &stop)?.unwrap();
        assert_eq!(listed.candidates.iter().map(|item| item.profile.name.as_str()).collect::<Vec<_>>(), ["Existing", "Secondary"]);
        let profile = listed.candidates[1].profile.clone();
        assert_eq!(load(listed.selected(&profile)?, LIMITS)?, images.map(Some));
        assert!(import_profile(&data, &root, "Existing", &source).is_err());
        assert!(import_profile(&data, &root, "Secondary", &source).is_err());
        fs::write(source.join(IMAGES[0]), b"changed")?;
        assert!(import_profile(&data, &root, "Broken", &source).is_err());
        assert_eq!(fs::read_dir(root.join(MANAGED))?.count(), 1);
        fs::write(dest.join(MANIFEST), fs::read(source.join(MANIFEST))?.into_iter().map(|byte| {
            if byte == b'a' { b'b' } else { byte }
        }).collect::<Vec<_>>())?;
        assert!(catalog(&data, &root, &stop)?.unwrap().selected(&profile).is_err());
        Ok(())
    }

    #[test]
    fn saved_boot_pair_round_trips_through_the_switch_writer() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path();
        let root = data.join("Boot");
        let images = test_images();
        let sizes = images.each_ref().map(|image| image.len() as u64);
        let paths = NAMES.map(|name| data.join(name));
        for (path, image) in paths.iter().zip(&images) {
            fs::write(path, image)?;
        }
        let files = [Some((File::open(&paths[0])?, sizes[0])), Some((File::open(&paths[1])?, sizes[1]))];
        save_profile(data, &root, "Primary", files, [None; 2])?;
        let catalog = catalog(data, &root, &AtomicBool::new(false))?.unwrap();
        let payload = load(&catalog.candidates[0], sizes)?;
        for (path, size) in paths.iter().zip(sizes) {
            File::create(path)?.set_len(size)?;
        }
        let open = |path| OpenOptions::new().read(true).write(true).open(path);
        let mut devices = [open(&paths[0])?, open(&paths[1])?];
        let (backup, hashes) = snapshot(&mut devices, sizes, &payload, data)?;
        apply(&mut devices, sizes, payload, backup.path(), hashes, |file, image| {
            flash(file, image, image.len() as u64, Sha256::digest(image).into())
        }, || Ok(())).map_err(|(error, _)| error)?;
        for (path, image) in paths.iter().zip(images) {
            assert_eq!(fs::read(path)?, image);
        }
        Ok(())
    }

    #[test]
    fn setboot_lists_configured_files_in_order_and_rejects_stale_selections() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path().canonicalize()?;
        let base = data.join("setboot");
        let legacy = data.join("legacy");
        fs::create_dir(&base)?;
        fs::create_dir(&legacy)?;
        package(&legacy, "Legacy", &test_images()[..1], false);
        fs::write(base.join("ramdisk.bin"), [0x1f, 0x8b, 0x08])?;
        fs::write(base.join("blank.img"), [0; 4])?;
        let stop = AtomicBool::new(false);
        let config = base.join("file.txt");
        let list = "# heading\r\nWindows / UEFI | /setboot/ramdisk.bin || icon=/setboot/win.png\r\nAndroid|/data/setboot/ramdisk.bin|setboot/blank.img||boot=recovery\r\nMissing|/setboot/missing.img\r\nTraversal|/../boot.img\r\nAndroid|setboot/ramdisk.bin\r\nboot_target=recovery\r\n";
        assert_eq!(catalog(&data, &legacy, &stop)?.unwrap().candidates[0].profile.name, "Legacy");
        fs::write(&config, "")?;
        assert!(catalog(&data, &legacy, &stop)?.unwrap().candidates.is_empty());
        fs::write(&config, list)?;
        let chosen = catalog(&data, &legacy, &stop)?.unwrap();
        assert_eq!(chosen.index_dir, base);
        assert_eq!(chosen.candidates.iter().map(|c| c.profile.name.as_str()).collect::<Vec<_>>(), ["Windows / UEFI", "Android"]);
        let profile = chosen.candidates[1].profile.clone();
        assert!(profile.with_dtbo);
        let source = chosen.selected(&profile)?;
        assert_eq!(load(source, [3, 4])?, [Some(vec![0x1f, 0x8b, 0x08]), Some(vec![0; 4])]);
        assert!(load(source, [2, 4]).is_err());
        assert!(load(source, [3, 3]).is_err());
        fs::write(&config, format!("{list}timeout=2\n"))?;
        assert!(catalog(&data, &legacy, &stop)?.unwrap().selected(&profile).is_err());
        fs::write(&config, format!("{list}test\n"))?;
        assert!(catalog(&data, &legacy, &stop)?.unwrap().candidates.is_empty());
        Ok(())
    }

    #[test]
    fn installed_image_match_checks_boot_and_only_the_requested_dtbo() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::write(root.path().join("boot"), b"boot padding")?;
        fs::write(root.path().join("dtbo"), b"dtbo padding")?;
        let mut devices = [File::open(root.path().join("boot"))?, File::open(root.path().join("dtbo"))?];
        assert!(installed_images_match(&mut devices, &[Some(b"boot".to_vec()), Some(b"dtbo".to_vec())])?);
        assert!(!installed_images_match(&mut devices, &[Some(b"boot".to_vec()), Some(b"bad!".to_vec())])?);
        assert!(installed_images_match(&mut devices, &[Some(b"boot".to_vec()), None])?);
        assert!(!installed_images_match(&mut devices, &[Some(b"bad!".to_vec()), None])?);
        Ok(())
    }

    #[test]
    fn failed_boot_write_restores_both_originals_or_blocks_system_reboot() {
        for ruin_backup in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let images = test_images().map(Some);
            let expected = [vec![7; 8192], vec![6; 4096]];
            let mut devices = NAMES.map(|name| OpenOptions::new().read(true).write(true).create_new(true).open(root.path().join(name)).unwrap());
            for (d, bytes) in devices.iter_mut().zip(&expected) {
                d.write_all(bytes).unwrap();
            }
            let sizes = expected.each_ref().map(|bytes| bytes.len() as u64);
            let (backup, hashes) = snapshot(&mut devices, sizes, &images, root.path()).unwrap();
            if ruin_backup {
                fs::write(backup.path().join(IMAGES[0]), []).unwrap();
            }
            let (_, recovery_only) = apply(&mut devices, sizes, images, backup.path(), hashes, |d, image| {
                flash(d, image, image.len() as u64, Sha256::digest(image).into())?;
                ensure!(!image.starts_with(b"ANDROID!"), "simulated boot verification failure");
                Ok(())
            }, || panic!("cannot persist a failed switch")).unwrap_err();
            assert_eq!(recovery_only, ruin_backup);
            assert_eq!(Some(read_back(&mut devices[1], sizes[1]).unwrap()), hashes[1]);
            assert_eq!(Some(read_back(&mut devices[0], sizes[0]).unwrap()) == hashes[0], !ruin_backup);
        }
    }

    #[test]
    fn boot_only_switch_never_writes_dtbo_and_rolls_back_if_index_update_fails() {
        let root = tempfile::tempdir().unwrap();
        let sizes = [8192, 4096];
        let mut devices = NAMES.map(|name| File::create(root.path().join(name)).unwrap());
        for (i, file) in devices.iter_mut().enumerate() { file.set_len(sizes[i]).unwrap(); }
        let mut devices = NAMES.map(|name| OpenOptions::new().read(true).write(true).open(root.path().join(name)).unwrap());
        let [boot, _] = test_images();
        let dtbo = read_back(&mut devices[1], sizes[1]).unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let images = [Some(boot.clone()), None];
        let (backup, hashes) = snapshot(&mut devices, sizes, &images, scratch.path()).unwrap();
        let backup_path = backup.path().to_owned();
        assert!(!root.path().join(".backups").exists());
        assert!(!backup_path.join(IMAGES[1]).exists());
        let mut writes = 0;
        let (_, recovery_only) = apply(&mut devices, sizes, images.clone(), backup.path(), hashes, |d, image| {
            writes += 1;
            flash(d, image, image.len() as u64, Sha256::digest(image).into())
        }, || anyhow::bail!("simulated index write failure")).unwrap_err();
        assert_eq!(writes, 1);
        assert!(!recovery_only);
        assert_eq!(Some(read_back(&mut devices[0], sizes[0]).unwrap()), hashes[0]);
        assert_eq!(read_back(&mut devices[1], sizes[1]).unwrap(), dtbo);
        apply(&mut devices, sizes, images, backup.path(), hashes, |d, image| {
            flash(d, image, image.len() as u64, Sha256::digest(image).into())
        }, || Ok(())).unwrap();
        assert_eq!(read_back(&mut devices[0], sizes[0]).unwrap().as_slice(), Sha256::digest(boot).as_slice());
        assert_eq!(read_back(&mut devices[1], sizes[1]).unwrap(), dtbo);
        drop(backup);
        assert!(!backup_path.exists());
    }

    #[test]
    fn catalog_uses_folder_names_and_reconciles_external_changes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        let mut devices = NAMES.map(|name| OpenOptions::new().read(true).write(true).create_new(true).open(path.join(name)).unwrap());
        let images = test_images();
        let mut linux = images[0].clone();
        linux[4096] = 1;
        package(path, "Desktop Linux", &[linux.clone()], false);
        package(path, "XNU", &images, true);
        package(path, ".internal", &images, true);
        fs::create_dir(path.join("No boot image")).unwrap();
        devices[0].write_all(&images[0]).unwrap();
        devices[1].write_all(&images[1]).unwrap();
        Index { current: Some("XNU".into()), last: Some("XNU".into()) }.save(path).unwrap();
        let stop = AtomicBool::new(false);
        let candidates = discover(path, &stop).unwrap().unwrap();
        assert_eq!(candidates.iter().map(|c| c.profile.name.as_str()).collect::<Vec<_>>(), ["Desktop Linux", "XNU"]);
        let index = Index::read(path);
        assert_eq!(identify(&candidates, &index, &mut devices, LIMITS, &stop).unwrap().as_deref(), Some("XNU"));
        devices[0].rewind().unwrap();
        devices[0].write_all(&linux).unwrap();
        let current = identify(&candidates, &index, &mut devices, LIMITS, &stop).unwrap();
        assert_eq!(current.as_deref(), Some("Desktop Linux"));
        assert_eq!(Index::read(path), index, "identification alone must not rewrite the index");
    }

    #[test]
    fn large_nonmatching_images_stop_after_the_first_chunk() {
        let mut package = io::repeat(1).take(LIMITS[0]);
        let mut live = io::repeat(2).take(LIMITS[0]);
        let stop = AtomicBool::new(false);
        assert!(!equal_prefix(&mut package, &mut live, LIMITS[0], Some([0; 32]), &stop).unwrap());
        assert_eq!(package.limit(), LIMITS[0] - (64 << 10));
        assert_eq!(live.limit(), package.limit());
        stop.store(true, Ordering::Relaxed);
        assert!(!equal_prefix(&mut package, &mut live, LIMITS[0], None, &stop).unwrap());
        assert_eq!(package.limit(), LIMITS[0] - (64 << 10));
    }

    #[test]
    fn supplied_packages_validate_when_provided() {
        let Some(root) = std::env::var_os("SKYWARD_TEST_BOOT_TARGETS") else { return };
        for target in ["Android", "Windows"] {
            let root = Path::new(&root);
            load(&legacy_candidate(&root.join(target), target.into()).unwrap(), LIMITS).unwrap();
        }
    }

    #[test]
    fn supplied_ubuntu_profile_validates_when_provided() {
        let Some(dir) = std::env::var_os("SKYWARD_TEST_UBUNTU_BOOT_TARGET") else { return };
        let profile = legacy_candidate(Path::new(&dir), "Ubuntu".into()).unwrap();
        let images = load(&profile, LIMITS).unwrap();
        assert!(images[1].as_ref().unwrap().iter().all(|&byte| byte == 0));
    }
}

#[cfg(target_os = "android")]
pub enum Discovery {
    Listed(BootCatalog),
    Done(Result<Option<String>>),
}

#[cfg(target_os = "android")]
pub struct Scanner {
    stop: Arc<AtomicBool>,
    told: skyward_sys::worker::Told<Discovery>,
}

#[cfg(target_os = "android")]
impl Scanner {
    pub fn start(root: PathBuf) -> Result<Self> {
        let (tell, told) = skyward_sys::worker::telling()?;
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        std::thread::Builder::new().name("boot discovery".into()).spawn(move || {
            let scan = || -> Result<Option<String>> {
                let catalog = catalog(Path::new("/data"), &root, &cancelled)?;
                if cancelled.load(Ordering::Relaxed) { return Ok(None); }
                let index = catalog.as_ref().map(|c| Index::read(&c.index_dir)).unwrap_or_default();
                let candidates = catalog.as_ref().map_or(&[][..], |c| c.candidates.as_slice());
                if !tell.tell(Discovery::Listed(BootCatalog {
                    profiles: candidates.iter().map(|c| c.profile.clone()).collect(),
                    current: None,
                    last: index.last.clone(),
                })) || cancelled.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                let Some(catalog) = &catalog else { return Ok(None); };
                let root = &catalog.index_dir;
                let current = if candidates.is_empty() { None } else {
                    let (mut devices, sizes) = open_partitions(false)?;
                    identify(candidates, &index, &mut devices, sizes, &cancelled)?
                };
                if current != index.current {
                    let _guard = INDEX_WRITE.lock().unwrap();
                    if !cancelled.load(Ordering::Relaxed) && Index::read(root) == index {
                        // The list and verified label are still useful if storage is read-only.
                        if let Err(error) = (Index { current: current.clone(), last: index.last }).save(root) {
                            let _ = skyward_sys::kmsg(&format!("Boot index: {error:#}"));
                        }
                    }
                }
                Ok(current)
            };
            let result = scan();
            if !cancelled.load(Ordering::Relaxed) { tell.tell(Discovery::Done(result)); }
        })?;
        Ok(Self { stop, told })
    }

    pub fn fd(&self) -> i32 { self.told.fd() }

    pub fn events(&self) -> Vec<Discovery> { self.told.take() }
}

#[cfg(target_os = "android")]
impl Drop for Scanner {
    fn drop(&mut self) {
        // A storage read can stall; never join this thread on the UI loop.
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(target_os = "android")]
pub fn switch(cfg: &skyward_config::DeviceConfig, root: &Path, target: &BootProfile, allow_write: bool, mut stage: impl FnMut(usize),
) -> Result<(), (anyhow::Error, bool)> {
    let prepare = || -> Result<_> {
        ensure!(supported(cfg), "only unslotted Raphael with separate recovery is supported");
        let catalog = catalog(Path::new("/data"), root, &AtomicBool::new(false))?.context("no boot catalog")?;
        let candidate = catalog.selected(target)?;
        let (mut installed, sizes) = open_partitions(false)?;
        ensure!(sizes == LIMITS, "unexpected Raphael boot/dtbo partition sizes");
        let images = load(candidate, sizes)?;
        if installed_images_match(&mut installed, &images)? {
            let _guard = INDEX_WRITE.lock().unwrap();
            let index = Index { current: Some(target.name.clone()), last: Some(target.name.clone()) };
            if Index::read(&catalog.index_dir) != index && let Err(error) = index.save(&catalog.index_dir) {
                let _ = skyward_sys::kmsg(&format!("Boot index: {error:#}"));
            }
            return Ok(None);
        }
        ensure!(allow_write, "installed boot images changed; reopen the boot menu to switch targets");
        ensure!(crate::raphael_layout::battery_ready()?, "at least 40% battery or a connected charger is required to flash Boot");
        let (devices, _) = open_partitions(true)?;
        Ok(Some((devices, sizes, images, catalog.index_dir)))
    };
    let Some((mut devices, sizes, images, root)) = prepare().map_err(|e| (e, false))? else {
        return Ok(());
    };
    stage(1);
    let (backup, hashes) = snapshot(&mut devices, sizes, &images, Path::new("/tmp"))
        .map_err(|e| (e.context("prepare temporary boot rollback"), false))?;
    stage(2);
    let result = apply(&mut devices, sizes, images, backup.path(), hashes, |device, image| {
        flash(device, image, image.len() as u64, Sha256::digest(image).into())
    }, || {
        let _guard = INDEX_WRITE.lock().unwrap();
        let old_index = Index::read(&root);
        let new_index = Index { current: Some(target.name.clone()), last: Some(target.name.clone()) };
        if old_index != new_index && let Err(error) = new_index.save(&root) {
            let _ = old_index.save(&root);
            return Err(error).context("update Boot index");
        }
        Ok(())
    });
    if matches!(result, Err((_, true))) {
        // Keep the originals available for manual repair until recovery reboots.
        let _ = backup.keep();
    }
    result
}
