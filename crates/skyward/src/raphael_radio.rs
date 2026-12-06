//! Keep the stock Raphael WLAN firmware services alive while Wi-Fi is on.

use anyhow::{bail, ensure, Context, Result};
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
    stopped: bool,
}

impl Radio {
    pub fn start(owned_module: bool, ramdisk: bool, builtin: bool, standalone: bool) -> Result<Self> {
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
        let runtime = if standalone { "standalone" } else if ramdisk { "ramdisk" } else { "stock" };
        command.args(["-c", include_str!("raphael_radio.sh"), "raphael-radio"])
            .arg(&ready).arg(if owned_module { "1" } else { "0" }).arg(runtime)
            .arg(if builtin { "builtin" } else { "module" })
            .process_group(0).stdin(Stdio::null()).stdout(output.try_clone()?).stderr(output);
        if runtime == "stock" && let Err(error) = crate::raphael_keys::old_system_args(&mut command) {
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
        let mut radio = Self { child, ready, log, stopped: false };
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
    pub fn shutdown(&mut self) -> Result<()> {
        if self.stopped {
            return Ok(());
        }
        let group = -(self.child.id() as libc::pid_t);
        if self.child.try_wait()?.is_none() {
            // Give the helper time to stop the remote-storage daemon and detach its RAM-backed devices.
            unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
        if unsafe { libc::kill(group, libc::SIGKILL) } < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error).context("stop lingering WLAN services");
            }
        }
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let exited = self.child.try_wait()?.is_some();
            if exited && unsafe { libc::kill(group, 0) } < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                break;
            }
            ensure!(Instant::now() < until, "WLAN services still retain their mount namespace");
            thread::sleep(Duration::from_millis(50));
        }
        self.stopped = true;
        let _ = fs::remove_file(&self.ready);
        Ok(())
    }
}

impl Drop for Radio {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown() {
            let _ = skyward_sys::kmsg(&format!("could not stop WLAN services: {error:#}"));
        }
    }
}
