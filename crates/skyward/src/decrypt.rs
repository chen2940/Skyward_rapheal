//! Opening the data partition and its users' own files on a thread of its
//! own, so the screen keeps up: the keys come from the secure world, and
//! what a user enters at their screen lock is checked slowly on purpose.

use anyhow::Result;
use crate::remembered::Credentials;
use skyward_binder::driver::Binder;
use skyward_crypto::data::{self, Closed, Opening};
use skyward_crypto::keymint::KeyMint;
use skyward_crypto::legacy_ice::{self, Layout as IceLayout};
use skyward_sys::worker::Worker;
use std::os::fd::RawFd;

pub enum Job {
    /// Open the partition as far as it opens with nothing a user knows.
    Open { allow_old_userdata: bool, raphael: bool, raphael_retrofit: bool, raphael_dual_layout: bool, read_remembered: bool },
    /// Open the own files of `user` with what they entered at their screen
    /// lock; `closed` are the users whose own files are still closed.
    Unlock { closed: Vec<Closed>, user: u32, credential: Vec<u8>, static_raphael: bool },
}

/// How a job ended: what it opened, or why it did not.
pub enum Ended {
    Opened(Result<Opening, String>, Option<Result<(Credentials, bool), String>>),
    Unlocked(Result<Vec<Closed>, String>),
}

/// A job done on a thread of its own, which the screen lets go once the
/// job has ended.
pub struct Decryptor {
    /// Tells how the job ended, once.
    worker: Worker<Ended>,
}

impl Decryptor {
    pub fn start(job: Job) -> Result<Decryptor> {
        let worker = Worker::start("decrypt", move |tell| {
            tell.tell(match job {
                Job::Open { allow_old_userdata, raphael, raphael_retrofit, raphael_dual_layout, read_remembered } => {
                    let opening = open_data(allow_old_userdata, raphael_retrofit, raphael_dual_layout);
                    let remembered = (read_remembered && opening.as_ref().is_ok_and(|opening| !opening.closed.is_empty()))
                        .then(|| crate::settings::read_credentials(raphael).map_err(|error| format!("{error:#}")));
                    Ended::Opened(opening, remembered)
                }
                Job::Unlock { closed, user, credential, static_raphael } => {
                    Ended::Unlocked(unlock_data(&closed, user, &credential, static_raphael))
                }
            });
        })?;
        Ok(Decryptor { worker })
    }

    /// Readable once the job has ended.
    pub fn fd(&self) -> RawFd {
        self.worker.fd()
    }

    /// How the job ended, once it has.
    pub fn ended(&self) -> Option<Ended> {
        self.worker.events().pop()
    }
}

/// Do `work` with the phone's key service, reached afresh for it, and say
/// why it failed in words for the page.
pub fn with_key_service<T>(work: impl FnOnce(&KeyMint) -> Result<T>) -> Result<T, String> {
    if let Some(sdk) = crate::raphael_keys::modern_key_sdk()? {
        return crate::raphael_keys::with_modern_keys(sdk, work);
    }
    let done = (|| {
        let binder = Binder::open()?;
        let service = KeyMint::open(&binder)?;
        work(&service)
    })();
    done.map_err(|e| format!("{e:#}"))
}

/// Do `work` with what reaching the data partition takes: the phone's key
/// service, reached afresh for it, where the phone's own table has the
/// partition encrypted, and nothing where it has not, so that a partition
/// kept as the plain filesystem it is opens on a phone whose key service
/// does not start. Says why it failed in words for the page.
pub fn with_data_keys<T>(work: impl FnOnce(Option<&KeyMint>) -> Result<T>) -> Result<T, String> {
    if data::keyed().map_err(|error| format!("{error:#}"))? {
        return with_key_service(|service| work(Some(service)));
    }
    work(None).map_err(|error| format!("{error:#}"))
}

fn legacy_ice_layout(static_raphael: bool) -> Result<Option<IceLayout>, String> {
    skyward_block::fstab::read(data::MOUNT)
        .map(|table| {
            use skyward_crypto::encryption;
            if encryption::legacy_qti_ice(&table) {
                Some(IceLayout::Stock)
            } else if static_raphael && encryption::raphael_optional_ice(&table) {
                Some(IceLayout::RaphaelOptional)
            } else {
                None
            }
        })
        .map_err(|err| format!("{err:#}"))
}

fn metadata_fallback(raphael: bool) -> Result<Option<skyward_block::fstab::Entry>> {
    if !raphael {
        return Ok(None);
    }
    use skyward_crypto::encryption;
    let entries = skyward_block::fstab::read(data::MOUNT)?;
    let Some((entry, _)) = encryption::whole(&entries)? else { return Ok(None) };
    if !encryption::key_dir(entry)?.starts_with("/metadata") {
        return Ok(None);
    }
    // Resolve the Recovery fallback only on a verified physical partition.
    Ok(crate::retrofit::physical_entries("metadata")?.into_iter().find(|entry| entry.filesystem == "ext4"))
}

pub fn reach_unmounted(raphael: bool) -> Result<data::Reached, String> {
    if raphael && let Some(layout) = legacy_ice_layout(true)? {
        return legacy_ice::reach_unmounted_ext4(layout).map_err(|error| format!("{error:#}"));
    }
    let metadata = metadata_fallback(raphael).map_err(|error| format!("Raphael metadata: {error:#}"))?;
    with_data_keys(|keys| data::reach_unmounted_with_metadata_fallback(keys, metadata.as_ref()))
}

pub fn open_data_with_keys(retrofit: bool, static_raphael: bool) -> Result<Opening, String> {
    let metadata = metadata_fallback(static_raphael && !retrofit).map_err(|error| format!("Raphael metadata: {error:#}"))?;
    with_data_keys(|keys| data::open_with_metadata_fallback(keys, retrofit, metadata.as_ref(), static_raphael || retrofit))
}

pub fn open_data(allow_old_userdata: bool, raphael_retrofit: bool, raphael_dual_layout: bool) -> Result<Opening, String> {
    if skyward_block::fstab::raphael_waiting_for_rom() {
        return data::open_waiting_for_raphael_rom(raphael_retrofit).map_err(|error| format!("{error:#}"));
    }
    let static_raphael = raphael_dual_layout && !raphael_retrofit;
    if let Some(layout) = legacy_ice_layout(static_raphael)? {
        if static_raphael
            && let Some(opening) = legacy_ice::open_keyless_userdata(layout).map_err(|error| format!("Legacy ICE userdata preflight: {error:#}"))?
        {
            return Ok(opening);
        }
        let old_userdata = (|| -> Result<_> {
            if legacy_ice::has_userdata(layout)? {
                return Ok(None);
            }
            if layout == IceLayout::Stock && allow_old_userdata && let Some(target) = crate::raphael_keys::old_userdata_targets()? {
                return Ok(Some(target));
            }
            if layout == IceLayout::RaphaelOptional {
                anyhow::bail!("crDroid-style optional ICE userdata has no supported filesystem at the current partition start; Data was left closed");
            }
            anyhow::bail!("userdata has no ext4 or F2FS filesystem at its current partition start. Back up or migrate the old data before Android initializes the new partition");
        })().map_err(|err| format!("{err:#}"))?;
        return crate::raphael_keys::with_binder(|binder| legacy_ice::open_without_credential(binder, old_userdata, layout));
    }
    let opening = open_data_with_keys(raphael_retrofit, raphael_dual_layout)?;
    if raphael_dual_layout && !raphael_retrofit && opening.closed.is_empty() {
        data::prepare_raphael_staging().map_err(|error| format!("{error:#}"))?;
    }
    Ok(opening)
}

pub fn unlock_data(closed: &[Closed], user: u32, credential: &[u8], static_raphael: bool) -> Result<Vec<Closed>, String> {
    if let Some(layout) = legacy_ice_layout(static_raphael)? {
        return crate::raphael_keys::with_binder(|binder| legacy_ice::unlock(binder, closed, user, credential, layout));
    }
    with_key_service(|service| data::unlock(service, closed, user, credential))
}
