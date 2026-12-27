//! The legacy Qualcomm ICE layout used by Android 11 on Raphael.

use crate::data::{self, Closed, Opened, Opening};
use crate::gatekeeper::Gatekeeper;
use crate::keymaster::Keymaster;
use crate::keystore::{StoredKey, Unwrap};
use crate::shared_storage::RAPHAEL_STAGING;
use crate::user::{self, Bound, Protector};
use crate::{encryption, fscrypt, legacy_keystore, optional_ice};
use anyhow::{ensure, Context, Result};
use skyward_binder::driver::Binder;
use skyward_block::{dm, fstab, loopdev, mount, probe};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Stock,
    RaphaelOptional,
}

/// Inspect userdata without replaying the journal or writing to it.
pub fn mount_read_only(at: &Path) -> Result<PathBuf> {
    mount_userdata(at, false, Layout::Stock).map(|(device, _)| device)
}

fn ice_entry(entry: &fstab::Entry) -> bool {
    matches!(entry.filesystem.as_str(), "ext4" | "f2fs")
        && encryption::legacy_qti_ice(std::slice::from_ref(entry))
        && !entry.extras.iter().any(|flag| matches!(flag.split('=').next(),
            Some("keydirectory" | "metadata_encryption" | "forceencrypt" | "forcefdeorfbe" | "encryptable")))
}

fn optional_metadata_is_unused() -> Result<()> {
    let at = Path::new("/metadata");
    let physical = Path::new(skyward_block::BY_NAME).join("metadata");
    let number = skyward_block::devnum(&physical)?;
    let entries = fstab::read("/metadata")?;
    let mounted = mount::visible(at)?.context("mount physical /metadata before checking optional ICE userdata")?;
    ensure!(!entries.is_empty() && mounted.device == number && mounted.root == Path::new("/")
        && mounted.filesystem == "ext4", "optional ICE requires the installed ROM's physical ext4 /metadata");
    for entry in &entries {
        ensure!(entry.filesystem == "ext4" && skyward_block::devnum(fstab::device(entry)?)? == number,
            "optional ICE metadata entries do not all describe the physical ext4 volume");
    }
    match fs::symlink_metadata(at.join("vold")) {
        Ok(directory) => ensure!(directory.is_dir(), "unexpected /metadata/vold path"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("inspect /metadata/vold"),
    }
    match fs::symlink_metadata(encryption::RAPHAEL_ICE_KEY_DIRECTORY) {
        Ok(_) => anyhow::bail!("optional ICE metadata encryption state exists; will not mount raw userdata"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("inspect the declared metadata encryption path"),
    }
}

fn userdata_device(layout: Layout) -> Result<Option<(PathBuf, fstab::Entry)>> {
    let entries = fstab::read(data::MOUNT)?;
    let recognized = match layout {
        Layout::Stock => entries.iter().all(ice_entry),
        Layout::RaphaelOptional => encryption::raphael_optional_ice(&entries),
    };
    let first = entries.first().filter(|_| recognized)
        .context("the installed userdata table does not match the selected legacy ICE layout")?;
    let device = PathBuf::from(fstab::device(first)?);
    let number = skyward_block::devnum(&device)?;
    for entry in &entries[1..] {
        ensure!(skyward_block::devnum(Path::new(&fstab::device(entry)?))? == number,
            "legacy ICE userdata entries point to different block devices");
    }
    if layout == Layout::RaphaelOptional {
        let physical = Path::new(skyward_block::BY_NAME).join("userdata");
        ensure!(number == skyward_block::devnum(&physical)?, "optional ICE must point to physical userdata");
        optional_metadata_is_unused()?;
        let Some(filesystem) = probe::android_filesystem_on(&device).context("inspect the optional ICE userdata superblock")? else {
            return Ok(None);
        };
        let entry = entries.into_iter().find(|entry| entry.filesystem == filesystem)
            .with_context(|| format!("optional ICE userdata holds {filesystem}, not listed in the installed fstab"))?;
        return Ok(Some((device, entry)));
    }
    let (filesystem, size) = if let Some(size) = probe::f2fs_size(&device)? { ("f2fs", size) }
        else if let Some(size) = probe::ext4_size(&device, 0)? { ("ext4", size) }
        else { return Ok(None) };
    let bytes = skyward_block::size_bytes(&device)?;
    ensure!(size <= bytes, "userdata {filesystem} spans {size} bytes, but its current partition only holds {bytes} bytes");
    let entry = entries.into_iter().find(|entry| entry.filesystem == filesystem)
        .with_context(|| format!("userdata holds {filesystem}, which is not in the installed legacy ICE fstab"))?;
    Ok(Some((device, entry)))
}

/// Diagnose a moved or uninitialized userdata partition before waiting for Keymaster.
pub fn has_userdata(layout: Layout) -> Result<bool> {
    if mount::is_mount_point(Path::new(data::MOUNT))? {
        return Ok(true);
    }
    Ok(userdata_device(layout)?.is_some())
}

/// Reach the ext4 metadata of a closed legacy ICE filesystem for repair.
pub fn reach_unmounted_ext4(layout: Layout) -> Result<data::Reached> {
    let (device, entry) = userdata_device(layout)?.context("legacy ICE userdata has no supported filesystem")?;
    ensure!(entry.filesystem == "ext4", "offline legacy ICE repair requires ext4");
    let number = skyward_block::devnum(&device)?;
    let physical = Path::new(skyward_block::BY_NAME).join("userdata");
    ensure!(number == skyward_block::devnum(&physical)?, "legacy ICE repair requires physical userdata");
    ensure!(mount::points_of(number)?.is_empty() && dm::status(data::MAPPED)?.is_none() && dm::status(data::OLD_USERDATA)?.is_none(),
        "close userdata before legacy ICE repair");
    Ok(data::Reached::physical(device))
}

fn mount_userdata(at: &Path, writable: bool, layout: Layout) -> Result<(PathBuf, String)> {
    let (device, entry) = userdata_device(layout)?.context("userdata has no ext4 or F2FS filesystem")?;
    ensure!(!mount::is_mount_point(at)?, "{} is already mounted", at.display());
    fs::create_dir_all(at).with_context(|| format!("create {}", at.display()))?;
    let mut entry = entry;
    entry.options = mount_options(&entry.filesystem, &entry.options, writable);
    crate::data_mount::mount_data(&entry, layout == Layout::RaphaelOptional, |options| {
        mount::mount(&device, at, &entry.filesystem, options)
    }).context("mount legacy ICE userdata")?;
    Ok((device, entry.filesystem))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Keyless {
    Staging,
    Initialized,
}

pub fn open_keyless_userdata(layout: Layout) -> Result<Option<Opening>> {
    let point = Path::new(data::MOUNT);
    if mount::is_mount_point(point)? {
        if layout == Layout::RaphaelOptional {
            verify_optional_mount(point)?;
            let mounted = mount::visible(point)?.context("optional ICE userdata is not mounted")?;
            if let Some(kind) = keyless_layout(point, &mounted.filesystem, layout)? {
                data::prepare_raphael_storage(&fstab::read(data::MOUNT)?, kind == Keyless::Staging)?;
                return Ok(Some(Opening { mounted: None, closed: Vec::new() }));
            }
        }
        return Ok(None);
    }
    let Some((device, entry)) = userdata_device(layout)? else { return Ok(None) };
    if layout == Layout::Stock && entry.filesystem != "ext4" {
        return Ok(None);
    }
    let Some(kind) = probe_keyless_userdata(&device, &entry, layout)? else { return Ok(None) };
    let (mapped, filesystem) = mount_userdata(point, true, layout)?;
    let prepared = (|| -> Result<()> {
        ensure!(keyless_layout(point, &filesystem, layout)? == Some(kind),
            "the userdata layout changed after mounting; Data was left closed");
        data::prepare_raphael_storage(&fstab::read(data::MOUNT)?, kind == Keyless::Staging)
    })();
    match prepared {
        Ok(()) => Ok(Some(Opening { mounted: Some(Opened { mapped, filesystem, checked: None }), closed: Vec::new() })),
        Err(error) => {
            if let Err(cleanup) = mount::umount(point) {
                return Err(error).context(format!("could not close userdata after preflight: {cleanup:#}"));
            }
            Err(error)
        }
    }
}

// A public read-only /data can acquire references from other startup
// workers or their mount namespaces before it is unmounted. Keep the
// temporary mount private and exit its namespace before opening /data rw.
fn probe_keyless_userdata(device: &Path, entry: &fstab::Entry, layout: Layout) -> Result<Option<Keyless>> {
    let point = Path::new(data::MOUNT);
    fs::create_dir_all(point)?;
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new().name("userdata-probe".into()).spawn_scoped(scope, || {
            if unsafe { libc::unshare(libc::CLONE_NEWNS) } < 0 {
                return Err(std::io::Error::last_os_error()).context("isolate the userdata probe mount namespace");
            }
            if unsafe { libc::mount(
                std::ptr::null(), c"/".as_ptr(), std::ptr::null(), libc::MS_REC | libc::MS_PRIVATE, std::ptr::null(),
            ) } < 0 {
                return Err(std::io::Error::last_os_error()).context("make the userdata probe mounts private");
            }
            let loop_device = if layout == Layout::RaphaelOptional {
                Some(loopdev::attach(device, 0, skyward_block::size_bytes(device)?)?)
            } else {
                None
            };
            let inspected = (|| -> Result<Option<Keyless>> {
                if let Some(read_only) = &loop_device {
                    ensure!(skyward_block::read_only(read_only)?
                        && skyward_block::size_bytes(read_only)? == skyward_block::size_bytes(device)?,
                        "userdata probe requires a full, read-only block device");
                }
                if let Err(error) = mount::mount(loop_device.as_deref().unwrap_or(device), point, &entry.filesystem,
                    &mount_options(&entry.filesystem, &entry.options, false))
                {
                    if layout == Layout::RaphaelOptional {
                        return Err(error).context("inspect optional ICE userdata on a read-only block device");
                    }
                    return Ok(None);
                }
                let kind = keyless_layout(point, &entry.filesystem, layout);
                mount::umount(point)?;
                kind
            })();
            if let Some(read_only) = loop_device
                && let Err(cleanup) = loopdev::detach(&read_only)
            {
                return inspected.and_then(|_| Err(cleanup));
            }
            inspected
        })?;
        worker.join().map_err(|_| anyhow::anyhow!("the userdata probe worker panicked"))?
    })
}

fn keyless_layout(point: &Path, filesystem: &str, layout: Layout) -> Result<Option<Keyless>> {
    let staging_filesystem = match layout { Layout::Stock => "ext4", Layout::RaphaelOptional => "f2fs" };
    let empty = uninitialized_layout(point, fscrypt::has_policy);
    match layout {
        Layout::Stock => Ok((filesystem == staging_filesystem && matches!(empty, Ok(true))).then_some(Keyless::Staging)),
        Layout::RaphaelOptional if empty? => {
            ensure!(filesystem == staging_filesystem, "fresh optional ICE userdata must use the ROM's formattable F2FS entry");
            Ok(Some(Keyless::Staging))
        }
        Layout::RaphaelOptional => Ok(optional_ice::initialized_plain(point, fscrypt::has_policy)?.then_some(Keyless::Initialized)),
    }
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

fn mount_options(filesystem: &str, stock: &[String], writable: bool) -> Vec<String> {
    if !writable {
        let no_replay = if filesystem == "f2fs" { "norecovery" } else { "noload" };
        return ["ro", no_replay, "nosuid", "nodev", "noexec", "inlinecrypt"].map(str::to_owned).into();
    }

    // Start a normal writable mount. The unlocked /sdcard view inherits
    // these options from /data, so a read-only mount cannot receive MTP files.
    stock.iter()
        .filter(|option| !matches!(option.as_str(), "ro" | "rw" | "noload" | "norecovery" | "disable_roll_forward" | "noexec" | "inlinecrypt"))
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
pub fn open_without_credential(hardware: &Binder, old_userdata: Option<[dm::Target; 2]>, layout: Layout) -> Result<Opening> {
    let at = Path::new(data::MOUNT);
    ensure!(layout == Layout::Stock || old_userdata.is_none(), "optional ICE cannot use relocated userdata");
    if layout == Layout::RaphaelOptional && mount::is_mount_point(at)? {
        verify_optional_mount(at)?;
    }
    let service = Keymaster::open(hardware).context("open the legacy ICE Keymaster service")?;
    service.initialize_hmac(hardware).context("initialize the legacy ICE Keymaster session")?;
    let mounted = if mount::is_mount_point(at)? {
        None
    } else {
        let (mapped, filesystem) = match old_userdata {
            Some(targets) => (mount_old_userdata(at, &targets)?, "ext4".to_owned()),
            None => mount_userdata(at, true, layout)?,
        };
        Some(Opened { mapped, filesystem, checked: None })
    };
    let opened = inspect_users(hardware, &service, at, layout).and_then(|closed| {
        if user_files_readable(at, 0)? {
            show_owner_storage(at)?;
        }
        Ok(closed)
    });
    match opened {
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
    if let Err(error) = mount::mount(&mapped, at, "ext4", &mount_options("ext4", &[], false)) {
        if let Err(cleanup) = dm::remove(data::OLD_USERDATA) {
            return Err(error).context(format!("could not remove the old userdata mapping: {cleanup:#}"));
        }
        return Err(error);
    }
    Ok(mapped)
}

fn inspect_users(hardware: &Binder, service: &Keymaster<'_>, at: &Path, layout: Layout) -> Result<Vec<Closed>> {
    if layout == Layout::RaphaelOptional {
        let reference = at.join("unencrypted/ref");
        let recorded = fs::read(&reference).context("no installed legacy ICE encryption state on userdata")?
            .try_into().map_err(|_| anyhow::anyhow!("invalid legacy ICE key descriptor"))?;
        ensure!(fscrypt::has_ice_policy(&at.join("misc"), &recorded)?,
            "initialized optional ICE userdata does not have a matching legacy ICE policy");
    }
    open_shared(service, at)?;
    let mut closed = Vec::new();
    let database = at.join("system/locksettings.db");
    for user in open_user_de(service, at)? {
        if user_files_readable(at, user)? {
            continue;
        }
        if !at.join("system_de").join(user.to_string()).join("spblob").try_exists()?
            && crate::locksettings::current_protector(&database, user)?.is_none()
        {
            let key = hardware_storage_key(service, &ce_key_path(at, user))?;
            install_user_ce_key(at, user, &key)?;
            continue;
        }
        let protector = data::protector_at(at, user)?;
        if let Some(lock) = protector.credential_lock() {
            let lock = crate::locksettings::prompt_kind(&database, user, lock.kind);
            closed.push(Closed { user, lock, protector: protector.fingerprint(), made_up: false, why: None });
        } else {
            open_user_ce(hardware, service, at, user, &protector, None)
                .with_context(|| format!("automatically open the files for user {user} without a screen lock"))?;
        }
    }
    Ok(closed)
}

/// Exercise the automatic unlock path without exposing this mount as /sdcard.
pub fn probe_owner_ce(hardware: &Binder, service: &Keymaster<'_>, at: &Path) -> Result<()> {
    let closed = inspect_users(hardware, service, at, Layout::Stock)?;
    ensure!(!closed.iter().any(|entry| entry.user == 0), "the owner has a screen lock; automatic unlock was not attempted");
    ensure!(user_files_readable(at, 0)?, "the owner's credential-encrypted directories did not open");
    Ok(())
}

fn verify_optional_mount(at: &Path) -> Result<()> {
    let visible = mount::visible(at)?.context("optional ICE userdata is not mounted")?;
    let (device, entry) = userdata_device(Layout::RaphaelOptional)?.context("no supported optional ICE userdata")?;
    ensure!(visible.device == skyward_block::devnum(&device)? && visible.root == Path::new("/")
        && visible.filesystem == entry.filesystem, "unexpected filesystem is mounted at /data");
    Ok(())
}

pub fn unlock(hardware: &Binder, closed: &[Closed], user: u32, credential: &[u8], layout: Layout) -> Result<Vec<Closed>> {
    let expected = closed.iter().find(|entry| entry.user == user).context("the user's files are not waiting for a screen lock")?;
    let at = Path::new(data::MOUNT);
    ensure!(mount::is_mount_point(at)?, "legacy userdata is not mounted");
    if layout == Layout::RaphaelOptional {
        verify_optional_mount(at)?;
    }
    let service = Keymaster::open(hardware)?;
    let protector = data::protector_at(at, user)?;
    ensure!(protector.fingerprint() == expected.protector, "the screen lock changed; reopen Data before trying again");
    ensure!(protector.credential_lock().is_some(), "the screen-lock record for user {user} changed while waiting for verification");
    open_user_ce(hardware, &service, at, user, &protector, Some(credential))?;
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
    hardware: &Binder, service: &Keymaster<'_>, at: &Path, user: u32, protector: &Protector,
    credential: Option<&[u8]>,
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
    let (stretched, enrolled) = protector.legacy_gatekeeper_input(credential)?;
    let token = match enrolled {
        Some(enrolled) => {
            let gatekeeper = Gatekeeper::open_hardware(hardware)?;
            let slot = data::TYPED_SLOT.checked_add(user).context("invalid Gatekeeper user number")?;
            Some(gatekeeper.verify(slot, enrolled, &user::gatekeeper_password(&stretched))
                .context("verify the protector with Gatekeeper")?)
        }
        None => None,
    };
    let (nonce, body) = content.split_at(12);
    let inner = service.gcm_decrypt_authenticated(&held, &[], nonce, body, token.as_ref())
        .context("open the Keymaster-protected synthetic password")?;
    let app_id = user::protector_secret(&stretched, secdiscardable);
    let synthetic = user::open_inner(&app_id, &inner)?;
    let secret = user::file_secret(version, &synthetic);
    let stored = StoredKey::load(&ce_key_path(at, user))?;
    let long_term = stored.unwrap_legacy_ce(service, &secret, protector.credential_lock().is_none())
        .context("unwrap the user's credential-encrypted storage key")?;
    let key = service.export_storage_key(&long_term)?;
    install_user_ce_key(at, user, &key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_userdata_mount_keeps_the_journal_and_inlinecrypt_for_mtp_uploads() {
        let stock = ["noatime", "nosuid", "nodev", "barrier=1", "noauto_da_alloc", "inlinecrypt", "ro", "norecovery"].map(str::to_owned);
        assert_eq!(mount_options("ext4", &stock, true), ["noatime", "nosuid", "nodev", "barrier=1", "noauto_da_alloc", "rw", "noexec", "inlinecrypt"]);
        assert_eq!(mount_options("ext4", &stock, false), ["ro", "noload", "nosuid", "nodev", "noexec", "inlinecrypt"]);
        let stock = ["noatime", "inlinecrypt", "fsync_mode=nobarrier", "disable_roll_forward"].map(str::to_owned);
        assert_eq!(mount_options("f2fs", &stock, true), ["noatime", "fsync_mode=nobarrier", "rw", "noexec", "inlinecrypt"]);
        assert_eq!(mount_options("f2fs", &stock, false), ["ro", "norecovery", "nosuid", "nodev", "noexec", "inlinecrypt"]);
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
