//! Where the settings the pages keep between starts live: a file of the
//! recovery's own on /metadata, which every phone here has, which needs no
//! screen lock to open, and which is there before the data partition opens,
//! in fastboot too. Skyward keeps /metadata read-only; it is writable only
//! while the file is written.

use anyhow::{Context, Result};
use aes_gcm::{aead::{Aead, KeyInit, Payload}, Aes256Gcm, Nonce};
use skyward_block::mount;
use skyward_net::supplicant::Security;
use skyward_ui::app::{SavedNetwork, Secret};
use skyward_ui::settings::{Kept, Settings};
use skyward_ui::wallpaper::{MAX_FILE, SOURCE, Wallpaper, image_name};
use sha2::{Digest, Sha256};
use crate::remembered::{self, Credentials};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

const METADATA: &str = "/metadata";
const FOLDER: &str = "/metadata/skyward";
const FILE: &str = "/metadata/skyward/settings.json";
const CREDENTIALS: &str = "/metadata/skyward/credentials.bin";
const WALLPAPER: &str = "/metadata/skyward/wallpaper.bin";
/// What a write goes into first, to be moved over the file whole.
const WRITING: &str = "/metadata/skyward/settings.json.new";
const DATA_WLAN_FOLDER: &str = "/data/.skyward-wlan";
pub const WLAN_LIMIT: usize = 24;
const WLAN_FILE_MAX: u64 = 64 * 1024;

pub type SavedWlan = Vec<(SavedNetwork, Secret)>;

fn wlan_storage<T>(data_open: bool, write: bool, work: impl FnOnce(&Path) -> Result<T>) -> Result<Option<T>> {
    if mount::is_mount_point(Path::new(METADATA))? || Path::new(skyward_block::BY_NAME).join("metadata").try_exists()? {
        return with_metadata(|| {
            if !write {
                return work(Path::new(FOLDER));
            }
            skyward_vab::metadata_writable(true)?;
            let result = work(Path::new(FOLDER));
            let back = skyward_vab::metadata_writable(false);
            let value = result?;
            back?;
            Ok(value)
        }).map(Some);
    }
    if data_open && mount::is_mount_point(Path::new("/data"))? {
        return work(Path::new(DATA_WLAN_FOLDER)).map(Some);
    }
    Ok(None)
}

fn encode_wlan(entries: &SavedWlan) -> Result<String> {
    use std::fmt::Write as _;
    anyhow::ensure!(entries.len() <= WLAN_LIMIT, "too many saved WLAN networks");
    let mut text = String::from("skyward-wlan-v1\n");
    for (network, password) in entries {
        let protection = match network.security {
            Security::Psk => "psk",
            Security::Sae => "sae",
            Security::PskSae => "mixed",
            _ => anyhow::bail!("unsupported saved WLAN protection"),
        };
        anyhow::ensure!((1..=32).contains(&network.ssid.len()) && (1..=1024).contains(&password.0.len()), "invalid saved WLAN record");
        writeln!(text, "{protection}\t{}\t{}", hex::encode(&network.ssid), hex::encode(password.0.as_bytes()))?;
    }
    Ok(text)
}

fn decode_wlan(text: &str) -> Result<SavedWlan> {
    let mut lines = text.lines();
    anyhow::ensure!(lines.next() == Some("skyward-wlan-v1"), "invalid saved WLAN header");
    let mut entries: SavedWlan = Vec::new();
    for line in lines {
        let mut fields = line.split('\t');
        let security = match fields.next() {
            Some("psk") => Security::Psk,
            Some("sae") => Security::Sae,
            Some("mixed") => Security::PskSae,
            _ => anyhow::bail!("invalid saved WLAN protection"),
        };
        let ssid = hex::decode(fields.next().filter(|ssid| (2..=64).contains(&ssid.len())).context("invalid saved WLAN SSID")?)?;
        let password = hex::decode(fields.next().filter(|password| (2..=2048).contains(&password.len())).context("invalid saved WLAN password")?)?;
        let password = String::from_utf8(password).map_err(|_| anyhow::anyhow!("invalid saved WLAN password"))?;
        let network = SavedNetwork { ssid, security };
        anyhow::ensure!(fields.next().is_none() && entries.len() < WLAN_LIMIT && !entries.iter().any(|(saved, _)| *saved == network), "invalid saved WLAN record");
        entries.push((network, Secret(password)));
    }
    Ok(entries)
}

pub fn read_wlan(data_open: bool) -> Result<Option<SavedWlan>> {
    wlan_storage(data_open, false, |folder| {
        if !check_wlan_folder(folder, false)? {
            return Ok(Vec::new());
        }
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(folder.join("wlan.conf")) {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err).context("open saved WLAN networks"),
        };
        let meta = file.metadata()?;
        anyhow::ensure!(meta.is_file() && meta.uid() == 0 && meta.permissions().mode() & 0o077 == 0, "unsafe saved WLAN file");
        let mut text = String::new();
        file.take(WLAN_FILE_MAX + 1).read_to_string(&mut text)?;
        anyhow::ensure!(text.len() as u64 <= WLAN_FILE_MAX, "saved WLAN file is too large");
        decode_wlan(&text)
    })
}

pub fn write_wlan(entries: &SavedWlan, data_open: bool) -> Result<bool> {
    let text = encode_wlan(entries)?;
    Ok(wlan_storage(data_open, true, |folder| {
        check_wlan_folder(folder, true)?;
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        file.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(folder.join("wlan.conf")).context("replace saved WLAN networks")?;
        File::open(folder)?.sync_all().context("sync saved WLAN networks")
    })?.is_some())
}

fn check_wlan_folder(folder: &Path, create: bool) -> Result<bool> {
    if create {
        match fs::DirBuilder::new().mode(0o700).create(folder) {
            Ok(()) => File::open(folder.parent().context("missing saved WLAN parent")?)?.sync_all()?,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("create saved WLAN folder"),
        }
    }
    let meta = match fs::symlink_metadata(folder) {
        Ok(meta) => meta,
        Err(error) if !create && error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("inspect saved WLAN folder"),
    };
    anyhow::ensure!(meta.is_dir() && meta.uid() == 0 && meta.permissions().mode() & 0o022 == 0, "unsafe saved WLAN folder");
    Ok(true)
}

/// What the file holds. The recovery starts as well where it cannot be
/// read, as with /metadata damaged, so why goes to the kernel log.
pub fn read() -> Result<Kept> {
    match with_metadata(read_file) {
        Ok(kept) => Ok(kept),
        Err(e) => {
            skyward_sys::kmsg(&format!("the settings were not read: {e:#}"))?;
            Ok(Kept::Unreadable)
        }
    }
}

fn read_file() -> Result<Kept> {
    match fs::read_to_string(FILE) {
        Ok(text) => match Settings::read(&text) {
            Ok(settings) => Ok(Kept::Settings(Box::new(settings))),
            Err(e) => {
                skyward_sys::kmsg(&format!("{FILE} does not read as settings, and is written afresh: {e:#}"))?;
                Ok(Kept::Nothing)
            }
        },
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Kept::Nothing),
        Err(e) => Err(e).with_context(|| format!("read {FILE}")),
    }
}

/// Write `settings` whole: into a file beside theirs, flushed, then moved
/// over it, with /metadata writable only meanwhile.
pub fn write(settings: &Settings) -> Result<()> {
    with_metadata(|| {
        skyward_vab::metadata_writable(true)?;
        let wrote = write_file(settings);
        let back = skyward_vab::metadata_writable(false);
        wrote?;
        back
    })
}

type SavedWallpaper = (String, Wallpaper);

fn wallpaper_folder() -> std::io::Result<File> {
    let open_dir = |path: &Path| OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(path);
    let skyward = open_dir(Path::new(SOURCE).parent().expect("wallpaper has a parent"))?;
    open_dir(&Path::new(&format!("/proc/self/fd/{}", skyward.as_raw_fd())).join("wallpaper"))
}

pub fn list_wallpapers() -> Result<Vec<String>> {
    let folder = match wallpaper_folder() {
        Ok(folder) => folder,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("open wallpaper folder"),
    };
    let mut names = Vec::new();
    for entry in fs::read_dir(format!("/proc/self/fd/{}", folder.as_raw_fd()))? {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && let Ok(name) = entry.file_name().into_string()
            && image_name(&name)
        {
            names.push(name);
        }
    }
    names.sort_unstable();
    Ok(names)
}

fn limited_image(file: File) -> Result<Vec<u8>> {
    let metadata = file.metadata()?;
    anyhow::ensure!(metadata.is_file() && metadata.len() <= MAX_FILE as u64, "invalid or oversized wallpaper file");
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= MAX_FILE, "wallpaper file is too large");
    Ok(bytes)
}

pub fn read_wallpaper(screen: (u32, u32)) -> Result<Option<SavedWallpaper>> {
    with_metadata(|| {
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(WALLPAPER) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("open saved wallpaper"),
        };
        let bytes = limited_image(file)?;
        Wallpaper::read_saved(&bytes, screen).map(Some)
    })
}

pub fn set_wallpaper(name: Option<String>, screen: (u32, u32)) -> Result<Option<SavedWallpaper>> {
    let selected = if let Some(name) = name {
        anyhow::ensure!(image_name(&name), "invalid wallpaper name");
        let folder = wallpaper_folder().context("open wallpaper folder")?;
        let path = Path::new(&format!("/proc/self/fd/{}", folder.as_raw_fd())).join(&name);
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)
            .context("open selected wallpaper")?;
        let bytes = limited_image(file)?;
        Some((name, Wallpaper::decode(&bytes, screen)?))
    } else {
        None
    };
    with_metadata(|| {
        skyward_vab::metadata_writable(true)?;
        let wrote = write_wallpaper(selected.as_ref());
        let back = skyward_vab::metadata_writable(false);
        wrote?;
        back
    })?;
    Ok(selected)
}

fn write_wallpaper(selected: Option<&SavedWallpaper>) -> Result<()> {
    if let Some((name, wallpaper)) = selected {
        fs::create_dir_all(FOLDER)?;
        let mut file = tempfile::NamedTempFile::new_in(FOLDER)?;
        wallpaper.write_saved(name, &mut file)?;
        file.as_file().sync_all()?;
        file.persist(WALLPAPER).context("replace saved wallpaper")?;
    } else {
        match fs::remove_file(WALLPAPER) {
            Ok(()) => (),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("remove saved wallpaper"),
        }
    }
    File::open(FOLDER)?.sync_all().context("sync wallpaper settings")
}

/// Read the credentials the user explicitly chose to remember. They are
/// encrypted with a key derived from the device's metadata encryption key,
/// so the settings file never contains a reusable screen-lock secret.
pub fn read_credentials() -> Result<(Credentials, bool)> {
    with_metadata(|| {
        let bytes = match fs::read(CREDENTIALS) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok((Credentials::new(), false)),
            Err(e) => return Err(e).with_context(|| format!("read {CREDENTIALS}")),
        };
        let plain = open_credentials(&bytes)?;
        remembered::decode(&plain)
    })
}

/// Write all remembered credentials atomically; an empty map removes them.
pub fn write_credentials(credentials: &Credentials) -> Result<()> {
    with_metadata(|| {
        skyward_vab::metadata_writable(true)?;
        let wrote = write_credentials_file(credentials);
        let back = skyward_vab::metadata_writable(false);
        wrote?;
        back
    })
}

fn write_credentials_file(credentials: &Credentials) -> Result<()> {
    fs::create_dir_all(FOLDER).with_context(|| format!("make {FOLDER}"))?;
    if credentials.is_empty() {
        match fs::remove_file(CREDENTIALS) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("remove {CREDENTIALS}")),
        }
        return File::open(FOLDER)?.sync_all().context("sync removal of remembered credentials");
    }
    let plain = remembered::encode(credentials)?;
    let encrypted = seal_credentials(&plain)?;
    let writing = format!("{CREDENTIALS}.new");
    let mut file = OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&writing)
        .with_context(|| format!("make {writing}"))?;
    file.write_all(&encrypted).with_context(|| format!("write {writing}"))?;
    file.sync_all().with_context(|| format!("write {writing}"))?;
    file.set_permissions(fs::Permissions::from_mode(0o600)).with_context(|| format!("protect {writing}"))?;
    fs::rename(&writing, CREDENTIALS).with_context(|| format!("move {writing} over {CREDENTIALS}"))?;
    File::open(FOLDER).and_then(|folder| folder.sync_all()).with_context(|| format!("write {FOLDER}"))
}

fn credentials_key() -> Result<[u8; 32]> {
    let stored = skyward_crypto::keystore::StoredKey::load(Path::new("/metadata/vold/metadata_encryption/key"))
        .context("read the device metadata encryption key")?;
    let metadata_key = crate::decrypt::with_key_service(|service| {
        stored.unwrap(skyward_crypto::keystore::Unwrap::Hardware(service))
    })
    .map_err(anyhow::Error::msg)?;
    let mut hash = Sha256::new();
    hash.update(b"skyward remembered credentials\0");
    hash.update(metadata_key);
    Ok(hash.finalize().into())
}

fn seal_credentials(plain: &[u8]) -> Result<Vec<u8>> {
    let key = credentials_key()?;
    let cipher = Aes256Gcm::new_from_slice(&key).expect("AES-256 key has the right size");
    let mut nonce = [0u8; 12];
    File::open("/dev/urandom").context("open the device random source")?.read_exact(&mut nonce).context("read the credential nonce")?;
    let body = cipher.encrypt(Nonce::from_slice(&nonce), Payload { msg: plain, aad: b"skyward-credentials-v1" })
        .map_err(|_| anyhow::anyhow!("encrypt remembered credentials"))?;
    Ok([nonce.as_slice(), body.as_slice()].concat())
}

fn open_credentials(stored: &[u8]) -> Result<Vec<u8>> {
    anyhow::ensure!(stored.len() >= 12 + 16, "remembered credentials are too short");
    let key = credentials_key()?;
    let cipher = Aes256Gcm::new_from_slice(&key).expect("AES-256 key has the right size");
    cipher.decrypt(Nonce::from_slice(&stored[..12]), Payload { msg: &stored[12..], aad: b"skyward-credentials-v1" })
        .map_err(|_| anyhow::anyhow!("decrypt remembered credentials"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_wlan_records_preserve_binary_ssids_and_reject_bad_records() -> Result<()> {
        let entries = vec![(SavedNetwork { ssid: vec![0xff, 0, 0x61], security: Security::Sae }, Secret("test\t密码".into()))];
        let text = encode_wlan(&entries)?;
        assert_eq!(decode_wlan(&text)?, entries);
        let duplicate = format!("{text}{}\n", text.lines().nth(1).unwrap());
        assert!(decode_wlan(&duplicate).is_err());
        assert!(decode_wlan("skyward-wlan-v1\npsk\t61\tff\n").is_err());
        assert_eq!(decode_wlan(&encode_wlan(&Vec::new())?)?, Vec::new());
        Ok(())
    }

}

fn write_file(settings: &Settings) -> Result<()> {
    fs::create_dir_all(FOLDER).with_context(|| format!("make {FOLDER}"))?;
    let mut file = File::create(WRITING).with_context(|| format!("make {WRITING}"))?;
    file.write_all(settings.text().as_bytes()).with_context(|| format!("write {WRITING}"))?;
    file.sync_all().with_context(|| format!("write {WRITING}"))?;
    fs::rename(WRITING, FILE).with_context(|| format!("move {WRITING} over {FILE}"))?;
    File::open(FOLDER).and_then(|folder| folder.sync_all()).with_context(|| format!("write {FOLDER}"))
}

/// Do `work` on /metadata, mounted read-only for the moment where it is not
/// mounted, as in fastboot, and taken away again after.
fn with_metadata<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    let at = Path::new(METADATA);
    if mount::is_mount_point(at)? {
        return work();
    }
    mount::mount_ro(&Path::new(skyward_block::BY_NAME).join("metadata"), at)?;
    let done = work();
    mount::umount(at)?;
    done
}
