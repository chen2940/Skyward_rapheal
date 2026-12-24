//! The backup and restore pages, and the page that follows either at work.

use super::*;

/// What a backup can take, in the order the backup page lists it.
pub const BACKUP_PARTS: [Text; 5] = [
    texts::backup::part::BOOT,
    texts::backup::part::SYSTEM,
    texts::backup::part::DATA,
    texts::backup::part::MEDIA,
    texts::backup::part::MODEM,
];

/// Where the data partition's files and the users' own in internal storage
/// are among [`BACKUP_PARTS`]: both are read and written only with every
/// user's files open.
pub const DATA_PART: usize = 2;
pub const MEDIA_PART: usize = 3;
pub const SYSTEM_PART: usize = 1;
pub const EFS_PART: usize = 4;

/// A backup found in a place's Skyward/backups folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupEntry {
    pub place: Place,
    /// Its folder's name: when it was begun.
    pub name: String,
    /// What it holds, as its manifest records it, or why that cannot be
    /// read: a backup that did not finish has none.
    pub held: Result<Held, String>,
}

impl BackupEntry {
    pub(crate) fn restorable_images<'a>(&'a self, state: &State) -> Vec<&'a str> {
        let Ok(held) = &self.held else { return Vec::new() };
        let dynamic = state.raphael_retrofit;
        if !state.only_a_internal_backup || held.device != "raphael" || held.raphael_layout != Some(dynamic) {
            return Vec::new();
        }
        let mut seen = std::collections::BTreeSet::new();
        held.images.iter().map(String::as_str).filter(|&name| {
            skyward_backup::raphael_image_target(dynamic, name).is_some_and(|target| {
                state.backup_images.iter().any(|(available, _, logical)| {
                    available == name && *logical == (target == skyward_backup::RaphaelImageTarget::Logical)
                })
            }) && seen.insert(name)
        }).collect()
    }

    pub(crate) fn restorable_parts(&self, state: &State) -> [bool; 5] {
        let Ok(held) = &self.held else { return [false; 5] };
        let files = [false, false, held.parts[DATA_PART], held.parts[MEDIA_PART], false];
        match (state.stock_backup, held.raphael_layout) {
            (true, Some(dynamic)) if state.only_a_internal_backup && held.device == "raphael" =>
                skyward_backup::raphael_restore_groups(held.parts, state.raphael_retrofit == dynamic, state.system_backup_available),
            (true, None) if state.only_a_internal_backup || self.place == Place::UsbDrive => files,
            _ => [false; 5],
        }
    }
}

#[cfg(test)]
#[test]
fn raw_raphael_restore_groups_follow_the_recorded_layout_and_rom_state() {
    let mut app = App::new(Screen::Restore, 1080, 2340, 3.0);
    app.enable_raphael_backup(false);
    let mut entry = BackupEntry { place: Place::Storage, name: "sample".into(), held: Ok(Held {
        encrypted: false,
        made: 0, size: 0, parts: [true; 5], contents: Default::default(), images: Vec::new(), device: "raphael".into(), system: None, raphael_layout: Some(false),
    }) };
    assert_eq!(entry.restorable_parts(&app.state), [true; 5]);
    app.set_system_backup_available(false);
    assert_eq!(entry.restorable_parts(&app.state), [true, false, true, true, true]);
    app.enable_raphael_backup(true);
    assert_eq!(entry.restorable_parts(&app.state), [false, false, true, true, false]);
    entry.held.as_mut().unwrap().raphael_layout = Some(true);
    assert_eq!(entry.restorable_parts(&app.state), [true, false, true, true, true]);
    app.set_system_backup_available(true);
    assert_eq!(entry.restorable_parts(&app.state), [true; 5]);
    app.enable_raphael_backup(false);
    assert_eq!(entry.restorable_parts(&app.state), [false, false, true, true, false]);
    entry.held.as_mut().unwrap().raphael_layout = None;
    assert_eq!(entry.restorable_parts(&app.state), [false, false, true, true, false]);
}

/// What a backup holds, and where it was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub encrypted: bool,
    /// When it was made, in Unix seconds.
    pub made: i64,
    /// The bytes its files take.
    pub size: u64,
    /// Which of [`BACKUP_PARTS`] it holds.
    pub parts: [bool; 5],
    /// Actual manifest members of each group, including unavailable ones.
    pub contents: [Vec<String>; 5],
    pub images: Vec<String>,
    /// The phone it was made on, by its codename, the system it ran, as
    /// its version reads, and the slot it was made from.
    pub device: String,
    pub system: Option<String>,
    pub raphael_layout: Option<bool>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct BackupPassword(zeroize::Zeroizing<String>);

impl BackupPassword {
    pub fn new(password: String) -> Self { Self(zeroize::Zeroizing::new(password)) }

    pub fn as_str(&self) -> &str { &self.0 }

    pub(super) fn input(&mut self) -> &mut String { &mut self.0 }
}

impl std::fmt::Debug for BackupPassword {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("BackupPassword([redacted])")
    }
}

/// Backing up or restoring, as its page shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupJob {
    /// Restoring a backup, rather than making one.
    pub restore: bool,
    /// Where the backup goes, or comes from.
    pub place: Place,
    /// Each part is read back to check it: all once they are written, for a
    /// backup; all before any is written, for a restore.
    pub checks: bool,
    /// The parts it goes through, by name with their bytes; none while it
    /// still measures them.
    pub plan: Vec<(String, u64)>,
    pub at: Option<BackupAt>,
    pub outcome: Option<BackupEnd>,
    /// Stopping was asked for and is under way.
    pub stopping: bool,
}

/// The part under way, by its place in the plan, and how far it has come:
/// bytes done of how many in this pass over it, and whether this is the
/// pass that checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupAt {
    pub item: usize,
    pub done: u64,
    pub of: u64,
    pub checking: bool,
}

/// How backing up or restoring ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupEnd {
    /// A backup made, in the folder of this name.
    Saved(String),
    /// A backup restored, but for what it held in the folders of users gone
    /// since, which only the system makes: where those were.
    Restored { unmade: Vec<String> },
    /// Stopped as asked: a backup stopped leaves nothing of itself, and a
    /// restore stops only while nothing is written.
    Stopped,
    Refused(BackupRefusal),
    /// What went wrong, as the system says it.
    Failed(String),
}

/// Why backing up or restoring did not start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupRefusal {
    UnlockBackup,
    /// Too little room where the backup goes: the bytes it takes, and the
    /// bytes free.
    Room { needed: u64, free: u64 },
    /// The backup was made on another phone, by its codename.
    OtherPhone(String),
    /// This partition is not the size it was backed up at, as after an
    /// update.
    Resized(String),
    /// The data partition was backed up on a newer Android than the phone
    /// runs, which does not read its files: the release the backup was
    /// made on, and the phone's.
    OlderAndroid { was: String, now: String },
}

impl App {
    /// Offer verified physical partition backups to USB OTG.
    pub fn enable_stock_backup(&mut self) {
        self.state.stock_backup = true;
        self.state.only_a_internal_backup = false;
        self.state.backup_to = Place::UsbDrive;
        // The device identity and calibration are included only by opt-in.
        self.state.backup = [true, true, false, false, false];
        self.refresh();
    }

    pub fn enable_raphael_backup(&mut self, retrofit: bool) {
        self.enable_stock_backup();
        self.state.raphael_retrofit = retrofit;
        self.state.only_a_internal_backup = true;
        self.state.backup_to = Place::Storage;
        self.state.compress = true;
        self.refresh();
    }

    pub fn set_system_backup_available(&mut self, available: bool) {
        self.state.system_backup_available = available;
        if !available {
            self.state.backup[SYSTEM_PART] = false;
        }
        self.refresh();
    }

    /// The old userdata shares space with the expanded system partition.
    pub fn select_old_userdata_backup(&mut self) {
        self.state.only_a_internal_backup = false;
        self.state.backup_to = Place::UsbDrive;
        self.state.backup = [false, false, true, true, false];
        self.refresh();
    }

    /// What was found in the places looked in for backups: the newest
    /// first, by when each was made, and those that cannot be read after
    /// them, by their folder's name, which is when each was begun.
    pub fn set_backups(&mut self, mut backups: Vec<BackupEntry>) {
        let key = |e: &BackupEntry| (e.held.is_ok(), e.held.as_ref().map_or(0, |h| h.made), e.name.clone());
        backups.sort_by_key(|e| std::cmp::Reverse(key(e)));
        self.state.backups = backups;
        self.refresh();
    }

    /// Look for backups in the places that can be read now.
    pub(super) fn find_backups(&self) -> Effect {
        Effect::FindBackups { storage: self.state.place_open(Place::Storage), usb: self.state.place_open(Place::UsbDrive) }
    }

    /// Backing up, or restoring, has begun: its page shows how far it comes.
    /// `checks` when each part is read back to check it.
    pub fn backup_started(&mut self, restore: bool, place: Place, checks: bool) {
        self.state.backup_job = Some(BackupJob { restore, place, checks, plan: Vec::new(), at: None, outcome: None, stopping: false });
        self.open(Screen::BackupJob);
    }

    /// The parts the work goes through, once they are measured.
    pub fn backup_plan(&mut self, plan: Vec<(String, u64)>) {
        self.state.backup_job.as_mut().expect("only work under way is measured").plan = plan;
        if self.screen() == Screen::BackupJob {
            self.refresh();
        }
    }

    /// How far the work has come.
    pub fn backup_at(&mut self, at: BackupAt) {
        self.state.backup_job.as_mut().expect("only work under way moves on").at = Some(at);
        if self.screen() == Screen::BackupJob {
            self.refresh();
        }
    }

    /// Backing up or restoring has ended: its page says how, lit for the
    /// user to read.
    pub fn backup_ended(&mut self, end: BackupEnd, now: u64) {
        let job = self.state.backup_job.as_mut().expect("only work under way ends");
        job.stopping = false;
        job.outcome = Some(end);
        self.wake(now);
        self.refresh();
    }

    /// How deleting the backup the restore page shows went: deleted, the
    /// page goes, and the backups left are looked for; not, why.
    pub fn backup_deleted(&mut self, outcome: Result<(), String>, now: u64) -> Vec<Effect> {
        match outcome {
            Ok(()) => {
                self.state.restore = None;
                self.state.asking_delete = false;
                if self.screen() == Screen::RestoreBackup {
                    self.leave(true);
                    self.stack.pop();
                    self.settle_page();
                }
                self.refresh();
                self.say(self.state.lang.pick(texts::toast::DELETED), now);
                vec![self.find_backups()]
            }
            Err(why) => {
                self.report(&texts::files::job::delete_failed(self.state.lang, why), now);
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::*;

    #[test]
    fn a_stock_backup_uses_usb_and_respects_verification_while_data_is_locked() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Backup, &f, &i);
        app.enable_stock_backup();
        app.state.verify = false;
        let hits = &app.frame(&f, &i).hits;
        assert!(hits.iter().all(|h| !matches!(h.action, Action::BackupPart(DATA_PART | MEDIA_PART) | Action::BackupTo(Place::Storage))));
        assert!(swipe(&mut app, &f, &i, Confirm::Backup).is_empty());
        app.set_usb_drive(Some(UsbDrive::Shown));
        assert_eq!(swipe(&mut app, &f, &i, Confirm::Backup), vec![Effect::Backup {
            parts: [true, true, false, false, false], place: Place::UsbDrive, compress: false, image_direct: false, verify: false,
        }]);
    }

    #[test]
    fn a_backup_takes_what_is_ticked_to_where_it_is_sent() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Backup, &f, &i);
        assert_eq!(app.state.backup, [true, true, false, false, true]);
        assert!(swipe(&mut app, &f, &i, Confirm::Backup).is_empty(), "internal storage waits for the data partition");
        assert_eq!(app.deadline(0), Some(TOAST_MS), "and says so");
        // The owner's files open first; another user's still wait.
        app.data_waiting(Some((10, Keys::Digits)));
        let first = Effect::Backup { parts: [true, true, false, false, true], place: Place::Storage, compress: false, image_direct: false, verify: true };
        assert_eq!(swipe(&mut app, &f, &i, Confirm::Backup), vec![first]);
        tap(&mut app, &f, &i, Action::BackupPart(MEDIA_PART));
        assert!(swipe(&mut app, &f, &i, Confirm::Backup).is_empty(), "the users' own files are backed up only with every user's files open");
        tap(&mut app, &f, &i, Action::BackupPart(MEDIA_PART));
        tap(&mut app, &f, &i, Action::BackupPart(DATA_PART));
        assert!(swipe(&mut app, &f, &i, Confirm::Backup).is_empty(), "and so is the data partition");
        app.data_waiting(None);
        tap(&mut app, &f, &i, Action::BackupPart(0));
        assert_eq!(app.state.backup, [false, true, true, false, true]);
        tap(&mut app, &f, &i, Action::BackupTo(Place::UsbDrive));
        tap(&mut app, &f, &i, Action::Toggle(Switch::Compress));
        tap(&mut app, &f, &i, Action::Toggle(Switch::ImageDirect));
        tap(&mut app, &f, &i, Action::Toggle(Switch::Verify));
        assert!(swipe(&mut app, &f, &i, Confirm::Backup).is_empty(), "no drive is plugged in");
        app.set_usb_drive(Some(UsbDrive::Shown));
        tap(&mut app, &f, &i, Action::BackupPart(MEDIA_PART));
        let second = Effect::Backup { parts: [false, true, true, true, true], place: Place::UsbDrive, compress: true, image_direct: true, verify: false };
        assert_eq!(swipe(&mut app, &f, &i, Confirm::Backup), vec![second]);
        for k in 1..5 {
            tap(&mut app, &f, &i, Action::BackupPart(k));
        }
        assert!(swipe(&mut app, &f, &i, Confirm::Backup).is_empty(), "nothing ticked, nothing backed up");
    }

    /// A backup found in `place`, made at `made`, holding `parts`.
    fn found(place: Place, made: i64, parts: [bool; 5]) -> BackupEntry {
        let held = Held {
            encrypted: false,
            made,
            size: 6_200_000_000,
            parts,
            contents: Default::default(),
            images: Vec::new(),
            device: "raphael".into(),
            system: Some("V12.5.6.0.RFKCNXM".into()),
            raphael_layout: None,
        };
        BackupEntry { place, name: fmt::stamp(made, State::default().zone()), held: Ok(held) }
    }

    #[test]
    fn backups_found_are_listed_newest_first_and_those_unread_last() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Home, W, H, PPD);
        assert_eq!(tap(&mut app, &f, &i, Action::Open(Screen::Restore)), vec![Effect::FindBackups { storage: false, usb: false }]);
        let unread = BackupEntry { place: Place::Storage, name: "20261021-150000".into(), held: Err("read backup.toml: not found".into()) };
        let (old, new) = (found(Place::UsbDrive, 1_792_000_000, [true; 5]), found(Place::Storage, 1_792_348_260, [true; 5]));
        app.set_backups(vec![unread.clone(), old.clone(), new.clone()]);
        assert_eq!(app.state.backups, [new, old, unread]);
        let opens = app.frame(&f, &i).hits.iter().filter(|h| matches!(h.action, Action::OpenBackup(_))).count();
        assert_eq!(opens, 3, "each opens, one that cannot be read to be deleted");
    }

    #[test]
    fn a_backup_found_opens_to_choose_what_to_restore() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        app.enable_raphael_backup(false);
        app.data_waiting(None);
        assert!(app.frame(&f, &i).hits.is_empty(), "nothing found, nothing to open");
        let mut entry = found(Place::Storage, 1_792_348_260, [true, true, false, false, true]);
        entry.held.as_mut().unwrap().raphael_layout = Some(false);
        app.set_backups(vec![entry]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        assert_eq!(app.screen(), Screen::RestoreBackup);
        let parts: Vec<Action> =
            app.frame(&f, &i).hits.iter().map(|h| h.action).filter(|a| matches!(a, Action::RestorePart(_))).collect();
        assert_eq!(parts, [Action::RestorePart(0), Action::RestorePart(1), Action::RestorePart(4)], "only what the backup holds");
        tap(&mut app, &f, &i, Action::RestorePart(1));
        tap(&mut app, &f, &i, Action::RestorePart(EFS_PART));
        assert_eq!(app.state.restore.as_ref().map(|r| r.1), Some([true, false, false, false, true]));
        let name = fmt::stamp(1_792_348_260, State::default().zone());
        assert_eq!(swipe(&mut app, &f, &i, Confirm::Restore), vec![Effect::Restore {
            place: Place::Storage,
            name: name.clone(),
            parts: [true, false, false, false, true]
        }]);
        for k in [0, 4] {
            tap(&mut app, &f, &i, Action::RestorePart(k));
        }
        assert!(swipe(&mut app, &f, &i, Confirm::Restore).is_empty(), "nothing ticked, nothing restored");
        assert_eq!(app.key(Key::Back, 0), vec![Effect::FindBackups { storage: true, usb: false }], "back on the list, it is looked for again");
        assert_eq!((app.screen(), app.state.restore.clone()), (Screen::Restore, None));
    }

    #[test]
    fn an_unmarked_backup_restores_only_its_files_from_usb_after_decryption() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        app.enable_raphael_backup(false);
        app.set_usb_drive(Some(UsbDrive::Shown));
        let entry = found(Place::UsbDrive, 1_792_348_260, [true; 5]);
        app.set_backups(vec![entry]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        assert!(swipe(&mut app, &f, &i, Confirm::Restore).is_empty());
        app.data_waiting(None);
        assert!(matches!(&swipe(&mut app, &f, &i, Confirm::Restore)[..], [Effect::Restore {
            place: Place::UsbDrive, parts: [false, false, true, true, false], ..
        }]));
    }

    #[test]
    fn raphael_restores_a_boot_and_efs_backup_from_internal_storage() {
        let (fonts, mut info) = (fonts(), info());
        info.codename = "raphael".into();
        let mut app = opened(Screen::Restore, &fonts, &info);
        app.enable_raphael_backup(true);
        app.data_waiting(None);
        let mut entry = found(Place::Storage, 1_792_348_260, [true, false, false, false, true]);
        let held = entry.held.as_mut().unwrap();
        held.device = info.codename.clone();
        held.raphael_layout = Some(true);
        app.set_backups(vec![entry]);
        tap(&mut app, &fonts, &info, Action::OpenBackup(0));
        tap(&mut app, &fonts, &info, Action::RestorePart(EFS_PART));
        assert!(matches!(&swipe(&mut app, &fonts, &info, Confirm::Restore)[..], [Effect::Restore {
            place: Place::Storage, parts: [true, false, false, false, true], ..
        }]));
    }

    #[test]
    fn standard_raphael_can_confirm_a_matching_boot_and_system_restore() {
        let (fonts, mut info) = (fonts(), info());
        info.codename = "raphael".into();
        let mut app = opened(Screen::Restore, &fonts, &info);
        app.enable_raphael_backup(false);
        app.data_waiting(None);
        let mut entry = found(Place::Storage, 1_792_348_260, [true, true, false, false, false]);
        let held = entry.held.as_mut().unwrap();
        held.device = info.codename.clone();
        held.raphael_layout = Some(false);
        app.set_backups(vec![entry]);
        tap(&mut app, &fonts, &info, Action::OpenBackup(0));
        assert!(matches!(&swipe(&mut app, &fonts, &info, Confirm::Restore)[..], [Effect::Restore {
            place: Place::Storage, parts: [true, true, false, false, false], ..
        }]));
    }

    #[test]
    fn standard_raphael_can_select_efs_from_usb_without_open_userdata_or_a_rom() {
        let (fonts, mut info) = (fonts(), info());
        info.codename = "raphael".into();
        let mut app = opened(Screen::Restore, &fonts, &info);
        app.enable_raphael_backup(false);
        app.set_usb_drive(Some(UsbDrive::Shown));
        app.set_system_backup_available(false);
        let mut entry = found(Place::UsbDrive, 1_792_348_260, [false, true, false, false, true]);
        let held = entry.held.as_mut().unwrap();
        held.device = info.codename.clone();
        held.raphael_layout = Some(false);
        held.contents[EFS_PART] = skyward_backup::RAPHAEL_EFS.iter().map(|&name| name.into()).collect();
        app.set_backups(vec![entry]);
        tap(&mut app, &fonts, &info, Action::OpenBackup(0));
        let frame = app.frame(&fonts, &info);
        assert!(frame.hits.iter().any(|hit| hit.action == Action::RestorePart(EFS_PART)));
        assert!(!frame.hits.iter().any(|hit| hit.action == Action::RestorePart(SYSTEM_PART)));
        tap(&mut app, &fonts, &info, Action::RestorePart(EFS_PART));
        assert!(matches!(&swipe(&mut app, &fonts, &info, Confirm::Restore)[..], [Effect::Restore {
            place: Place::UsbDrive, parts: [false, false, false, false, true], ..
        }]));
    }

    #[test]
    fn raphael_backups_to_internal_storage_are_compressed() {
        let (fonts, info) = (fonts(), info());
        let mut app = opened(Screen::Backup, &fonts, &info);
        for retrofit in [false, true] {
            app.enable_raphael_backup(retrofit);
            app.data_waiting(None);
            assert!(matches!(&swipe(&mut app, &fonts, &info, Confirm::Backup)[..], [Effect::Backup {
                place: Place::Storage, compress: true, verify: true, ..
            }]));
            tap(&mut app, &fonts, &info, Action::Toggle(Switch::Verify));
            assert!(matches!(&swipe(&mut app, &fonts, &info, Confirm::Backup)[..], [Effect::Backup { verify: false, .. }]));
            tap(&mut app, &fonts, &info, Action::Toggle(Switch::Verify));
        }
        assert!(app.state.compress);
        assert_eq!(app.state.backup_to, Place::Storage);
        assert_eq!(app.state.backup, [true, true, false, false, false]);
        app.select_old_userdata_backup();
        assert_eq!(app.state.backup_to, Place::UsbDrive);
        assert!(!app.state.only_a_internal_backup);
    }

    #[test]
    fn password_protecting_a_backup_requires_matching_entries() {
        let (fonts, info) = (fonts(), info());
        let mut app = opened(Screen::Backup, &fonts, &info);
        app.enable_raphael_backup(false);
        app.data_waiting(None);
        tap(&mut app, &fonts, &info, Action::Toggle(Switch::ImageDirect));
        tap(&mut app, &fonts, &info, Action::ToggleBackupEncryption);
        assert!(swipe(&mut app, &fonts, &info, Confirm::Backup).is_empty());
        assert_eq!(app.screen(), Screen::BackupPassword);
        for password in ["good password", "does not match", "good password"] {
            app.state.backup_password.input().push_str(password);
            assert!(tap(&mut app, &fonts, &info, Action::Type(Cap::Enter)).is_empty());
        }
        app.state.backup_password.input().push_str("good password");
        let effects = tap(&mut app, &fonts, &info, Action::Type(Cap::Enter));
        assert!(matches!(&effects[..], [Effect::BackupProtected { compress: true, image_direct: true, password, .. }]
            if password.as_str() == "good password"));
        assert!(!format!("{effects:?}").contains("good password"));
        assert!(app.state.backup_password_first.is_none() && app.state.backup_password.as_str().is_empty());
        assert_eq!(app.screen(), Screen::Backup);
    }

    #[test]
    fn restoring_a_protected_backup_prompts_for_a_password_and_can_cancel() {
        let (fonts, info) = (fonts(), info());
        let mut app = opened(Screen::Restore, &fonts, &info);
        app.enable_raphael_backup(false);
        app.data_waiting(None);
        let mut entry = found(Place::Storage, 1_792_348_260, [true, false, false, false, false]);
        let held = entry.held.as_mut().unwrap();
        held.encrypted = true;
        held.raphael_layout = Some(false);
        app.set_backups(vec![entry]);
        tap(&mut app, &fonts, &info, Action::OpenBackup(0));
        assert!(swipe(&mut app, &fonts, &info, Confirm::Restore).is_empty());
        assert_eq!(app.screen(), Screen::RestorePassword);
        app.state.backup_password.input().push_str("cancelled");
        assert!(app.back(0).is_empty());
        assert!(app.state.backup_password.as_str().is_empty());
        assert!(swipe(&mut app, &fonts, &info, Confirm::Restore).is_empty());
        app.state.backup_password.input().push_str("good password");
        assert!(matches!(&tap(&mut app, &fonts, &info, Action::Type(Cap::Enter))[..],
            [Effect::RestoreProtected { password, .. }] if password.as_str() == "good password"));
        assert_eq!(app.screen(), Screen::RestoreBackup);
    }

    #[test]
    fn custom_images_are_opt_in_and_restore_with_the_backup_password() {
        let (fonts, mut info) = (fonts(), info());
        info.codename = "raphael".into();
        let mut app = opened(Screen::Restore, &fonts, &info);
        app.enable_raphael_backup(true);
        app.state.backup_images = vec![("system".into(), 4096, true), ("persist".into(), 4096, false), ("vendor".into(), 4096, true)];
        let mut entry = found(Place::UsbDrive, 1_792_348_260, [false, false, false, false, true]);
        let held = entry.held.as_mut().unwrap();
        held.device = "raphael".into();
        held.raphael_layout = Some(true);
        held.encrypted = true;
        held.images = vec!["system".into(), "persist".into(), "vendor".into()];
        assert_eq!(entry.restorable_images(&app.state), ["system", "persist", "vendor"]);
        app.set_backups(vec![entry]);
        tap(&mut app, &fonts, &info, Action::OpenBackup(0));
        assert!(app.state.restore_images.is_empty());
        assert!(!app.state.restore.as_ref().unwrap().1[EFS_PART]);
        tap(&mut app, &fonts, &info, Action::RestorePart(EFS_PART));
        assert!(app.state.restore.as_ref().unwrap().1[EFS_PART]);
        tap(&mut app, &fonts, &info, Action::RestoreImage(1));
        assert!(!app.state.restore.as_ref().unwrap().1[EFS_PART]);
        assert!(app.state.restore_images.contains("persist"));
        tap(&mut app, &fonts, &info, Action::RestorePart(EFS_PART));
        assert!(app.state.restore_images.is_empty());
        tap(&mut app, &fonts, &info, Action::RestorePart(EFS_PART));
        assert!(swipe(&mut app, &fonts, &info, Confirm::Restore).is_empty());
        assert_eq!(app.screen(), Screen::RestoreBackup);
        tap(&mut app, &fonts, &info, Action::RestoreImage(1));
        assert!(swipe(&mut app, &fonts, &info, Confirm::Restore).is_empty());
        assert_eq!(app.screen(), Screen::RestorePassword);
        app.state.backup_password.input().push_str("good password");
        assert!(matches!(&tap(&mut app, &fonts, &info, Action::Type(Cap::Enter))[..],
            [Effect::RestoreWithImages { parts, images, password: Some(password), .. }]
            if *parts == [false; 5] && images == &["persist"] && password.as_str() == "good password"));
    }

    #[test]
    fn raphael_can_back_up_only_the_checked_partition_images() {
        let (fonts, info) = (fonts(), info());
        let mut app = opened(Screen::Backup, &fonts, &info);
        app.enable_raphael_backup(true);
        app.data_waiting(None);
        app.state.backup = [false; 5];
        app.state.backup_images = vec![("boot".into(), 64 << 20, false), ("odm".into(), 32 << 20, true)];
        assert!(!app.frame(&fonts, &info).hits.iter().any(|hit| matches!(hit.action, Action::BackupImage(_))));
        tap_at(&mut app, &fonts, &info, Action::Open(Screen::BackupImages), 0);
        assert_eq!(app.screen(), Screen::BackupImages);
        tap_at(&mut app, &fonts, &info, Action::BackupImage(1), 0);
        app.act(Action::Back, 0);
        assert_eq!(app.screen(), Screen::Backup);
        tap(&mut app, &fonts, &info, Action::Toggle(Switch::ImageDirect));
        assert!(matches!(&swipe(&mut app, &fonts, &info, Confirm::Backup)[..], [Effect::BackupWithImages {
            parts, images, image_direct: true, ..
        }] if *parts == [false; 5] && images == &["odm"]));
        app.act(Action::Open(Screen::BackupImages), 0);
        app.act(Action::BackupImage(1), 0);
        app.act(Action::Back, 0);
        assert!(swipe(&mut app, &fonts, &info, Confirm::Backup).is_empty());
    }

    #[test]
    fn standard_raphael_offers_boot_backup_while_waiting_for_a_rom() {
        let (fonts, info) = (fonts(), info());
        let mut app = opened(Screen::Backup, &fonts, &info);
        app.enable_raphael_backup(false);
        app.set_system_backup_available(false);
        app.data_waiting(None);
        assert!(!app.frame(&fonts, &info).hits.iter().any(|hit| hit.action == Action::BackupPart(SYSTEM_PART)));
        app.act(Action::BackupPart(SYSTEM_PART), 0);
        assert!(matches!(&swipe(&mut app, &fonts, &info, Confirm::Backup)[..], [Effect::Backup {
            parts: [true, false, false, false, false], place: Place::Storage, ..
        }]));
        app.set_system_backup_available(true);
        assert!(app.frame(&fonts, &info).hits.iter().any(|hit| hit.action == Action::BackupPart(SYSTEM_PART)));
    }

    #[test]
    fn standard_raphael_restores_files_but_not_raw_images_from_internal_storage() {
        let (fonts, info) = (fonts(), info());
        let mut app = opened(Screen::Restore, &fonts, &info);
        app.enable_raphael_backup(false);
        app.data_waiting(None);
        let entry = found(Place::Storage, 1_792_348_260, [true; 5]);
        app.set_backups(vec![entry]);
        tap(&mut app, &fonts, &info, Action::OpenBackup(0));
        assert!(matches!(&swipe(&mut app, &fonts, &info, Confirm::Restore)[..], [Effect::Restore {
            place: Place::Storage, parts: [false, false, true, true, false], ..
        }]));
    }

    #[test]
    fn a_data_backup_is_restored_only_with_every_users_files_open() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        app.enable_raphael_backup(false);
        app.set_backups(vec![found(Place::Storage, 1_792_348_260, [false, false, true, true, false])]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        assert!(swipe(&mut app, &f, &i, Confirm::Restore).is_empty());
        assert_eq!(app.deadline(0), Some(TOAST_MS), "the page says to decrypt first");
        tap(&mut app, &f, &i, Action::RestorePart(DATA_PART));
        assert!(swipe(&mut app, &f, &i, Confirm::Restore).is_empty(), "the users' own files wait for it as the data partition does");
        assert_eq!(toast(&app), Some("恢复 data 分区或内部存储需先完成「解密」"));
        tap(&mut app, &f, &i, Action::RestorePart(DATA_PART));
        app.data_waiting(None);
        let fx = swipe(&mut app, &f, &i, Confirm::Restore);
        assert!(matches!(&fx[..], [Effect::Restore { parts: [false, false, true, true, false], .. }]), "{fx:?}");
    }

    #[test]
    fn a_data_partition_erased_is_restored_once_the_system_has_made_it_again() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        app.enable_raphael_backup(false);
        app.set_usb_drive(Some(UsbDrive::Shown));
        let mut entry = found(Place::UsbDrive, 1_792_348_260, [true, false, true, true, false]);
        entry.held.as_mut().unwrap().raphael_layout = Some(false);
        app.set_backups(vec![entry]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        app.state.data = Data::Erased;
        assert!(swipe(&mut app, &f, &i, Confirm::Restore).is_empty(), "there is nothing yet to put the files into");
        assert_eq!(toast(&app), Some("data 分区已清除，需先启动一次系统，重新创建后再恢复"), "and the page says what makes it");
        for k in [DATA_PART, MEDIA_PART] {
            tap(&mut app, &f, &i, Action::RestorePart(k));
        }
        let fx = swipe(&mut app, &f, &i, Confirm::Restore);
        assert!(matches!(&fx[..], [Effect::Restore { parts: [true, false, false, false, false], .. }]), "the boot partitions wait for nothing: {fx:?}");
    }

    #[test]
    fn a_backup_made_on_another_phone_is_not_restored_here() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        let mut other = found(Place::Storage, 1_792_348_260, [true; 5]);
        other.held.as_mut().unwrap().device = "aurora".into();
        let unread = BackupEntry { place: Place::Storage, name: "20261021-150000".into(), held: Err("read backup.toml: not found".into()) };
        app.set_backups(vec![other, unread]);
        for k in 0..2 {
            tap(&mut app, &f, &i, Action::OpenBackup(k));
            let actions: Vec<Action> = app.frame(&f, &i).hits.iter().map(|h| h.action).collect();
            assert!(!actions.contains(&Action::Confirm(Confirm::Restore)) && actions.contains(&Action::AskDelete), "{k}: {actions:?}");
            app.key(Key::Back, 0);
        }
    }

    #[test]
    fn a_backup_is_deleted_once_a_swipe_confirms_it() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        app.data_waiting(None);
        let entry = found(Place::Storage, 1_792_348_260, [true; 5]);
        app.set_backups(vec![entry.clone()]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        assert!(app.frame(&f, &i).hits.iter().all(|h| h.action != Action::Confirm(Confirm::DeleteBackup)), "asked for first");
        tap(&mut app, &f, &i, Action::AskDelete);
        assert_eq!(swipe(&mut app, &f, &i, Confirm::DeleteBackup), vec![Effect::DeleteBackup { place: Place::Storage, name: entry.name }]);
        assert!(app.backup_deleted(Err("Permission denied".into()), 0).is_empty());
        assert_eq!(app.screen(), Screen::RestoreBackup, "not deleted, the page stays and says why");
        assert_eq!(app.backup_deleted(Ok(()), 0), vec![Effect::FindBackups { storage: true, usb: false }]);
        assert_eq!((app.screen(), app.state.restore.clone()), (Screen::Restore, None));
    }

    #[test]
    fn a_backup_on_a_drive_pulled_out_leaves_its_page() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Home, W, H, PPD);
        app.set_usb_drive(Some(UsbDrive::Shown));
        assert_eq!(tap(&mut app, &f, &i, Action::Open(Screen::Restore)), vec![Effect::FindBackups { storage: false, usb: true }]);
        app.set_backups(vec![found(Place::UsbDrive, 1_792_348_260, [true; 5])]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        assert_eq!(app.set_usb_drive(None), vec![Effect::FindBackups { storage: false, usb: false }]);
        assert_eq!((app.screen(), app.state.restore.clone()), (Screen::Restore, None));
        assert_eq!(app.set_usb_drive(Some(UsbDrive::Shown)), vec![Effect::FindBackups { storage: false, usb: true }], "one plugged in is looked in");
    }

    #[test]
    fn backing_up_shows_how_far_it_has_come_and_stops_when_asked() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Backup, &f, &i);
        app.data_waiting(None);
        app.backup_started(false, Place::Storage, true);
        assert_eq!(app.screen(), Screen::BackupJob);
        app.key(Key::Back, 0);
        assert_eq!(app.screen(), Screen::BackupJob, "the page stays while the backup goes on");
        app.backup_plan(vec![("boot".into(), 200), ("system".into(), 800)]);
        app.backup_at(BackupAt { item: 1, done: 400, of: 800, checking: false });
        assert_eq!(tap(&mut app, &f, &i, Action::StopBackup), vec![Effect::StopBackup]);
        assert!(app.state.backup_job.as_ref().unwrap().stopping);
        assert!(app.frame(&f, &i).hits.iter().all(|h| h.action != Action::StopBackup), "only one stop is asked for");
        app.backup_ended(BackupEnd::Stopped, 0);
        tap_at(&mut app, &f, &i, Action::Back, 1000);
        assert_eq!((app.screen(), app.state.backup_job.clone()), (Screen::Backup, None));
    }

    #[test]
    fn a_restore_checks_its_backup_first_and_goes_on_to_its_end_once_writing() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        app.set_backups(vec![found(Place::Storage, 1_792_348_260, [true; 5])]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        app.backup_started(true, Place::Storage, true);
        app.backup_plan(vec![("boot".into(), 200), ("data".into(), 800)]);
        app.backup_at(BackupAt { item: 0, done: 100, of: 200, checking: true });
        let stops = |app: &mut App| app.frame(&f, &i).hits.iter().any(|h| h.action == Action::StopBackup);
        assert!(stops(&mut app), "nothing is written while the backup is checked");
        app.backup_at(BackupAt { item: 0, done: 0, of: 400, checking: false });
        assert!(!stops(&mut app), "what has begun to be written is not stopped");
        app.key(Key::Back, 0);
        assert_eq!(app.screen(), Screen::BackupJob);
        app.backup_ended(BackupEnd::Restored { unmade: vec!["/data/user/10".into()] }, 0);
        assert_eq!(tap_at(&mut app, &f, &i, Action::RebootTo(Target::System), 1000), vec![Effect::Reboot(Target::System)]);
    }

    #[test]
    fn restore_separates_backup_groups_from_single_partition_images() {
        let (f, mut i) = (fonts(), info());
        i.codename = "raphael".into();
        let mut app = opened(Screen::Restore, &f, &i);
        app.enable_raphael_backup(false);
        app.state.data = Data::Open;
        app.state.backup_images = vec![("boot".into(), 1024, false), ("dtbo".into(), 1024, false)];
        let mut entry = found(Place::UsbDrive, 1_792_348_260, [true, false, false, false, false]);
        if let Ok(held) = &mut entry.held {
            held.device = "raphael".into();
            held.raphael_layout = Some(false);
            held.images = vec!["boot".into(), "dtbo".into()];
        }
        app.set_backups(vec![entry]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        let frame = app.frame(&f, &i);
        let group = frame.hits.iter().find(|h| h.action == Action::RestorePart(0)).unwrap().rect;
        let image = frame.hits.iter().find(|h| h.action == Action::RestoreImage(0)).unwrap().rect;
        assert!(image.y - (group.y + group.h) >= 40.0, "expected section gap between groups and single-partition images");
    }
}
