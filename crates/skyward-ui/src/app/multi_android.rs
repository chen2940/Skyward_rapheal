use super::{App, Effect, Install, Place, Screen};

pub const MULTI_ANDROID_CAPACITIES: [u64; 5] = [8, 16, 32, 64, 128];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiAndroidPackage {
    pub place: Place,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiAndroidCapacity {
    pub primary_before: u64,
    pub primary_after: u64,
    pub transaction_bytes: u64,
    pub slot: u8,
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MultiAndroidOptions {
    pub label: String,
    pub activate: bool,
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
            Self::CheckData => "Checking primary Data offline before resizing".into(),
            Self::Stage(0) => "Checking the ROM and partition layout".into(),
            Self::Stage(1) => "Shrinking primary Data offline".into(),
            Self::Stage(2) => "Preparing and verifying target partitions".into(),
            Self::Stage(3) => "Writing and checking both GPT copies".into(),
            Self::Stage(4) => "Verification complete".into(),
            Self::Stage(_) => return None,
            Self::Image { name, index, total } => format!("Writing and verifying {name} ({}/{total})", index + 1),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MultiAndroid {
    pub supported: bool,
    pub managed: bool,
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
}

impl App {
    pub fn multi_android_started(&mut self, switch_after: bool) {
        self.state.multi_android.progress = MultiAndroidProgress::Preparing;
        self.state.multi_android.output.clear();
        self.state.multi_android.work = None;
        self.state.multi_android.restart = false;
        self.state.multi_android.switch_after = switch_after;
        self.open(Screen::MultiAndroidWork);
    }

    pub fn multi_android_finished(&mut self, outcome: Result<(), String>, restart: bool) {
        self.state.multi_android.work = Some(outcome);
        self.state.multi_android.restart = restart;
        self.refresh();
    }

    pub(super) fn choose_multi_android_package(&mut self, place: Place, path: String) {
        let multi = &mut self.state.multi_android;
        let label = multi.update_target.and_then(|id| multi.groups.as_ref()?.as_ref().ok()?.iter().find(|group| group.id == id))
            .map(|group| group.label.clone()).unwrap_or_default();
        multi.options = MultiAndroidOptions { label, activate: false };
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
        self.refresh();
        vec![Effect::PlanMultiAndroid { package, data_gib }]
    }

    pub fn set_multi_android_capacity(&mut self, package: &MultiAndroidPackage, data_gib: u64, outcome: Result<MultiAndroidCapacity, String>) {
        let multi = &mut self.state.multi_android;
        if multi.package.as_ref() == Some(package) && multi.data_gib == Some(data_gib) {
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
    use crate::app::{Action, BootCatalog, BootProfile, FileKind, UsbDrive};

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
            [Effect::PlanMultiAndroid { package: package.clone(), data_gib: 32 }]);
        assert!(app.back(0).is_empty());
        assert_eq!(app.screen(), Screen::MultiAndroidPlan);
        app.set_multi_android_capacity(&package, 32, Err("insufficient space".into()));
        assert_eq!(app.state.multi_android.capacity, Some(Err("insufficient space".into())));
        assert_eq!(tap(&mut app, &fonts, &device, Action::MultiAndroidCapacity(16)),
            [Effect::PlanMultiAndroid { package: package.clone(), data_gib: 16 }]);
        assert!(app.state.multi_android.capacity.is_none());
        app.set_multi_android_capacity(&package, 16, Ok(MultiAndroidCapacity {
            primary_before: 128 << 30, primary_after: 106 << 30, transaction_bytes: 353 << 20, slot: 1,
        }));
        app.act(Action::EditMultiAndroidLabel(None), 0);
        app.state.new_name = "MIUI test".into();
        app.act(Action::Type(crate::widgets::Cap::Enter), 0);
        assert_eq!(app.screen(), Screen::MultiAndroidPlan);
        app.act(Action::ToggleMultiAndroidActivate, 0);
        assert_eq!(app.confirmed(crate::app::Confirm::MultiAndroidInstall, 0), [Effect::InstallMultiAndroid {
            package: package.clone(), data_gib: 16, options: MultiAndroidOptions { label: "MIUI test".into(), activate: true },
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

    #[test]
    fn installation_output_stays_on_the_work_page_until_the_next_run() {
        let mut app = App::new(Screen::Install, W, H, PPD);
        app.multi_android_started(false);
        app.multi_android_output("Writing system".into());
        assert_eq!(app.screen(), Screen::MultiAndroidWork);
        app.multi_android_finished(Err("write failed".into()), false);
        assert_eq!(app.state.multi_android.output, ["Writing system"]);
        app.multi_android_started(false);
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
        assert!(frame.hits.iter().any(|hit| hit.action == Action::OpenChoice(crate::app::ChoiceMenu::BootTarget)));
        assert!(frame.hits.iter().any(|hit| hit.action == Action::Open(detail)));
        assert!(tap(&mut app, &fonts, &device, Action::Open(detail)).is_empty());
        assert_eq!(app.screen(), detail);
        assert!(app.frame(&fonts, &device).hits.is_empty());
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
}
