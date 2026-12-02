//! Keep the stock Raphael WLAN firmware services alive while Wi-Fi is on.

use anyhow::{bail, Context, Result};
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub struct Radio {
    child: Child,
    ready: PathBuf,
    log: PathBuf,
}

impl Radio {
    pub fn start(owned_module: bool, ramdisk: bool, builtin: bool) -> Result<Self> {
        let run = Path::new(skyward_sys::RUN);
        let ready = run.join("raphael-radio.ready");
        let log = run.join("raphael-radio.log");
        match fs::remove_file(&ready) {
            Ok(()) => (),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
            Err(err) => return Err(err).context("clear the Raphael radio readiness file"),
        }
        let output = fs::File::create(&log).context("open the Raphael radio log")?;
        let output_for_probe = output.try_clone()?;
        let mut command = Command::new("/system/bin/sh");
        command.args(["-c", include_str!("raphael_radio.sh"), "raphael-radio"])
            .arg(&ready).arg(if owned_module { "1" } else { "0" }).arg(if ramdisk { "ramdisk" } else { "stock" })
            .arg(if builtin { "builtin" } else { "module" })
            .process_group(0).stdin(Stdio::null()).stdout(output.try_clone()?).stderr(output);
        if !ramdisk && let Err(error) = crate::raphael_keys::old_system_args(&mut command) {
            use std::io::Write;
            let _ = writeln!(&output_for_probe, "Raphael expanded layout probe failed: {error:#}");
        }
        let parent = std::process::id() as libc::pid_t;
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) < 0 || libc::getppid() != parent {
                    return Err(std::io::Error::other("could not bind the radio helper to recovery"));
                }
                crate::raphael_keys::private_mounts()
            });
        }
        let child = command.spawn().context("start the stock Raphael radio services")?;
        let mut radio = Self { child, ready, log };
        let deadline = Instant::now() + Duration::from_secs(38);
        while Instant::now() < deadline {
            radio.check()?;
            if radio.ready.is_file() {
                return Ok(radio);
            }
            thread::sleep(Duration::from_millis(100));
        }
        bail!("timed out waiting for the stock radio firmware, see {}", radio.log.display())
    }

    pub fn check(&mut self) -> Result<()> {
        if let Some(status) = self.child.try_wait().context("check the stock radio services")? {
            bail!("the stock radio services exited ({status}), see {}", self.log.display());
        }
        Ok(())
    }
}

impl Drop for Radio {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            // Give the helper time to stop the remote-storage daemon and detach its RAM-backed devices.
            unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            if matches!(self.child.try_wait(), Ok(None)) {
                // The helper and its daemons are the only members of this process group.
                unsafe { libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL) };
            }
        }
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.ready);
    }
}
