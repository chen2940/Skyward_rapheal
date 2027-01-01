//! Installs script ZIPs and partition images on Raphael.

pub mod adb;
pub mod asked;
pub mod blockmap;
pub mod commands;
pub mod fuse;
pub mod image;
pub mod package;
pub mod script;
pub mod signature;
pub mod upgrade;
pub mod wipe;

#[cfg(target_os = "android")]
mod ffs;
#[cfg(target_os = "android")]
mod run;
#[cfg(target_os = "android")]
pub mod isolated;
#[cfg(any(target_os = "android", test))]
mod isolated_mounts;
#[cfg(any(target_os = "android", all(test, target_os = "linux")))]
mod script_stage;

pub use image::{Filesystem, ImageKind, Place, Ramdisk, Target};
#[cfg(target_os = "android")]
pub use run::{Detach, Installer};
use skyward_info::{Battery, Charge};

/// The least charge to install on, without and with a charger, as
/// Android's recovery asks.
const BATTERY_ALONE: u8 = 20;
const BATTERY_CHARGING: u8 = 15;

/// The least charge to install on, with a charger in or not.
pub fn least_charge(charging: bool) -> u8 {
    if charging {
        BATTERY_CHARGING
    } else {
        BATTERY_ALONE
    }
}

/// Why `battery` holds too little charge to install on, if it does. A
/// charger is in while the battery charges, is full, or is held from
/// charging.
pub fn battery_refusal(battery: &Battery) -> Option<Refusal> {
    let charging = matches!(battery.charge, Charge::Charging | Charge::Full | Charge::NotCharging);
    (battery.level < least_charge(charging)).then_some(Refusal::Battery { level: battery.level, charging })
}

/// Where the installer keeps what the install script it last ran showed
/// and asked for, with what it and the programs it ran wrote, in the
/// recovery service's own folder.
pub const SCRIPT_LOG: &str = "/skyward/run/install-script.log";

/// The read-only logical system that can stand in for the backing device
/// in the private mount namespace of a Magisk installer.
pub struct RaphaelSystem {
    pub logical: std::path::PathBuf,
    pub backing: std::path::PathBuf,
}

/// One validated ROM filesystem available to a script through fstab.
pub struct RaphaelInstallMount {
    pub point: &'static str,
    pub device: std::path::PathBuf,
    pub filesystem: String,
}

/// Filesystems the updater may mount. Held until the updater has exited.
#[derive(Default)]
pub struct RaphaelInstallMounts {
    pub entries: Vec<RaphaelInstallMount>,
    mappings: Vec<(String, (u32, u32))>,
}

impl RaphaelInstallMounts {
    /// Own a temporary read-only device-mapper node for this install.
    pub fn map_read_only(&mut self, name: String, targets: &[skyward_block::dm::Target]) -> anyhow::Result<std::path::PathBuf> {
        let node = skyward_block::dm::create(&name, targets, true)?;
        // Push only nodes this install created. A later failure drops them too.
        let number = match skyward_block::dm::status(&name) {
            Ok(Some(number)) => number,
            Ok(None) => anyhow::bail!("temporary install mapping {name} disappeared"),
            Err(error) => {
                if let Err(cleanup) = skyward_block::dm::remove(&name) {
                    return Err(error.context(format!("could not remove {name}: {cleanup:#}")));
                }
                return Err(error);
            }
        };
        self.mappings.push((name, number));
        anyhow::ensure!(skyward_block::devnum(&node)? == number, "temporary install mapping node has the wrong device number");
        Ok(node)
    }
}

impl Drop for RaphaelInstallMounts {
    fn drop(&mut self) {
        for (name, number) in self.mappings.iter().rev() {
            let result = skyward_block::dm::status(name).and_then(|found| {
                if found == Some(*number) { skyward_block::dm::remove(name) } else { Ok(()) }
            });
            if let Err(error) = result {
                let _ = skyward_sys::kmsg(&format!("install: could not remove temporary mapping {name}: {error:#}"));
            }
        }
    }
}

/// What the screen asks of an install besides the package.
#[derive(Clone, Default)]
pub struct Options {
    /// Verify the whole-file signature of Android OTA and script ZIPs.
    pub check_signature: bool,
    /// Verify transferred package blocks (SHA-256) and read back flashed images.
    /// Off by default for faster local/OTG/sideload flashing; toggle before starting.
    pub verify_install: bool,
    /// Skip the minimum battery level check when installing packages or images.
    pub allow_low_battery: bool,
    /// Use the original Raphael Recovery trust store rather than the base ramdisk's.
    pub raphael_ota_keys: bool,
    /// Prepare the read-only system alias for Magisk on Raphael retrofit.
    /// Presence of this callback also enables retrofit package and image handling.
    pub prepare_raphael_system: Option<fn() -> anyhow::Result<RaphaelSystem>>,
    /// Read-only on-demand mount entries for scripts in the active layout.
    pub raphael_install_mounts: Option<fn() -> anyhow::Result<RaphaelInstallMounts>>,
    pub check_raphael_legacy_ota: Option<fn(&RaphaelLegacyPool) -> anyhow::Result<()>>,
    pub prepare_raphael_legacy_ota: Option<fn(&RaphaelLegacyPool) -> anyhow::Result<()>>,
    pub prepare_raphael_cust_pool: Option<fn(&skyward_lp::Metadata) -> anyhow::Result<()>>,
    pub check_raphael_static: Option<fn() -> anyhow::Result<[u64; 2]>>,
    pub prepare_raphael_static: Option<fn() -> anyhow::Result<()>>,
    pub release_raphael_static_script_mounts: Option<fn(Option<&std::path::Path>) -> anyhow::Result<()>>,
    pub prepare_external_raphael_script: Option<fn() -> anyhow::Result<()>>,
    pub prepare_raphael_gpt: Option<fn(bool) -> anyhow::Result<CheckGpt>>,
    pub check_raphael_script: Option<fn(bool) -> anyhow::Result<()>>,
    pub prepare_raphael_physical: Option<fn(&str, (u32, u32), Option<&std::path::Path>) -> anyhow::Result<()>>,
    pub before_raphael_write: Option<std::sync::Arc<dyn Fn() -> anyhow::Result<Box<dyn Send>> + Send + Sync>>,
}

pub type CheckGpt = Box<dyn FnOnce() -> anyhow::Result<bool>>;

pub struct RaphaelLegacyPool {
    pub group: String,
    pub limit: u64,
    pub partitions: Vec<(String, u64)>,
    pub cust_bytes: Option<u64>,
}

/// What the installer tells the screen, in the order it happens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// USB is ready for `adb sideload`.
    Waiting,
    /// A package of this many bytes is being looked at: one the computer
    /// started sending, or a file on the phone.
    Checking { size: u64 },
    /// A partition image, held until [`Command::Flash`] says where it goes:
    /// the bytes it takes in a partition, and the partitions of this phone
    /// it can go to, the likeliest first.
    Image { kind: ImageKind, size: u64, partitions: Vec<Target>, suggestion: Option<usize> },
    /// A zip that installs itself by running the script inside it, held
    /// until [`Command::Install`]: a script may write over any partition,
    /// so it always waits.
    Script { dynamic: bool, cust_pool: bool },
    GptWriting,
    /// The install script has started.
    Running,
    /// A line the install script shows.
    Print(String),
    Progress(Stage),
    /// In rescue, the computer asked for all user data to be erased: the
    /// screen erases it and says how that went with [`Command::Wiped`].
    Wipe,
    /// In rescue, the computer asked for the phone to leave for `target`:
    /// empty for the system, or `bootloader`, `fastboot`, `recovery` or
    /// `rescue`. The installer finishes after it.
    Reboot(String),
    /// In rescue, what the computer asked for last ended this way; the
    /// computer may ask for more.
    Done(Outcome),
    Finished(Outcome),
}

/// How far the work is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    /// It reads back what it wrote, one partition after another.
    Verifying { index: usize, count: usize, partition: String },
    /// The logical partition an image goes to is made as large as the
    /// image, in super's own record of its partitions.
    Resizing,
    /// An image is written and read back: bytes so far, of all.
    Flashing { done: u64, total: u64 },
    /// The install script runs, as far as it says it is, in thousandths.
    Script { thousandths: u16 },
    /// The zip's signature is checked: bytes read so far of what it is a
    /// signature of, and of all of that.
    Signature { done: u64, total: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The image is in the partition of these slots; of none, where the
    /// phone has the partition once.
    Flashed { partition: String },
    /// The install script ran to its end; `wipe_cache` when it asked for
    /// the cache partition to be erased after.
    Ran { wipe_cache: bool },
    /// Stopped before anything was written.
    Cancelled,
    /// Not installed, for this reason; nothing was written.
    Refused(Refusal),
    Failed(Failure),
}

/// Why a package is not installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// A file this recovery cannot install.
    Unknown,
    /// A partition image, where the system asked for a package that
    /// installs itself.
    Image,
    /// A package in misc that does not say it erases the phone for good;
    /// the type it names.
    NotBrick(String),
    /// A package that erases the phone for good and names no phone, where
    /// the system is signed with the keys its maker keeps.
    NoSerial,
    /// The phone came to the recovery after its kernel stopped: an install
    /// the system asked for before that is not started, as Android's own
    /// recovery does not start one.
    Panicked,
    /// Made for other devices: the ones it names.
    OtherDevice(String),
    /// Made for particular phones, not this one.
    OtherSerial,
    /// An image that fits no partition this phone has.
    NoPartition,
    /// Too little charge to install safely: the level, and whether a
    /// charger is in.
    Battery { level: u8, charging: bool },
    /// The computer's adb is too old to send a package a block at a time.
    OldHost,
    /// An install ZIP that has no signature of the whole of
    /// it, where the screen asked for one.
    Unsigned,
    /// An install ZIP whose signature was made with none of
    /// the phone's update keys, or not of the zip as it is, where the
    /// screen asked for one made with them.
    Unverified,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The install script ended with this status, or 128 and the signal
    /// that ended it, as a shell tells it.
    Script(i32),
    /// The computer stopped sending: the cable came out or `adb sideload`
    /// was stopped.
    Disconnected,
    /// Reading the file on the phone failed, for this reason: the USB
    /// drive came out, or the storage failed.
    Unreadable(String),
    /// The package changed where it is while it was being read: on the
    /// computer as it was sent, or the file on the phone.
    Changed,
    /// Anything else: the error and its causes.
    Error(String),
}

/// What the screen tells the installer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Write the image held in [`Event::Image`] to `partition`, one of
    /// those it offered: in these slots where the phone has it in each, in
    /// the slot it runs from where it is a logical one, and in no slot
    /// where it has it once.
    Flash { partition: String },
    /// Install the update held in [`Event::Ready`], or run the script held
    /// in [`Event::Script`].
    Install,
    /// The user data the computer asked to be erased in [`Event::Wipe`]
    /// was erased, or was not.
    Wiped(bool),
    /// Stop without installing anything.
    Cancel,
}
