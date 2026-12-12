use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootProvider { KernelSu, Magisk }

impl RootProvider {
    pub fn name(self) -> &'static str {
        match self { Self::KernelSu => "KernelSU", Self::Magisk => "Magisk" }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RootTarget {
    #[default]
    Unchecked,
    Unsupported,
    Android { ksu_ramdisk: bool, ksu_kernel: bool, magisk: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootModule {
    pub id: String,
    pub title: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub disabled: bool,
    pub pending_removal: bool,
    pub invalid_markers: bool,
    pub staged: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleAction {
    SetEnabled(bool),
    Remove,
    CancelRemoval,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RootState {
    pub patch_after_install: bool,
    pub post_install_message: Option<String>,
    pub target: RootTarget,
    pub modules: Option<Vec<RootModule>>,
    pub selected_module: Option<String>,
    pub busy: bool,
    pub synced: Option<(RootProvider, String, String)>,
    pub rollback: bool,
    pub magisk: MagiskStatus,
    pub kernelsu: KernelSuStatus,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KernelSuStatus {
    pub module_version: Option<String>,
    pub managers: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MagiskStatus {
    pub boot_ramdisk: Option<bool>,
    pub patch_version: Option<&'static str>,
    pub zygisk: ZygiskSetting,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ZygiskSetting {
    #[default]
    Unknown,
    NotConfigured,
    Enabled,
    Disabled,
}

impl RootState {
    pub fn android(&self) -> bool { matches!(self.target, RootTarget::Android { .. }) }
}

impl State {
    pub fn selected_root_module(&self) -> Option<&RootModule> {
        let id = self.root.selected_module.as_deref()?;
        self.root.modules.as_ref()?.iter().find(|module| module.id == id)
    }

    pub fn can_change_root_module(&self, module: &RootModule, action: ModuleAction) -> bool {
        self.raphael_boot_switch && self.data.storage_open() && !self.root.busy && !module.invalid_markers
            && match action {
                ModuleAction::Remove => !module.pending_removal,
                ModuleAction::CancelRemoval => module.pending_removal,
                ModuleAction::SetEnabled(enabled) => (!enabled || !module.pending_removal)
                    && enabled == module.disabled,
            }
    }

    pub fn can_select_auto_patch(&self) -> bool {
        self.raphael_boot_switch && !self.root.busy
            && matches!(self.install, Install::Idle | Install::Finished { .. })
    }

    pub fn can_patch_boot(&self) -> bool {
        self.data.storage_open() && !self.root.busy && !self.root.rollback
            && matches!(self.root.target, RootTarget::Android { ksu_ramdisk: false, ksu_kernel: false, magisk: false })
    }

    pub fn can_restore_boot(&self) -> bool {
        self.data.storage_open() && self.root.android() && self.root.rollback && !self.root.busy
    }

    pub fn can_sync_root(&self) -> bool {
        self.root.android() && !self.root.busy && self.data.storage_open()
            && self.wlan.as_ref().and_then(|w| w.joined.as_ref())
                .is_some_and(|joined| matches!(joined.stage, skyward_net::wlan::Stage::Connected(_)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::*;

    #[test]
    fn root_entry_is_below_wlan_and_unsupported_targets_have_no_actions() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Home, W, H, PPD);
        app.state.wlan = Some(skyward_net::wlan::Wlan::default());
        app.state.raphael_boot_switch = true;
        let entry = Action::Open(Screen::Root);
        assert!(spot(&mut app, &f, &i, entry).1 > spot(&mut app, &f, &i, Action::Open(Screen::Wlan)).1);
        assert_eq!(tap(&mut app, &f, &i, entry), vec![Effect::ReadRoot]);
        app.state.root.target = RootTarget::Unsupported;
        app.refresh();
        let provider = Action::Open(Screen::RootProvider(RootProvider::Magisk));
        assert!(!app.frame(&f, &i).hits.iter().any(|h| h.action == provider));
        assert!(app.act(provider, 0).is_empty());
        assert_eq!(app.screen(), Screen::Root);
    }

    #[test]
    fn auto_patch_can_be_selected_before_a_rom_is_present() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Install, W, H, PPD);
        let magisk = Action::AutoPatchMagisk(true);
        assert!(!app.frame(&f, &i).hits.iter().any(|hit| hit.action == magisk));
        app.state.raphael_boot_switch = true;
        app.state.root.target = RootTarget::Unsupported;
        app.refresh();
        assert!(app.frame(&f, &i).hits.iter().any(|hit| hit.action == magisk));
        app.act(magisk, 0);
        assert!(app.state.root.patch_after_install);
        app.state.install = Install::PatchingBoot;
        app.act(Action::AutoPatchMagisk(false), 0);
        assert!(app.state.root.patch_after_install);
        app.state.install = Install::Idle;
        app.act(Action::AutoPatchMagisk(false), 0);
        assert!(!app.state.root.patch_after_install);
    }

    #[test]
    fn modules_are_available_without_boot_detection_and_removal_requires_confirmation() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Root, W, H, PPD);
        app.state.raphael_boot_switch = true;
        app.state.root.target = RootTarget::Unsupported;
        let list = Action::Open(Screen::RootModules);
        assert_eq!(tap(&mut app, &f, &i, list), vec![Effect::ReadRootModules]);
        let select = Action::SelectRootModule(0);
        assert!(app.act(select, 0).is_empty());
        assert!(app.frame(&f, &i).button.is_none());
        assert!(app.frame(&f, &i).hits.iter().any(|hit| hit.action == Action::Open(Screen::Decrypt)));
        app.state.data = Data::Open;
        app.state.root.modules = Some(vec![RootModule {
            id: "sample".into(), title: "Stateful module".into(),
            version: "v2.1".into(), author: "Test author".into(),
            description: "Status=running and this text is not limited to one screen. ".repeat(220),
            disabled: false, pending_removal: false, invalid_markers: false, staged: false,
        }]);
        app.refresh();
        assert_eq!(app.frame(&f, &i).button, Some((widgets::Glyph::Refresh, Action::ReadRootModules)));
        assert_eq!(tap_button(&mut app, &f, &i, 0), vec![Effect::ReadRootModules]);
        assert!(tap(&mut app, &f, &i, select).is_empty());
        assert_eq!(app.screen(), Screen::RootModule);
        assert_eq!(app.frame(&f, &i).title, "Stateful module");
        assert!(app.frame(&f, &i).canvas.h > 3 * H);
        assert!(!app.frame(&f, &i).hits.iter().any(|hit| hit.action == Action::ReadRootModules));
        assert_eq!(tap(&mut app, &f, &i, Action::SetRootModuleEnabled(false)), vec![Effect::ChangeRootModule {
            id: "sample".into(), action: ModuleAction::SetEnabled(false),
        }]);
        assert!(!app.state.selected_root_module().unwrap().disabled);
        app.state.root.busy = true;
        app.refresh();
        let which = Confirm::RemoveRootModule;
        assert!(app.frame(&f, &i).button.is_none());
        assert!(app.confirmed(which, 0).is_empty());
        app.state.root.busy = false;
        app.refresh();
        let track = app.frame(&f, &i).hits.last().unwrap();
        assert_eq!(track.action, Action::Confirm(which));
        let scroll = app.max_scroll();
        scroll_to(&mut app, &f, scroll, 0);
        assert_eq!(tap_button(&mut app, &f, &i, 900), vec![Effect::ReadRootModules]);
        assert!(tap(&mut app, &f, &i, Action::Confirm(which)).is_empty());
        assert_eq!(swipe(&mut app, &f, &i, which), vec![Effect::ChangeRootModule {
            id: "sample".into(), action: ModuleAction::Remove,
        }]);
        assert_eq!(app.screen(), Screen::RootModule);
        app.state.root.modules.as_mut().unwrap()[0].pending_removal = true;
        app.refresh();
        assert!(!app.frame(&f, &i).hits.iter().any(|hit| hit.action == Action::Confirm(which)));
        assert_eq!(tap(&mut app, &f, &i, Action::CancelRootModuleRemoval), vec![Effect::ChangeRootModule {
            id: "sample".into(), action: ModuleAction::CancelRemoval,
        }]);
    }
}
