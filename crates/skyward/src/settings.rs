//! Where the settings the pages keep between starts live: a file of the
//! recovery's own on /metadata, which every phone here has, which needs no
//! screen lock to open, and which is there before the data partition opens,
//! in fastboot too. Skyward keeps /metadata read-only; it is writable only
//! while the file is written.

use anyhow::{Context, Result};
use aes_gcm::{aead::{Aead, KeyInit, Payload}, Aes256Gcm, Nonce};
use skyward_block::mount;
use skyward_ui::settings::{Kept, Settings};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

const METADATA: &str = "/metadata";
const FOLDER: &str = "/metadata/skyward";
const FILE: &str = "/metadata/skyward/settings.json";
const CREDENTIALS: &str = "/metadata/skyward/credentials.bin";
/// What a write goes into first, to be moved over the file whole.
const WRITING: &str = "/metadata/skyward/settings.json.new";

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

/// Read the credentials the user explicitly chose to remember. They are
/// encrypted with a key derived from the device's metadata encryption key,
/// so the settings file never contains a reusable screen-lock secret.
pub fn read_credentials() -> Result<BTreeMap<u32, Vec<u8>>> {
    with_metadata(|| {
        let bytes = match fs::read(CREDENTIALS) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(e).with_context(|| format!("read {CREDENTIALS}")),
        };
        let plain = open_credentials(&bytes)?;
        decode_credentials(&plain)
    })
}

/// Write all remembered credentials atomically; an empty map removes them.
pub fn write_credentials(credentials: &BTreeMap<u32, Vec<u8>>) -> Result<()> {
    with_metadata(|| {
        skyward_vab::metadata_writable(true)?;
        let wrote = write_credentials_file(credentials);
        let back = skyward_vab::metadata_writable(false);
        wrote?;
        back
    })
}

fn write_credentials_file(credentials: &BTreeMap<u32, Vec<u8>>) -> Result<()> {
    fs::create_dir_all(FOLDER).with_context(|| format!("make {FOLDER}"))?;
    if credentials.is_empty() {
        match fs::remove_file(CREDENTIALS) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("remove {CREDENTIALS}")),
        }
        return Ok(());
    }
    let plain = encode_credentials(credentials)?;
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

fn encode_credentials(credentials: &BTreeMap<u32, Vec<u8>>) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(b"SKYCRED1");
    out.extend_from_slice(&(credentials.len() as u32).to_le_bytes());
    for (user, credential) in credentials {
        anyhow::ensure!(credential.len() <= u32::MAX as usize, "credential is too long");
        out.extend_from_slice(&user.to_le_bytes());
        out.extend_from_slice(&(credential.len() as u32).to_le_bytes());
        out.extend_from_slice(credential);
    }
    Ok(out)
}

fn decode_credentials(bytes: &[u8]) -> Result<BTreeMap<u32, Vec<u8>>> {
    anyhow::ensure!(bytes.len() >= 12 && &bytes[..8] == b"SKYCRED1", "remembered credentials have an unknown format");
    let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let mut at = 12;
    let mut out = BTreeMap::new();
    for _ in 0..count {
        anyhow::ensure!(bytes.len().saturating_sub(at) >= 8, "remembered credentials are truncated");
        let user = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let len = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        at += 8;
        anyhow::ensure!(bytes.len().saturating_sub(at) >= len, "remembered credential is truncated");
        out.insert(user, bytes[at..at + len].to_vec());
        at += len;
    }
    anyhow::ensure!(at == bytes.len(), "remembered credentials have trailing data");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembered_credentials_round_trip() {
        let credentials = BTreeMap::from([(0, b"1234".to_vec()), (10, b"pattern".to_vec())]);
        let encoded = encode_credentials(&credentials).unwrap();
        assert_eq!(decode_credentials(&encoded).unwrap(), credentials);
    }

    #[test]
    fn remembered_credentials_reject_trailing_data() {
        let mut encoded = encode_credentials(&BTreeMap::from([(0, b"1234".to_vec())])).unwrap();
        encoded.push(0);
        assert!(decode_credentials(&encoded).is_err());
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
