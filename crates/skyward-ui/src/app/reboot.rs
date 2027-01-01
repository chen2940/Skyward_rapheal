//! The reboot page and the fastboot page: where the phone leaves for, and
//! how fastboot stands.

use super::*;

/// Where the reboot page sends the device, in the order it lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    System,
    Recovery,
    Fastboot,
    Bootloader,
    Edl,
    PowerOff,
}

pub const TARGETS: [Target; 6] = [Target::System, Target::Recovery, Target::Fastboot, Target::Bootloader, Target::Edl, Target::PowerOff];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootProfile {
    pub name: String,
    pub with_dtbo: bool,
    pub revision: Option<[u8; 32]>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BootCatalog {
    pub profiles: Vec<BootProfile>,
    pub current: Option<String>,
    pub last: Option<String>,
}

pub const BOOT_TARGET_FOLDER: &str = "Skyward/Boot";
pub const SETBOOT_CONFIG: &str = "/data/setboot/file.txt";

/// Where the fastboot page goes, in the order it lists them: the volume
/// keys move between them and the power key takes one.
pub const FASTBOOT_CHOICES: [(Text, Action); 4] = [
    (texts::installed::REBOOT_TO_SYSTEM, Action::RebootTo(Target::System)),
    (texts::afterwards::ENTER_RECOVERY, Action::EnterRecovery),
    (texts::fastboot::REBOOT_TO_BOOTLOADER, Action::RebootTo(Target::Bootloader)),
    (texts::reboot::target::POWER_OFF, Action::RebootTo(Target::PowerOff)),
];

/// How far a computer has the USB port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbLink {
    /// No cable, or nothing answering at its other end.
    Unplugged,
    /// Plugged in, with the computer still setting the port up.
    Connecting,
    /// Set up by the computer, which can send commands.
    Connected,
}

/// Fastboot as its page shows it: whether the phone's fastbootd runs and
/// how far a computer has the port, as the runtime last read them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fastboot {
    pub running: bool,
    pub link: UsbLink,
}

impl App {
    pub fn find_boot_targets(&mut self) {
        self.set_boot_targets(BootCatalog::default());
        self.state.boot_discovering = self.state.raphael_boot_switch && self.state.data.storage_open();
    }

    pub fn set_boot_targets(&mut self, catalog: BootCatalog) {
        self.state.boot_discovering = false;
        self.state.boot_catalog = catalog;
        self.state.boot_target = None;
        self.state.confirm = 0.0;
        self.refresh();
    }

    pub fn set_current_boot(&mut self, current: Option<String>) {
        if matches!(self.screen(), Screen::BootSwitch | Screen::BootProfiles) && self.state.boot_catalog.current != current {
            self.state.boot_catalog.current = current;
            self.refresh();
        }
    }

    /// The runtime read whether fastbootd runs and how far a computer has
    /// the port: keep it and show it if it changed.
    pub fn set_fastboot(&mut self, running: bool, link: UsbLink) {
        let now = Fastboot { running, link };
        if self.state.fastboot != now {
            self.state.fastboot = now;
            self.refresh();
        }
    }

    /// Fastboot has stopped and the recovery is up: its pages start again
    /// from the home page, which nothing can go back from to fastboot.
    pub fn enter_recovery(&mut self) {
        self.stack = vec![(Screen::Home, 0.0, Focus::Unset)];
        self.settle_page();
        self.refresh();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn boot_switch_requires_a_ready_target_and_explicit_swipe() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Reboot, W, H, PPD);
        let entry = Action::Open(Screen::BootSwitch);
        assert!(!app.frame(&f, &i).hits.iter().any(|h| h.action == entry));
        app.state.raphael_boot_switch = true;
        app.refresh();
        assert_eq!(tap(&mut app, &f, &i, entry), vec![Effect::ReadBootTargets]);
        app.set_boot_targets(BootCatalog { profiles: vec![BootProfile { name: "Desktop Linux".into(), with_dtbo: false, revision: None }], ..Default::default() });
        assert!(app.act(Action::BootTarget(1), 0).is_empty());
        assert!(app.confirmed(Confirm::BootSwitch, 0).is_empty());
        tap(&mut app, &f, &i, Action::OpenChoice(ChoiceMenu::BootTarget));
        assert!(tap(&mut app, &f, &i, Action::BootTarget(0)).is_empty());
        app.set_current_boot(Some("Desktop Linux".into()));
        assert_eq!(app.state.boot_target, Some(0), "background identification keeps the selected profile");
        assert_eq!(swipe(&mut app, &f, &i, Confirm::BootSwitch), vec![Effect::BootSwitch("Desktop Linux".into())]);
        assert!(app.confirmed(Confirm::BootSwitch, 0).is_empty());
    }

    #[test]
    fn raphael_layout_switch_needs_an_explicit_choice_and_full_swipe() {
        let (fonts, info) = (fonts(), info());
        for current in [false, true] {
            let mut app = App::new(Screen::About, W, H, PPD);
            assert!(!app.frame(&fonts, &info).hits.iter().any(|hit| hit.action == Action::Open(Screen::PartitionLayout)));
            app.state.raphael_layout = Some(current);
            app.refresh();
            tap(&mut app, &fonts, &info, Action::Open(Screen::PartitionLayout));
            assert_eq!(app.screen(), Screen::PartitionLayout);
            assert!(!app.frame(&fonts, &info).hits.iter().any(|hit| hit.action == Action::Confirm(Confirm::SwitchLayout)));
            tap(&mut app, &fonts, &info, Action::OpenChoice(crate::app::ChoiceMenu::LayoutTarget));
            assert!(tap(&mut app, &fonts, &info, Action::LayoutTarget(current)).is_empty());
            assert!(app.confirmed(Confirm::SwitchLayout, 0).is_empty());
            tap(&mut app, &fonts, &info, Action::OpenChoice(crate::app::ChoiceMenu::LayoutTarget));
            assert!(tap(&mut app, &fonts, &info, Action::LayoutTarget(!current)).is_empty());
            assert_eq!(swipe(&mut app, &fonts, &info, Confirm::SwitchLayout), vec![Effect::SwitchLayout(!current)]);
            assert!(app.confirmed(Confirm::SwitchLayout, 0).is_empty());
        }
    }

    use super::*;
    use crate::app::testing::*;

    #[test]
    fn raphael_capacity_can_be_changed_without_switching_either_layout() {
        let (fonts, info) = (fonts(), info());
        for dynamic in [false, true] {
            let mut app = App::new(Screen::PartitionLayout, W, H, PPD);
            app.state.raphael_layout = Some(dynamic);
            let current = [5 << 30, 7 << 30, 1 << 30];
            let target = [8 << 30, 7 << 30, 1 << 30];
            app.state.layout_sizes = Some(LayoutCapacities { current, available: vec![current, target] });
            app.refresh();
            assert!(app.confirmed(Confirm::SwitchLayout, 0).is_empty());
            tap(&mut app, &fonts, &info, Action::Open(Screen::PartitionSizes));
            assert_eq!(app.screen(), Screen::PartitionSizes);
            tap(&mut app, &fonts, &info, Action::OpenChoice(crate::app::ChoiceMenu::LayoutSize(0)));
            tap(&mut app, &fonts, &info, Action::LayoutSize(0, target[0]));
            assert!(app.confirmed(Confirm::SwitchLayout, 0).is_empty());
            app.act(Action::Back, 0);
            assert_eq!(app.screen(), Screen::PartitionLayout);
            assert_eq!(swipe(&mut app, &fonts, &info, Confirm::SwitchLayout),
                vec![Effect::ResizeLayout { dynamic, expected: current, target }]);
            assert!(app.confirmed(Confirm::SwitchLayout, 0).is_empty());
        }
    }

    #[test]
    fn raphael_layout_target_does_not_change_the_selected_capacity_operation() {
        let (fonts, info) = (fonts(), info());
        let mut app = App::new(Screen::PartitionLayout, W, H, PPD);
        app.state.raphael_layout = Some(false);
        let current = [5 << 30, 7 << 30, 1 << 30];
        let target = [5 << 30, 8 << 30, 2 << 30];
        app.state.layout_sizes = Some(LayoutCapacities {
            current, available: vec![current, [current[0], target[1], current[2]], target],
        });
        app.refresh();
        tap(&mut app, &fonts, &info, Action::OpenChoice(crate::app::ChoiceMenu::LayoutTarget));
        assert!(tap(&mut app, &fonts, &info, Action::LayoutTarget(true)).is_empty());
        tap(&mut app, &fonts, &info, Action::Open(Screen::PartitionSizes));
        tap(&mut app, &fonts, &info, Action::OpenChoice(crate::app::ChoiceMenu::LayoutSize(1)));
        tap(&mut app, &fonts, &info, Action::LayoutSize(1, target[1]));
        tap(&mut app, &fonts, &info, Action::OpenChoice(crate::app::ChoiceMenu::LayoutSize(2)));
        tap(&mut app, &fonts, &info, Action::LayoutSize(2, target[2]));
        app.act(Action::Back, 0);
        assert_eq!(swipe(&mut app, &fonts, &info, Confirm::SwitchLayout),
            vec![Effect::ResizeLayout { dynamic: true, expected: current, target }]);
    }

    #[test]
    fn raphael_refuses_an_unsafe_combination_instead_of_switching_layout() {
        let (fonts, info) = (fonts(), info());
        let mut app = App::new(Screen::PartitionLayout, W, H, PPD);
        app.state.raphael_layout = Some(false);
        let current = [5 << 30, 7 << 30, 1 << 30];
        let target = [6 << 30, 7 << 30, 1 << 30];
        app.state.layout_sizes = Some(LayoutCapacities {
            current, available: vec![current, target, [current[0], current[1], 8 << 30]],
        });
        app.refresh();
        tap(&mut app, &fonts, &info, Action::OpenChoice(crate::app::ChoiceMenu::LayoutTarget));
        tap(&mut app, &fonts, &info, Action::LayoutTarget(true));
        tap(&mut app, &fonts, &info, Action::Open(Screen::PartitionSizes));
        tap(&mut app, &fonts, &info, Action::OpenChoice(crate::app::ChoiceMenu::LayoutSize(0)));
        tap(&mut app, &fonts, &info, Action::LayoutSize(0, target[0]));
        let unsafe_choice = Action::LayoutSize(2, 8 << 30);
        assert!(!app.frame(&fonts, &info).hits.iter().any(|hit| hit.action == unsafe_choice));
        assert!(app.act(unsafe_choice, 0).is_empty());
        app.act(Action::Back, 0);
        assert_eq!(swipe(&mut app, &fonts, &info, Confirm::SwitchLayout),
            vec![Effect::ResizeLayout { dynamic: true, expected: current, target }]);
    }

    #[test]
    fn swiping_the_knob_reboots_to_the_chosen_target() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Reboot, W, H, PPD);
        tap(&mut app, &f, &i, Action::OpenChoice(ChoiceMenu::Reboot));
        tap(&mut app, &f, &i, Action::RebootTarget(3));
        let track = app.frame(&f, &i).hits.iter().find(|h| h.action == Action::Confirm(Confirm::Reboot)).unwrap().rect;
        let y = track.centre().1;
        app.touch(Touch::Down(track.x + track.h / 2.0, y), &f, 0);
        app.touch(Touch::Move(track.x + track.w / 2.0, y), &f, 0);
        app.touch(Touch::Move(track.x + track.w, y), &f, 0);
        let fx = app.touch(Touch::Up, &f, 0);
        assert_eq!(fx, vec![Effect::Reboot(Target::Bootloader)]);
        assert_eq!(app.state.confirm, 0.0, "the knob springs back");
    }

    #[test]
    fn letting_go_halfway_does_not_reboot() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Reboot, W, H, PPD);
        let track = app.frame(&f, &i).hits.iter().find(|h| h.action == Action::Confirm(Confirm::Reboot)).unwrap().rect;
        let y = track.centre().1;
        app.touch(Touch::Down(track.x + track.h / 2.0, y), &f, 0);
        app.touch(Touch::Move(track.x + track.w / 2.0, y), &f, 0);
        assert!(app.touch(Touch::Up, &f, 0).is_empty());
    }

    #[test]
    fn fastboot_is_chosen_and_restarted_to_like_any_target() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Reboot, W, H, PPD);
        let fastboot = TARGETS.iter().position(|t| *t == Target::Fastboot).unwrap();
        tap(&mut app, &f, &i, Action::OpenChoice(ChoiceMenu::Reboot));
        tap(&mut app, &f, &i, Action::RebootTarget(fastboot));
        assert_eq!(app.state.reboot, fastboot);
        assert_eq!(swipe(&mut app, &f, &i, Confirm::Reboot), vec![Effect::Reboot(Target::Fastboot)]);
    }

    #[test]
    fn the_fastboot_page_is_worked_with_the_keys() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Fastboot, W, H, PPD);
        let choice = |k: usize| Some(Stop::Hit(FASTBOOT_CHOICES[k].1));
        assert_eq!(lit(&mut app, &f, &i), choice(0), "the first choice is lit as the page opens");
        assert!(press(&mut app, Key::VolumeDown, 0).is_empty());
        assert_eq!(lit(&mut app, &f, &i), choice(1), "down moves to the next choice");
        assert!(app.key(Key::Power, 0).is_empty(), "power takes it as it comes up");
        assert_eq!(app.key_up(Key::Power, 0), vec![Effect::EnterRecovery]);
        assert!(app.display_on(), "power leaves the panel on here");
        press(&mut app, Key::VolumeUp, 0);
        press(&mut app, Key::VolumeUp, 0);
        assert_eq!(lit(&mut app, &f, &i), choice(FASTBOOT_CHOICES.len() - 1), "up from the first goes round to the last");
        assert_eq!(press(&mut app, Key::Power, 0), vec![Effect::Reboot(Target::PowerOff)]);
        assert_eq!(tap(&mut app, &f, &i, Action::RebootTo(Target::Bootloader)), vec![Effect::Reboot(Target::Bootloader)], "a touch takes a choice too");
        assert!(press(&mut app, Key::Back, 0).is_empty());
        assert_eq!(app.screen(), Screen::Fastboot, "there is nothing to go back to");
    }

    #[test]
    fn the_recovery_comes_up_from_fastboot_at_the_home_page() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Fastboot, W, H, PPD);
        app.frame(&f, &i);
        app.enter_recovery();
        assert_eq!(app.screen(), Screen::Home);
        app.key(Key::Back, 0);
        assert_eq!(app.screen(), Screen::Home, "fastboot is not behind it");
        assert_eq!(lit(&mut app, &f, &i), Some(Stop::Hit(Action::Open(Screen::Search))), "the keys go on working the pages");
        app.touch(Touch::Down(W as f32 / 2.0, 200.0), &f, 0);
        app.touch(Touch::Up, &f, 0);
        assert_eq!(press(&mut app, Key::Power, 0), vec![Effect::Ticks]);
        assert!(!app.display_on(), "with the light put out, power turns the panel off");
    }
}
