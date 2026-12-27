//! The page that gives the data partition's files their SELinux labels.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvbStatus {
    pub checks: skyward_install::commands::VbmetaChecks,
    pub unlocked: Option<bool>,
}

impl AvbStatus {
    pub fn can_disable(self) -> bool {
        self.unlocked == Some(true) && (self.checks.verity || self.checks.verification)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProtectionStatus {
    pub unlocked: Option<bool>,
    pub recovery_files_found: usize,
    pub recovery_files_neutralized: usize,
    pub rom_mounted: bool,
    pub avb_targets: usize,
    pub avb_enabled: bool,
}

impl ProtectionStatus {
    pub fn can_run(self, prevent_stock_recovery: bool, auto_disable_avb: bool) -> bool {
        prevent_stock_recovery || auto_disable_avb
    }
}

/// Giving the data partition's files their SELinux labels, as its page
/// shows it: how far it has come and how it ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelabelJob {
    /// Entries looked at and how many there are, 0 while they are still
    /// counted, and how many took a new label.
    pub checked: u64,
    pub total: u64,
    pub changed: u64,
    pub outcome: Option<JobEnd>,
    /// Stopping was asked for and is under way.
    pub stopping: bool,
}

impl App {
    /// Giving the data partition's files their labels has started: its page
    /// follows how far it comes.
    pub fn relabel_started(&mut self) {
        self.state.relabel = Some(RelabelJob::default());
        self.refresh();
    }

    /// How far giving the data partition's files their labels has come:
    /// entries looked at, of how many, and how many took a new label.
    pub fn relabel_progress(&mut self, checked: u64, total: u64, changed: u64) {
        let job = self.state.relabel.as_mut().expect("only work under way moves on");
        (job.checked, job.total, job.changed) = (checked, total, changed);
        if self.screen() == Screen::Relabel {
            self.refresh();
        }
    }

    /// Giving the data partition's files their labels has ended: its page
    /// says how, lit for the user to read.
    pub fn relabel_ended(&mut self, end: JobEnd, now: u64) {
        let job = self.state.relabel.as_mut().expect("only work under way ends");
        job.stopping = false;
        job.outcome = Some(end);
        self.wake(now);
        self.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::*;

    #[test]
    fn raphael_security_pages_read_status_and_confirm_changes() {
        let (fonts, info) = (fonts(), info());
        let mut app = App::new(Screen::Advanced, W, H, PPD);
        app.state.raphael_security = true;
        assert_eq!(tap(&mut app, &fonts, &info, Action::Open(Screen::Avb)), vec![Effect::ReadAvb]);

        let checks = skyward_install::commands::VbmetaChecks { verity: true, verification: false };
        app.state.avb = Some(Ok(AvbStatus { checks, unlocked: Some(false) }));
        app.refresh();
        assert!(!app.frame(&fonts, &info).hits.iter().any(|hit| hit.action == Action::Confirm(Confirm::DisableAvb)));
        app.state.avb = Some(Ok(AvbStatus { checks, unlocked: Some(true) }));
        app.refresh();
        assert_eq!(swipe(&mut app, &fonts, &info, Confirm::DisableAvb), vec![Effect::DisableAvb]);
        tap_back(&mut app, &fonts, &info, 2000);
        assert_eq!(app.screen(), Screen::Advanced);

        assert_eq!(tap_at(&mut app, &fonts, &info, Action::Open(Screen::Selinux), 3000), vec![Effect::ReadSelinux]);
        app.state.selinux = Some(Ok(false));
        app.refresh();
        assert_eq!(swipe(&mut app, &fonts, &info, Confirm::SetSelinux(true)), vec![Effect::SetSelinux(true)]);
        assert_eq!(tap_at(&mut app, &fonts, &info, Action::Open(Screen::Relabel), 4000), vec![]);
        assert_eq!(app.screen(), Screen::Relabel);
        app.state.data = Data::Mounted;
        app.refresh();
        assert_eq!(swipe(&mut app, &fonts, &info, Confirm::Relabel), vec![Effect::Relabel]);
    }

    #[test]
    fn recovery_protect_page_toggles_switches_and_runs_manually() {
        let (fonts, info) = (fonts(), info());
        let mut app = App::new(Screen::Advanced, W, H, PPD);
        assert_eq!(tap(&mut app, &fonts, &info, Action::Open(Screen::RecoveryProtect)), vec![Effect::ReadRecoveryProtect]);
        assert!(app.state.prevent_stock_recovery);
        assert!(!app.state.auto_disable_avb);

        app.state.recovery_protect = Some(Ok(ProtectionStatus {
            unlocked: Some(true),
            recovery_files_found: 2,
            recovery_files_neutralized: 0,
            rom_mounted: true,
            avb_targets: 1,
            avb_enabled: true,
        }));
        app.refresh();
        assert_eq!(swipe(&mut app, &fonts, &info, Confirm::RunRecoveryProtect), vec![Effect::RunRecoveryProtect]);

        // Toggle auto-disable AVB on and prevent stock recovery off.
        tap_at(&mut app, &fonts, &info, Action::Toggle(Switch::AutoDisableAvb), 2000);
        assert!(app.state.auto_disable_avb);
        tap_at(&mut app, &fonts, &info, Action::Toggle(Switch::PreventStockRecovery), 3000);
        assert!(!app.state.prevent_stock_recovery);
        // Still runnable because auto_disable_avb is enabled.
        assert_eq!(swipe(&mut app, &fonts, &info, Confirm::RunRecoveryProtect), vec![Effect::RunRecoveryProtect]);

        // Turning both off hides the manual swipe control.
        tap_at(&mut app, &fonts, &info, Action::Toggle(Switch::AutoDisableAvb), 5000);
        assert!(!app.state.prevent_stock_recovery && !app.state.auto_disable_avb);
        assert!(!app.frame(&fonts, &info).hits.iter().any(|hit| hit.action == Action::Confirm(Confirm::RunRecoveryProtect)));

        // Settings round-trip preserves both switches.
        app.state.prevent_stock_recovery = false;
        app.state.auto_disable_avb = true;
        let saved = crate::settings::Settings::of(&app.state);
        let decoded = crate::settings::Settings::read(&saved.text()).unwrap();
        let mut restored = State::default();
        decoded.apply(&mut restored);
        assert!(!restored.prevent_stock_recovery);
        assert!(restored.auto_disable_avb);
    }
}
