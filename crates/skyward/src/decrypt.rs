//! Opening the data partition and its users' own files on a thread of its
//! own, so the screen keeps up: the keys come from the secure world, and
//! what a user enters at their screen lock is checked slowly on purpose.

use anyhow::Result;
use crate::remembered::Credentials;
use skyward_binder::driver::Binder;
use skyward_crypto::data::{self, Closed, Opening};
use skyward_crypto::keymint::KeyMint;
use skyward_sys::worker::Worker;
use std::os::fd::RawFd;

pub enum Job {
    /// Open the partition as far as it opens with nothing a user knows.
    Open { allow_old_userdata: bool, raphael: bool, raphael_retrofit: bool, raphael_dual_layout: bool, read_remembered: bool },
    /// Open the own files of `user` with what they entered at their screen
    /// lock; `closed` are the users whose own files are still closed.
    Unlock { closed: Vec<Closed>, user: u32, credential: Vec<u8> },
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
                Job::Unlock { closed, user, credential } => {
                    Ended::Unlocked(unlock_data(&closed, user, &credential))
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

fn legacy_ice() -> Result<bool, String> {
    skyward_block::fstab::read(data::MOUNT)
        .map(|table| skyward_crypto::encryption::legacy_qti_ice(&table))
        .map_err(|err| format!("{err:#}"))
}

pub fn open_data(allow_old_userdata: bool, raphael_retrofit: bool, raphael_dual_layout: bool) -> Result<Opening, String> {
    if skyward_block::fstab::raphael_waiting_for_rom() {
        return data::open_waiting_for_raphael_rom(raphael_retrofit).map_err(|error| format!("{error:#}"));
    }
    if legacy_ice()? {
        if raphael_dual_layout && !raphael_retrofit
            && let Some(opening) = skyward_crypto::legacy_ice::open_uninitialized_userdata().map_err(|error| format!("{error:#}"))?
        {
            return Ok(opening);
        }
        let old_userdata = (|| -> Result<_> {
            if skyward_crypto::legacy_ice::has_userdata()? {
                return Ok(None);
            }
            if allow_old_userdata && let Some(target) = crate::raphael_keys::old_userdata_targets()? {
                return Ok(Some(target));
            }
            anyhow::bail!("userdata has no ext4 filesystem at its current partition start. Back up or migrate the old data before Android initializes the new partition");
        })().map_err(|err| format!("{err:#}"))?;
        return crate::raphael_keys::with_binder(|binder| skyward_crypto::legacy_ice::open_without_credential(binder, old_userdata));
    }
    let opening = with_data_keys(|keys| data::open_without_credential(keys, raphael_retrofit))?;
    if raphael_dual_layout && !raphael_retrofit && opening.closed.is_empty() {
        data::prepare_raphael_staging().map_err(|error| format!("{error:#}"))?;
    }
    Ok(opening)
}

pub fn unlock_data(closed: &[Closed], user: u32, credential: &[u8]) -> Result<Vec<Closed>, String> {
    if legacy_ice()? {
        return crate::raphael_keys::with_binder(|binder| skyward_crypto::legacy_ice::unlock(binder, closed, user, credential));
    }
    with_key_service(|service| data::unlock(service, closed, user, credential))
}
