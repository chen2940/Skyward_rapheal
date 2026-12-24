//! Where the settings the pages keep between starts live: a file of the
//! recovery's own on /metadata (or /cache on Raphael without metadata).
//! This does not require a screen lock or an open data partition.

use anyhow::{Context, Result};
use aes_gcm::{aead::{Aead, KeyInit, Payload}, Aes256Gcm, Nonce};
use skyward_block::mount;
use skyward_net::supplicant::Security;
use skyward_ui::app::{SavedNetwork, Secret};
use skyward_ui::settings::{Kept, Settings};
use skyward_ui::wallpaper::{MAX_FILE, Wallpaper};
use sha2::{Digest, Sha256};
use crate::remembered::{self, Credentials};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

const METADATA: &str = "/metadata";

fn metadata_writable(writable: bool) -> Result<()> {
    mount::remount_writable(Path::new(METADATA), writable)
}
const FOLDER: &str = "/metadata/skyward";
const CACHE: &str = "/cache";
const CREDENTIALS: &str = "credentials.bin";
const CREDENTIALS_LIMIT: u64 = 256 * 1024;
const WALLPAPER: &str = "/metadata/skyward/wallpaper.bin";
const SPLASH_FILE: &str = "splash.bin";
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
            metadata_writable(true)?;
            let result = work(Path::new(FOLDER));
            let back = metadata_writable(false);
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
        if !check_private_folder(folder, false)? {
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
        check_private_folder(folder, true)?;
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        file.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(folder.join("wlan.conf")).context("replace saved WLAN networks")?;
        File::open(folder)?.sync_all().context("sync saved WLAN networks")
    })?.is_some())
}

fn check_private_folder(folder: &Path, create: bool) -> Result<bool> {
    if create {
        match fs::DirBuilder::new().mode(0o700).create(folder) {
            Ok(()) => File::open(folder.parent().context("missing saved WLAN parent")?)?.sync_all()?,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).with_context(|| format!("create {}", folder.display())),
        }
    }
    let meta = match fs::symlink_metadata(folder) {
        Ok(meta) => meta,
        Err(error) if !create && error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("inspect {}", folder.display())),
    };
    anyhow::ensure!(meta.is_dir() && meta.uid() == 0 && meta.permissions().mode() & 0o022 == 0, "unsafe folder {}", folder.display());
    Ok(true)
}

/// What the file holds. The recovery starts as well where it cannot be
/// read, as with /metadata damaged, so why goes to the kernel log.
pub fn read(raphael: bool) -> Result<Kept> {
    match settings_storage(raphael, false, |folder| read_file(&folder.join("settings.json"))) {
        Ok(kept) => Ok(kept),
        Err(e) => {
            skyward_sys::kmsg(&format!("the settings were not read: {e:#}"))?;
            Ok(Kept::Unreadable)
        }
    }
}

fn read_file(path: &Path) -> Result<Kept> {
    match fs::read_to_string(path) {
        Ok(text) => match Settings::read(&text) {
            Ok(settings) => Ok(Kept::Settings(Box::new(settings))),
            Err(e) => {
                skyward_sys::kmsg(&format!("{} does not read as settings, and is written afresh: {e:#}", path.display()))?;
                Ok(Kept::Nothing)
            }
        },
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Kept::Nothing),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Write `settings` whole: into a file beside theirs, flushed, then moved
/// over it, with a read-only volume writable only meanwhile.
pub fn write(settings: &Settings, raphael: bool) -> Result<()> {
    settings_storage(raphael, true, |folder| {
        check_private_folder(folder, true)?;
        replace_private_file(folder, "settings.json", settings.text().as_bytes())
    })
}

type SavedWallpaper = (String, Wallpaper);

fn limited_image(file: File) -> Result<Vec<u8>> {
    let metadata = file.metadata()?;
    anyhow::ensure!(metadata.is_file() && metadata.len() <= MAX_FILE as u64, "invalid or oversized wallpaper file");
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= MAX_FILE, "wallpaper file is too large");
    Ok(bytes)
}

pub fn read_picture(path: &Path, screen: (u32, u32)) -> Result<SavedWallpaper> {
    let name = path.file_name().and_then(|name| name.to_str()).context("missing image filename")?;
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)
        .with_context(|| format!("open {}", path.display()))?;
    let wallpaper = Wallpaper::decode(&limited_image(file)?, screen)?;
    Ok((name.into(), wallpaper))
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

pub fn set_wallpaper(selected: Option<SavedWallpaper>) -> Result<Option<SavedWallpaper>> {
    with_metadata(|| {
        metadata_writable(true)?;
        let wrote = write_wallpaper(selected.as_ref());
        let back = metadata_writable(false);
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

pub fn read_splash(raphael: bool, screen: (u32, u32)) -> Result<Option<SavedWallpaper>> {
    settings_storage(raphael, false, |folder| {
        let path = folder.join(SPLASH_FILE);
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("open saved startup splash"),
        };
        let bytes = limited_image(file)?;
        Wallpaper::read_saved(&bytes, screen).map(Some)
    })
}

pub fn set_splash(raphael: bool, selected: Option<&SavedWallpaper>) -> Result<Option<String>> {
    settings_storage(raphael, true, |folder| {
        let path = folder.join(SPLASH_FILE);
        if let Some((name, wallpaper)) = selected {
            fs::create_dir_all(folder)?;
            let mut file = tempfile::NamedTempFile::new_in(folder)?;
            wallpaper.write_saved(name, &mut file)?;
            file.as_file().sync_all()?;
            file.persist(&path).context("replace saved startup splash")?;
            File::open(folder)?.sync_all().context("sync startup splash settings")?;
        } else {
            match fs::remove_file(&path) {
                Ok(()) => {
                    if let Ok(dir) = File::open(folder) {
                        let _ = dir.sync_all();
                    }
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("remove saved startup splash"),
            }
        }
        Ok(selected.map(|(name, _)| name.clone()))
    })
}

/// Read the credentials the user explicitly chose to remember. They are
/// encrypted with a key derived from the hardware-protected userdata key,
/// so the settings file never contains a reusable screen-lock secret.
pub fn read_credentials(raphael: bool) -> Result<(Credentials, bool)> {
    settings_storage(raphael, false, |folder| {
        if !check_private_folder(folder, false)? {
            return Ok((Credentials::new(), false));
        }
        let path = folder.join(CREDENTIALS);
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok((Credentials::new(), false)),
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        let meta = file.metadata()?;
        anyhow::ensure!(meta.is_file() && meta.uid() == 0 && meta.permissions().mode() & 0o077 == 0,
            "unsafe saved credentials file");
        let mut bytes = Vec::new();
        file.take(CREDENTIALS_LIMIT + 1).read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() as u64 <= CREDENTIALS_LIMIT, "saved credentials file is too large");
        let plain = open_credentials(&bytes, &credentials_key()?)?;
        remembered::decode(&plain)
    })
}

/// Write all remembered credentials atomically; an empty map removes them.
pub fn write_credentials(credentials: &Credentials, raphael: bool) -> Result<()> {
    let encrypted = if credentials.is_empty() { None } else {
        // Unwrap while metadata still has its usual mount flags. Do not write
        // any password if the current ROM's hardware key is unavailable.
        Some(settings_storage(raphael, false, |_| seal_credentials(&remembered::encode(credentials)?, &credentials_key()?))?)
    };
    settings_storage(raphael, true, |folder| {
        if let Some(bytes) = encrypted {
            check_private_folder(folder, true)?;
            return replace_private_file(folder, CREDENTIALS, &bytes);
        }
        if check_private_folder(folder, false)? {
            let path = folder.join(CREDENTIALS);
            match fs::remove_file(&path) {
                Ok(()) => File::open(folder)?.sync_all().context("sync removal of remembered credentials")?,
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("remove {}", path.display())),
            }
        }
        Ok(())
    })
}

fn replace_private_file(folder: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(folder.join(name)).with_context(|| format!("replace {name}"))?;
    File::open(folder)?.sync_all().with_context(|| format!("sync {}", folder.display()))
}

fn credentials_key() -> Result<[u8; 32]> {
    use skyward_crypto::keystore::{StoredKey, Unwrap};
    let table = skyward_block::fstab::read(skyward_crypto::data::MOUNT)?;
    let (path, legacy_ice) = credential_key_location(&table)?;
    if path.starts_with(skyward_crypto::data::MOUNT) {
        anyhow::ensure!(mount::is_mount_point(Path::new(skyward_crypto::data::MOUNT))?, "open userdata before accessing its encryption key");
    }
    let stored = StoredKey::load(&path).context("read the userdata encryption key")?;
    let key = if legacy_ice {
        crate::raphael_keys::with_binder(|binder| {
            let service = skyward_crypto::keymaster::Keymaster::open(binder)?;
            stored.unwrap(Unwrap::Hardware(&service))
        })
    } else {
        crate::decrypt::with_key_service(|service| stored.unwrap(Unwrap::Hardware(service)))
    }.map_err(anyhow::Error::msg)?;
    anyhow::ensure!(!key.is_empty(), "empty userdata encryption key");
    let mut hash = Sha256::new();
    hash.update(b"skyward remembered credentials\0");
    hash.update(key);
    Ok(hash.finalize().into())
}

fn credential_key_location(table: &[skyward_block::fstab::Entry]) -> Result<(std::path::PathBuf, bool)> {
    use skyward_crypto::encryption;
    let legacy_ice = encryption::legacy_qti_ice(table);
    if !legacy_ice && let Some((entry, _)) = encryption::whole(table)? {
        let path = encryption::key_dir(entry)?;
        anyhow::ensure!(path.starts_with(METADATA) && !path.components().any(|c| c == std::path::Component::ParentDir),
            "metadata encryption key must be on /metadata");
        return Ok((path, false));
    }
    anyhow::ensure!(encryption::files(table), "no file encryption key is configured");
    Ok(("/data/unencrypted/key".into(), legacy_ice))
}

fn seal_credentials(plain: &[u8], key: &[u8; 32]) -> Result<Vec<u8>> {
    anyhow::ensure!(plain.len() as u64 <= CREDENTIALS_LIMIT - 12 - 16, "too many saved credentials");
    let cipher = Aes256Gcm::new_from_slice(key).expect("AES-256 key has the right size");
    let mut nonce = [0u8; 12];
    File::open("/dev/urandom").context("open the device random source")?.read_exact(&mut nonce).context("read the credential nonce")?;
    let body = cipher.encrypt(Nonce::from_slice(&nonce), Payload { msg: plain, aad: b"skyward-credentials-v1" })
        .map_err(|_| anyhow::anyhow!("encrypt remembered credentials"))?;
    Ok([nonce.as_slice(), body.as_slice()].concat())
}

fn open_credentials(stored: &[u8], key: &[u8; 32]) -> Result<Vec<u8>> {
    anyhow::ensure!(stored.len() >= 12 + 16, "remembered credentials are too short");
    let cipher = Aes256Gcm::new_from_slice(key).expect("AES-256 key has the right size");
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

fn settings_storage<T>(raphael: bool, write: bool, work: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    if !raphael || crate::standalone::present("metadata")? {
        return with_metadata(|| with_writable_storage(Path::new(METADATA), write, || work(Path::new(FOLDER))));
    }
    let at = Path::new(CACHE);
    let device = crate::raphael_parts::device("cache")?;
    let existing = mount::visible(at)?;
    if let Some(visible) = &existing {
        anyhow::ensure!(visible.device == skyward_block::devnum(&device)? && visible.root == Path::new("/"),
            "unexpected mount at {CACHE}");
    } else {
        mount::mount_ro(&device, at).context("mount Raphael cache for settings")?;
    }
    let done = with_writable_storage(at, write, || work(&at.join("skyward")));
    if existing.is_none() {
        let unmounted = mount::umount(at);
        let value = done?;
        unmounted?;
        return Ok(value);
    }
    done
}

fn with_writable_storage<T>(volume: &Path, write: bool, work: impl FnOnce() -> Result<T>) -> Result<T> {
    if !write || !mount::visible(volume)?.context("settings volume is not mounted")?.read_only {
        return work();
    }
    mount::remount_writable(volume, true)?;
    let result = work();
    let back = mount::remount_writable(volume, false);
    let value = result?;
    back?;
    Ok(value)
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
