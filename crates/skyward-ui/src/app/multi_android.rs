use super::{App, Effect, Install, Place, Screen};

pub const MULTI_ANDROID_CAPACITIES: [u64; 5] = [8, 16, 32, 64, 128];
/// System and Vendor sizes a new group may take, in GiB. `None` follows the
/// ROM's images, or the primary system when the ZIP runs its own installer.
pub const MULTI_ANDROID_SYSTEM_SIZES: [Option<u64>; 6] = [None, Some(3), Some(4), Some(5), Some(6), Some(8)];
pub const MULTI_ANDROID_VENDOR_SIZES: [Option<u64>; 6] = [None, Some(1), Some(2), Some(3), Some(5), Some(7)];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiAndroidPackage {
    pub place: Place,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiAndroidCapacity {
    pub primary_free_before: u64,
    pub primary_free_after: u64,
    pub group_bytes: u64,
    pub slot: u8,
    pub system_bytes: u64,
    pub vendor_bytes: u64,
    /// The ZIP's own installer runs against the new group.
    pub script: bool,
    /// AVB and compatibility notes the preflight raised without refusing.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiAndroidGroup {
    pub id: [u8; 16],
    pub slot: u8,
    pub label: String,
    pub active: bool,
    pub primary: bool,
    pub ready: bool,
    pub may_restore_recovery: bool,
    pub data_bytes: u64,
}

/// A shared partition a ZIP installer changed, waiting for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiAndroidFirmware {
    pub name: String,
    pub bytes: u64,
    /// Bootloader-chain firmware: a bad write can need EDL to recover.
    pub boot_chain: bool,
}

/// What happens to captured firmware.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FirmwareChoice {
    #[default]
    None,
    /// Waiting for the user to write or drop it.
    Pending(Vec<MultiAndroidFirmware>),
    /// Being written or dropped.
    Working { apply: bool },
    Written,
    Dropped,
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MultiAndroidOptions {
    pub label: String,
    pub activate: bool,
    /// Chosen System and Vendor sizes in bytes for a new group.
    pub backing: [Option<u64>; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MultiAndroidProgress {
    #[default]
    Preparing,
    CheckData,
    Stage(usize),
    Image { name: &'static str, index: usize, total: usize },
}

impl MultiAndroidProgress {
    pub fn output(self) -> Option<String> {
        Some(match self {
            Self::Preparing => return None,
            Self::CheckData => "Checking primary Data before creating the group".into(),
            Self::Stage(0) => "Checking the ROM and group layout".into(),
            Self::Stage(1) => "Allocating the group's files on primary Data".into(),
            Self::Stage(2) => "Preparing and verifying the group's partitions".into(),
            Self::Stage(3) => "Writing the system's boot images".into(),
            Self::Stage(4) => "Verification complete".into(),
            Self::Stage(_) => return None,
            Self::Image { name, index, total } => format!("Writing and verifying {name} ({}/{total})", index + 1),
        })
    }
}

/// What a multi-Android work page is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MultiAndroidAction {
    #[default]
    Install,
    Update,
    /// Make another system the one that starts.
    Switch,
    Delete,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MultiAndroid {
    pub supported: bool,
    pub managed: bool,
    pub action: MultiAndroidAction,
    pub progress: MultiAndroidProgress,
    pub options: MultiAndroidOptions,
    pub output: Vec<String>,
    pub work: Option<Result<(), String>>,
    pub restart: bool,
    pub switch_after: bool,
    pub update_target: Option<[u8; 16]>,
    pub groups: Option<Result<Vec<MultiAndroidGroup>, String>>,
    pub package: Option<MultiAndroidPackage>,
    pub data_gib: Option<u64>,
    pub capacity: Option<Result<MultiAndroidCapacity, String>>,
    pub firmware: FirmwareChoice,
}

impl App {
    pub fn multi_android_started(&mut self, action: MultiAndroidAction, switch_after: bool) {
        self.state.multi_android.action = action;
        self.state.multi_android.progress = MultiAndroidProgress::Preparing;
        self.state.multi_android.output.clear();
        self.state.multi_android.work = None;
        self.state.multi_android.restart = false;
        self.state.multi_android.switch_after = switch_after;
        self.state.multi_android.firmware = FirmwareChoice::None;
        self.open(Screen::MultiAndroidWork);
    }

    pub fn multi_android_finished(&mut self, outcome: Result<(), String>, restart: bool) {
        if outcome.is_err() {
            // Recovery dropped the staged images with the failed install.
            self.state.multi_android.firmware = FirmwareChoice::None;
        }
        if outcome.is_ok() && self.state.multi_android.action == MultiAndroidAction::Delete {
            // The deleted system's page is under the work page: going back
            // from the work page returns to the list, not to a system gone.
            let len = self.stack.len();
            if len >= 2 && matches!(self.stack[len - 2].0, Screen::MultiAndroidGroup(_)) {
                self.stack.remove(len - 2);
            }
        }
        self.state.multi_android.work = Some(outcome);
        self.state.multi_android.restart = restart;
        self.refresh();
    }

    pub(super) fn choose_multi_android_package(&mut self, place: Place, path: String) {
        let multi = &mut self.state.multi_android;
        let label = multi.update_target.and_then(|id| multi.groups.as_ref()?.as_ref().ok()?.iter().find(|group| group.id == id))
            .map(|group| group.label.clone()).unwrap_or_default();
        multi.options = MultiAndroidOptions { label, activate: false, backing: [None; 2] };
        multi.package = Some(MultiAndroidPackage { place, path });
        multi.data_gib = None;
        multi.capacity = None;
        self.open(Screen::MultiAndroidPlan);
    }

    pub(super) fn plan_multi_android(&mut self, data_gib: u64) -> Vec<Effect> {
        if self.screen() != Screen::MultiAndroidPlan {
            return Vec::new();
        }
        let multi = &mut self.state.multi_android;
        if !multi.supported || !MULTI_ANDROID_CAPACITIES.contains(&data_gib)
            || (multi.data_gib.is_some() && multi.capacity.is_none())
            || !matches!(self.state.install, Install::Idle | Install::Finished { .. })
        {
            return Vec::new();
        }
        let Some(package) = multi.package.clone() else { return Vec::new() };
        multi.data_gib = Some(data_gib);
        multi.capacity = None;
        let backing = multi.options.backing;
        self.refresh();
        vec![Effect::PlanMultiAndroid { package, data_gib, backing }]
    }

    /// Choose the size of the new group's System (0) or Vendor (1) and plan
    /// again with the capacity already picked.
    pub(super) fn choose_multi_android_backing(&mut self, index: usize, gib: Option<u64>) -> Vec<Effect> {
        self.state.clear_choice_menu();
        let sizes = if index == 0 { MULTI_ANDROID_SYSTEM_SIZES } else { MULTI_ANDROID_VENDOR_SIZES };
        if self.screen() != Screen::MultiAndroidPlan || index > 1 || !sizes.contains(&gib)
            || self.state.multi_android.update_target.is_some() {
            return Vec::new();
        }
        let multi = &mut self.state.multi_android;
        if multi.data_gib.is_some() && multi.capacity.is_none() {
            return Vec::new();
        }
        multi.options.backing[index] = gib.map(|gib| gib << 30);
        match multi.data_gib {
            Some(data_gib) => {
                multi.data_gib = None;
                self.plan_multi_android(data_gib)
            }
            None => {
                self.refresh();
                Vec::new()
            }
        }
    }

    pub fn set_multi_android_capacity(&mut self, package: &MultiAndroidPackage, data_gib: u64, backing: [Option<u64>; 2], outcome: Result<MultiAndroidCapacity, String>) {
        let multi = &mut self.state.multi_android;
        if multi.package.as_ref() == Some(package) && multi.data_gib == Some(data_gib) && multi.options.backing == backing {
            multi.capacity = Some(outcome);
            self.refresh();
        }
    }

    pub fn set_multi_android_groups(&mut self, outcome: Result<Vec<MultiAndroidGroup>, String>) {
        self.state.multi_android.groups = Some(outcome);
        self.refresh();
    }

    pub fn multi_android_output(&mut self, line: String) {
        let output = &mut self.state.multi_android.output;
        if output.len() == super::SCRIPT_LINES {
            output.remove(0);
        }
        output.push(line);
        self.refresh();
    }

    pub fn multi_android_firmware(&mut self, parts: Vec<MultiAndroidFirmware>) {
        self.state.multi_android.firmware = FirmwareChoice::Pending(parts);
        self.refresh();
    }

    pub fn multi_android_firmware_done(&mut self, outcome: Result<bool, String>) {
        self.state.multi_android.firmware = match outcome {
            Ok(true) => FirmwareChoice::Written,
            Ok(false) => FirmwareChoice::Dropped,
            Err(error) => FirmwareChoice::Failed(error),
        };
        self.refresh();
    }

    /// The firmware choice blocks leaving the page and restarting until
    /// the user has made it.
    pub fn multi_android_firmware_pending(&self) -> bool {
        matches!(self.state.multi_android.firmware, FirmwareChoice::Pending(_) | FirmwareChoice::Working { .. })
    }

    pub(super) fn decide_multi_android_firmware(&mut self, apply: bool) -> Vec<Effect> {
        let on_page = self.screen() == Screen::MultiAndroidWork;
        let multi = &mut self.state.multi_android;
        if !on_page || !matches!(multi.work, Some(Ok(()))) || !matches!(multi.firmware, FirmwareChoice::Pending(_)) {
            return Vec::new();
        }
        multi.firmware = FirmwareChoice::Working { apply };
        self.refresh();
        vec![Effect::MultiAndroidFirmware { apply }]
    }

    pub fn multi_android_label_saved(&mut self, now: u64) {
        if matches!(self.screen(), Screen::MultiAndroidLabel(Some(_))) {
            self.back(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::{H, LISTED, PPD, W, entry, fonts, info, tap};
    use crate::app::{Action, BootCatalog, BootProfile, ChoiceMenu, FileKind, UsbDrive};

    #[test]
    fn secondary_package_selection_stays_out_of_the_normal_installer() {
        let (fonts, device) = (fonts(), info());
        let mut app = App::new(Screen::Install, W, H, PPD);
        app.state.multi_android.supported = true;
        app.state.usb_drive = Some(UsbDrive::Shown);
        let picker = Screen::Choose(Place::UsbDrive);
        assert!(tap(&mut app, &fonts, &device, Action::Open(Screen::MultiAndroidSource)).is_empty());
        assert_eq!(tap(&mut app, &fonts, &device, Action::Open(picker)), [Effect::ReadPlace(Place::UsbDrive, String::new())]);
        app.set_place(Place::UsbDrive, String::new(), Ok(vec![entry("rom.zip", FileKind::File)]), LISTED);
        assert!(tap(&mut app, &fonts, &device, Action::ChooseEntry(0)).is_empty());
        assert_eq!(app.screen(), Screen::MultiAndroidPlan);
        assert_eq!(app.state.install, Install::Idle);
        let package = MultiAndroidPackage { place: Place::UsbDrive, path: "rom.zip".into() };
        assert_eq!(tap(&mut app, &fonts, &device, Action::MultiAndroidCapacity(32)),
            [Effect::PlanMultiAndroid { package: package.clone(), data_gib: 32, backing: [None; 2] }]);
        assert!(app.back(0).is_empty());
        assert_eq!(app.screen(), Screen::MultiAndroidPlan);
        app.set_multi_android_capacity(&package, 32, [None; 2], Err("insufficient space".into()));
        assert_eq!(app.state.multi_android.capacity, Some(Err("insufficient space".into())));
        assert_eq!(tap(&mut app, &fonts, &device, Action::MultiAndroidCapacity(16)),
            [Effect::PlanMultiAndroid { package: package.clone(), data_gib: 16, backing: [None; 2] }]);
        assert!(app.state.multi_android.capacity.is_none());
        app.set_multi_android_capacity(&package, 16, [None; 2], Ok(capacity()));
        app.act(Action::EditMultiAndroidLabel(None), 0);
        app.state.new_name = "MIUI test".into();
        app.act(Action::Type(crate::widgets::Cap::Enter), 0);
        assert_eq!(app.screen(), Screen::MultiAndroidPlan);
        app.act(Action::ToggleMultiAndroidActivate, 0);
        assert_eq!(app.confirmed(crate::app::Confirm::MultiAndroidInstall, 0), [Effect::InstallMultiAndroid {
            package: package.clone(), data_gib: 16, options: MultiAndroidOptions { label: "MIUI test".into(), activate: true, backing: [None; 2] },
        }]);
        assert!(app.back(0).is_empty());
        assert_eq!(app.screen(), picker);
        assert!(app.state.multi_android.package.is_none());
        app.back(0);
        app.back(0);
        assert_eq!(app.screen(), Screen::Install);
        tap(&mut app, &fonts, &device, Action::Open(picker));
        assert_eq!(tap(&mut app, &fonts, &device, Action::ChooseEntry(0)),
            [Effect::InstallFile(Place::UsbDrive, "rom.zip".into())]);
    }

    fn capacity() -> MultiAndroidCapacity {
        MultiAndroidCapacity {
            primary_free_before: 128 << 30, primary_free_after: 106 << 30, group_bytes: 22 << 30, slot: 1,
            system_bytes: 5 << 30, vendor_bytes: 7 << 30, script: true, notes: vec!["vbmeta AVB flags 0x2".into()],
        }
    }

    #[test]
    fn backing_choices_replan_with_the_selected_capacity_and_reach_the_install() {
        let (fonts, device) = (fonts(), info());
        let mut app = App::new(Screen::Install, W, H, PPD);
        app.state.multi_android.supported = true;
        app.state.usb_drive = Some(UsbDrive::Shown);
        tap(&mut app, &fonts, &device, Action::Open(Screen::MultiAndroidSource));
        tap(&mut app, &fonts, &device, Action::Open(Screen::Choose(Place::UsbDrive)));
        app.set_place(Place::UsbDrive, String::new(), Ok(vec![entry("oos.zip", FileKind::File)]), LISTED);
        tap(&mut app, &fonts, &device, Action::ChooseEntry(0));
        assert_eq!(app.screen(), Screen::MultiAndroidPlan);
        let package = MultiAndroidPackage { place: Place::UsbDrive, path: "oos.zip".into() };
        let frame = app.frame(&fonts, &device);
        assert!(frame.hits.iter().any(|hit| hit.action == Action::OpenChoice(ChoiceMenu::MultiAndroidBacking(1))));
        // Before a Data capacity is picked a size choice only records itself.
        assert!(app.act(Action::MultiAndroidBacking(0, Some(5)), 0).is_empty());
        assert!(app.act(Action::MultiAndroidBacking(0, Some(9)), 0).is_empty(), "sizes outside the list are ignored");
        assert_eq!(app.state.multi_android.options.backing, [Some(5 << 30), None]);
        assert_eq!(tap(&mut app, &fonts, &device, Action::MultiAndroidCapacity(16)),
            [Effect::PlanMultiAndroid { package: package.clone(), data_gib: 16, backing: [Some(5 << 30), None] }]);
        assert!(app.act(Action::MultiAndroidBacking(1, Some(7)), 0).is_empty(), "no new plan while one is pending");
        app.set_multi_android_capacity(&package, 16, [None; 2], Ok(capacity()));
        assert!(app.state.multi_android.capacity.is_none(), "a stale answer is ignored");
        app.set_multi_android_capacity(&package, 16, [Some(5 << 30), None], Ok(capacity()));
        assert_eq!(app.act(Action::MultiAndroidBacking(1, Some(7)), 0),
            [Effect::PlanMultiAndroid { package: package.clone(), data_gib: 16, backing: [Some(5 << 30), Some(7 << 30)] }]);
        app.set_multi_android_capacity(&package, 16, [Some(5 << 30), Some(7 << 30)], Ok(capacity()));
        let backing = [Some(5 << 30), Some(7 << 30)];
        assert_eq!(app.confirmed(crate::app::Confirm::MultiAndroidInstall, 0), [Effect::InstallMultiAndroid {
            package, data_gib: 16, options: MultiAndroidOptions { label: String::new(), activate: false, backing },
        }]);
    }

    #[test]
    fn captured_firmware_waits_for_a_choice_before_restart() {
        use crate::app::Confirm;
        let (fonts, device) = (fonts(), info());
        let mut app = App::new(Screen::Install, W, H, PPD);
        app.multi_android_started(MultiAndroidAction::Install, false);
        let parts = vec![
            MultiAndroidFirmware { name: "xbl".into(), bytes: 3584 << 10, boot_chain: true },
            MultiAndroidFirmware { name: "modem".into(), bytes: 180 << 20, boot_chain: false },
        ];
        app.multi_android_firmware(parts);
        assert!(app.confirmed(Confirm::MultiAndroidFirmware, 0).is_empty(), "no choice before the install finishes");
        app.multi_android_finished(Ok(()), true);
        let frame = app.frame(&fonts, &device);
        assert!(frame.hits.iter().any(|hit| hit.action == Action::Confirm(Confirm::MultiAndroidFirmware)));
        assert!(frame.hits.iter().any(|hit| hit.action == Action::DropMultiAndroidFirmware));
        assert!(!frame.hits.iter().any(|hit| hit.action == Action::RestartMultiAndroid), "restart waits for the choice");
        assert!(app.act(Action::RestartMultiAndroid, 0).is_empty());
        assert!(app.back(0).is_empty());
        assert_eq!(app.screen(), Screen::MultiAndroidWork);

        assert_eq!(app.confirmed(Confirm::MultiAndroidFirmware, 0), [Effect::MultiAndroidFirmware { apply: true }]);
        assert!(app.act(Action::DropMultiAndroidFirmware, 0).is_empty(), "one choice at a time");
        app.multi_android_firmware_done(Ok(true));
        assert_eq!(app.state.multi_android.firmware, FirmwareChoice::Written);
        let frame = app.frame(&fonts, &device);
        assert!(frame.hits.iter().any(|hit| hit.action == Action::RestartMultiAndroid));

        app.multi_android_started(MultiAndroidAction::Install, false);
        assert_eq!(app.state.multi_android.firmware, FirmwareChoice::None);
        app.multi_android_firmware(vec![MultiAndroidFirmware { name: "dsp".into(), bytes: 64 << 20, boot_chain: false }]);
        app.multi_android_finished(Ok(()), false);
        assert_eq!(app.act(Action::DropMultiAndroidFirmware, 0), [Effect::MultiAndroidFirmware { apply: false }]);
    }

    #[test]
    fn installation_output_stays_on_the_work_page_until_the_next_run() {
        let mut app = App::new(Screen::Install, W, H, PPD);
        app.multi_android_started(MultiAndroidAction::Install, false);
        app.multi_android_output("Writing system".into());
        assert_eq!(app.screen(), Screen::MultiAndroidWork);
        app.multi_android_finished(Err("write failed".into()), false);
        assert_eq!(app.state.multi_android.output, ["Writing system"]);
        app.multi_android_started(MultiAndroidAction::Install, false);
        assert!(app.state.multi_android.output.is_empty());
    }

    #[test]
    fn physical_groups_and_boot_profiles_have_distinct_actions() {
        let (fonts, device) = (fonts(), info());
        let mut app = App::new(Screen::BootSwitch, W, H, PPD);
        app.state.raphael_boot_switch = true;
        app.state.multi_android.supported = true;
        app.set_boot_targets(BootCatalog {
            profiles: vec![BootProfile { name: "setboot".into(), with_dtbo: false, revision: None }],
            ..Default::default()
        });
        let id = [9; 16];
        app.set_multi_android_groups(Ok(vec![MultiAndroidGroup {
            id, slot: 1, label: String::new(), active: false, primary: false, ready: false, may_restore_recovery: false, data_bytes: 16 << 30,
        }]));
        let detail = Screen::MultiAndroidGroup(id);
        let frame = app.frame(&fonts, &device);
        assert!(frame.hits.iter().any(|hit| hit.action == Action::Open(detail)));
        assert!(!frame.hits.iter().any(|hit| hit.action == Action::OpenChoice(ChoiceMenu::BootTarget)),
            "the old boot profile picker stays off the system list");
        assert_eq!(tap(&mut app, &fonts, &device, Action::Open(Screen::BootProfiles)), [Effect::ReadBootTargets]);
        assert!(app.frame(&fonts, &device).hits.iter().any(|hit| hit.action == Action::OpenChoice(ChoiceMenu::BootTarget)));
        assert_eq!(app.back(0), [Effect::ReadBootTargets]);
        assert_eq!(app.screen(), Screen::BootSwitch);
        assert!(tap(&mut app, &fonts, &device, Action::Open(detail)).is_empty());
        assert_eq!(app.screen(), detail);
        assert!(!app.frame(&fonts, &device).hits.iter().any(|hit| hit.action == Action::OpenChoice(ChoiceMenu::BootTarget)));
        assert_eq!(app.back(0), [Effect::ReadBootTargets]);
    }

    #[test]
    fn an_incomplete_secondary_allows_reinstall_and_delete_but_not_activation() {
        use crate::app::Confirm;
        let (fonts, device) = (fonts(), info());
        let id = [7; 16];
        let mut app = App::new(Screen::MultiAndroidGroup(id), W, H, PPD);
        app.state.multi_android.supported = true;
        app.state.multi_android.managed = true;
        app.set_multi_android_groups(Ok(vec![MultiAndroidGroup {
            id, slot: 2, label: "Test ROM".into(), active: false, primary: false, ready: false, may_restore_recovery: false, data_bytes: 16 << 30,
        }]));
        let frame = app.frame(&fonts, &device);
        assert!(frame.hits.iter().any(|hit| hit.action == Action::ChooseMultiAndroidUpdate(id)));
        assert!(frame.hits.iter().any(|hit| hit.action == Action::Confirm(Confirm::MultiAndroidManage(true))));
        assert!(app.confirmed(Confirm::MultiAndroidManage(false), 0).is_empty());
        assert_eq!(app.confirmed(Confirm::MultiAndroidManage(true), 0), [Effect::ManageMultiAndroid { id, delete: true }]);
    }

    fn group(id: u8, slot: u8, label: &str, active: bool, primary: bool, ready: bool) -> MultiAndroidGroup {
        MultiAndroidGroup { id: [id; 16], slot, label: label.into(), active, primary, ready, may_restore_recovery: false, data_bytes: 16 << 30 }
    }

    #[test]
    fn a_system_page_switches_and_restarts_into_the_system_chosen() {
        use crate::app::{Confirm, Target};
        let (fonts, device) = (fonts(), info());
        let id = [5; 16];
        let mut app = App::new(Screen::MultiAndroidGroup(id), W, H, PPD);
        app.state.multi_android.supported = true;
        app.state.multi_android.managed = true;
        app.set_multi_android_groups(Ok(vec![
            group(1, 0, "", true, true, true),
            group(5, 1, "MIUI", false, false, true),
        ]));
        let frame = app.frame(&fonts, &device);
        assert!(frame.hits.iter().any(|hit| hit.action == Action::Confirm(Confirm::MultiAndroidManage(false))));
        assert!(frame.hits.iter().any(|hit| hit.action == Action::Confirm(Confirm::MultiAndroidManage(true))));
        assert_eq!(app.confirmed(Confirm::MultiAndroidManage(false), 0), [Effect::ManageMultiAndroid { id, delete: false }]);
        app.multi_android_started(MultiAndroidAction::Switch, true);
        app.state.multi_android.progress = MultiAndroidProgress::Stage(3);
        app.refresh();
        assert!(app.frame(&fonts, &device).hits.is_empty(), "no button while the switch is under way");
        app.multi_android_finished(Ok(()), false);
        let frame = app.frame(&fonts, &device);
        assert!(frame.hits.iter().any(|hit| hit.action == Action::RebootTo(Target::System)));
        assert!(!frame.hits.iter().any(|hit| hit.action == Action::RestartMultiAndroid));
    }

    #[test]
    fn deleting_a_secondary_returns_to_the_system_list_whatever_else_starts() {
        use crate::app::Confirm;
        let (fonts, device) = (fonts(), info());
        let id = [6; 16];
        let mut app = App::new(Screen::BootSwitch, W, H, PPD);
        app.state.multi_android.supported = true;
        app.state.multi_android.managed = true;
        app.set_multi_android_groups(Ok(vec![
            group(1, 0, "", false, true, true),
            group(5, 1, "OriginOS", true, false, true),
            group(6, 2, "MIUI", false, false, true),
        ]));
        app.open(Screen::MultiAndroidGroup(id));
        let frame = app.frame(&fonts, &device);
        assert!(frame.hits.iter().any(|hit| hit.action == Action::Confirm(Confirm::MultiAndroidManage(true))),
            "an inactive secondary can be deleted while another one starts");
        assert_eq!(app.confirmed(Confirm::MultiAndroidManage(true), 0), [Effect::ManageMultiAndroid { id, delete: true }]);
        app.multi_android_started(MultiAndroidAction::Delete, false);
        app.multi_android_finished(Ok(()), false);
        let frame = app.frame(&fonts, &device);
        assert!(frame.hits.iter().any(|hit| hit.action == Action::Back));
        assert_eq!(app.back(0), [Effect::ReadBootTargets]);
        assert_eq!(app.screen(), Screen::BootSwitch, "the deleted system's page is gone");
    }

    #[test]
    fn the_system_list_marks_what_starts_and_opens_each_system() {
        let (fonts, device) = (fonts(), info());
        let mut app = App::new(Screen::BootSwitch, W, H, PPD);
        app.state.raphael_boot_switch = true;
        app.state.multi_android.supported = true;
        app.state.multi_android.managed = true;
        app.set_multi_android_groups(Ok(vec![
            group(1, 0, "", true, true, true),
            group(5, 1, "MIUI", false, false, true),
        ]));
        let frame = app.frame(&fonts, &device);
        assert!(frame.hits.iter().any(|hit| hit.action == Action::Open(Screen::MultiAndroidGroup([5; 16]))));
        assert!(frame.hits.iter().any(|hit| hit.action == Action::Open(Screen::BootProfiles)));
    }

    #[test]
    fn a_systems_file_manager_opens_its_own_files() {
        let (fonts, device) = (fonts(), info());
        let id = [5; 16];
        let mut app = App::new(Screen::MultiAndroidGroup(id), W, H, PPD);
        app.state.data = crate::app::Data::Open;
        app.state.multi_android.supported = true;
        app.state.multi_android.managed = true;
        app.set_multi_android_groups(Ok(vec![
            group(1, 0, "", true, true, true),
            group(5, 1, "MIUI", false, false, true),
        ]));
        let frame = app.frame(&fonts, &device);
        assert!(frame.hits.iter().any(|hit| hit.action == Action::BrowseGroupFiles(id)));
        assert_eq!(tap(&mut app, &fonts, &device, Action::BrowseGroupFiles(id)), [Effect::ReadDir("/data/skyward/systems/b".into())]);
        assert_eq!(app.screen(), Screen::Files);
        assert_eq!(app.state.file_location, crate::app::FileLocation::Root);

        let primary = [1; 16];
        let mut app = App::new(Screen::MultiAndroidGroup(primary), W, H, PPD);
        app.state.data = crate::app::Data::Open;
        app.state.multi_android.supported = true;
        app.state.multi_android.managed = true;
        app.set_multi_android_groups(Ok(vec![group(1, 0, "", true, true, true)]));
        assert_eq!(tap(&mut app, &fonts, &device, Action::BrowseGroupFiles(primary)), [Effect::ReadDir("/sdcard".into())]);
        assert_eq!(app.state.file_location, crate::app::FileLocation::Storage);
    }
}
