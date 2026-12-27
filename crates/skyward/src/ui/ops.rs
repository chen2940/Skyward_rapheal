//! Unified preflight checks, conflict troubleshooting, and background-resource
//! suspension shared across Flash, Backup, Restore, Wipe, Filesystem, Root,
//! Module management, Boot switch, and Partition layout operations.

use super::hardware::withhold;
use super::Pages;
use crate::wlan;
use anyhow::{Context, Result};
use skyward_ui::app::{DATA_OPENING, INSTALL_UNFINISHED};
use std::time::Instant;

/// How MTP file transfer must be handled before an operation starts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MtpRelease {
    /// Leave MTP untouched (read-only or non-storage-conflicting work).
    Keep,
    /// Temporarily withdraw internal storage from MTP; re-offered once idle.
    Withhold,
    /// Stop MTP completely (used before destructive repartitioning / rebooting).
    Stop,
}

/// Declarative preflight requirements for a recovery operation.
#[derive(Clone, Copy)]
pub(super) struct OpSpec {
    pub name: &'static str,
    pub release_storage: bool,
    pub require_storage_open: bool,
    pub require_rom_ready: bool,
    pub protect_old_userdata: bool,
    pub min_battery_40: bool,
    pub mtp: MtpRelease,
}

impl Pages<'_> {
    /// Return the WLAN partition interlock when Raphael standalone radio is active.
    pub(super) fn wifi_interlock(&self) -> Option<wlan::Interlock> {
        self.wlan.as_ref().and_then(wlan::Worker::interlock)
    }

    /// Unified conflict check across all active recovery operations.
    pub(super) fn op_blocker(&self, release_storage: bool) -> Option<&'static str> {
        let l = self.app.state.lang;
        [
            (self.fastboot, l.among("请先退出 Fastboot。", "請先退出 Fastboot。", "Exit Fastboot first.")),
            (self.installer.is_some() || self.sideloading, l.pick(INSTALL_UNFINISHED)),
            (
                release_storage && self.pending.is_some(),
                l.among("请先完成或取消系统请求的安装。", "請先完成或取消系統請求的安裝。", "Complete or cancel the system-requested install first."),
            ),
            (self.decryptor.is_some(), l.pick(DATA_OPENING)),
            (self.backuper.is_some(), l.among("备份或恢复正在运行。", "備份或還原正在執行。", "Backup or restore is running.")),
            (self.eraser.is_some() || self.part_worker.is_some() || self.relabeler.is_some() || self.ab_busy(), self.raphael_partition_notice()),
            (self.root_worker.is_some(), l.among("Root 任务正在运行。", "Root 工作正在執行。", "A Root task is running.")),
            (
                release_storage && self.raphael_rom_mounts() && self.wlan.as_ref().is_some_and(wlan::Worker::uses_partitions),
                l.among("请先关闭依赖系统分区的 WLAN。", "請先關閉依賴系統分割區的 WLAN。", "Turn off WLAN first; it holds the ROM partitions."),
            ),
            (self.skyward_updater.is_some(), l.among("Skyward 更新正在运行。", "Skyward 更新正在執行。", "A Skyward update is running.")),
            (self.worker.is_some(), l.among("文件操作正在运行。", "檔案操作正在執行。", "A file operation is running.")),
            (self.shell.is_some(), l.among("请先退出终端会话。", "請先退出終端機工作階段。", "Exit the terminal session first.")),
            (
                self.aera.has_active() || (release_storage && self.aera.storage_busy()),
                l.among("请先关闭或停止占用存储的 AERA 插件。", "請先關閉或停止佔用儲存的 AERA 外掛。", "Close or stop the active AERA plugin first."),
            ),
            (
                self.aera_browser.is_some(),
                l.among("正在关闭浏览器，请稍后重试。", "正在關閉瀏覽器，請稍後重試。", "Closing browser; try again shortly."),
            ),
            (self.leave_at.is_some() || self.layout_restart_required, l.among("正在等待重启。", "正在等待重新啟動。", "A reboot is pending.")),
        ]
        .into_iter()
        .find_map(|(active, reason)| active.then_some(reason))
    }

    /// Run all preflight checks and automatically suspend idle background
    /// resources (boot scanner, media playback, idle QSEE/Keymaster daemons,
    /// browser teardown, and MTP) before starting an operation.
    ///
    /// Returns `Ok(None)` when ready to start, or `Ok(Some(reason))` when
    /// blocked with a user-facing message (also logged to `kmsg`).
    pub(super) fn preflight_op(&mut self, spec: OpSpec, now: u64) -> Result<Option<String>> {
        let started = Instant::now();
        let l = self.app.state.lang;
        if self.app.state.multi_android.supported
            && matches!(spec.name, "boot-switch" | "root-boot-restore" | "root-boot-patch" | "layout-switch"
                | "install" | "factory-reset" | "wipe" | "filesystem" | "restore")
            && crate::raphael_resize::multi_system::layout_present()?
        {
            return Ok(Some(l.among(
                "已启用物理分区组，请从多安卓系统页管理。",
                "已啟用實體分割區群組，請從多 Android 系統頁管理。",
                "Physical partition groups are enabled. Manage them from Multi-Android.",
            ).into()));
        }

        // 1. Automatically suspend benign background readers so they never
        //    unnecessarily block user operations.
        self.boot_scanner = None;
        if spec.release_storage {
            self.pending_media = None;
            if let Some(media) = self.media.take() {
                media.cancel();
            }
        }
        if spec.mtp == MtpRelease::Stop {
            self.aera.stop_all();
        }
        if let Some(browser) = &mut self.aera_browser {
            browser.close();
        }

        // 2. Unified conflict check.
        if let Some(reason) = self.op_blocker(spec.release_storage) {
            let _ = skyward_sys::kmsg(&format!("op preflight blocked ({}): {reason}", spec.name));
            return Ok(Some(reason.into()));
        }

        // 3. Storage / ROM / old-userdata / battery prerequisites.
        if spec.require_storage_open && !self.app.state.data.storage_open() {
            let reason = l.among("请先解锁内部存储。", "請先解鎖內部儲存。", "Unlock internal storage first.");
            let _ = skyward_sys::kmsg(&format!("op preflight blocked ({}): storage locked", spec.name));
            return Ok(Some(reason.into()));
        }
        if spec.require_rom_ready && self.raphael_waiting_for_rom {
            let reason = l.among("当前布局尚未安装可用 ROM。", "目前配置尚未安裝可用 ROM。", "No ready Android ROM in this layout.");
            let _ = skyward_sys::kmsg(&format!("op preflight blocked ({}): waiting for ROM", spec.name));
            return Ok(Some(reason.into()));
        }
        if spec.protect_old_userdata && self.old_userdata_mapped()? {
            let reason = self.old_userdata_notice();
            let _ = skyward_sys::kmsg(&format!("op preflight blocked ({}): old userdata mapped", spec.name));
            return Ok(Some(reason.into()));
        }
        if spec.min_battery_40 && !crate::raphael_layout::battery_ready()? {
            let reason = l.among(
                "电量需达到 40%（或连接充电器）才能继续。",
                "電量需達 40%（或連接充電器）才能繼續。",
                "At least 40% battery (or charger connected) is required.",
            );
            let _ = skyward_sys::kmsg(&format!("op preflight blocked ({}): battery below 40%", spec.name));
            return Ok(Some(reason.into()));
        }

        // 4. Proactively release idle Raphael Keymaster/QSEE mounts before
        //    storage-modifying workers start so teardown is faster and cleaner.
        if spec.release_storage
            && self.cfg.device.codename == "raphael"
            && self.app.state.data.storage_open()
            && self.decryptor.is_none()
            && self.closed.iter().all(|c| c.made_up)
            && !self.credentials_dirty
            && crate::raphael_keys::Services::is_active()
            && let Err(error) = crate::raphael_keys::Services::stop()
        {
            let _ = skyward_sys::kmsg(&format!("op preflight ({}) keymaster release: {error:#}", spec.name));
        }

        // 5. Suspend or stop MTP and Wi-Fi file transfer as required.
        match spec.mtp {
            MtpRelease::Keep => {}
            MtpRelease::Withhold => {
                self.stop_wifi_transfer(false);
                if !withhold(&mut self.transfer, &mut self.app, now)? {
                    let _ = skyward_sys::kmsg(&format!("op preflight blocked ({}): MTP did not release storage", spec.name));
                    return Ok(Some(
                        l.among("MTP 正在占用内部存储，请稍后重试。", "MTP 正在佔用內部儲存，請稍後重試。", "MTP is still holding internal storage.").into(),
                    ));
                }
            }
            MtpRelease::Stop => {
                self.stop_wifi_transfer(true);
                if let Some(transfer) = self.transfer.take() {
                    self.app.state.file_transfer = false;
                    transfer.stop(true).with_context(|| format!("stop file transfer before {}", spec.name))?;
                }
            }
        }

        let elapsed = started.elapsed().as_millis();
        if elapsed >= 5 {
            let _ = skyward_sys::kmsg(&format!("op preflight ready ({}) in {elapsed} ms", spec.name));
        }
        Ok(None)
    }
}
