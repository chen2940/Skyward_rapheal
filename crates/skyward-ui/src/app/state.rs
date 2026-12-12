//! What the pages show and the user changes, all in one place.

use super::*;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AeraPage {
    pub title: String,
    pub body: String,
    pub status: String,
    pub buttons: Vec<(u32, String, bool)>,
    pub metrics: Vec<(u32, String, String)>,
    pub back_action: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AeraCatalogEntry {
    pub name: String,
    pub details: String,
    pub launchable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AeraCatalog {
    pub plugins: Vec<AeraCatalogEntry>,
    pub rejected: usize,
    pub truncated: bool,
}

impl State {
    pub(crate) fn layout_resize_mask(&self) -> usize {
        usize::from(self.layout_resize[0]) | (usize::from(self.layout_resize[1]) << 1)
    }
}

/// Choices the pages show and the user changes, and where installing
/// stands.
#[derive(Clone, Debug, PartialEq)]
pub struct State {
    /// The language the pages speak.
    pub lang: Lang,
    /// The language was chosen on the language page, now or at an earlier
    /// start, where otherwise it is the one the system names.
    pub language_chosen: bool,
    pub dark: bool,
    pub wallpaper: Option<(String, crate::wallpaper::Wallpaper)>,
    pub wallpapers: Result<Vec<String>, String>,
    pub brightness: f32,
    /// How long the screen stays on with nothing touched, by its place in
    /// [`SCREEN_OFF`].
    pub screen_off: usize,
    /// The clock and the times on the pages keep the time zone the
    /// installed system is set to, where that is known.
    pub follow_system_zone: bool,
    /// The time zone chosen on its pages, by its place in [`TIME_ZONES`],
    /// which the clock keeps while the system's is not followed or not
    /// known.
    pub time_zone: usize,
    /// The time zone the installed system is set to, as far as it is
    /// known: read from the data partition once it opens, and until then
    /// the one read at an earlier start, or the one the system is built to
    /// start in.
    pub system_zone: Option<SystemZone>,
    /// The time, in Unix seconds and to the minute, at which the time zone
    /// pages tell how far each zone is from UTC.
    pub now: i64,
    pub vibrate: bool,
    /// How strongly the motor taps, from 0 at the slider's left end to 1
    /// at its right.
    pub vibration: f32,
    pub media_volume: f32,
    /// A computer connected over USB is offered internal storage.
    pub file_transfer: bool,
    pub reboot: usize,
    pub raphael_boot_switch: bool,
    pub boot_catalog: BootCatalog,
    pub root: RootState,
    pub boot_discovering: bool,
    pub boot_target: Option<usize>,
    pub boot_switch_recovery_only: bool,
    /// What the wipe page has chosen, by place in [`WIPES`].
    pub wipe: [bool; WIPES.len()],
    pub(crate) post_install_wipe: [bool; 2],
    /// The phone has a cache partition, which the wipe page then offers.
    pub cache_partition: bool,
    /// How many folders of its own the phone keeps logs in on the data
    /// partition, which erasing the logs takes in.
    pub phone_logs: usize,
    pub pattern: Vec<usize>,
    /// How far the swipe-to-confirm knob is dragged, 0 to 1.
    pub confirm: f32,
    pub install: Install,
    /// Where the package being installed comes from.
    pub source: Source,
    /// The name of the file being installed, when it is one on the phone.
    pub package_name: Option<String>,
    /// What the install script last run showed, its latest lines.
    pub script_output: Vec<String>,
    /// The phone keeps its recovery in a partition of each slot, which the
    /// install page then offers to keep Skyward in.
    pub recovery_partitions: bool,
    /// Skyward goes back into the recovery partitions an install writes
    /// over.
    pub keep_recovery: bool,
    pub check_signature: bool,
    /// How Skyward went back into the recovery partitions the install
    /// wrote over, where it did.
    pub reflash: Option<Reflash>,
    /// The mount page's partitions, as the runtime last read them, or why
    /// it could not.
    pub mounts: Result<Vec<MountRow>, String>,
    pub mount_failure: Option<MountFailure>,
    /// Which of [`BACKUP_PARTS`] a backup takes.
    pub backup: [bool; 5],
    pub backup_images: Vec<(String, u64, bool)>,
    pub backup_images_selected: std::collections::BTreeSet<String>,
    pub system_backup_available: bool,
    pub stock_backup: bool,
    pub only_a_internal_backup: bool,
    pub raphael_retrofit: bool,
    pub raphael_layout: Option<bool>,
    pub layout_target: Option<bool>,
    pub layout_resize: [bool; 2],
    pub layout_resize_choices: [Option<bool>; 2],
    pub layout_resize_valid: [bool; 4],
    /// Recovery is using its own storage because Android media does not exist yet.
    pub raphael_staging: bool,
    /// Where a backup goes.
    pub backup_to: Place,
    pub compress: bool,
    pub verify: bool,
    pub encrypt_backup: bool,
    pub backup_password: BackupPassword,
    pub backup_password_first: Option<BackupPassword>,
    /// The backups found, newest first, those that cannot be read last.
    pub backups: Vec<BackupEntry>,
    /// The backup the restore page shows, as it was found, and which of its
    /// parts to restore.
    pub restore: Option<(BackupEntry, [bool; 5])>,
    pub restore_images: std::collections::BTreeSet<String>,
    /// Backing up or restoring under way, or how it last ended.
    pub backup_job: Option<BackupJob>,
    /// Which logs to export: the recovery's, the kernel's.
    pub logs: [bool; 2],
    /// Log destination index: temporary, internal storage, or USB OTG.
    pub logs_to: usize,
    /// What the phone's boot control holds of the slots, as the runtime
    /// last read it for the slot or reboot page, or why it could not.
    pub boot_slots: Option<Result<BootSlots, String>>,
    /// The slot picked on the slot page to start next; with none picked,
    /// the page shows the one the boot control starts next.
    pub next_slot: Option<Slot>,
    /// The phone has what a second system needs: boot and init_boot
    /// partitions in both slots, which a switch writes, and recovery
    /// partitions apart from them, which keep Skyward through it.
    pub dual_boot: bool,
    /// The systems, as the runtime last read them, or why it could not;
    /// none until it has.
    pub systems: Option<Result<Overview, String>>,
    /// The system picked on the systems page to start next; with none
    /// picked, the page shows the one that starts.
    pub system_pick: Option<Who>,
    /// Work on the systems under way.
    pub systems_work: Option<SystemsWork>,
    /// Why the second system's start stopped, as its first program told
    /// it, which the systems page shows.
    pub system_notice: Option<String>,
    /// Where the data partition stands, and what is typed at the screen
    /// lock its users' own files wait on.
    pub data: Data,
    pub code: String,
    /// Keep a credential in device-bound storage across Recovery starts.
    pub remember_credential: bool,
    pub data_has_credential: bool,
    pub calculator: Calculator,
    pub clock_tools: ClockTools,
    /// What is typed in the search field.
    pub search: String,
    /// The on-screen keyboard's layer.
    pub layer: Layer,
    /// The key of the on-screen keyboard, or the choice of a list open over
    /// the page, a finger holds down.
    pub held: Option<Action>,
    /// The folder the file manager shows.
    pub files: Folder,
    pub file_location: FileLocation,
    /// The folder of internal storage a file to install is chosen in, its
    /// path from the top of the storage.
    pub storage: Folder,
    /// The USB drive plugged in, as the runtime last found it, and the
    /// folder of it a file to install is chosen in, its path from the top
    /// of the drive.
    pub usb_drive: Option<UsbDrive>,
    pub drive: Folder,
    /// The entry the file page describes.
    pub file: Option<FileRow>,
    pub fastboot: Fastboot,
    pub erase: Erase,
    pub asked: Asked,
    /// The entry picked to copy or move, while a folder for it is looked
    /// for.
    pub clip: Option<Clip>,
    /// What is typed as an entry's new name.
    pub new_name: String,
    /// The text file the editor page shows, as typed so far.
    pub editor: Option<Editor>,
    pub aera: Option<AeraPage>,
    pub allow_aera_plugins: bool,
    pub allow_unofficial_aera_plugins: bool,
    pub aera_browser: Option<AeraBrowser>,
    pub aera_catalog: Option<Result<AeraCatalog, String>>,
    pub aera_font: Option<String>,
    pub aera_font_selection: Option<crate::settings::SavedAeraFont>,
    pub media: Option<crate::media::View>,
    pub(crate) audio: Option<audio::Audio>,
    /// Deleting the entry the file page shows, or the backup the restore
    /// page shows, was asked for; a swipe confirms it.
    pub asking_delete: bool,
    /// A copy or move waiting on what to do with the names taken where it
    /// goes, and those names.
    pub clash: Option<(Clip, String, Vec<String>)>,
    /// Work on files under way, or how it last ended.
    pub job: Option<FileJob>,
    /// Giving the data partition's files their SELinux labels under way, or
    /// how it last ended.
    pub relabel: Option<RelabelJob>,
    /// The filesystem page's partitions, as the runtime last read them, or
    /// why it could not; none until it has.
    pub filesystems: Option<Result<Vec<FsRow>, String>>,
    /// Which of them the page for one shows, and what it is to do to it:
    /// a repair, which leaves what it holds as it is, until another is
    /// chosen.
    pub fs_chosen: usize,
    pub fs_action: FsAction,
    /// Work on whole partitions under way, or how it last ended.
    pub part_work: Option<PartWork>,
    /// Where an update the system installed stands, as the runtime last
    /// read it.
    pub update: Standing,
    /// The WLAN, as the runtime last told it; none on a phone whose WLAN the
    /// recovery does not bring up.
    pub wlan: Option<Wlan>,
    pub wlan_needs_rom: bool,
    pub saved_wlan: Vec<SavedNetwork>,
    pub save_network: bool,
    /// The network the password page is for, and what is typed there.
    pub joining: Option<Network>,
    /// The network the details page is of, as it was found.
    pub details: Option<Network>,
    /// The network the page that adds one is adding.
    pub adding: Option<Adding>,
    /// The password typed on the password page or the page that adds a
    /// network, and whether it shows.
    pub password: String,
    pub show_password: bool,
    /// The phone maker's update server is known, and the update page asks
    /// it.
    pub update_server: bool,
    pub check: Check,
    pub have: Have,
    /// Downloading the newest system's full package, or how that last
    /// ended.
    pub download: Option<DownloadJob>,
    pub skyward_check: SkywardCheck,
    /// Updating Skyward, or how that last ended.
    pub skyward_job: Option<SkywardJob>,
    /// How fast data went over the network joined in the last second.
    pub traffic: Traffic,
}

impl Default for State {
    fn default() -> Self {
        State {
            lang: Lang::Hans,
            language_chosen: false,
            dark: false,
            wallpaper: None,
            wallpapers: Ok(Vec::new()),
            brightness: SLIDER_START,
            // Two minutes.
            screen_off: 3,
            follow_system_zone: true,
            time_zone: listed(FIRST_ZONE).expect("the first zone is one listed"),
            system_zone: None,
            now: 0,
            vibrate: true,
            vibration: SLIDER_STEP,
            media_volume: 1.0,
            file_transfer: false,
            reboot: 0,
            raphael_boot_switch: false,
            boot_catalog: BootCatalog::default(),
            root: RootState::default(),
            boot_discovering: false,
            boot_target: None,
            boot_switch_recovery_only: false,
            wipe: [false; WIPES.len()],
            post_install_wipe: [false; 2],
            cache_partition: false,
            phone_logs: 0,
            pattern: Vec::new(),
            confirm: 0.0,
            install: Install::Idle,
            source: Source::Computer,
            package_name: None,
            script_output: Vec::new(),
            recovery_partitions: false,
            keep_recovery: true,
            check_signature: false,
            reflash: None,
            mounts: Ok(Vec::new()),
            mount_failure: None,
            backup: [true, true, false, false, true],
            backup_images: Vec::new(),
            backup_images_selected: Default::default(),
            system_backup_available: true,
            stock_backup: false,
            only_a_internal_backup: false,
            raphael_retrofit: false,
            raphael_layout: None,
            layout_target: None,
            layout_resize: [false; 2],
            layout_resize_choices: [None; 2],
            layout_resize_valid: [false; 4],
            raphael_staging: false,
            backup_to: Place::Storage,
            compress: false,
            verify: true,
            encrypt_backup: false,
            backup_password: BackupPassword::default(),
            backup_password_first: None,
            backups: Vec::new(),
            restore: None,
            restore_images: Default::default(),
            backup_job: None,
            logs: [true, true],
            logs_to: 0,
            boot_slots: None,
            next_slot: None,
            dual_boot: false,
            systems: None,
            system_pick: None,
            systems_work: None,
            system_notice: None,
            data: Data::Closed,
            code: String::new(),
            remember_credential: false,
            data_has_credential: false,
            calculator: Calculator::default(),
            clock_tools: ClockTools::default(),
            search: String::new(),
            layer: Layer::Letters,
            held: None,
            files: Folder::new("/"),
            file_location: FileLocation::Root,
            storage: Folder::new(""),
            usb_drive: None,
            drive: Folder::new(""),
            file: None,
            fastboot: Fastboot { running: false, link: UsbLink::Unplugged },
            erase: Erase::default(),
            asked: Asked::default(),
            clip: None,
            new_name: String::new(),
            editor: None,
            aera: None,
            allow_aera_plugins: false,
            allow_unofficial_aera_plugins: false,
            aera_browser: None,
            aera_catalog: None,
            aera_font: None,
            aera_font_selection: None,
            media: None,
            audio: None,
            asking_delete: false,
            clash: None,
            job: None,
            relabel: None,
            filesystems: None,
            fs_chosen: 0,
            fs_action: FsAction::Repair,
            part_work: None,
            update: Standing::None,
            wlan: None,
            wlan_needs_rom: false,
            saved_wlan: Vec::new(),
            save_network: false,
            joining: None,
            details: None,
            adding: None,
            password: String::new(),
            show_password: false,
            update_server: false,
            check: Check::Idle,
            have: Have::Nothing,
            download: None,
            skyward_check: SkywardCheck::Idle,
            skyward_job: None,
            traffic: Traffic::default(),
        }
    }
}

impl State {
    /// The key of the on-screen keyboard a finger holds down.
    pub fn key_held(&self) -> Option<Cap> {
        match self.held {
            Some(Action::Type(cap)) => Some(cap),
            _ => None,
        }
    }

    /// The folder the list on page `screen` shows: the file manager's, or
    /// a place's to choose a file to install in.
    pub fn folder(&self, screen: Screen) -> &Folder {
        match screen {
            Screen::Files => &self.files,
            Screen::Choose(Place::Storage) => &self.storage,
            Screen::Choose(Place::UsbDrive) => &self.drive,
            other => unreachable!("{other:?} lists no folder"),
        }
    }

    pub(super) fn folder_mut(&mut self, screen: Screen) -> &mut Folder {
        match screen {
            Screen::Files => &mut self.files,
            Screen::Choose(Place::Storage) => &mut self.storage,
            Screen::Choose(Place::UsbDrive) => &mut self.drive,
            other => unreachable!("{other:?} lists no folder"),
        }
    }

    /// File transfer can run only while the owner's internal storage is open.
    pub fn file_transfer_on(&self) -> bool {
        self.data.storage_open() && self.file_transfer
    }

    /// Whether the files of `place` can be read: internal storage once it
    /// is open, a USB drive once the runtime shows it.
    pub fn place_open(&self, place: Place) -> bool {
        match place {
            Place::Storage => self.data.storage_open(),
            Place::UsbDrive => self.usb_drive == Some(UsbDrive::Shown),
        }
    }

    /// Whether a network is joined and has given an address.
    pub fn online(&self) -> bool {
        matches!(&self.wlan, Some(Wlan { joined: Some(j), .. }) if matches!(j.stage, Joining::Connected(_)))
    }

    /// The newest system the update server told of.
    pub fn newest(&self) -> Option<&Release> {
        match &self.check {
            Check::Answered(Some(r)) => Some(r),
            _ => None,
        }
    }

    /// Whether the full package is being downloaded.
    pub fn downloading(&self) -> bool {
        self.download.as_ref().is_some_and(|d| d.outcome.is_none())
    }

    /// Skyward's newest release, as GitHub told of it.
    pub fn skyward_newest(&self) -> Option<&Newest> {
        match &self.skyward_check {
            SkywardCheck::Answered(n) => Some(n),
            _ => None,
        }
    }

    /// Whether Skyward is being updated.
    pub fn updating_skyward(&self) -> bool {
        self.skyward_job.as_ref().is_some_and(|j| j.outcome.is_none())
    }

    /// Whether the phone has the page `screen`: the WLAN page where the
    /// recovery brings the phone's WLAN up, and updating Skyward where the
    /// phone also keeps its recovery in a partition of each slot.
    pub fn offers(&self, screen: Screen) -> bool {
        match screen {
            Screen::Wlan | Screen::WlanSaved => self.wlan.is_some(),
            Screen::PartitionLayout => self.raphael_layout.is_some(),
            Screen::SkywardUpdate => self.wlan.is_some() && (self.recovery_partitions || self.raphael_retrofit || self.raphael_layout.is_some()),
            Screen::Systems => cfg!(feature = "ab") && self.dual_boot,
            Screen::Slot | Screen::Relabel | Screen::Update => cfg!(feature = "ab"),
            _ => true,
        }
    }
}
