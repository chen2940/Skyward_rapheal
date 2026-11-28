//! Stock Keymaster 4.0 and Gatekeeper in a private mount namespace.

use anyhow::{ensure, Context, Result};
use skyward_binder::driver::Binder;
use skyward_crypto::{gatekeeper::Gatekeeper, keymaster::Keymaster};
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static HELPER: AtomicU32 = AtomicU32::new(0);
const LOG: &str = "/skyward/run/raphael-keys.log";
const BY_NAME: &str = "/dev/block/bootdevice/by-name";
const VENDOR: &str = "/dev/block/bootdevice/by-name/vendor";
const MIB: u64 = 1024 * 1024;
const OLD_VENDOR_BYTES: u64 = 1536 * MIB;
const OLD_SYSTEM_BYTES: u64 = 3584 * MIB;
const SECTOR: u64 = 512;

/// sysfs uses 512-byte sectors even when the disk's GPT uses 4096-byte LBAs.
pub fn is_expanded_layout() -> Result<bool> {
    for (label, device, offset) in [
        ("system", "sda31", 1984 * MIB),
        ("userdata", "sda32", (1984 + 6144) * MIB),
        ("vendor", "sde53", 960 * MIB),
    ] {
        let partition = Path::new(BY_NAME).join(label);
        if !partition.exists() || fs::canonicalize(partition)? != Path::new("/dev/block").join(device) {
            return Ok(false);
        }
        let start: u64 = fs::read_to_string(format!("/sys/class/block/{device}/start"))?.trim().parse()?;
        if start != offset / SECTOR {
            return Ok(false);
        }
    }
    Ok(skyward_block::size_bytes(Path::new(BY_NAME).join("system"))? == 6144 * MIB
        && skyward_block::size_bytes(VENDOR)? == OLD_VENDOR_BYTES + OLD_SYSTEM_BYTES)
}

/// Map the old ext4 span for backup only. dm-linear keeps the original UFS
/// inline-encryption path, while a loop device cannot read those file contents.
pub fn old_userdata_targets() -> Result<Option<[skyward_block::dm::Target; 2]>> {
    if !is_expanded_layout()? {
        return Ok(None);
    }
    use skyward_block::dm::Target;
    let head = Path::new(BY_NAME).join("system");
    let tail = Path::new(BY_NAME).join("userdata");
    let head_bytes = skyward_block::size_bytes(&head)?;
    let tail_bytes = skyward_block::size_bytes(&tail)?;
    let length = head_bytes.checked_add(tail_bytes).context("old userdata length overflow")?;
    if skyward_block::probe::ext4_size(&head, 0)? != Some(length) {
        return Ok(None);
    }
    // Taking a claim on the entire disk prevents mounting unrelated partitions,
    // such as the WLAN calibration partition. Claim only the two extents used.
    Ok(Some([
        Target::Linear { sectors: head_bytes / SECTOR, device: skyward_block::devnum(head)?, offset: 0 },
        Target::Linear { sectors: tail_bytes / SECTOR, device: skyward_block::devnum(tail)?, offset: 0 },
    ]))
}

pub const OLD_SYSTEM_VENDOR: &str = VENDOR;
pub const OLD_SYSTEM_OFFSET: u64 = OLD_VENDOR_BYTES;
pub const OLD_SYSTEM_LENGTH: u64 = OLD_SYSTEM_BYTES;

pub fn resized_system_available() -> Result<bool> {
    if !is_expanded_layout()? {
        return Ok(false);
    }
    let vendor = Path::new(VENDOR);
    // The fallback must lie outside the filesystem currently mounted as
    // vendor, and must have an ext4 superblock that fits the old system slice.
    use skyward_block::probe::ext4_size;
    Ok(ext4_size(vendor, 0)?.is_some_and(|bytes| bytes <= OLD_VENDOR_BYTES)
        && ext4_size(vendor, OLD_VENDOR_BYTES)?.is_some_and(|bytes| bytes <= OLD_SYSTEM_BYTES))
}

pub fn old_system_args(command: &mut Command) -> Result<()> {
    if resized_system_available()? {
        command.arg(VENDOR).arg(OLD_VENDOR_BYTES.to_string()).arg(OLD_SYSTEM_BYTES.to_string());
    }
    Ok(())
}

/// Run the stock helpers in a separate, recursively private mount namespace.
/// The device's toybox turns `-o rprivate` into a recursive slave mount.
/// This function runs after fork and before exec, so only use raw syscalls.
pub fn private_mounts() -> std::io::Result<()> {
    unsafe {
        if libc::unshare(libc::CLONE_NEWNS) < 0 || libc::mount(
            std::ptr::null(), c"/".as_ptr(), std::ptr::null(),
            libc::MS_REC | libc::MS_PRIVATE, std::ptr::null(),
        ) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

pub struct Services(Child);

impl Services {
    pub fn start() -> Result<Self> {
        let log = fs::File::create(LOG).context("open the Raphael Keymaster log")?;
        let mut command = Command::new("/system/bin/sh");
        command.args(["-c", include_str!("raphael_keys.sh"), "raphael-keys"])
            .process_group(0).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log.try_clone()?);
        if let Err(error) = old_system_args(&mut command) {
            use std::io::Write;
            let _ = writeln!(&log, "Raphael expanded layout probe failed: {error:#}");
        }
        let parent = std::process::id() as libc::pid_t;
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) < 0 || libc::getppid() != parent {
                    return Err(std::io::Error::other("could not bind Keymaster services to recovery"));
                }
                private_mounts()
            });
        }
        let child = command.spawn().context("start the stock Raphael Keymaster services")?;
        HELPER.store(child.id(), Ordering::Release);
        Ok(Self(child))
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        HELPER.store(0, Ordering::Release);
        let pid = self.0.id() as libc::pid_t;
        if matches!(self.0.try_wait(), Ok(None)) {
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let deadline = Instant::now() + Duration::from_secs(3);
            while matches!(self.0.try_wait(), Ok(None)) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(50));
            }
            if matches!(self.0.try_wait(), Ok(None)) {
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
        }
        let _ = self.0.wait();
    }
}

pub fn with_binder<T>(work: impl FnOnce(&Binder) -> Result<T>) -> Result<T, String> {
    (|| {
        let pid = HELPER.load(Ordering::Acquire);
        ensure!(pid != 0, "the Raphael Keymaster services were not started");
        let root = format!("/proc/{pid}/root");
        let device = Path::new(&root).join("dev/skyward-keybinder/hwbinder");
        let deadline = Instant::now() + Duration::from_secs(13);
        let binder = loop {
            match Binder::open_device(&device).and_then(|binder| {
                Keymaster::open(&binder)?;
                Gatekeeper::open_hardware(&binder)?;
                Ok(binder)
            }) {
                Ok(binder) => break binder,
                Err(error) if Instant::now() >= deadline || !Path::new(&root).exists() => {
                    return Err(error).with_context(|| format!("Raphael Keymaster or Gatekeeper unavailable, see {LOG}"));
                }
                Err(_) => thread::sleep(Duration::from_millis(200)),
            }
        };
        work(&binder)
    })().map_err(|err| format!("{err:#}"))
}
