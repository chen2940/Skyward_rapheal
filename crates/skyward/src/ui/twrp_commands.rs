use super::*;
use anyhow::bail;
use crate::recovery_cli::{self, Action, BackupLocation, BackupSelection, Reply, UpdateCheck};
use skyward_install::{Event as InstallEvent, Failure, Outcome};
use skyward_net::github::{Newest, Unanswered};

const USB_REPLY_DELAY_MS: u64 = 750;

pub(super) enum DataRequest {
    Mount { reply: Reply, point: &'static str },
    Decrypt { reply: Reply, user: u32, password: String },
}

pub(super) struct Install {
    reply: Option<Reply>,
    partition: Option<String>,
    refusal: Option<String>,
}

impl From<BackupLocation> for Place {
    fn from(location: BackupLocation) -> Self {
        match location {
            BackupLocation::Internal => Self::Storage,
            BackupLocation::Usb => Self::UsbDrive,
        }
    }
}

fn backup_parts(selection: &BackupSelection) -> Result<[bool; 5]> {
    let parts = selection.parts();
    ensure!(parts.contains(&true) || !selection.images.is_empty(), "select a backup group or partition image");
    for image in &selection.images {
        ensure!(!skyward_backup::raphael_image_conflicts(image, parts[0], parts[1], parts[4]),
            "image {image} overlaps a selected backup group");
    }
    Ok(parts)
}

impl Pages<'_> {
    pub(super) fn defer_twrp_usb(&mut self) {
        self.twrp_usb_at = Some(monotonic_ms() + USB_REPLY_DELAY_MS);
    }

    pub(super) fn twrp_holds_usb(&self) -> bool {
        self.twrp_usb_at.is_some() || self.twrp_data.is_some() || self.twrp_erase.is_some()
            || self.cli_backup.is_some() || self.cli_about.is_some() || self.cli_boot_profile.is_some()
            || self.cli_update_check.is_some() || self.cli_update.is_some()
            || self.twrp_install.as_ref().is_some_and(|install| install.reply.is_some())
    }

    pub(super) fn twrp_told(&mut self, now: u64) {
        let Some(server) = &self.twrp else { return };
        let request = server.receive();
        match request {
            Ok(Some((action, reply))) => {
                let mut reply = Some(reply);
                let result = self.run_twrp(action, &mut reply, now);
                if let Some(reply) = reply {
                    reply.send(result);
                }
            }
            Ok(None) => {}
            Err(error) => eprintln!("could not receive a recovery command: {error:#}"),
        }
    }

    fn run_twrp(&mut self, action: Action, reply: &mut Option<Reply>, now: u64) -> Result<String> {
        if matches!(action, Action::ListMounts) {
            return recovery_cli::list_mounts();
        }
        if let Action::Set { key, value } = action {
            return self.cli_settings(key, value.as_deref(), now);
        }
        if matches!(action, Action::About) {
            if self.layout_restart_required {
                return Ok(self.cli_about_text());
            }
            ensure!(self.cli_about.is_none(), "device information is being read already");
            self.cli_about = reply.take();
            self.readings.ask_system_kernel();
            return Ok(String::new());
        }
        ensure!(!self.layout_restart_required, "reboot after changing the partition layout");
        match action {
            Action::About | Action::ListMounts | Action::Set { .. } => unreachable!(),
            Action::UpdateCheck => {
                self.start_skyward_check()?;
                self.cli_update_offer = None;
                self.cli_update_check = reply.take();
            }
            Action::UpdateLocal { zip } => {
                ensure!(zip.is_absolute(), "the update ZIP path must be absolute");
                self.start_skyward_update(updates::Task::UpdateLocal {
                    path: zip,
                    codename: self.cfg.device.codename.clone(),
                    profile: skyward_install::upgrade::Profile::for_device(self.cfg),
                    installed_build: self.cfg.raphael_ota_build,
                })?;
                self.app.skyward_started();
                self.cli_update = reply.take();
            }
            Action::UpdateOnline { name, sha256 } => {
                let build = self.cli_update_offer.as_ref().filter(|build| build.name == name && build.sha256 == sha256)
                    .context("the update offer has changed; run skyward update again")?.clone();
                self.start_skyward_online(build)?;
                self.cli_update_offer = None;
                self.app.skyward_started();
                self.cli_update = reply.take();
            }
            Action::Install { zip } => {
                self.start_twrp_install(Some(zip), None, reply, now)?;
            }
            Action::Flash { partition, image } => {
                self.start_twrp_install(Some(image), Some(partition), reply, now)?;
            }
            Action::BootProfile(command) => {
                ensure!(crate::raphael_boot::supported(self.cfg), "boot profiles require unslotted Raphael with separate recovery");
                if let Some(reason) = self.preflight_op(OpSpec {
                    name: "boot-profile",
                    release_storage: false,
                    require_storage_open: true,
                    require_rom_ready: false,
                    protect_old_userdata: false,
                    min_battery_40: false,
                    mtp: MtpRelease::Withhold,
                }, now)? {
                    bail!("{reason}");
                }
                let root = in_place(Place::Storage, skyward_ui::app::BOOT_TARGET_FOLDER);
                self.part_worker = Some(partwork::Worker::start(partwork::Task::BootProfile { root, command })?);
                self.cli_boot_profile = reply.take();
            }
            Action::Backup { name, location, selection, compress, raw_images, password } => {
                if let Some(name) = &name {
                    recovery_cli::backup_name(name)?;
                }
                let parts = backup_parts(&selection)?;
                if let Some(reason) = self.start_backup(
                    parts, selection.images, location.into(), compress, raw_images, true,
                    password.map(skyward_ui::app::BackupPassword::new), name, now,
                )? {
                    bail!("{reason}");
                }
                self.cli_backup = reply.take();
            }
            Action::Restore { name, location, selection, password } => {
                recovery_cli::backup_name(&name)?;
                let parts = backup_parts(&selection)?;
                if let Some(reason) = self.start_restore(
                    location.into(), &name, parts, selection.images,
                    password.map(skyward_ui::app::BackupPassword::new), now,
                )? {
                    bail!("{reason}");
                }
                self.cli_backup = reply.take();
            }
            Action::Sideload => {
                self.start_twrp_install(None, None, reply, now)?;
                return Ok("Sideload requested. Send the package with adb sideload.".into());
            }
            Action::Mount { volume } => self.twrp_mount(&volume, true, reply, now)?,
            Action::Unmount { volume } => self.twrp_mount(&volume, false, reply, now)?,
            Action::Wipe { volume } => {
                let steps = match recovery_cli::wipe_volume(&volume)? {
                    "cache" => vec![Wipe::Cache],
                    "dalvik" => vec![Wipe::Art],
                    "data" => vec![Wipe::AppData, Wipe::Art, Wipe::SystemCaches],
                    "internal" => vec![Wipe::Media],
                    _ => bail!("unsupported wipe volume {volume:?}"),
                };
                self.start_twrp_wipe(steps, reply, now)?;
            }
            Action::Format { volume } => {
                ensure!(recovery_cli::wipe_volume(&volume)? == "data", "only data can be formatted with the recovery CLI");
                self.start_twrp_wipe(vec![Wipe::All], reply, now)?;
            }
            Action::Decrypt { password, user } => {
                self.check_twrp_busy(false)?;
                let mounted = mount::is_mount_point(Path::new(skyward_crypto::data::MOUNT))?;
                if mounted {
                    if self.start_twrp_unlock(user, password)? {
                        self.twrp_data = Some(DataRequest::Decrypt {
                            reply: reply.take().expect("twrp reply"), user, password: String::new(),
                        });
                    }
                } else {
                    self.start_twrp_data_open()?;
                    self.twrp_data = Some(DataRequest::Decrypt {
                        reply: reply.take().expect("twrp reply"), user, password,
                    });
                }
            }
            Action::Reboot { target } => {
                let target = match target.as_str() {
                    "system" => Target::System,
                    "recovery" => Target::Recovery,
                    "fastboot" => Target::Fastboot,
                    "bootloader" | "download" => Target::Bootloader,
                    "edl" => Target::Edl,
                    "off" | "poweroff" => Target::PowerOff,
                    _ => bail!("unknown reboot target {target:?}"),
                };
                self.check_twrp_busy(false)?;
                ensure!(self.can_leave_for(target, now)?, "recovery cannot reboot to that target now");
                self.done_with_request()?;
                self.leave = target;
                self.leave_at = Some(now + LEAVE_AFTER_MS);
            }
        }
        Ok(String::new())
    }

    pub(super) fn cli_about_text(&self) -> String {
        let mut text = skyward_ui::pages::about_text(&self.info, &self.app.state);
        if let Some(build) = self.cfg.raphael_ota_build {
            use std::fmt::Write;
            let _ = writeln!(text, "OTA Build = {build}");
        }
        text.trim_end().to_owned()
    }

    pub(super) fn reply_to_cli_update_check(&mut self, answer: &Result<Newest, Unanswered>) {
        let Some(reply) = self.cli_update_check.take() else { return };
        let result = match answer {
            Ok(Newest { version, build: Some(build), newer: true }) => {
                self.cli_update_offer = Some(build.clone());
                Ok(UpdateCheck::Available {
                    version: version.clone(), name: build.name.clone(), size: build.size, sha256: build.sha256.clone(),
                })
            }
            Ok(Newest { version, build: Some(_), newer: false }) => Ok(UpdateCheck::Current { version: version.clone() }),
            Ok(Newest { version, build: None, .. }) => Ok(UpdateCheck::Unavailable { version: version.clone() }),
            Err(Unanswered::Login) => Err(anyhow!("WLAN sign-in is required before checking for updates")),
            Err(Unanswered::Offline(why)) => Err(anyhow!("no Internet connection: {why}")),
            Err(Unanswered::Failed(why)) => Err(anyhow!("could not check for a Skyward update: {why}")),
        };
        self.defer_twrp_usb();
        reply.send(result.and_then(|status| Ok(serde_json::to_string(&status)?)));
    }

    fn check_twrp_busy(&self, storage: bool) -> Result<()> {
        if let Some(reason) = self.op_blocker(storage) {
            bail!("{reason}");
        }
        Ok(())
    }

    fn twrp_mount(&mut self, volume: &str, mounting: bool, reply: &mut Option<Reply>, now: u64) -> Result<()> {
        let name = recovery_cli::volume_name(volume)?;
        if matches!(name, "data" | "sdcard") {
            use skyward_crypto::data::{MOUNT, SDCARD};
            let point = if name == "data" { MOUNT } else { SDCARD };
            if mount::is_mount_point(Path::new(point))? == mounting {
                return Ok(());
            }
            self.check_twrp_busy(true)?;
            if mounting {
                self.start_twrp_data_open()?;
                self.twrp_data = Some(DataRequest::Mount { reply: reply.take().expect("twrp reply"), point });
            } else {
                ensure!(name == "data", "unmount data to release its shared storage");
                let result = self.close_data(now);
                self.defer_twrp_usb();
                result?;
                ensure!(!mount::is_mount_point(Path::new(MOUNT))?, "data is still mounted");
            }
            return Ok(());
        }
        self.check_twrp_busy(false)?;
        if self.cfg.raphael_retrofit || crate::standalone::enabled(self.cfg) {
            let rows = self.mounts().map_err(anyhow::Error::msg)?;
            let row = rows.iter().find(|row| row.base == name)
                .with_context(|| format!("unknown recovery volume {volume:?}"))?;
            if row.mounted != mounting {
                change_mount(self.cfg, name, mounting)?;
                self.app.set_mounts(self.mounts());
            }
        } else {
            let point = format!("/{name}");
            let entry = fstab::read(&point)?.into_iter().next().or(fstab::partition(name)?)
                .with_context(|| format!("unknown recovery volume {volume:?}"))?;
            let at = Path::new(&entry.mount_point);
            ensure!(at.is_absolute() && at != Path::new("/"), "invalid recovery mountpoint");
            if mount::is_mount_point(at)? != mounting {
                if mounting {
                    fs::create_dir_all(at)?;
                    mount::mount(Path::new(&fstab::device(&entry)?), at, &entry.filesystem, &entry.options)?;
                } else {
                    mount::umount(at)?;
                }
            }
        }
        Ok(())
    }

    fn start_twrp_data_open(&mut self) -> Result<()> {
        self.decryptor = Some(Decryptor::start(decrypt::Job::Open {
            allow_old_userdata: false,
            raphael: self.cfg.device.codename == "raphael",
            raphael_retrofit: self.cfg.raphael_retrofit,
            raphael_dual_layout: self.cfg.raphael_dual_layout,
            read_remembered: false,
        })?);
        Ok(())
    }

    fn start_twrp_unlock(&mut self, user: u32, password: String) -> Result<bool> {
        if !self.closed.iter().any(|closed| closed.user == user && !closed.made_up) {
            let user_dir = Path::new("/data/user_de").join(user.to_string());
            ensure!(user_dir.is_dir() || (user == 0 && self.app.state.data.storage_open()),
                "data for user {user} is unavailable");
            return Ok(false);
        }
        self.decryptor = Some(Decryptor::start(decrypt::Job::Unlock {
            closed: self.closed.clone(),
            user,
            credential: password.into_bytes(),
            static_raphael: self.cfg.raphael_dual_layout && !self.cfg.raphael_retrofit,
        })?);
        Ok(true)
    }

    pub(super) fn finish_twrp_data(&mut self, result: Result<bool, String>) {
        let Some(request) = self.twrp_data.take() else { return };
        self.defer_twrp_usb();
        match request {
            DataRequest::Mount { reply, point } => {
                reply.send(result.map_err(anyhow::Error::msg).and_then(|_| {
                    ensure!(mount::is_mount_point(Path::new(point))?, "{point} is not available");
                    Ok(String::new())
                }));
            }
            DataRequest::Decrypt { reply, user, password } => match result {
                Ok(true) => match self.start_twrp_unlock(user, password) {
                    Ok(true) => self.twrp_data = Some(DataRequest::Decrypt { reply, user, password: String::new() }),
                    Ok(false) => reply.send(Ok(String::new())),
                    Err(error) => reply.send(Err(error)),
                },
                Ok(false) => reply.send(Ok(String::new())),
                Err(error) => reply.send(Err(anyhow!("{error}"))),
            },
        }
    }

    fn start_twrp_wipe(&mut self, steps: Vec<Wipe>, reply: &mut Option<Reply>, now: u64) -> Result<()> {
        if let Some(reason) = self.start_wipe(steps, self.app.state.cache_partition, now)? {
            bail!("{reason}");
        }
        ensure!(self.eraser.is_some(), "there is no data to wipe");
        self.twrp_erase = reply.take();
        Ok(())
    }

    fn start_twrp_install(
        &mut self, path: Option<PathBuf>, partition: Option<String>, reply: &mut Option<Reply>, now: u64,
    ) -> Result<()> {
        if let Some(path) = &path {
            ensure!(path.is_absolute(), "the install source path must be absolute");
        }
        if let Some(reason) = self.install_preflight(now)? {
            bail!("{reason}");
        }
        let (detach, options) = self.installer_options();
        let (installer, pending_reply) = if let Some(path) = path {
            let installer = Installer::open(path.clone(), detach, options)?;
            self.app.start_cli_install(&path);
            (installer, reply.take())
        } else {
            let installer = Installer::start_after(detach, options, Duration::from_millis(USB_REPLY_DELAY_MS))?;
            self.app.start_sideload();
            self.sideloading = true;
            (installer, None)
        };
        self.installer = Some(installer);
        self.twrp_install = Some(Install { reply: pending_reply, partition, refusal: None });
        Ok(())
    }

    pub(super) fn twrp_install_event(&mut self, event: &InstallEvent) -> Result<()> {
        if let Some(cli) = &mut self.twrp_install {
            let installer = self.installer.as_ref().context("CLI installer is no longer running")?;
            match (event, &cli.partition) {
                (InstallEvent::Script { .. }, None) => installer.install(),
                (InstallEvent::Script { .. }, Some(_)) => {
                    cli.refusal = Some("flash expects a partition image".into());
                    installer.cancel()?;
                }
                (InstallEvent::Image { partitions, .. }, Some(partition)) => {
                    if partitions.iter().any(|target| target.name == *partition) {
                        installer.flash(partition.clone());
                    } else {
                        let available = partitions.iter().map(|target| target.name.as_str()).collect::<Vec<_>>();
                        cli.refusal = Some(format!("image cannot be flashed to {partition}; supported targets: {}", available.join(", ")));
                        installer.cancel()?;
                    }
                }
                (InstallEvent::Image { .. }, None) => {
                    cli.refusal = Some("install expects a ZIP package".into());
                    installer.cancel()?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn take_twrp_install_result(&mut self, outcome: &Outcome) -> Option<(Reply, Result<String>)> {
        let Install { reply, refusal, .. } = self.twrp_install.take()?;
        let result = match outcome {
            _ if let Some(reason) = refusal => Err(anyhow!("{reason}")),
            Outcome::Ran { .. } => Ok(String::new()),
            Outcome::Flashed { partition } => Ok(format!("Flashed {partition}")),
            Outcome::Failed(Failure::Error(error) | Failure::Unreadable(error)) => Err(anyhow!("{error}")),
            outcome => Err(anyhow!("installation ended with {outcome:?}")),
        };
        Some((reply?, result))
    }
}
