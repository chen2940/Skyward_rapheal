//! The legacy Qualcomm ICE layout used by Android 11 on Raphael.

use crate::data::{self, Closed, Opened, Opening};
use crate::gatekeeper::Gatekeeper;
use crate::keymaster::Keymaster;
use crate::keystore::{StoredKey, Unwrap};
use crate::shared_storage::RAPHAEL_STAGING;
use crate::user::{self, Bound, Protector};
use crate::{encryption, fscrypt, legacy_keystore};
use anyhow::{ensure, Context, Result};
use skyward_binder::driver::Binder;
use skyward_block::{dm, fstab, mount, probe};
use std::fs;
use std::path::{Path, PathBuf};

/// Inspect userdata without replaying the journal or writing to it.
pub fn mount_read_only(at: &Path) -> Result<PathBuf> {
    mount_userdata(at, false)
}

fn userdata_device() -> Result<(PathBuf, Vec<String>)> {
    let entries = fstab::read("/data")?;
    let entry = entries.iter().find(|entry| encryption::legacy_qti_ice(std::slice::from_ref(entry)) && entry.filesystem == "ext4")
        .context("legacy ICE userdata is not described as ext4 in the installed fstab")?;
    let device = PathBuf::from(fstab::device(entry)?);
    Ok((device, entry.options.clone()))
}

/// Diagnose a moved or uninitialized userdata partition before waiting for Keymaster.
pub fn has_userdata() -> Result<bool> {
    if mount::is_mount_point(Path::new(data::MOUNT))? {
        return Ok(true);
    }
    let (device, _) = userdata_device()?;
    let bytes = skyward_block::size_bytes(&device)?;
    let Some(filesystem) = probe::ext4_size(&device, 0)? else { return Ok(false) };
    ensure!(filesystem <= bytes, "userdata ext4 spans {filesystem} bytes, but its current partition only holds {bytes} bytes");
    Ok(true)
}

fn mount_userdata(at: &Path, writable: bool) -> Result<PathBuf> {
    let (device, stock) = userdata_device()?;
    ensure!(!mount::is_mount_point(at)?, "{} is already mounted", at.display());
    fs::create_dir_all(at).with_context(|| format!("create {}", at.display()))?;
    let options = mount_options(&stock, writable);
    mount::mount(&device, at, "ext4", &options)?;
    Ok(device)
}

pub fn open_uninitialized_userdata() -> Result<Option<Opening>> {
    let point = Path::new(data::MOUNT);
    if mount::is_mount_point(point)? || !has_userdata()? {
        return Ok(None);
    }
    if mount_userdata(point, false).is_err() {
        return Ok(None);
    }
    let inspected = uninitialized_layout(point, fscrypt::has_policy);
    mount::umount(point)?;
    if !matches!(inspected, Ok(true)) {
        return Ok(None);
    }
    let mapped = mount_userdata(point, true)?;
    match prepare_uninitialized_storage(point) {
        Ok(true) => Ok(Some(Opening { mounted: Some(Opened { mapped, filesystem: "ext4".to_owned(), checked: None }), closed: Vec::new() })),
        Ok(false) => {
            mount::umount(point)?;
            Ok(None)
        }
        Err(error) => {
            if let Err(cleanup) = mount::umount(point) {
                return Err(error).context(format!("could not close uninitialized userdata: {cleanup:#}"));
            }
            Err(error)
        }
    }
}

/// Recheck after ext4 may have replayed its journal, before exposing storage.
fn prepare_uninitialized_storage(point: &Path) -> Result<bool> {
    if !matches!(uninitialized_layout(point, fscrypt::has_policy), Ok(true)) {
        return Ok(false);
    }
    data::prepare_raphael_storage(&fstab::read(data::MOUNT)?, true)?;
    Ok(true)
}

/// A filesystem may already support fscrypt even before Android creates
/// any directories or installs keys. Inspect the actual visible directories.
fn uninitialized_layout(point: &Path, has_policy: impl Fn(&Path) -> Result<bool>) -> Result<bool> {
    if has_policy(point)? {
        return Ok(false);
    }
    for entry in fs::read_dir(point)? {
        let entry = entry?;
        let name = entry.file_name();
        if !matches!(name.to_str(), Some("lost+found" | "media" | RAPHAEL_STAGING)) || !entry.file_type()?.is_dir() {
            return Ok(false);
        }
        let path = entry.path();
        if has_policy(&path)? {
            return Ok(false);
        }
        let mut children = fs::read_dir(&path)?;
        if let Some(child) = children.next().transpose()? {
            if name != RAPHAEL_STAGING || child.file_name() != "0" || !child.file_type()?.is_dir()
                || has_policy(&child.path())? || children.next().transpose()?.is_some()
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn mount_options(stock: &[String], writable: bool) -> Vec<String> {
    if !writable {
        return ["ro", "noload", "nosuid", "nodev", "noexec", "inlinecrypt"].map(str::to_owned).into();
    }

    // Start a normal journaled ext4 mount. The unlocked /sdcard view inherits
    // these options from /data, so a read-only mount cannot receive MTP files.
    stock.iter()
        .filter(|option| !matches!(option.as_str(), "ro" | "rw" | "noload" | "norecovery" | "noexec" | "inlinecrypt"))
        .cloned()
        .chain(["rw", "noexec", "inlinecrypt"].map(str::to_owned))
        .collect()
}

fn hardware_storage_key(service: &Keymaster<'_>, path: &Path) -> Result<Vec<u8>> {
    let long_term = StoredKey::load(path)?.unwrap(Unwrap::Hardware(service)).with_context(|| format!("unwrap {}", path.display()))?;
    service.export_storage_key(&long_term).with_context(|| format!("prepare the ICE key from {}", path.display()))
}

pub fn open_shared(service: &Keymaster<'_>, at: &Path) -> Result<()> {
    let unencrypted = at.join("unencrypted");
    let mode = fs::read_to_string(unencrypted.join("mode")).context("read the legacy vold encryption mode")?;
    let needs_policy = fscrypt::legacy_mode_needs_policy_check(&mode)?;
    let recorded: [u8; fscrypt::DESCRIPTOR_BYTES] = fs::read(unencrypted.join("ref"))
        .context("read the shared key descriptor")?.try_into()
        .map_err(|raw: Vec<u8>| anyhow::anyhow!("expected an eight-byte shared ICE descriptor, got {} bytes", raw.len()))?;
    if needs_policy {
        ensure!(fscrypt::has_ice_policy(&at.join("misc"), &recorded)?,
            "legacy vold mode {:?} conflicts with the on-disk shared ICE policy", mode.trim());
    }
    let key = hardware_storage_key(service, &unencrypted.join("key"))?;
    let descriptor = fscrypt::ice_descriptor(&key)?;
    ensure!(recorded == descriptor, "the shared ICE key does not match its recorded descriptor");
    fscrypt::add_ice_key(at, &key, &descriptor)
}

pub fn open_user_de(service: &Keymaster<'_>, at: &Path) -> Result<Vec<u32>> {
    let root = at.join("misc/vold/user_keys/de");
    let mut users = Vec::new();
    for entry in fs::read_dir(&root).with_context(|| format!("read {}", root.display()))? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Ok(user) = entry.file_name().to_string_lossy().parse::<u32>() else { continue };
        let key = hardware_storage_key(service, &entry.path())?;
        let descriptor = fscrypt::ice_descriptor(&key)?;
        fscrypt::add_ice_key(at, &key, &descriptor)?;
        let directory = at.join("system_de").join(user.to_string());
        ensure!(encrypted_open(&directory)?, "the device-encrypted directory for user {user} did not open");
        users.push(user);
    }
    ensure!(users.contains(&0), "the owner has no installed device-encrypted key");
    users.sort_unstable();
    Ok(users)
}

/// Load device keys after mounting normal userdata, or the old extent read-only.
/// Key upgrades stay in memory. A failed first open releases the mount and its keys.
pub fn open_without_credential(hardware: &Binder, old_userdata: Option<[dm::Target; 2]>) -> Result<Opening> {
    let at = Path::new(data::MOUNT);
    let service = Keymaster::open(hardware)?;
    service.initialize_hmac(hardware)?;
    let mounted = if mount::is_mount_point(at)? {
        None
    } else {
        let mapped = match old_userdata {
            Some(targets) => mount_old_userdata(at, &targets)?,
            None => mount_userdata(at, true)?,
        };
        Some(Opened { mapped, filesystem: "ext4".to_owned(), checked: None })
    };
    match inspect_users(&service, at) {
        Ok(closed) => Ok(Opening { closed, mounted }),
        Err(error) => {
            if mounted.is_some() && let Err(cleanup) = data::close() {
                return Err(error).context(format!("could not clean up legacy userdata: {cleanup:#}"));
            }
            Err(error)
        }
    }
}

fn mount_old_userdata(at: &Path, targets: &[dm::Target]) -> Result<PathBuf> {
    fs::create_dir_all(at)?;
    let mapped = dm::create(data::OLD_USERDATA, targets, true)?;
    if let Err(error) = mount::mount(&mapped, at, "ext4", &mount_options(&[], false)) {
        if let Err(cleanup) = dm::remove(data::OLD_USERDATA) {
            return Err(error).context(format!("could not remove the old userdata mapping: {cleanup:#}"));
        }
        return Err(error);
    }
    Ok(mapped)
}

fn inspect_users(service: &Keymaster<'_>, at: &Path) -> Result<Vec<Closed>> {
    open_shared(service, at)?;
    let mut closed = Vec::new();
    for user in open_user_de(service, at)? {
        if user_files_readable(at, user)? {
            continue;
        }
        if !at.join("system_de").join(user.to_string()).join("spblob").try_exists()?
            && crate::locksettings::current_protector(&at.join("system/locksettings.db"), user)?.is_none()
        {
            let key = hardware_storage_key(service, &ce_key_path(at, user))?;
            install_user_ce_key(at, user, &key)?;
            continue;
        }
        let protector = data::protector_at(at, user)?;
        if let Some(lock) = protector.credential_lock() {
            closed.push(Closed { user, lock: lock.kind, protector: protector.fingerprint(), made_up: false, why: None });
        } else {
            open_user_ce(service, at, user, &protector, None, None)?;
        }
    }
    if user_files_readable(at, 0)? {
        show_owner_storage(at)?;
    }
    Ok(closed)
}

pub fn unlock(hardware: &Binder, closed: &[Closed], user: u32, credential: &[u8]) -> Result<Vec<Closed>> {
    let expected = closed.iter().find(|entry| entry.user == user).context("the user's files are not waiting for a screen lock")?;
    let at = Path::new(data::MOUNT);
    ensure!(mount::is_mount_point(at)?, "legacy userdata is not mounted");
    let service = Keymaster::open(hardware)?;
    let gatekeeper = Gatekeeper::open_hardware(hardware)?;
    let protector = data::protector_at(at, user)?;
    ensure!(protector.fingerprint() == expected.protector, "the screen lock changed; reopen Data before trying again");
    ensure!(protector.credential_lock().is_some(), "the screen-lock record for user {user} changed while waiting for verification");
    open_user_ce(&service, at, user, &protector, Some(credential), Some(&gatekeeper))?;
    if user == 0 {
        show_owner_storage(at)?;
    }
    Ok(closed.iter().filter(|entry| entry.user != user).cloned().collect())
}

fn show_owner_storage(at: &Path) -> Result<()> {
    ensure!(directory_access(&at.join("media/0"))?.readable(), "the owner's shared storage did not open");
    data::show_owner_storage()
}

fn user_files_readable(at: &Path, user: u32) -> Result<bool> {
    let directory = if user == 0 { at.join("data") } else { at.join("user").join(user.to_string()) };
    Ok(directory_access(&directory)?.readable() && (user != 0 || directory_access(&at.join("media/0"))?.readable()))
}

fn encrypted_open(directory: &Path) -> Result<bool> {
    directory_access(directory)?.encrypted_open(directory)
}

fn directory_access(directory: &Path) -> Result<fscrypt::Access> {
    ensure!(directory.is_dir(), "{} is missing or is not a directory", directory.display());
    fscrypt::access(directory)
}

fn ce_key_path(at: &Path, user: u32) -> PathBuf {
    at.join("misc/vold/user_keys/ce").join(user.to_string()).join("current")
}

fn install_user_ce_key(at: &Path, user: u32, key: &[u8]) -> Result<()> {
    let descriptor = fscrypt::ice_descriptor(key)?;
    fscrypt::add_ice_key(at, key, &descriptor)?;
    ensure!(user_files_readable(at, user)?, "the credential-encrypted directories for user {user} did not open");
    Ok(())
}

fn open_user_ce(
    service: &Keymaster<'_>, at: &Path, user: u32, protector: &Protector,
    credential: Option<&[u8]>, gatekeeper: Option<&Gatekeeper<'_>>,
) -> Result<()> {
    let (version, content) = user::content(&protector.blob)?;
    ensure!(content.len() >= 12 + 16, "truncated encrypted synthetic password");
    let Bound::Secdiscardable(secdiscardable) = &protector.bound else {
        anyhow::bail!("legacy ICE recovery currently supports secdiscardable-bound protectors");
    };
    let database = at.join("misc/keystore/persistent.sqlite");
    let held = if database.try_exists()? {
        crate::keystore2::key_blob(&database, &protector.key_alias())?
    } else {
        let directory = at.join("misc/keystore").join(format!("user_{user}"));
        legacy_keystore::protector_key(&directory, &protector.key_alias())?
    };
    let (stretched, token) = match protector.credential_lock() {
        Some(lock) => {
            let credential = credential.context("the user must enter their screen lock")?;
            let gatekeeper = gatekeeper.context("Gatekeeper is required for this user")?;
            let stretched = lock.stretched(credential)?;
            let slot = data::TYPED_SLOT.checked_add(user).context("invalid Gatekeeper user number")?;
            let token = gatekeeper.verify(slot, &lock.enrolled, &user::gatekeeper_password(&stretched))?;
            (stretched, Some(token))
        }
        None => {
            let stretched = match &protector.lock {
                Some(lock) => lock.stretched(&[])?,
                None => user::stretched_without_credential(),
            };
            (stretched, None)
        }
    };
    let (nonce, body) = content.split_at(12);
    let inner = service.gcm_decrypt_authenticated(&held, &[], nonce, body, token.as_ref())
        .context("open the Keymaster-protected synthetic password")?;
    let app_id = user::protector_secret(&stretched, secdiscardable);
    let synthetic = user::open_inner(&app_id, &inner)?;
    let secret = user::file_secret(version, &synthetic);
    let stored = StoredKey::load(&ce_key_path(at, user))?;
    let long_term = stored.unwrap(Unwrap::<Keymaster>::Secret(&secret))?;
    let key = service.export_storage_key(&long_term)?;
    install_user_ce_key(at, user, &key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_userdata_mount_keeps_the_journal_and_inlinecrypt_for_mtp_uploads() {
        let stock = ["noatime", "nosuid", "nodev", "barrier=1", "noauto_da_alloc", "inlinecrypt", "ro", "norecovery"].map(str::to_owned);
        assert_eq!(mount_options(&stock, true), ["noatime", "nosuid", "nodev", "barrier=1", "noauto_da_alloc", "rw", "noexec", "inlinecrypt"]);
        assert_eq!(mount_options(&stock, false), ["ro", "noload", "nosuid", "nodev", "noexec", "inlinecrypt"]);
    }

    #[test]
    fn factory_reset_layout_allows_only_empty_system_directories_and_plain_staging() -> Result<()> {
        let point = std::env::temp_dir().join(format!("skyward-ice-layout-{}", std::process::id()));
        fs::create_dir(&point)?;
        let result = (|| -> Result<()> {
            let plain = |_: &Path| Ok(false);
            let recovered = point.join("lost+found");
            fs::create_dir(&recovered)?;
            assert!(uninitialized_layout(&point, plain)?);
            fs::write(recovered.join("orphan"), b"old data")?;
            assert!(!uninitialized_layout(&point, plain)?);
            fs::remove_file(recovered.join("orphan"))?;

            let staging = point.join(RAPHAEL_STAGING);
            let owner = staging.join("0");
            fs::create_dir_all(&owner)?;
            fs::write(owner.join("update.zip"), b"staged package")?;
            assert!(uninitialized_layout(&point, plain)?);
            for protected in [&point, &staging, &owner] {
                assert!(!uninitialized_layout(&point, |dir| Ok(dir == protected))?);
            }
            let android = point.join("unencrypted");
            fs::create_dir(&android)?;
            assert!(!uninitialized_layout(&point, plain)?);
            fs::remove_dir(android)?;

            let media = point.join("media");
            std::os::unix::fs::symlink(&staging, &media)?;
            assert!(!uninitialized_layout(&point, plain)?);
            fs::remove_file(&media)?;
            fs::create_dir_all(media.join("0"))?;
            assert!(!uninitialized_layout(&point, plain)?);
            Ok(())
        })();
        fs::remove_dir_all(point)?;
        result
    }

    #[test]
    #[ignore = "requires a read-only mount of freshly reset Raphael userdata"]
    fn freshly_reset_userdata_with_encrypt_feature_has_no_policies() -> Result<()> {
        let point = PathBuf::from(std::env::var_os("SKYWARD_FRESH_DATA_TEST_MOUNT").context("provide the temporary mount point")?);
        let mounted = mount::visible(&point)?.context("test volume is not mounted")?;
        let userdata = Path::new(skyward_block::BY_NAME).join("userdata");
        ensure!(mounted.read_only && mounted.filesystem == "ext4" && mounted.root == Path::new("/")
            && mounted.device == skyward_block::devnum(&userdata)?, "expected read-only physical userdata");
        assert!(probe::ext4_has_file_encryption(&userdata)?);
        assert!(uninitialized_layout(&point, fscrypt::has_policy)?);
        Ok(())
    }
}
