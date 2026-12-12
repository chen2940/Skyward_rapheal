//! Stock Keymaster 4.0 and Gatekeeper in a private mount namespace.

use anyhow::{ensure, Context, Result};
use skyward_binder::driver::Binder;
use skyward_crypto::{gatekeeper::Gatekeeper, keymaster::Keymaster};
use skyward_crypto::keymint::KeyMint;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

static HELPER: Mutex<Option<Child>> = Mutex::new(None);
// Teardown must drain even a queued prewarm before releasing its mounts.
static PREWARM: Mutex<Option<thread::JoinHandle<()>>> = Mutex::new(None);
const STOP_TIMEOUT: Duration = Duration::from_secs(3);
const LOG: &str = "/skyward/run/raphael-keys.log";
const BY_NAME: &str = "/dev/block/bootdevice/by-name";
const VENDOR: &str = skyward_block::loopdev::RAPHAEL_OLD_VENDOR;
const MIB: u64 = 1024 * 1024;
const OLD_VENDOR_BYTES: u64 = skyward_block::loopdev::RAPHAEL_OLD_SYSTEM_OFFSET;
const OLD_SYSTEM_BYTES: u64 = skyward_block::loopdev::RAPHAEL_OLD_SYSTEM_LENGTH;
const SECTOR: u64 = 512;

/// sysfs uses 512-byte sectors even when the disk's GPT uses 4096-byte LBAs.
pub fn is_expanded_layout() -> Result<bool> {
    let cust = Path::new(BY_NAME).join("cust");
    if !cust.exists() || fs::canonicalize(&cust)? != Path::new("/dev/block/sda30") {
        return Ok(false);
    }
    let cust_start: u64 = fs::read_to_string("/sys/class/block/sda30/start")?.trim().parse()?;
    let cust_size = skyward_block::size_bytes(&cust)?;
    if cust_start != 960 * MIB / SECTOR || ![1024 * MIB, 8192 * MIB].contains(&cust_size) {
        return Ok(false);
    }
    let system_start = 960 * MIB + cust_size;
    for (label, device, offset) in [
        ("system", "sda31", system_start),
        ("userdata", "sda32", system_start + 6144 * MIB),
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
    if !is_expanded_layout()? || skyward_block::size_bytes(Path::new(BY_NAME).join("cust"))? != 1024 * MIB {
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

pub struct Services;

fn modern_profile() -> Result<Option<(u32, &'static str)>> {
    use crate::raphael_key_profile::{self as profile, KM40, KM41};
    if skyward_sys::prop("ro.product.device").as_deref() != Some("raphael") {
        return Ok(None);
    }
    let has_40 = Path::new(KM40).is_file();
    let has_41 = Path::new(KM41).is_file();
    if !has_40 && !has_41 { return Ok(None); }
    let table = skyward_block::fstab::read("/data")?;
    if !profile::encrypted_data(&table) {
        return Ok(None);
    }
    let system = fs::read_to_string("/system_root/system/build.prop");
    // Keep the previous wrapped-key path and its diagnostic if System is missing.
    let previous = has_41 && profile::previous_wrapped_profile(has_40, &table);
    let sdk = match system {
        Ok(props) => profile::android_sdk(&props),
        Err(err) if previous => return Err(err).context("read the ROM's SDK from /system_root/system/build.prop"),
        Err(_) => None,
    };
    if previous && sdk.is_none() {
        anyhow::bail!("the installed ROM does not declare a valid Android SDK");
    }
    let Some(sdk) = sdk.filter(|&sdk| sdk >= 31 || previous) else { return Ok(None) };
    let (mut declares_40, mut declares_41) = (false, false);
    if has_40 && has_41 {
        for path in ["/vendor/etc/init", "/odm/etc/init"] {
            for entry in fs::read_dir(path).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "rc") && path.is_file()
                    && let Ok(init) = fs::read_to_string(path)
                {
                    for hal in profile::declared_hal(&init) {
                        declares_40 |= hal == KM40;
                        declares_41 |= hal == KM41;
                    }
                }
            }
        }
    }
    Ok(profile::select_hal(has_40, has_41, declares_40, declares_41).map(|hal| (sdk, hal)))
}

impl Services {
    pub fn for_device(cfg: &skyward_config::DeviceConfig) -> Option<Self> {
        (cfg.device.codename == "raphael" && (cfg.raphael_retrofit || crate::standalone::enabled(cfg))).then_some(Self)
    }

    pub fn prewarm(modern_only: bool) -> Result<()> {
        let mut pending = PREWARM.lock().map_err(|_| anyhow::anyhow!("Raphael Keymaster prewarm lock was poisoned"))?;
        if pending.as_ref().is_some_and(|thread| !thread.is_finished()) {
            return Ok(());
        }
        *pending = Some(thread::Builder::new().name("raphael-keywarm".into()).spawn(move || {
            let start = || -> Result<()> {
                if !modern_only || modern_profile()?.is_some() {
                    let _ = skyward_sys::kmsg("Raphael Keymaster prewarm starting");
                    Self::ensure_started()?;
                }
                Ok(())
            };
            if let Err(error) = start() {
                let _ = skyward_sys::kmsg(&format!("Raphael Keymaster prewarm unavailable; decryption can retry: {error:#}"));
            }
        }).context("start Raphael Keymaster prewarm thread")?);
        Ok(())
    }

    pub fn ensure_started() -> Result<()> {
        let mut helper = HELPER.lock().map_err(|_| anyhow::anyhow!("Raphael Keymaster service lock was poisoned"))?;
        if let Some(child) = helper.as_mut() {
            if !leader_exited(child.id() as libc::pid_t)? {
                return Ok(());
            }
            stop_child(child).context("clean up the exited stock Raphael Keymaster services")?;
            *helper = None;
        }
        let log = fs::File::create(LOG).context("open the Raphael Keymaster log")?;
        let mut command = Command::new("/system/bin/sh");
        command.args(["-c", include_str!("raphael_keys.sh"), "raphael-keys"])
            .process_group(0).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log.try_clone()?);
        let parent = std::process::id() as libc::pid_t;
        command.arg("--parent").arg(parent.to_string());
        if let Some((_, hal)) = modern_profile()? {
            stop_recovery_hal()?;
            stop_init_service("keystore2")?;
            command.arg("--modern").arg(hal);
        } else if let Err(error) = old_system_args(&mut command) {
            use std::io::Write;
            let _ = writeln!(&log, "Raphael expanded layout probe failed: {error:#}");
        }
        unsafe {
            command.pre_exec(move || {
                if libc::getppid() != parent {
                    return Err(std::io::Error::other("could not bind Keymaster services to recovery"));
                }
                private_mounts()
            });
        }
        *helper = Some(command.spawn().context("start the stock Raphael Keymaster services")?);
        Ok(())
    }

    pub fn stop() -> Result<()> {
        let mut pending = PREWARM.lock().map_err(|_| anyhow::anyhow!("Raphael Keymaster prewarm lock was poisoned"))?;
        if let Some(thread) = pending.take() && thread.join().is_err() {
            let _ = skyward_sys::kmsg("Raphael Keymaster prewarm thread panicked");
        }
        let mut helper = HELPER.lock().map_err(|_| anyhow::anyhow!("Raphael Keymaster service lock was poisoned"))?;
        if let Some(child) = helper.as_mut() {
            stop_child(child).context("stop the stock Raphael Keymaster services")?;
            *helper = None;
        }
        Ok(())
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        let _ = Self::stop();
    }
}

fn signal(pid: libc::pid_t, value: libc::c_int) -> std::io::Result<bool> {
    if unsafe { libc::kill(pid, value) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) { Ok(false) } else { Err(error) }
}

fn leader_exited(pid: libc::pid_t) -> std::io::Result<bool> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    loop {
        if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) } == 0 {
            return Ok(unsafe { info.si_pid() } == pid);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn stop_child(child: &mut Child) -> Result<()> {
    let pid = child.id() as libc::pid_t;
    signal(-pid, libc::SIGTERM)?;
    let deadline = Instant::now() + STOP_TIMEOUT;
    while !leader_exited(pid)? && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    signal(-pid, libc::SIGKILL)?;
    child.wait()?;
    let deadline = Instant::now() + STOP_TIMEOUT;
    while signal(-pid, 0)? {
        ensure!(Instant::now() < deadline, "Raphael Keymaster process group {pid} has not exited");
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

pub fn stop_recovery_hal() -> Result<()> {
    for service in ["gatekeeper-1-0-qti", "keymaster-4-1-qti", "qseecomd"] {
        stop_init_service(service)?;
    }
    Ok(())
}

pub fn release_vendor_holders() -> Result<()> {
    stop_recovery_hal().context("release Raphael vendor libraries held by decryption services")?;
    for service in ["health-hal-2-1", "vendor.qti.vibrator"] {
        stop_init_service(service)?;
    }
    Ok(())
}

fn stop_init_service(service: &str) -> Result<()> {
    let state = format!("init.svc.{service}");
    if !matches!(skyward_sys::prop(&state).as_deref(), None | Some("" | "stopped")) {
        skyward_sys::set_prop("ctl.stop", service).with_context(|| format!("stop Raphael recovery service {service}"))?;
        skyward_sys::wait_prop(&state, "stopped", STOP_TIMEOUT)?;
    }
    Ok(())
}

pub fn with_binder<T>(work: impl FnOnce(&Binder) -> Result<T>) -> Result<T, String> {
    (|| {
        Services::ensure_started()?;
        let helper = HELPER.lock().map_err(|_| anyhow::anyhow!("Raphael Keymaster service lock was poisoned"))?;
        let pid = helper.as_ref().context("the Raphael Keymaster services were not started")?.id();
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

pub fn modern_key_sdk() -> Result<Option<u32>, String> {
    modern_profile().map(|profile| profile.map(|(sdk, _)| sdk)).map_err(|error| format!("{error:#}"))
}

pub fn with_modern_keys<T>(sdk: u32, work: impl FnOnce(&KeyMint) -> Result<T>) -> Result<T, String> {
    (|| {
        Services::ensure_started()?;
        let helper = HELPER.lock().map_err(|_| anyhow::anyhow!("Raphael Keymaster service lock was poisoned"))?;
        let pid = helper.as_ref().context("the Raphael Keymaster services were not started")?.id();
        let devices = Path::new("/proc").join(pid.to_string()).join("root/dev/skyward-keybinder");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match (|| -> Result<_> {
                Ok((Binder::open_device(&devices.join("binder"))?, Binder::open_device(&devices.join("hwbinder"))?))
            })() {
                Ok((binder, hardware)) => match KeyMint::open_compat(&binder, &hardware, sdk) {
                    Ok(service) => return work(&service),
                    Err(error) if Instant::now() >= deadline || leader_exited(pid as libc::pid_t)? => return Err(error),
                    Err(_) => (),
                },
                Err(error) if Instant::now() >= deadline || leader_exited(pid as libc::pid_t)? => return Err(error),
                Err(_) => (),
            }
            thread::sleep(Duration::from_millis(200));
        }
    })().with_context(|| format!("Raphael ROM Keymaster path (service log: {LOG})")).map_err(|error| format!("{error:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    #[test]
    fn stopping_the_helper_waits_for_its_worker_to_exit() {
        let mut child = Command::new("/system/bin/sh")
            .args(["-c", "sleep 30 & worker=$!; trap 'kill \"$worker\"; wait \"$worker\"; exit 0' TERM; echo \"$worker\"; wait \"$worker\""])
            .process_group(0).stdout(Stdio::piped()).spawn().unwrap();
        let mut ready = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut ready).unwrap();
        let worker: libc::pid_t = ready.trim().parse().unwrap();
        stop_child(&mut child).unwrap();
        assert!(child.try_wait().unwrap().is_some());
        assert_eq!(unsafe { libc::kill(worker, 0) }, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }

    #[test]
    fn stopping_the_helper_also_kills_workers_left_behind_by_the_leader() {
        let mut child = Command::new("/system/bin/sh")
            .args(["-c", "sleep 30 1>&2 & echo $!; exit 0"])
            .process_group(0).stdout(Stdio::piped()).spawn().unwrap();
        let mut ready = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut ready).unwrap();
        let worker: libc::pid_t = ready.trim().parse().unwrap();
        let deadline = Instant::now() + STOP_TIMEOUT;
        while !leader_exited(child.id() as libc::pid_t).unwrap() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
        assert!(signal(worker, 0).unwrap());
        stop_child(&mut child).unwrap();
        assert!(!signal(worker, 0).unwrap());
    }
}
