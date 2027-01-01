//! Root management, post-install boot patching, Raphael boot target switching,
//! and Raphael partition layout switching handlers for [`Pages`].

use super::hardware::power_target;
use super::ops::{MtpRelease, OpSpec};
use super::storage::in_place;
use super::{AutoPatchBaseline, Pages};
use crate::partwork;
use crate::raphael_resize::multi_system::{self, MainAccess};
use anyhow::{ensure, Context, Result};
use skyward_ui::app::{Effect, PartKind, Place, Screen, Target};

impl Pages<'_> {
    pub(super) fn read_multi_android_groups(&mut self) {
        let groups = crate::raphael_resize::multi_android_groups();
        self.app.state.multi_android.managed = groups.as_ref().is_ok_and(|(_, managed)| *managed);
        self.app.set_multi_android_groups(groups.map(|(groups, _)| groups).map_err(|error| format!("{error:#}")));
    }

    pub(super) fn start_multi_android(&mut self, task: partwork::Task, now: u64) -> Result<()> {
        use skyward_ui::app::MultiAndroidAction;
        let release_storage = !matches!(task, partwork::Task::UpdateMultiAndroid { .. });
        let (action, switch_after) = match &task {
            partwork::Task::InstallMultiAndroid { options, .. } => (MultiAndroidAction::Install, options.activate),
            partwork::Task::UpdateMultiAndroid { options, .. } => (MultiAndroidAction::Update, options.activate),
            partwork::Task::ManageMultiAndroid { delete, .. } =>
                (if *delete { MultiAndroidAction::Delete } else { MultiAndroidAction::Switch }, !*delete),
            _ => (MultiAndroidAction::Install, false),
        };
        if let Some(reason) = self.preflight_op(OpSpec {
            name: "multi-android",
            release_storage,
            require_storage_open: false,
            require_rom_ready: true,
            protect_old_userdata: true,
            min_battery_40: true,
            mtp: MtpRelease::Stop,
        }, now)? {
            anyhow::bail!("{reason}");
        }
        self.part_worker = Some(partwork::Worker::start(task)?);
        self.layout_restart_required = true;
        self.app.multi_android_started(action, switch_after);
        Ok(())
    }
    pub(super) fn start_post_install_patch(
        &mut self, baseline: AutoPatchBaseline, outcome: skyward_install::Outcome, now: u64,
    ) {
        use skyward_ui::app::Install;
        self.auto_patch_outcome = Some(outcome);
        self.app.state.root.target = skyward_ui::app::RootTarget::Unchecked;
        self.app.state.root.kernelsu = Default::default();
        self.app.state.root.rollback = false;
        let baseline = baseline.lock().expect("Boot baseline lock").take();
        let start = baseline.context("pre-install Boot snapshot unavailable")
            .and_then(|hash| hash.map_err(anyhow::Error::msg))
            .and_then(|hash| self.launch_root_boot(false, Some(hash), now));
        match start {
            Ok(()) => {
                self.app.state.install = Install::PatchingBoot;
                self.app.refresh();
            }
            Err(error) => {
                let message = self.root_boot_error(error, now);
                self.finish_post_install_patch(message, now);
            }
        }
    }

    pub(super) fn finish_post_install_patch(&mut self, message: String, now: u64) {
        if let Some(outcome) = self.auto_patch_outcome.take() {
            self.app.state.root.post_install_message = Some(message);
            self.app.install(skyward_install::Event::Finished(outcome), now);
        }
    }

    pub(super) fn root_told(&mut self, now: u64) {
        use crate::root_management::Event;
        let Some(worker) = &self.root_worker else { return };
        let events = worker.events();
        if events.is_empty() { return; }
        self.root_worker = None;
        self.root_module_write_active = false;
        self.app.state.root.busy = false;
        let mut boot_read = false;
        for event in events {
            match event {
                Event::Read(Ok(found)) => {
                    boot_read = true;
                    let open = self.app.state.data.storage_open();
                    self.app.state.root.target = found.target;
                    self.app.state.root.rollback = found.rollback && open;
                    self.app.state.root.magisk = found.magisk;
                    self.app.state.root.kernelsu = found.kernelsu;
                    if open {
                        if let Some(modules) = found.modules {
                            self.app.state.root.modules = Some(modules);
                        }
                    } else {
                        self.app.state.root.magisk.zygisk = Default::default();
                        self.app.state.root.magisk.denylist = Default::default();
                        self.app.state.root.magisk.managers.clear();
                        self.app.state.root.kernelsu.ksud_present = None;
                        self.app.state.root.kernelsu.managers.clear();
                    }
                }
                Event::Read(Err(error)) => {
                    boot_read = true;
                    self.app.state.root.target = skyward_ui::app::RootTarget::Unsupported;
                    self.app.state.root.kernelsu = Default::default();
                    let _ = skyward_sys::kmsg(&format!("Root detection: {error:#}"));
                }
                Event::Modules(result) => self.root_modules_read(result),
                Event::ModuleChanged(action, result, listed) => {
                    use skyward_ui::app::ModuleAction;
                    self.root_modules_read(listed);
                    match result {
                        Ok(()) => {
                            let l = self.app.state.lang;
                            self.app.report(match action {
                                ModuleAction::SetEnabled(true) => l.among("已启用，下次启动生效。", "已啟用，下次啟動生效。", "Enabled for the next boot."),
                                ModuleAction::SetEnabled(false) => l.among("已停用，下次启动生效。", "已停用，下次啟動生效。", "Disabled for the next boot."),
                                ModuleAction::Remove => l.among("已标记，下次启动时卸载。", "已標記，下次啟動時解除安裝。", "Marked for removal on the next boot."),
                                ModuleAction::CancelRemoval => l.among("已取消卸载。", "已取消解除安裝。", "Removal cancelled."),
                            }, now);
                        }
                        Err(error) => self.root_module_write_error(error, now),
                    }
                }
                Event::Synced(provider, Ok((version, filename))) => {
                    let lang = self.app.state.lang;
                    self.app.report(&format!("{}: Skyward/Download/{filename}", lang.among("已保存", "已儲存", "Saved")), now);
                    self.app.state.root.synced = Some((provider, version, filename));
                }
                Event::Synced(_, Err(error)) => self.root_error(error, now),
                Event::Boot { restore, result } => {
                    self.root_boot_active = false;
                    match result {
                        Ok((target, mut magisk)) => {
                            self.root_boot_unsafe = false;
                            self.app.state.root.target = target;
                            self.app.state.root.kernelsu = Default::default();
                            self.app.state.root.kernelsu.boot_ramdisk = magisk.boot_ramdisk;
                            self.app.state.root.rollback = !restore;
                            // Preserve already-detected installed managers across Boot patch/restore.
                            magisk.managers = std::mem::take(&mut self.app.state.root.magisk.managers);
                            self.app.state.root.magisk = magisk;
                            let lang = self.app.state.lang;
                            let message = if restore {
                                lang.among("原始 Boot 已恢复并校验。", "原始 Boot 已還原並驗證。", "Original Boot restored and verified.")
                            } else {
                                lang.among("当前 Boot 已修补，原始镜像已保存。", "目前 Boot 已修補，原始映像已保存。", "Boot patched; original image saved for rollback.")
                            };
                            self.app.report(message, now);
                            self.finish_post_install_patch(message.into(), now);
                        }
                        Err((error, unsafe_boot)) => {
                            self.root_boot_unsafe |= unsafe_boot;
                            let message = self.root_boot_error(error, now);
                            self.finish_post_install_patch(message, now);
                        }
                    }
                }
                Event::BootUnchanged => {
                    self.root_boot_active = false;
                    let message = self.app.state.lang.among("Boot 未变化，已跳过自动修补。", "Boot 未變更，已略過自動修補。", "Boot did not change; automatic patch skipped.");
                    self.finish_post_install_patch(message.into(), now);
                }
            }
        }
        if boot_read && self.app.screen() == Screen::RootModules {
            let _ = self.effect(Effect::ReadRootModules, now);
        }
        if matches!(self.app.screen(), Screen::Root | Screen::RootModules | Screen::RootModule | Screen::RootProvider(_)) { self.app.refresh(); }
    }

    pub(super) fn root_modules_read(&mut self, result: Result<Vec<skyward_ui::app::RootModule>>) {
        self.app.state.root.modules = match result {
            Ok(modules) if self.app.state.data.storage_open() => Some(modules),
            Ok(_) => None,
            Err(error) => {
                let _ = skyward_sys::kmsg(&format!("Root modules: {error:#}"));
                None
            }
        };
        self.app.refresh();
    }

    pub(super) fn root_module_write_error(&mut self, error: anyhow::Error, now: u64) {
        let _ = skyward_sys::kmsg(&format!("Root module change: {error:#}"));
        let l = self.app.state.lang;
        self.app.report(&format!("{}: {error}", l.among("模块操作失败", "模組操作失敗", "Module action failed")), now);
    }

    pub(super) fn root_boot_error(&mut self, error: anyhow::Error, now: u64) -> String {
        let _ = skyward_sys::kmsg(&format!("Root Boot operation: {error:#}"));
        let lang = self.app.state.lang;
        let message = if self.root_boot_unsafe {
            lang.among("Boot 写入和自动恢复均失败，已阻止启动系统。", "Boot 寫入和自動還原均失敗，已阻止啟動系統。", "Boot write and automatic recovery failed. System reboot blocked.")
        } else {
            lang.among("Boot 操作未完成；未保留任何未经校验的写入。", "Boot 操作未完成；未保留任何未驗證的寫入。", "Boot operation did not complete; no unverified write was kept.")
        };
        let message = if self.root_boot_unsafe { message.into() } else { format!("{message}\n{error}") };
        self.app.report(&message, now);
        message
    }

    pub(super) fn start_root_boot(&mut self, restore: bool, now: u64) -> Result<()> {
        use skyward_ui::app::RootProvider;
        ensure!(self.app.screen() == Screen::RootProvider(RootProvider::Magisk)
            && if restore { self.app.state.can_restore_boot() } else { self.app.state.can_patch_boot() }, "Boot action is not available");
        self.launch_root_boot(restore, None, now)
    }

    pub(super) fn launch_root_boot(&mut self, restore: bool, before_install: Option<[u8; 32]>, now: u64) -> Result<()> {
        if let Some(reason) = self.main_system_blocker(MainAccess::Boot) {
            anyhow::bail!("{reason}");
        }
        if let Some(reason) = self.preflight_op(OpSpec {
            name: if restore { "root-boot-restore" } else { "root-boot-patch" },
            release_storage: false,
            require_storage_open: true,
            require_rom_ready: true,
            protect_old_userdata: false,
            min_battery_40: true,
            mtp: MtpRelease::Withhold,
        }, now)? {
            anyhow::bail!("{reason}");
        }
        self.root_worker = Some(crate::root_management::boot_job(self.cfg, restore, self.servers.clone(), before_install)?);
        self.root_boot_active = true;
        self.app.state.root.busy = true;
        self.app.refresh();
        Ok(())
    }

    pub(super) fn root_error(&mut self, error: anyhow::Error, now: u64) {
        let _ = skyward_sys::kmsg(&format!("Root release sync: {error:#}"));
        let lang = self.app.state.lang;
        self.app.report(lang.among("同步官方 Root 包失败。", "同步官方 Root 套件失敗。", "Could not sync the official Root package."), now);
    }

    pub(super) fn boot_targets_told(&mut self, now: u64) {
        use crate::raphael_boot::Discovery;
        if !matches!(self.app.screen(), Screen::BootSwitch | Screen::BootProfiles) || !self.app.state.data.storage_open() {
            self.boot_scanner = None;
            return;
        }
        let events = self.boot_scanner.as_ref().map(|scanner| scanner.events()).unwrap_or_default();
        for event in events {
            match event {
                Discovery::Listed(catalog) => self.app.set_boot_targets(catalog),
                Discovery::Done(result) => {
                    self.boot_scanner = None;
                    match result {
                        Ok(current) => self.app.set_current_boot(current),
                        Err(error) => self.boot_discovery_failed(error, now),
                    }
                }
            }
        }
    }

    pub(super) fn boot_discovery_failed(&mut self, error: anyhow::Error, now: u64) {
        let _ = skyward_sys::kmsg(&format!("Boot catalog: {error:#}"));
        if self.app.state.boot_discovering {
            self.app.set_boot_targets(Default::default());
            let lang = self.app.state.lang;
            self.app.report(lang.among("无法读取启动配置。", "無法讀取啟動設定。", "Could not read boot profiles."), now);
        }
    }

    pub(super) fn switch_raphael_boot(&mut self, target: String, now: u64) -> Result<()> {
        let lang = self.app.state.lang;
        ensure!(matches!(self.app.screen(), Screen::BootSwitch | Screen::BootProfiles) && crate::raphael_boot::supported(self.cfg),
            "{}", lang.among("当前无法切换目标系统。", "目前無法切換目標系統。", "Boot switching is not available now."));
        if !self.can_leave_for(Target::System, now)? {
            return Ok(());
        }
        if let Some(reason) = self.main_system_blocker(MainAccess::Boot) {
            anyhow::bail!("{reason}");
        }
        if let Some(reason) = self.preflight_op(OpSpec {
            name: "boot-switch",
            release_storage: true,
            require_storage_open: true,
            require_rom_ready: false,
            protect_old_userdata: false,
            min_battery_40: false,
            mtp: MtpRelease::Stop,
        }, now)? {
            anyhow::bail!("{reason}");
        }
        self.done_with_request()?;
        let root = in_place(Place::Storage, skyward_ui::app::BOOT_TARGET_FOLDER);
        let profile = self.app.state.boot_catalog.profiles.iter().find(|p| p.name == target)
            .context("boot profile no longer listed")?.clone();
        let allow_write = self.app.state.boot_catalog.current.as_deref() != Some(target.as_str());
        let worker = partwork::Worker::start(partwork::Task::BootSwitch { current: Box::new(self.cfg.clone()), root, target: profile, allow_write })?;
        self.app.part_work_started(PartKind::BootSwitch(target), false);
        self.part_worker = Some(worker);
        self.layout_restart_required = true;
        Ok(())
    }

    pub(super) fn switch_raphael_layout(&mut self, change: partwork::LayoutChange, now: u64) -> Result<()> {
        let lang = self.app.state.lang;
        ensure!(self.cfg.raphael_dual_layout && !matches!(change, partwork::LayoutChange::Switch(dynamic) if self.cfg.raphael_retrofit == dynamic), "{}", lang.among(
            "请选择不同的目标分区类型。", "請選擇不同的目標分割區類型。", "Choose a different target partition layout.",
        ));
        if let Some(reason) = self.preflight_op(OpSpec {
            name: match change {
                partwork::LayoutChange::Switch(_) => "layout-switch",
                partwork::LayoutChange::Resize { .. } => "layout-resize",
                partwork::LayoutChange::RestoreStock { .. } => "restore-stock-gpt",
            },
            release_storage: true,
            require_storage_open: false,
            require_rom_ready: false,
            protect_old_userdata: false,
            min_battery_40: true,
            mtp: MtpRelease::Stop,
        }, now)? {
            anyhow::bail!("{reason}");
        }
        self.done_with_request()?;
        let wifi = self.wifi_interlock();
        let worker = partwork::Worker::start(partwork::Task::SwitchLayout { current: Box::new(self.cfg.clone()), change, wifi })?;
        self.app.part_work_started(PartKind::SwitchLayout, false);
        self.part_worker = Some(worker);
        self.layout_restart_required = true;
        Ok(())
    }

    /// Keep partition operations exclusive on retrofit, including the time a
    /// flashable ZIP holds its source open or a self-update is downloading.
    pub(super) fn raphael_rom_mounts(&self) -> bool {
        self.cfg.raphael_retrofit || (self.cfg.device.codename == "raphael" && crate::standalone::enabled(self.cfg))
    }

    pub(super) fn can_leave_for(&mut self, target: Target, now: u64) -> Result<bool> {
        if self.app.state.multi_android.supported && target != Target::Recovery
            && let Err(error) = multi_system::check_pending()
        {
            self.app.report(&format!("{error:#}"), now);
            return Ok(false);
        }
        if target == Target::Fastboot && let Some(reason) = self.main_system_blocker(MainAccess::Boot) {
            self.app.report(&reason, now);
            return Ok(false);
        }
        if self.cli_boot_profile.is_some() {
            self.app.report(self.raphael_partition_notice(), now);
            return Ok(false);
        }
        if self.root_module_write_active {
            let l = self.app.state.lang;
            self.app.report(l.among("模块操作尚未完成。", "模組操作尚未完成。", "Module changes are still being saved."), now);
            return Ok(false);
        }
        if self.root_boot_active || (target == Target::System && self.root_boot_unsafe) {
            self.app.report(self.app.state.lang.among("当前不能启动系统：Boot 尚未通过校验。", "目前不能啟動系統：Boot 尚未通過驗證。", "Cannot boot the system: Boot has not been verified."), now);
            return Ok(false);
        }
        if crate::standalone::rom_allows_power(self.raphael_waiting_for_rom, power_target(target)) {
            if self.app.state.torch_on && crate::raphael::torch::set(false).is_ok() {
                self.app.state.torch_on = false;
                self.app.refresh();
            }
            return Ok(true);
        }
        skyward_sys::kmsg("system reboot stopped: Raphael is waiting for a matching ROM")?;
        self.app.report(self.app.state.lang.among(
            "请先安装与当前分区布局匹配的完整 ROM，再重启到系统。",
            "請先安裝與目前分割區配置相符的完整 ROM，再重新啟動至系統。",
            "Install a full ROM matching the current partition layout before rebooting to system.",
        ), now);
        Ok(false)
    }

    pub(super) fn raphael_partition_busy(&self) -> bool {
        self.raphael_rom_mounts() && (self.installer.is_some() || self.backuper.is_some()
            || self.eraser.is_some() || self.part_worker.is_some() || self.root_worker.is_some()
            || self.relabeler.is_some() || self.skyward_updater.is_some())
    }

    pub(super) fn raphael_partition_notice(&self) -> &'static str {
        self.app.state.lang.among(
            "请等待当前分区操作结束。",
            "請等待目前的分割區操作結束。",
            "Wait for the current partition operation to finish.",
        )
    }
}
