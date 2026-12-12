use crate::{FORMAT, FORMAT_ENCRYPTED, Manifest};
use age::secrecy::{ExposeSecret, SecretString};
use anyhow::{Context, Result, ensure};
use zeroize::Zeroizing;

pub use age::x25519::Identity as BackupKey;

const WORK_FACTOR: u8 = 17;

fn public(mut manifest: Manifest, sealed: Option<String>) -> Manifest {
    manifest.format = FORMAT_ENCRYPTED;
    manifest.data_key = None;
    manifest.sealed = sealed;
    for item in &mut manifest.items {
        item.stored.sha256.clear();
    }
    manifest
}

pub fn seal(manifest: Manifest, key: &BackupKey, password: &str) -> Result<Manifest> {
    ensure!(manifest.format == FORMAT && manifest.sealed.is_none(), "invalid backup manifest for encryption");
    ensure!(!password.trim().is_empty() && password.len() <= 128, "invalid backup password");
    let identity = key.to_string();
    let encoded = Zeroizing::new(toml::to_string(&manifest).context("serialize encrypted backup metadata")?);
    let mut payload = Zeroizing::new(Vec::with_capacity(identity.expose_secret().len() + 1 + encoded.len()));
    payload.extend_from_slice(identity.expose_secret().as_bytes());
    payload.push(b'\n');
    payload.extend_from_slice(encoded.as_bytes());
    let mut recipient = age::scrypt::Recipient::new(SecretString::from(password.to_owned()));
    recipient.set_work_factor(WORK_FACTOR);
    let ciphertext = age::encrypt(&recipient, &payload).context("encrypt backup metadata")?;
    Ok(public(manifest, Some(hex::encode(ciphertext))))
}

pub fn unlock(manifest: Manifest, password: Option<&str>) -> Result<(Manifest, Option<BackupKey>)> {
    let Some(sealed) = &manifest.sealed else {
        ensure!(password.is_none() && manifest.format != FORMAT_ENCRYPTED, "the backup encryption metadata changed");
        return Ok((manifest, None));
    };
    let password = password.filter(|value| !value.trim().is_empty() && value.len() <= 128).context("enter the backup password")?;
    let ciphertext = hex::decode(sealed).context("invalid encrypted backup metadata")?;
    let mut identity = age::scrypt::Identity::new(SecretString::from(password.to_owned()));
    identity.set_max_work_factor(WORK_FACTOR);
    let payload = Zeroizing::new(age::decrypt(&identity, &ciphertext).context("wrong backup password or damaged backup metadata")?);
    let text = std::str::from_utf8(&payload).context("invalid decrypted backup metadata")?;
    let (identity, metadata) = text.split_once('\n').context("missing decrypted backup key")?;
    let private: Manifest = toml::from_str(metadata).map_err(|_| anyhow::anyhow!("invalid decrypted backup metadata"))?;
    ensure!(private.format == FORMAT && private.sealed.is_none(), "invalid decrypted backup format");
    let key = identity.parse::<BackupKey>().map_err(|_| anyhow::anyhow!("invalid decrypted backup key"))?;
    let mut summary = manifest;
    summary.sealed = None;
    ensure!(public(private.clone(), None) == summary, "backup metadata has been modified");
    Ok((private, Some(key)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Item, Part, store::{Reader, Writer}};
    use skyward_files::Ownership;
    use std::io::{Read, Write};

    #[test]
    fn encrypted_backup_round_trip_and_rejects_invalid_password_or_tampering() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let folder = temp.path();
        let password = "Starling-mountain-8";
        let key = BackupKey::generate();
        let secret = b"private archive content to protect".repeat(6000);
        let mut items = Vec::new();
        for (name, compressed) in [("boot", false), ("data", true)] {
            let mut writer = Writer::create_with(folder, name, compressed, Ownership::Kept, Some(&key), 16384)?;
            writer.write_all(&secret)?;
            let (part, label) = if compressed { (Part::Data, name.to_owned()) } else { (Part::Image, format!("image-{name}")) };
            items.push(Item { name: label, part, stored: writer.finish()? });
        }
        assert!(items[0].stored.files.len() > 1);
        let manifest = Manifest { format: FORMAT, device: "raphael".into(), made: 1, slot: crate::RAPHAEL_STANDARD_SLOT.into(),
            system: None, android: None, data_key: Some("private-data-key-reference".into()), items, sealed: None };
        seal(manifest.clone(), &key, password)?.write(folder, Ownership::Kept)?;
        let on_disk = Manifest::read(folder)?;
        assert!(on_disk.data_key.is_none());
        assert!(on_disk.items.iter().all(|item| item.stored.sha256.is_empty()));
        assert!(unlock(on_disk.clone(), None).is_err());
        assert!(unlock(on_disk.clone(), Some("wrong password")).is_err());
        let (unlocked, key) = unlock(on_disk.clone(), Some(password))?;
        assert_eq!(unlocked, manifest);
        let selected = unlocked.raphael_restore_images(crate::RAPHAEL_STANDARD_SLOT, &["boot".into()], false, false, false)?;
        assert_eq!(selected[0], (&unlocked.items[0], crate::RaphaelImageTarget::Physical));
        let key = key.as_ref();
        for item in &unlocked.items {
            let mut read = Vec::new();
            let mut reader = Reader::open_with(folder, &item.stored, key)?;
            reader.read_to_end(&mut read)?;
            reader.check(&item.stored)?;
            assert_eq!(read, secret);
            assert!(!std::fs::read(folder.join(&item.stored.files[0]))?.windows(32).any(|chunk| chunk == &secret[..32]));
        }
        let mut altered = on_disk;
        altered.slot = crate::RAPHAEL_RETROFIT_SLOT.into();
        assert!(unlock(altered, Some(password)).is_err());
        let stored = &unlocked.items[0].stored;
        let tail = folder.join(stored.files.last().context("missing last chunk")?);
        let mut ciphertext = std::fs::read(&tail)?;
        *ciphertext.last_mut().context("empty ciphertext")? ^= 1;
        std::fs::write(&tail, &ciphertext)?;
        assert!(Reader::open_with(folder, stored, key)?.read_to_end(&mut Vec::new()).is_err());
        ciphertext.pop();
        std::fs::write(&tail, ciphertext)?;
        assert!(Reader::open_with(folder, stored, key).is_err());
        Ok(())
    }
}
