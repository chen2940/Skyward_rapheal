use super::Pages;
use anyhow::{Context, Result, ensure};
use skyward_install::commands::{disable_vbmeta_checks, vbmeta_checks};
use skyward_ui::app::AvbStatus;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

const ENFORCE: &str = "/sys/fs/selinux/enforce";

fn vbmeta() -> Result<PathBuf> {
    ensure!(skyward_block::slot_suffix()?.is_none(), "Raphael requires unslotted vbmeta");
    crate::raphael_parts::device("vbmeta")
}

fn unlocked() -> Option<bool> {
    let device = skyward_sys::prop("ro.boot.vbmeta.device_state");
    let flash = skyward_sys::prop("ro.boot.flash.locked");
    match (device.as_deref(), flash.as_deref()) {
        (Some("locked"), _) | (_, Some("1")) => Some(false),
        (Some("unlocked"), _) | (None, Some("0")) => Some(true),
        _ => None,
    }
}

fn enforcing() -> Result<bool> {
    match fs::read_to_string(ENFORCE).context("read Recovery SELinux mode")?.trim() {
        "1" => Ok(true),
        "0" => Ok(false),
        mode => anyhow::bail!("unknown Recovery SELinux mode: {mode}"),
    }
}

fn set_enforcing(want: bool) -> Result<()> {
    if enforcing()? != want {
        let mut file = OpenOptions::new().write(true).open(ENFORCE).context("open Recovery SELinux mode for writing")?;
        file.write_all(if want { b"1" } else { b"0" }).context("write Recovery SELinux mode")?;
    }
    ensure!(enforcing()? == want, "Recovery SELinux mode did not change");
    Ok(())
}

impl Pages<'_> {
    pub(super) fn read_avb(&mut self) {
        let status = || Ok(AvbStatus { checks: vbmeta_checks(&vbmeta()?)?, unlocked: unlocked() });
        self.app.state.avb = Some(status().map_err(|error: anyhow::Error| format!("{error:#}")));
        self.app.refresh();
    }

    pub(super) fn disable_avb(&mut self, now: u64) {
        if let Some(reason) = self.op_blocker(false) {
            self.app.report(reason, now);
            return;
        }
        let disable = || -> Result<()> {
            disable_vbmeta_checks(&vbmeta()?, unlocked() == Some(true)).context("disable AVB on Raphael")
        };
        if let Err(error) = disable() {
            self.app.report(&format!("{error:#}"), now);
        }
        self.read_avb();
    }

    pub(super) fn read_selinux(&mut self) {
        self.app.state.selinux = Some(enforcing().map_err(|error| format!("{error:#}")));
        self.app.refresh();
    }

    pub(super) fn set_selinux(&mut self, enforcing: bool, now: u64) {
        if let Some(reason) = self.op_blocker(false) {
            self.app.report(reason, now);
            return;
        }
        if let Err(error) = set_enforcing(enforcing) {
            self.app.report(&format!("{error:#}"), now);
        }
        self.read_selinux();
    }

    pub(super) fn read_recovery_protect(&mut self) {
        self.app.state.recovery_protect = Some(
            crate::recovery_protect::inspect_status().map_err(|error| format!("{error:#}")),
        );
        self.app.refresh();
    }

    pub(super) fn run_recovery_protect(&mut self, now: u64) {
        if let Some(reason) = self.op_blocker(false) {
            self.app.report(reason, now);
            return;
        }
        let prevent = self.app.state.prevent_stock_recovery;
        let avb = self.app.state.auto_disable_avb;
        if !prevent && !avb {
            return;
        }
        let boot_blocker = if avb { self.main_system_blocker(crate::raphael_resize::multi_system::MainAccess::Boot) } else { None };
        let report = crate::recovery_protect::apply(prevent, avb && boot_blocker.is_none());
        let lang = self.app.state.lang;
        let mut parts = Vec::new();
        if !report.recovery_patched.is_empty() {
            parts.push(match lang {
                skyward_ui::Lang::Hans => format!("已屏蔽 {} 个原厂覆盖文件", report.recovery_patched.len()),
                skyward_ui::Lang::Hant => format!("已停用 {} 個原廠覆蓋檔案", report.recovery_patched.len()),
                _ => format!("Neutralized {} stock recovery file(s)", report.recovery_patched.len()),
            });
        }
        if !report.recovery_skipped_ro.is_empty() {
            parts.push(match lang {
                skyward_ui::Lang::Hans => format!("{} 个文件位于只读分区无法修改", report.recovery_skipped_ro.len()),
                skyward_ui::Lang::Hant => format!("{} 個檔案位於唯讀分割區無法修改", report.recovery_skipped_ro.len()),
                _ => format!("{} file(s) on read-only filesystem", report.recovery_skipped_ro.len()),
            });
        }
        if !report.avb_patched.is_empty() {
            let names = report.avb_patched.join(", ");
            parts.push(match lang {
                skyward_ui::Lang::Hans => format!("已关闭 AVB: {names}"),
                skyward_ui::Lang::Hant => format!("已關閉 AVB: {names}"),
                _ => format!("Disabled AVB on {names}"),
            });
        } else if report.avb_locked {
            parts.push(lang.among(
                "启动加载器未解锁，已跳过关闭 AVB",
                "開機載入器未解鎖，已略過關閉 AVB",
                "Bootloader is locked; skipped AVB disable",
            ).into());
        }
        if !report.errors.is_empty() {
            parts.push(report.errors.join("; "));
        }
        if let Some(reason) = boot_blocker {
            parts.push(reason);
        }
        if parts.is_empty() {
            parts.push(lang.among(
                "检测完成，无需修改。",
                "偵測完成，無需修改。",
                "Check complete; no changes needed.",
            ).into());
        }
        self.app.report(&parts.join("；"), now);
        self.read_recovery_protect();
    }

    pub(super) fn auto_recovery_protect(&mut self) {
        let prevent = self.app.state.prevent_stock_recovery;
        let avb = self.app.state.auto_disable_avb
            && self.main_system_blocker(crate::raphael_resize::multi_system::MainAccess::Boot).is_none();
        if prevent || avb {
            let _ = crate::recovery_protect::apply(prevent, avb);
        }
    }
}
