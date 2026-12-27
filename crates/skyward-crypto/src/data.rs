//! Opening the data partition. A phone encrypts the whole of it with a key
//! its storage hardware holds, and encrypts each user's files again with a
//! key only that user's credential leads to. This is the first of the two:
//! what it opens holds every file, with the names and contents of the ones
//! that are a user's own still encrypted. A phone whose own table has the
//! partition encrypted in neither way keeps it as the plain filesystem it
//! is, which opens with no key and no key service.

use crate::data_mount::mount_data;
use crate::encryption::{self, key_dir, target, Encryption};
use crate::keymint::KeyMint;
use crate::keystore::{StoredKey, Unwrap};
use crate::shared_storage::{direct_directory, prepare_shared_dirs, raphael_media_directory};
use crate::token::Token;
use crate::user::Bound;
use crate::weaver::Weaver;
use anyhow::{Context, Result};
use skyward_binder::driver::Binder;
use skyward_block::fsck::Checked;
use skyward_block::fstab::Entry;
use skyward_block::{dm, mount};
use std::path::{Path, PathBuf};

/// Where the data partition is mounted, and the name its decrypted form is
/// given among the device-mapper's devices.
pub const MOUNT: &str = "/data";
pub const MAPPED: &str = "userdata";
pub const OLD_USERDATA: &str = "skyward-raphael-old-data";

/// Where the phone keeps the files its users share between apps, a folder
/// for each user, and where the recovery shows the owner's, the way the
/// phone shows them to apps.
pub const SHARED_STORAGE: &str = "/data/media";
pub const SDCARD: &str = "/sdcard";
pub const RAPHAEL_STAGING_ROOT: &str = "/.skyward-staging/0";

/// The phone's owner, the first of its users.
const OWNER: u32 = 0;

/// Unwrap the key the phone keeps for its data partition and give the
/// storage hardware the form of it that lasts until the phone is started
/// again.
fn storage_key(service: &KeyMint, entry: &Entry, encryption: &Encryption, metadata_fallback: Option<&Entry>) -> Result<Vec<u8>> {
    let directory = key_dir(entry)?;
    let metadata = Path::new("/metadata");
    let Ok(relative) = directory.strip_prefix(metadata) else {
        return hardware_key(service, &directory, encryption.wrapped);
    };
    let declared = skyward_block::fstab::read("/metadata")?;
    let first = metadata_entries(&declared, metadata_fallback).iter()
        .find(|entry| metadata_filesystem(entry, &entry.filesystem)).context("the phone's table does not describe a supported /metadata partition")?;
    let device = PathBuf::from(skyward_block::fstab::device(first)?);
    let number = skyward_block::devnum(&device)?;
    let shown = mount::visible(metadata)?;
    let filesystem = match &shown {
        Some(visible) => {
            anyhow::ensure!(visible.device == number && visible.root == Path::new("/"), "unexpected mount at /metadata");
            visible.filesystem.clone()
        }
        None => skyward_block::probe::filesystem(&device)?.context("no filesystem found on /metadata")?,
    };
    let entry = metadata_entry(&declared, metadata_fallback, &filesystem)?;
    anyhow::ensure!(skyward_block::devnum(skyward_block::fstab::device(entry)?)? == number,
        "metadata fstab alternatives refer to different devices");
    if shown.is_some() {
        return hardware_key(service, &directory, encryption.wrapped);
    }
    let temporary = Path::new("/skyward/run/data-key-metadata");
    std::fs::create_dir_all(temporary)?;
    anyhow::ensure!(temporary.canonicalize()? == temporary && mount::visible(temporary)?.is_none(),
        "the temporary metadata mount point is already in use");
    mount::mount(&device, temporary, &filesystem, &[
        "ro".into(), if filesystem == "f2fs" { "norecovery" } else { "noload" }.into(),
        "nosuid".into(), "nodev".into(), "noexec".into(),
    ])?;
    let result = hardware_key(service, &temporary.join(relative), encryption.wrapped);
    match mount::umount(temporary) {
        Ok(()) => result,
        Err(cleanup) => result.and(Err(cleanup)).context("unmount the temporary metadata view"),
    }
}

fn metadata_entries<'a>(declared: &'a [Entry], fallback: Option<&'a Entry>) -> &'a [Entry] {
    if declared.is_empty() { fallback.map_or(&[], std::slice::from_ref) } else { declared }
}

fn metadata_filesystem(entry: &Entry, filesystem: &str) -> bool {
    matches!(filesystem, "ext4" | "f2fs") && entry.filesystem == filesystem && entry.mount_point == "/metadata"
}

fn metadata_entry<'a>(declared: &'a [Entry], fallback: Option<&'a Entry>, filesystem: &str) -> Result<&'a Entry> {
    metadata_entries(declared, fallback).iter().find(|entry| metadata_filesystem(entry, filesystem))
        .with_context(|| format!("the phone's table does not describe {filesystem} /metadata"))
}

/// The key a directory holds, in the form the storage hardware takes for
/// this start of the phone. A key the hardware holds never appears as
/// itself: what comes back is wrapped again, for this start only.
fn hardware_key(service: &KeyMint, dir: &Path, wrapped: bool) -> Result<Vec<u8>> {
    let stored = StoredKey::load(dir).with_context(|| format!("read the key in {}", dir.display()))?;
    let key = stored.unwrap(Unwrap::Hardware(service)).with_context(|| format!("unwrap the key in {}", dir.display()))?;
    match wrapped {
        true => service.ephemeral_storage_key(&key).with_context(|| format!("make the key in {} usable now", dir.display())),
        false => Ok(key),
    }
}

/// What the phone's own table says about its data partition: every entry
/// it has for it, the one the system tries first first.
fn table() -> Result<Vec<Entry>> {
    let entries = skyward_block::fstab::read(MOUNT)?;
    anyhow::ensure!(!entries.is_empty(), "the phone's own table says nothing about {MOUNT}");
    anyhow::ensure!(
        !encryption::legacy_qti_ice(&entries),
        "legacy Qualcomm ICE file encryption with wrapped keys is not supported by Skyward"
    );
    Ok(entries)
}

/// Whether opening the data partition takes the phone's key service: it
/// does where the phone's table has the partition encrypted whole or its
/// files encrypted one by one. A partition the table has in neither way
/// opens on a phone whose key service is not running.
pub fn keyed() -> Result<bool> {
    let entries = table()?;
    Ok(encryption::whole(&entries)?.is_some() || encryption::files(&entries))
}

/// The key service a partition the phone encrypts is opened with.
fn key_service<'a, 'b>(keys: Option<&'a KeyMint<'b>>) -> Result<&'a KeyMint<'b>> {
    keys.context("the phone's table has its data partition encrypted, and the key service was not reached for it")
}

/// The data partition as [`open`] leaves it.
pub struct Opened {
    /// The device the partition is read and written through: decrypted
    /// where the phone encrypts the partition whole, and the partition
    /// itself where it does not.
    pub mapped: PathBuf,
    pub filesystem: String,
    /// How the check before mounting ended, where the phone's table asks
    /// for one.
    pub checked: Option<Checked>,
}

/// Open the phone's data partition: where the phone encrypts it whole,
/// unwrap the key it is encrypted with and give that to the storage
/// hardware; check the filesystem where the phone's table asks for it,
/// and mount it writable, as the phone mounts it. The names and contents
/// of each user's own files stay encrypted until that user's key is let in
/// as well. A partition that does not mount leaves no device behind.
fn open(keys: Option<&KeyMint>, entries: &[Entry], metadata_fallback: Option<&Entry>, raphael: bool) -> Result<Opened> {
    anyhow::ensure!(mount::visible(Path::new(SDCARD))?.is_none(), "another mount occupies {SDCARD}");
    let reached = reach(keys, entries, metadata_fallback)?;
    let mounted = (|| -> Result<(Option<Checked>, String)> {
        let holds = skyward_block::probe::filesystem(&reached.device)?;
        let entry = mount_entry(entries, &reached.device, holds.as_deref())?;
        let checked = match entry.extras.iter().any(|e| e == "check") {
            true => Some(skyward_block::fsck::check(&reached.device, &entry.filesystem)?),
            false => None,
        };
        std::fs::create_dir_all(MOUNT).with_context(|| format!("make {MOUNT}"))?;
        mount_data(entry, raphael, |options| {
            mount::mount(&reached.device, Path::new(MOUNT), &entry.filesystem, options)
        })?;
        Ok((checked, entry.filesystem.clone()))
    })();
    match mounted {
        Ok((checked, filesystem)) => Ok(Opened { mapped: reached.device, filesystem, checked }),
        Err(e) => match reached.close() {
            Ok(()) => Err(e),
            Err(r) => Err(e.context(format!("removing {MAPPED} afterwards failed too: {r:#}"))),
        },
    }
}

/// Only select a filesystem the device actually holds. The first fstab
/// entry may describe a different filesystem or the partition may be blank.
fn mount_entry<'a>(entries: &'a [Entry], device: &Path, holds: Option<&str>) -> Result<&'a Entry> {
    let filesystem = holds.with_context(|| format!("{} has no recognized filesystem", device.display()))?;
    entries.iter().find(|e| e.filesystem == filesystem)
        .with_context(|| format!("{} holds {filesystem}, which the phone's table does not list for {MOUNT}", device.display()))
}

/// The device the data partition's filesystem is read and written through,
/// with nothing mounted from it.
pub struct Reached {
    pub device: PathBuf,
    /// Whether the device was made for this, to read the partition
    /// decrypted, and goes again once it is done with.
    mapped: bool,
}

impl Reached {
    pub(crate) fn physical(device: PathBuf) -> Self {
        Self { device, mapped: false }
    }

    /// Take the device away again where it was made for this; the
    /// partition itself stays as it is.
    pub fn close(self) -> Result<()> {
        match self.mapped {
            true => dm::remove(MAPPED),
            false => Ok(()),
        }
    }
}

/// Reach the device the data partition's filesystem is read and written
/// through: the partition mapped decrypted, under the key the phone keeps
/// for it, where an entry of its table has it encrypted whole, and the
/// partition itself where none has.
fn reach(keys: Option<&KeyMint>, entries: &[Entry], metadata_fallback: Option<&Entry>) -> Result<Reached> {
    let device = skyward_block::fstab::device(&entries[0])?;
    let Some((entry, encryption)) = encryption::whole(entries)? else {
        return Ok(Reached::physical(PathBuf::from(device)));
    };
    let key = storage_key(key_service(keys)?, entry, &encryption, metadata_fallback)?;
    let sectors = skyward_block::size_bytes(&device)? / 512;
    let mapped = dm::create(MAPPED, &[target(&device, sectors, &key, &encryption)], false)?;
    Ok(Reached { device: mapped, mapped: true })
}

/// Reach the data partition's filesystem without mounting it, for it to be
/// repaired. The partition is to be closed, and what this gives is to be
/// closed again once done with.
pub fn reach_unmounted(keys: Option<&KeyMint>) -> Result<Reached> {
    reach_unmounted_with_metadata_fallback(keys, None)
}

pub fn reach_unmounted_with_metadata_fallback(keys: Option<&KeyMint>, metadata_fallback: Option<&Entry>) -> Result<Reached> {
    anyhow::ensure!(!mount::is_mount_point(Path::new(MOUNT))? && dm::status(MAPPED)?.is_none(), "the data partition is open");
    reach(keys, &table()?, metadata_fallback)
}

/// Show the owner's shared storage at /sdcard; shown already, it stays.
pub(crate) fn show_owner_storage() -> Result<()> {
    let at = Path::new(SDCARD);
    if mount::is_mount_point(at)? {
        return Ok(());
    }
    mount::bind(&Path::new(SHARED_STORAGE).join(OWNER.to_string()), at)
}

/// Open the owner storage on physical userdata and prepare it on first use
/// where the filesystem is writable.
pub(crate) fn prepare_raphael_storage(entries: &[Entry], standard_staging: bool) -> Result<()> {
    let point = Path::new(MOUNT);
    let userdata = Path::new(skyward_block::BY_NAME).join("userdata");
    let number = skyward_block::devnum(userdata)?;
    let mounted = mount::visible(point)?.context("userdata is not mounted")?;
    anyhow::ensure!(mounted.device == number && mounted.root == Path::new("/"),
        "{MOUNT} is not the root of the physical userdata filesystem");
    anyhow::ensure!(matches!(mounted.filesystem.as_str(), "ext4" | "f2fs")
        && entries.iter().any(|entry| entry.filesystem == mounted.filesystem),
        "{MOUNT} is not a userdata filesystem listed in the ROM's table");

    let media = point.join(raphael_media_directory(standard_staging));
    let owner = media.join(OWNER.to_string());
    let sdcard = Path::new(SDCARD);
    if standard_staging {
        anyhow::ensure!(!crate::fscrypt::has_policy(point)?, "userdata root has a file encryption policy");
        for path in [&media, &owner] {
            if direct_directory(path)? {
                anyhow::ensure!(!crate::fscrypt::has_policy(path)?, "{} has a file encryption policy", path.display());
            }
        }
    }
    anyhow::ensure!(!mount::is_mount_point(&media)? && !mount::is_mount_point(&owner)?,
        "another filesystem is mounted over shared storage");
    if let Some(shown) = mount::visible(sdcard)? {
        let expected = Path::new("/").join(raphael_media_directory(standard_staging)).join(OWNER.to_string());
        anyhow::ensure!(shown.device == number && shown.root == expected,
            "{SDCARD} is occupied by another mount");
    } else {
        anyhow::ensure!(direct_directory(sdcard)?, "{SDCARD} is not a direct directory");
    }
    if mounted.read_only {
        if !direct_directory(&media)? || !direct_directory(&owner)? {
            return Ok(());
        }
    } else {
        let ids = if standard_staging { (0, 0) } else { (1023, 1023) };
        prepare_shared_dirs(&media, &owner, ids)?;
    }
    if !mount::is_mount_point(sdcard)? {
        mount::bind(&owner, sdcard)?;
    }
    Ok(())
}

pub fn open_waiting_for_raphael_rom(retrofit: bool) -> Result<Opening> {
    let entries = table()?;
    anyhow::ensure!(encryption::plain_data(&entries)?, "pending Raphael Data is not plain");
    let mounted = if mount::is_mount_point(Path::new(MOUNT))? { None } else { Some(open(None, &entries, None, true)?) };
    if let Err(error) = prepare_raphael_storage(&entries, !retrofit) {
        if mounted.is_some() && let Err(cleanup) = close() {
            return Err(error).context(format!("could not close pending Raphael Data: {cleanup:#}"));
        }
        return Err(error);
    }
    Ok(Opening { mounted, closed: Vec::new() })
}

/// Keep Recovery folders available on standard Raphael before Android has
/// created its media tree. Never substitute staging for locked media.
pub fn prepare_raphael_staging() -> Result<()> {
    let entries = table()?;
    if encryption::plain_data(&entries)?
        && !direct_directory(Path::new(SHARED_STORAGE))?
        && !mount::is_mount_point(Path::new(SDCARD))?
    {
        prepare_raphael_storage(&entries, true)?;
    }
    Ok(())
}

/// Close what opening the partition opened, where the recovery opened it:
/// /sdcard, the partition's mount, and the device it is read through.
pub fn close() -> Result<()> {
    for at in [SDCARD, MOUNT] {
        if mount::is_mount_point(Path::new(at))? {
            mount::umount(Path::new(at))?;
        }
    }
    for mapping in [MAPPED, OLD_USERDATA] {
        if dm::status(mapping)?.is_some() {
            dm::remove(mapping)?;
        }
    }
    Ok(())
}

/// A user whose own files are still closed: who, the kind of screen lock
/// they set in the phone's numbering, and whether the phone made their
/// credential up, in which case they open behind the owner and nobody is
/// asked for it. `why` says why such a user did not open behind the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closed {
    pub user: u32,
    pub lock: i32,
    pub protector: [u8; 32],
    pub made_up: bool,
    pub why: Option<String>,
}

/// The data partition as far as it opens with nothing a user knows.
pub struct Opening {
    /// How it was mounted, where this mounted it rather than an earlier
    /// run of the recovery.
    pub mounted: Option<Opened>,
    /// The users whose own files are still closed, the owner first.
    pub closed: Vec<Closed>,
}

/// Open the data partition as far as it opens with nothing a user knows:
/// mount it where it is not mounted, let in the keys of the files that
/// belong to no one user and of each user's files readable before they
/// sign in, and open the own files of every user who set no screen lock
/// and, behind the owner's, of those whose credential the phone made up.
/// `keys` is the phone's key service, which a partition the phone's table
/// has encrypted in neither way is opened without. A plain Raphael
/// retrofit can populate empty internal storage as part of opening.
pub fn open_without_credential(keys: Option<&KeyMint>, raphael_retrofit: bool) -> Result<Opening> {
    open_with_metadata_fallback(keys, raphael_retrofit, None, raphael_retrofit)
}

/// A device-specific fallback for reading an existing metadata key. The ROM's
/// own entry takes precedence, and the fallback never creates a filesystem.
pub fn open_with_metadata_fallback(
    keys: Option<&KeyMint>, raphael_retrofit: bool, metadata_fallback: Option<&Entry>, raphael: bool,
) -> Result<Opening> {
    let entries = table()?;
    let mounted = match mount::is_mount_point(Path::new(MOUNT))? {
        true => None,
        false => Some(open(keys, &entries, metadata_fallback, raphael)?),
    };
    let opened = finish_open(keys, &entries, raphael_retrofit);
    match opened {
        Ok(closed) => Ok(Opening { mounted, closed }),
        Err(error) if mounted.is_some() => match close() {
            Ok(()) => Err(error),
            Err(cleanup) => Err(error.context(format!("could not close userdata after opening failed: {cleanup:#}"))),
        },
        Err(error) => Err(error),
    }
}

fn finish_open(keys: Option<&KeyMint>, entries: &[Entry], raphael_retrofit: bool) -> Result<Vec<Closed>> {
    // A phone whose table has no file of the partition encrypted reads
    // every name and every file as it is: there is no key to let in, and
    // nobody's own files stay closed. The owner's shared storage shows
    // once the system has made it. Plain Raphael retrofit userdata can
    // share files before the first Android start as well.
    if !encryption::files(entries) {
        if raphael_retrofit && encryption::plain_data(entries)? {
            prepare_raphael_storage(entries, false)?;
        } else if Path::new(SHARED_STORAGE).join(OWNER.to_string()).is_dir() {
            show_owner_storage()?;
        }
        return Ok(Vec::new());
    }
    let service = key_service(keys)?;
    open_shared(service)?;
    let mut closed = Vec::new();
    let mut owner = Note::default();
    for user in open_users(service)? {
        let protector = protector(user)?;
        match protector.credential_lock() {
            None => {
                let note = open_user_files(service, user, None, None, None)?;
                if user == OWNER {
                    owner = note;
                }
            }
            Some(lock) => closed.push(Closed { user, lock: lock.kind, protector: protector.fingerprint(), made_up: made_up(user, &protector.id), why: None }),
        }
    }
    Ok(open_made_up(service, closed, &owner))
}

/// Open the own files of `user` with what they typed at their screen lock
/// and, where `user` is the owner, of each of `closed` whose credential
/// the phone made up behind theirs; give those still closed.
pub fn unlock(service: &KeyMint, closed: &[Closed], user: u32, credential: &[u8]) -> Result<Vec<Closed>> {
    let expected = closed.iter().find(|entry| entry.user == user).context("the user's files are not waiting for a screen lock")?;
    let note = open_user_files(service, user, Some(credential), None, Some(expected.protector))?;
    let rest = closed.iter().filter(|c| c.user != user).cloned().collect();
    Ok(match user == OWNER {
        true => open_made_up(service, rest, &note),
        false => rest,
    })
}

/// Open the own files of each of `closed` whose credential the phone made
/// up, behind `owner`, the note the owner's own secret gave; give those
/// still closed, a made-up one with why it did not open. Where the secure
/// world wrote no note, none of them is tried and each is left with why.
fn open_made_up(service: &KeyMint, closed: Vec<Closed>, owner: &Note) -> Vec<Closed> {
    let Some(token) = &owner.token else {
        return closed
            .into_iter()
            .map(|c| match c.made_up {
                true => Closed { why: owner.refused.clone(), ..c },
                false => c,
            })
            .collect();
    };
    closed
        .into_iter()
        .filter_map(|c| match c.made_up {
            false => Some(c),
            true => match open_user_files(service, c.user, None, Some(token), None) {
                Ok(_) => None,
                Err(e) => Some(Closed { why: Some(format!("{e:#}")), ..c }),
            },
        })
        .collect()
}

/// Whether the phone made up the credential of `user`, whose protector is
/// `id`, keeping it behind the owner's.
fn made_up(user: u32, id: &str) -> bool {
    made_up_record(user, id).is_some()
}

/// Where the phone keeps the key for the files that are readable before
/// anyone signs in, and what it says about how those files are encrypted.
const SHARED_KEY: &str = "/data/unencrypted/key";
const SHARED_NAME: &str = "/data/unencrypted/ref";
const FILE_MODE: &str = "/data/unencrypted/mode";

/// Where the phone keeps each user's own keys.
const USER_KEYS: &str = "/data/misc/vold/user_keys";

/// Let in the key for the files that belong to no one user. Until it is
/// in, most of what the data partition holds reads as scrambled names.
fn open_shared(service: &KeyMint) -> Result<[u8; crate::fscrypt::NAME_BYTES]> {
    let mode = std::fs::read_to_string(FILE_MODE).with_context(|| format!("read {FILE_MODE}"))?;
    let wrapped = crate::fscrypt::hardware_wrapped(mode.trim());
    let raw = hardware_key(service, Path::new(SHARED_KEY), wrapped)?;
    let name = crate::fscrypt::add_key(Path::new(MOUNT), &raw, wrapped)?;
    let recorded = crate::fscrypt::recorded_name(Path::new(SHARED_NAME))?;
    if name != recorded {
        anyhow::bail!("the key in {SHARED_KEY} is not the one {SHARED_NAME} names");
    }
    Ok(name)
}

/// Which users the phone keeps keys for, in order.
fn users() -> Result<Vec<u32>> {
    let dir = Path::new(USER_KEYS).join("de");
    let mut users = Vec::new();
    for entry in std::fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry.with_context(|| format!("read {}", dir.display()))?.path();
        let Some(user) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.parse::<u32>().ok()) else { continue };
        users.push(user);
    }
    users.sort_unstable();
    Ok(users)
}

/// Let in the keys for the files of each user that are readable before
/// that user signs in, and give the users they belong to.
fn open_users(service: &KeyMint) -> Result<Vec<u32>> {
    let mode = std::fs::read_to_string(FILE_MODE).with_context(|| format!("read {FILE_MODE}"))?;
    let wrapped = crate::fscrypt::hardware_wrapped(mode.trim());
    let users = users()?;
    for user in &users {
        let dir = Path::new(USER_KEYS).join("de").join(user.to_string());
        let raw = hardware_key(service, &dir, wrapped)?;
        crate::fscrypt::add_key(Path::new(MOUNT), &raw, wrapped)?;
    }
    Ok(users)
}

/// Where a phone keeps what it needs to recover a user's own secret.
const PROTECTORS: &str = "/data/system_de";

/// Read what a user's own credential keeps their secret behind. A phone
/// may keep more than one blob for a user: Android keeps one for each
/// token some part of the phone was given to reach the secret with, and
/// HyperOS, once the owner changes one screen lock for another with a
/// fingerprint enrolled, keeps a second one for a while, so that the
/// credential before can still be used. Which of them the user's current
/// credential opens is the phone's own business, and it writes that down,
/// so this reads it rather than guess.
fn protector(user: u32) -> Result<crate::user::Protector> {
    protector_at(Path::new(MOUNT), user)
}

pub(crate) fn protector_at(at: &Path, user: u32) -> Result<crate::user::Protector> {
    let dir = at.join("system_de").join(user.to_string()).join(BLOBS);
    let mut ids = Vec::new();
    for entry in std::fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry.with_context(|| format!("read {}", dir.display()))?.path();
        if path.extension().is_some_and(|e| e == "spblob")
            && let Some(id) = path.file_stem().and_then(|s| s.to_str())
        {
            ids.push(id.to_string());
        }
    }
    let id = match crate::locksettings::current_protector(&at.join("system/locksettings.db"), user)? {
        Some(recorded) => {
            anyhow::ensure!(
                ids.contains(&recorded),
                "the phone keeps user {user}'s secret behind the blob {recorded}, which is not among the {} in {}",
                ids.len(),
                dir.display()
            );
            recorded
        }
        // Where the phone records none, only a blob that is alone is
        // beyond doubt the user's.
        None => match &ids[..] {
            [only] => only.clone(),
            _ => anyhow::bail!(
                "{} holds {} of the user's blobs, and the phone records none of them as the one the user's own credential opens",
                dir.display(),
                ids.len()
            ),
        },
    };
    // Older Android versions can record an explicit NONE with password data.
    let recorded = dir.join(format!("{id}.pwd"));
    let lock = match recorded.try_exists()? {
        true => Some(crate::user::Lock::of(
            &std::fs::read(&recorded).with_context(|| format!("read {}", recorded.display()))?,
        )?),
        false => None,
    };
    // A phone with a weaver records the slot it keeps for the blob; any
    // other keeps the bytes the blob is bound to beside it.
    let slot = dir.join(format!("{id}.weaver"));
    let bound = match slot.exists() {
        true => Bound::Weaver(crate::user::weaver_slot(&std::fs::read(&slot).with_context(|| format!("read {}", slot.display()))?)?),
        false => Bound::Secdiscardable(
            std::fs::read(dir.join(format!("{id}.secdis"))).with_context(|| format!("read what the blob in {} is bound to", dir.display()))?,
        ),
    };
    Ok(crate::user::Protector {
        blob: std::fs::read(dir.join(format!("{id}.spblob"))).with_context(|| format!("read the blob in {}", dir.display()))?,
        bound,
        id,
        lock,
    })
}

/// Which of the secure world's slots a user's enrolments sit in. What the
/// user types is enrolled a hundred thousand above their own number,
/// keeping it apart from the enrolments made before phones kept
/// credentials this way; the secret behind it is enrolled under the
/// number itself.
pub(crate) const TYPED_SLOT: u32 = 100_000;

/// What the phone calls the enrolment of a user's own secret, among the
/// blobs it keeps for that user.
const BLOBS: &str = "spblob";
const SECRET_HANDLE: &str = "0000000000000000.handle";

/// Where a user's blobs are.
fn blobs(user: u32) -> PathBuf {
    Path::new(PROTECTORS).join(user.to_string()).join(BLOBS)
}

/// Where a phone keeps the credential it made up itself for a user whose
/// screen lock is the owner's. The file holds a nonce and then the
/// credential, encrypted under a key the owner's own secret guards.
const MADE_UP: &str = "/data/system/users";
const MADE_UP_FILE: &str = "gatekeeper.profile.key";

/// The name the key service keeps that key under, the user's number after
/// it.
const MADE_UP_KEY: &str = "profile_key_name_decrypt_";

/// HyperOS keeps the file beside the blob of the user's protector instead,
/// named after the protector with this ending, and puts the protector's
/// name after the user's number in the key's name too.
const MADE_UP_BESIDE_BLOB: &str = "profile_pwd";

/// The file holding the credential the phone made up for `user`, whose
/// protector is `id`, and the name of the key it is encrypted under: where
/// Android keeps them, or where HyperOS does. `None` where it made none up.
fn made_up_record(user: u32, id: &str) -> Option<(PathBuf, String)> {
    let android = Path::new(MADE_UP).join(user.to_string()).join(MADE_UP_FILE);
    if android.is_file() {
        return Some((android, format!("{MADE_UP_KEY}{user}")));
    }
    let hyperos = blobs(user).join(format!("{id}.{MADE_UP_BESIDE_BLOB}"));
    hyperos.is_file().then(|| (hyperos, format!("{MADE_UP_KEY}{user}.{id}")))
}

/// The credential a phone made up for `user`, whose protector is `id`,
/// where it made one up. A phone does this for the users it keeps beside
/// the owner's own, such as the one that holds a second copy of an app:
/// nobody ever types their credential, so the phone writes one down for
/// itself and keeps it behind the owner's. `owner` is the note the owner's
/// credential gave.
fn made_up_credential(service: &KeyMint, user: u32, id: &str, owner: Option<&Token>) -> Result<Option<Vec<u8>>> {
    let Some((file, alias)) = made_up_record(user, id) else { return Ok(None) };
    let stored = std::fs::read(&file).with_context(|| format!("read {}", file.display()))?;
    if stored.len() < NONCE_BYTES + TAG_BYTES {
        anyhow::bail!("{} is {} bytes, too few to hold a credential", file.display(), stored.len());
    }
    let (nonce, body) = stored.split_at(NONCE_BYTES);
    let held = crate::keystore2::key_blob(Path::new(crate::keystore2::DATABASE), &alias)?;
    let credential = service.gcm_decrypt(&held, &[], nonce, body, owner).with_context(|| {
        format!("open the credential the phone made up for user {user}, which is kept behind the owner's own")
    })?;
    Ok(Some(credential))
}

/// How long the nonce and the check are on everything the key service
/// encrypts.
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;

/// Let in the key for a user's own files, and give the note the secure
/// world wrote for the secret behind their credential, which is what the
/// keys the phone keeps for them are guarded by. `credential` is what the
/// user would type at their screen lock; a user who has set none needs
/// none, and a user the phone made one up for needs `owner`, the note the
/// owner's own secret gave. The owner's files open, their shared storage
/// shows at /sdcard.
fn open_user_files(service: &KeyMint, user: u32, credential: Option<&[u8]>, owner: Option<&Token>, expected: Option<[u8; 32]>) -> Result<Note> {
    let protector = protector(user)?;
    anyhow::ensure!(expected.is_none_or(|expected| protector.fingerprint() == expected), "the screen lock changed; reopen Data before trying again");
    let (version, content) = crate::user::content(&protector.blob)?;
    anyhow::ensure!(content.len() >= NONCE_BYTES + TAG_BYTES, "the user's blob is too short to hold anything");
    let held = crate::keystore2::protector_key(&protector.key_alias())?;
    let stretched = match protector.credential_lock() {
        Some(lock) => {
            let typed = match made_up_credential(service, user, &protector.id, owner)? {
                Some(made_up) => made_up,
                None => credential
                    .with_context(|| format!("user {user} has set a screen lock, and their files do not open without it"))?
                    .to_vec(),
            };
            lock.stretched(&typed).context("stretch the credential")?
        }
        None => match &protector.lock {
            Some(record) => record.stretched(&[]).context("stretch the default credential")?,
            None => crate::user::stretched_without_credential(),
        },
    };
    let (secret, note) = match (&protector.bound, protector.credential_lock()) {
        // The weaver checks the credential itself, and gives back the value
        // the secret is bound to only for the right one. The key holding
        // the secret is then guarded by nothing else.
        (Bound::Weaver(slot), _) => {
            let binder = Binder::open()?;
            let weaver = Weaver::open(&binder)?;
            let key = crate::user::weaver_key(&stretched, weaver.config()?.key_bytes)?;
            let value = weaver.read(*slot, &key)?;
            (crate::user::weaver_protector_secret(&stretched, &value), None)
        }
        // The key holding this user's secret is guarded by the screen lock,
        // so the secure world has to be shown the credential itself before
        // it will use that key.
        (Bound::Secdiscardable(secdiscardable), Some(lock)) => {
            let note = service.verify_credential(
                TYPED_SLOT + user,
                &lock.enrolled,
                &crate::user::gatekeeper_password(&stretched),
            )?;
            (crate::user::protector_secret(&stretched, secdiscardable), Some(note))
        }
        (Bound::Secdiscardable(secdiscardable), None) => (crate::user::protector_secret(&stretched, secdiscardable), None),
    };
    let (nonce, body) = content.split_at(NONCE_BYTES);
    let inner = service
        .gcm_decrypt(&held, &[], nonce, body, note.as_ref())
        .context("open what the secure world holds the user's blob closed with")?;
    let synthetic_password = crate::user::open_inner(&secret, &inner)?;
    let file_secret = crate::user::file_secret(version, &synthetic_password);

    let mode = std::fs::read_to_string(FILE_MODE).with_context(|| format!("read {FILE_MODE}"))?;
    let wrapped = crate::fscrypt::hardware_wrapped(mode.trim());
    let dir = Path::new(USER_KEYS).join("ce").join(user.to_string()).join("current");
    let stored = StoredKey::load(&dir).with_context(|| format!("read the key in {}", dir.display()))?;
    let raw = stored.unwrap(Unwrap::<KeyMint>::Secret(&file_secret)).with_context(|| format!("unwrap the key in {}", dir.display()))?;
    let raw = match wrapped {
        true => service.ephemeral_storage_key(&raw).with_context(|| format!("make the key in {} usable now", dir.display()))?,
        false => raw,
    };
    crate::fscrypt::add_key(Path::new(MOUNT), &raw, wrapped)?;
    if user == OWNER {
        show_owner_storage()?;
    }
    secret_note(service, user, version, &synthetic_password)
}

/// What the secure world wrote for a user's own secret, which is what the
/// credentials the phone made up for other users are kept behind. A user
/// whose secret the secure world knows nothing about has none, and so has
/// one whose secure world would write none; the user's own files are open
/// either way, and only the users kept behind this one stay closed.
#[derive(Debug, Default)]
struct Note {
    token: Option<Token>,
    /// Why the secure world wrote none, where it was asked and would not.
    refused: Option<String>,
}

/// Have the secure world check the user's own secret, so the keys the
/// phone keeps for that user can be used.
fn secret_note(service: &KeyMint, user: u32, version: crate::user::PasswordVersion, synthetic_password: &[u8]) -> Result<Note> {
    let handle = blobs(user).join(SECRET_HANDLE);
    if !handle.is_file() {
        return Ok(Note::default());
    }
    let enrolled = std::fs::read(&handle).with_context(|| format!("read {}", handle.display()))?;
    let password = crate::user::secret_gatekeeper_password(version, synthetic_password);
    let asked = service.verify_credential(user, &enrolled, &password)
        .with_context(|| format!("have the secure world check the secret behind user {user}'s credential"));
    Ok(match asked {
        Ok(token) => Note { token: Some(token), refused: None },
        Err(e) => Note { token: None, refused: Some(format!("{e:#}")) },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_metadata_fallback_only_fills_a_missing_rom_entry() {
        let table = skyward_block::fstab::entries("\
/dev/block/by-name/metadata /metadata ext4 ro wait
/dev/block/bootdevice/by-name/metadata /metadata ext4 rw wait
/dev/block/by-name/metadata /metadata f2fs rw wait
/dev/block/by-name/userdata /data ext4 rw wait
");
        assert_eq!(metadata_entry(&[], Some(&table[0]), "ext4").unwrap(), &table[0]);
        assert_eq!(metadata_entry(&table[1..2], Some(&table[0]), "ext4").unwrap(), &table[1]);
        assert!(metadata_entry(&table[2..3], Some(&table[0]), "ext4").is_err());
        assert!(metadata_entry(&[], Some(&table[3]), "ext4").is_err());
        assert!(metadata_entry(&[], None, "ext4").is_err());
        let f2fs = skyward_block::fstab::entries("/dev/metadata /metadata f2fs ro wait");
        assert_eq!(metadata_entry(&f2fs, Some(&table[0]), "f2fs").unwrap(), &f2fs[0]);
    }

    #[test]
    fn data_mount_uses_the_detected_filesystem_without_guessing() {
        let entries = skyward_block::fstab::entries(concat!(
            "/dev/userdata /data ext4 rw check\n",
            "/dev/userdata /data f2fs rw check,formattable\n",
        ));
        let device = Path::new("/dev/userdata");
        assert_eq!(mount_entry(&entries, device, Some("f2fs")).unwrap(), &entries[1]);
        assert_eq!(mount_entry(&entries, device, Some("ext4")).unwrap(), &entries[0]);
        assert!(mount_entry(&entries, device, None).unwrap_err().to_string().contains("no recognized filesystem"));
        assert!(mount_entry(&entries, device, Some("erofs")).unwrap_err().to_string().contains("does not list"));
    }
}
