mod aera_media;
mod cli_settings;
mod hardware;
mod ops;
mod root_boot;
mod security;
mod storage;
mod twrp_commands;

use self::hardware::{
    fastboot_status, look_for_drive, plug, power_target, usb_link, withhold, Backlight, Plugged,
    RenderAffinity, Transfer, USB_TIMEOUT,
};
use self::ops::{MtpRelease, OpSpec};
use self::storage::{
    backup_end, backups_in, change_mount, clash_rule, delete_backup, export_logs, find_backups,
    fs_part, in_place, keep_held_screenshots, list, list_place, ownership,
    prepare_storage_folders, read_filesystems, read_mounts, save_screenshot, unix_now,
    STORAGE_LOGS, TMP_LOGS,
};
use crate::backup;
use crate::decrypt::{self, Decryptor};
use crate::filework;
use crate::haptics::Haptics;
use crate::relabel;
use crate::input::{boottime_ms, monotonic_ms, Event, Inputs};
use crate::partwork;
use crate::pty;
use crate::readings::{Reading, Readings};
use crate::secure;
use crate::remembered::{self, Credential, Credentials};
use crate::settings;
use crate::updates;
use crate::wipe::{self, Eraser, Step};
use crate::wlan;
use anyhow::{anyhow, ensure, Context, Result};
use skyward_block::fsck::Fixed;
use skyward_block::usb::Drive;
use skyward_block::{fstab, mount};
use skyward_config::{DeviceConfig, Service};
use skyward_crypto::data::{Closed, Opened, SDCARD};
use skyward_install::asked::{self, Needs};
use skyward_install::{Detach, Installer, Options};
use skyward_sys::bcb::{self, Work, REFORMATS};
use skyward_sys::control::{Control, Request};
use skyward_net::http::Servers;
use skyward_net::supplicant::Security;
use skyward_net::wlan::{Power as WlanPower, Stage as Joining, Wlan};
use skyward_sys::sleep::{Sleeper, Slept};
use skyward_sys::uevent;
use skyward_ui::app::{
    App, Asked, BackupAt, ClashChoice, Data, Effect, EraseStop, FileOp, FileTask, FsAction, GptRestoreInfo, GPT_CAPACITIES,
    ItemEnd, ItemState, JobEnd, Keys, MountFailure, Part, PartKind, PartStop, Place,
    RenameRefused, SavedNetwork, Screen, Secret, SkywardEnd, SkywardStage, Target, UsbDrive,
    UsbLink, Wipe, DATA_PARTITION, INSTALL_UNFINISHED, USB_DRIVE,
};
use skyward_ui::settings::Keeper;
use skyward_ui::surface::kms::KmsSurface;
use skyward_ui::{Canvas, Fonts, Lang, Surface};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long the page shows that the work the system asked for is done
/// before the phone starts the system or powers off.
const LEAVE_AFTER_MS: u64 = 1500;

/// How long after the screen starts a touch panel may still come up; with
/// none by then, the pages are worked with the keys, their light shown.
const TOUCH_WAIT: Duration = Duration::from_secs(5);
const STARTUP_HOLD: Duration = Duration::from_secs(5);

/// How long a panel gone dark rests, ready to light again at once, before
/// the display turns off; the phone's own system keeps its panel dozing
/// about as long after the screen goes off.
const REST: Duration = Duration::from_secs(5);

/// The phone's readings that could not be taken, and why the log was last
/// told each could not: the battery's, read each second, and all the
/// phone's details, read less often and after what changes them.
#[derive(Default)]
struct Untaken {
    battery: skyward_sys::ToldOnce,
    details: skyward_sys::ToldOnce,
}

/// Take in how reading `what` went, `why` it failed where it did. A reading
/// that cannot be taken leaves the pages with the one they have, and what
/// is under way goes on; the log is told why, once for as long as the
/// reason stays the same.
fn untaken(told: &mut skyward_sys::ToldOnce, what: &str, why: Option<&anyhow::Error>) -> Result<()> {
    let why = why.map(|e| format!("{e:#}"));
    if told.untold(why.as_deref()) {
        skyward_sys::kmsg(&format!("{what} could not be read, and the pages keep what they have: {}", why.unwrap_or_default()))?;
    }
    Ok(())
}

/// Read all the phone's details anew into `info`, which keeps what it has
/// where they cannot be read.
fn read_details(cfg: &DeviceConfig, info: &mut skyward_info::DeviceInfo, told: &mut skyward_sys::ToldOnce) -> Result<()> {
    let read = skyward_info::collect(cfg);
    untaken(told, "the phone's details", read.as_ref().err())?;
    if let Ok(read) = read {
        *info = read;
    }
    Ok(())
}

/// What a request from misc shows on the pages that answer it.
fn asked(request: &bcb::Request) -> Asked {
    Asked {
        reason: request.reason.clone(),
        shutdown_after: request.shutdown_after,
        unhandled: match &request.work {
            Work::Unsupported(what) => Some(what.clone()),
            _ => None,
        },
    }
}

/// The page's name for a part erasing goes through.
fn part(step: Step) -> Part {
    match step {
        Step::Data => Part::Data,
        Step::Cache => Part::Cache,
        Step::Metadata => Part::Metadata,
        Step::AppData => Part::AppData,
        Step::Media => Part::Media,
        Step::AppCaches => Part::AppCaches,
        Step::SystemCaches => Part::SystemCaches,
        Step::Art => Part::Art,
        Step::Logs => Part::Logs,
        Step::Updates => Part::Updates,
    }
}

/// The part of the phone a choice of the wipe page other than everything
/// erases.
fn step(choice: Wipe) -> Step {
    match choice {
        Wipe::AppData => Step::AppData,
        Wipe::Media => Step::Media,
        Wipe::AppCaches => Step::AppCaches,
        Wipe::SystemCaches => Step::SystemCaches,
        Wipe::Art => Step::Art,
        Wipe::Cache => Step::Cache,
        Wipe::Logs => Step::Logs,
        Wipe::Updates => Step::Updates,
        Wipe::All => unreachable!("everything is a factory reset, not a part of one"),
    }
}

/// How erasing stopped, as its page tells it.
fn erase_stop(stop: wipe::Stop) -> EraseStop {
    match stop {
        wipe::Stop::Refused(wipe::Refusal::NotRebuilt) => EraseStop::NotRebuilt,
        wipe::Stop::Refused(wipe::Refusal::NoCache) => EraseStop::NoCache,
        wipe::Stop::Closed(why) => EraseStop::Closed(why),
        wipe::Stop::Locked(users) => EraseStop::Locked(users),
        wipe::Stop::Failed(step, e) => EraseStop::Failed(part(step), format!("{e:#}")),
    }
}

/// Start erasing all user data, its page following it; why it cannot
/// start ends it at once, on the same page. `asked` when the system asked
/// for it; `reformat` the filesystem every part is made afresh as, where
/// one was asked for.
fn reset_layout(cfg: &DeviceConfig) -> wipe::ResetLayout {
    if cfg.raphael_retrofit {
        wipe::ResetLayout::RaphaelDynamic
    } else if cfg.raphael_image() || (cfg.standalone_vendor && cfg.device.codename == "raphael") {
        wipe::ResetLayout::RaphaelStandard
    } else {
        wipe::ResetLayout::Generic
    }
}

fn pause_wlan(interlock: Option<wlan::Interlock>, step: Step) -> Result<Option<wlan::Paused>, wipe::Stop> {
    wlan::pause_for(interlock.as_ref(), "wipe").map_err(|error| wipe::Stop::Failed(step, error))
}

fn factory_reset(
    app: &mut App, cfg: &DeviceConfig, keep_memtag_mode: bool, asked: bool, reformat: Option<String>,
    interlock: Option<wlan::Interlock>,
) -> Result<Eraser> {
    start_reset(app, wipe::factory_reset(reformat, reset_layout(cfg)), keep_memtag_mode, asked, interlock)
}

fn start_reset(
    app: &mut App, plan: Result<wipe::Plan, wipe::Stop>, keep_memtag_mode: bool, asked: bool,
    interlock: Option<wlan::Interlock>,
) -> Result<Eraser> {
    match plan {
        Ok(plan) => {
            app.erase_started(true, asked, plan.steps().into_iter().map(part).collect());
            Eraser::start(move |tell| {
                let _paused = pause_wlan(interlock, Step::Data)?;
                plan.carry_out(keep_memtag_mode, tell)
            })
        }
        Err(stop) => {
            app.erase_started(true, asked, Vec::new());
            Eraser::stopped(stop)
        }
    }
}

/// Start erasing all user data for rescue, the installing page saying so
/// meanwhile: as a factory reset erases it, the memory tagging asked of the
/// bootloader forgotten too.
fn rescue_wipe(app: &mut App, cfg: &DeviceConfig, interlock: Option<wlan::Interlock>) -> Result<Eraser> {
    app.rescue_wiping();
    match wipe::factory_reset(None, reset_layout(cfg)) {
        Ok(plan) => Eraser::start(move |tell| {
            let _paused = pause_wlan(interlock, Step::Data)?;
            plan.carry_out(false, tell)
        }),
        Err(stop) => Eraser::stopped(stop),
    }
}

/// Start erasing parts on their own, its page following it: parts of the
/// data partition, and the cache partition, made afresh as `reformat`
/// where the system asked for that filesystem; `logs` are the phone's own
/// log folders. `asked` when the system asked for it.
fn parts_wipe(
    app: &mut App, cfg: &DeviceConfig, steps: Vec<Step>, asked: bool, reformat: Option<String>, interlock: Option<wlan::Interlock>,
) -> Result<Eraser> {
    let retrofit = app.state.raphael_retrofit;
    let raphael = reset_layout(cfg) != wipe::ResetLayout::Generic;
    let data_step = steps.iter().copied().find(|step| *step != Step::Cache);
    match wipe::parts(steps, &cfg.wipe.logs, reformat, reset_layout(cfg)) {
        Ok(parts) => {
            app.erase_started(false, asked, parts.steps().into_iter().map(part).collect());
            Eraser::start(move |tell| {
                let _paused = match data_step {
                    Some(step) => pause_wlan(interlock, step)?,
                    None => None,
                };
                parts.carry_out(retrofit, raphael, tell)
            })
        }
        Err(stop) => {
            app.erase_started(false, asked, Vec::new());
            Eraser::stopped(stop)
        }
    }
}

/// The reasons the bootloader gives for a start that followed the kernel
/// stopping, as Android's own recovery lists them; it does not start an
/// install the system asked for before such a start.
const PANICS: [&str; 2] = ["kernel_panic", "Panic"];

/// Whether the phone came to the recovery after its kernel stopped.
pub fn panicked() -> bool {
    skyward_sys::prop("ro.boot.bootreason").is_some_and(|reason| PANICS.iter().any(|p| p.eq_ignore_ascii_case(&reason)))
}

/// An install the system asked for that waits for the data partition to
/// open, or for the user whose own files hold the package to unlock them.
struct Pending {
    package: asked::Asked,
    needs: Needs,
    retry: bool,
}

/// Start installing the package the system asked for.
fn install_asked(detach: Detach, options: Options, pending: Pending) -> Result<Installer> {
    if pending.needs == Needs::Cache {
        let cache = wipe::cache()?.context("the phone has no cache partition")?;
        let at = Path::new(&cache.mount_point);
        if !mount::is_mount_point(at)? {
            fs::create_dir_all(at).with_context(|| format!("make {}", at.display()))?;
            mount::mount_ro(Path::new(&fstab::device(&cache)?), at)?;
        }
    }
    Installer::asked(pending.package, pending.retry, detach, options)
}

/// Where a reboot rescue asked for goes: the target, and whether it is
/// rescue again, which the recovery is told in misc.
fn rescue_target(target: &str) -> (Target, bool) {
    match target {
        "bootloader" => (Target::Bootloader, false),
        "fastboot" => (Target::Fastboot, false),
        "recovery" => (Target::Recovery, false),
        "rescue" => (Target::Recovery, true),
        // As minadbd has it, anything else starts the system.
        _ => (Target::System, false),
    }
}

/// How a partition's work ended, as its page tells it.
fn item_end(item: partwork::Item) -> ItemEnd {
    match item {
        partwork::Item::Fixed(Fixed::Clean) => ItemEnd::Clean,
        partwork::Item::Fixed(Fixed::Fixed) => ItemEnd::Fixed,
        partwork::Item::Made => ItemEnd::Made,
        // What the program said shows below.
        partwork::Item::Fixed(Fixed::Failed) => ItemEnd::Failed(None),
        partwork::Item::Failed(why) => ItemEnd::Failed(Some(why)),
    }
}

/// Why work on whole partitions stopped, as its page tells it.
fn part_stop(stop: partwork::Stop) -> PartStop {
    match stop {
        partwork::Stop::Failed(why) => PartStop::Failed(why),
    }
}

/// What the pages act on: a touch or a key, what a program asked on the
/// recovery socket, or a USB drive plugged in or pulled out.
enum Incoming {
    /// The page shown first, which may ask for work as it shows.
    Arrived,
    Input(Event),
    Asked(Request),
    Drive(Option<UsbDrive>),
}

/// What a request on the recovery socket comes to. adbd asks for fastboot
/// while the slot's partitions are up, which fastbootd cannot work with, so
/// the phone restarts into fastboot as from the reboot page; fastbootd asks
/// for the recovery it runs in. A request that finds the recovery already
/// where it asks to be, as when the keys left fastboot first, needs nothing.
fn answer(request: Request, fastboot: bool) -> Vec<Effect> {
    match (request, fastboot) {
        (Request::Fastboot, false) => vec![Effect::Reboot(Target::Fastboot)],
        (Request::Recovery, true) => vec![Effect::EnterRecovery],
        _ => Vec::new(),
    }
}

/// Tell the pages which time zone the installed system is set to, where
/// one is named: `kept`, the one init keeps in the data partition, and
/// else the one the system is built to start in. A name the recovery
/// carries no rules for goes to the kernel log, and the clock stays in the
/// zone it keeps.
fn follow_system_zone(app: &mut App, kept: Option<&str>, info: &skyward_info::DeviceInfo) -> Result<()> {
    let Some(name) = kept.or(info.time_zone.as_deref()) else { return Ok(()) };
    match app.set_system_zone(name) {
        Ok(()) => skyward_sys::kmsg(&format!("the installed system keeps the time zone {name}")),
        Err(e) => skyward_sys::kmsg(&format!("the installed system's time zone is not followed: {e:#}")),
    }
}

/// Speak the language Android last kept once the data partition is open,
/// unless the recovery request or the user has already chosen one.
fn follow_system_language(app: &mut App, requested: Option<&str>) -> Result<()> {
    if app.state.language_chosen || requested.is_some_and(|locale| Lang::for_locale(locale.trim()).is_ok()) {
        return Ok(());
    }
    let locale = match skyward_info::kept_locale(Path::new(skyward_crypto::data::MOUNT)) {
        Ok(locale) => locale,
        Err(e) => {
            skyward_sys::kmsg(&format!("the locale the installed system keeps was not read: {e:#}"))?;
            return Ok(());
        }
    };
    let Some(locale) = locale else { return Ok(()) };
    match Lang::for_locale(&locale) {
        Ok(language) => {
            app.take_settings(None, Some(language));
            skyward_sys::kmsg(&format!("the installed system keeps the locale {locale}"))
        }
        Err(e) => skyward_sys::kmsg(&format!("the installed system's locale is not followed: {e:#}")),
    }
}

/// The time zone init keeps in the data partition, once that is mounted.
/// One that cannot be read goes to the kernel log, and counts as none.
fn kept_time_zone() -> Result<Option<String>> {
    match skyward_info::kept_time_zone(Path::new(skyward_crypto::data::MOUNT)) {
        Ok(zone) => Ok(zone),
        Err(e) => {
            skyward_sys::kmsg(&format!("the time zone the installed system keeps was not read: {e:#}"))?;
            Ok(None)
        }
    }
}

/// Tell the kernel log how the data partition was mounted, where opening
/// it mounted it: the check made first, in full where it found something,
/// and the device it is read through.
fn log_mounted(mounted: &Opened) -> Result<()> {
    if let Some(checked) = &mounted.checked {
        skyward_sys::kmsg(&format!("the check of {} ended with {}", mounted.mapped.display(), checked.status))?;
        if checked.status != 0 {
            for line in checked.said.lines() {
                skyward_sys::kmsg(line)?;
            }
        }
    }
    skyward_sys::kmsg(&format!("{} holds {} at {}", mounted.mapped.display(), mounted.filesystem, skyward_crypto::data::MOUNT))
}

/// Show what the data partition still keeps closed: the first user whose
/// own files wait on a screen lock they set themselves, with the control
/// that lock is answered with, or nothing. Users whose credential the phone
/// made up open behind the owner and are never asked; one that did not
/// open goes to the kernel log with why.
fn show_closed(app: &mut App, closed: &[Closed]) -> Result<()> {
    use skyward_crypto::user::Lock;
    skyward_sys::kmsg(&format!("the users whose own files are still closed: {:?}", closed.iter().map(|c| c.user).collect::<Vec<_>>()))?;
    for c in closed {
        if let Some(why) = &c.why {
            skyward_sys::kmsg(&format!("the files of user {} stay closed: {why}", c.user))?;
        }
    }
    if let Err(error) = prepare_storage_folders() {
        let _ = skyward_sys::kmsg(&format!("could not prepare shared storage folders: {error:#}"));
    }
    let waiting = closed.iter().find(|c| !c.made_up).map(|c| {
        let keys = match c.lock {
            Lock::PATTERN => Keys::Pattern,
            Lock::PIN => Keys::Digits,
            _ => Keys::Letters,
        };
        (c.user, keys)
    });
    let storage = mount::visible(Path::new(skyward_crypto::data::SDCARD))?;
    app.state.raphael_staging = storage.as_ref().is_some_and(|volume|
        volume.root == Path::new(skyward_crypto::data::RAPHAEL_STAGING_ROOT));
    if app.state.raphael_staging {
        app.state.backup[skyward_ui::app::MEDIA_PART] = false;
    }
    if app.state.only_a_internal_backup && waiting.is_none() && storage.is_none() {
        app.data_mounted();
    } else {
        app.data_waiting(waiting);
    }
    Ok(())
}




fn detach(_services: Vec<Service>) -> Detach {
    Box::new(|| anyhow::bail!("no Raphael logical partition detach handler"))
}

/// What an install does besides installing, as the install page's switches
/// are set: puts Skyward back into the recovery partitions it writes over,
/// on a phone that has them, and checks a zip's signature before its
/// install script runs.
fn install_options(app: &App, raphael: bool) -> Options {
    Options {
        check_signature: app.state.check_signature,
        verify_install: app.state.verify_install,
        allow_low_battery: app.state.allow_low_battery,
        raphael_ota_keys: raphael,
        ..Options::default()
    }
}

/// How often the WLAN page scans while it shows.
const SCAN_EVERY: Duration = Duration::from_secs(10);

fn wlan_worker(w: &Option<wlan::Worker>) -> Result<&wlan::Worker> {
    w.as_ref().context("the phone's WLAN is not brought up")
}




/// Wait until a device, the installer or the recovery socket has something,
/// or `timeout_ms` passes.
fn wait(fds: &[i32], timeout_ms: i32) -> Result<()> {
    let mut polls: Vec<libc::pollfd> = fds.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
    let n = unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, timeout_ms) };
    if n < 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err).context("poll input devices");
        }
    }
    Ok(())
}

/// How work on files ended, as its page tells it.
fn job_end(end: filework::End) -> JobEnd {
    match end {
        filework::End::Done => JobEnd::Done,
        filework::End::Stopped => JobEnd::Stopped,
        filework::End::Failed(why) => JobEnd::Failed(why),
    }
}

/// Run the pages. What `request`, read from misc, asks for decides the
/// first of them; asking for nothing, they start at `start`. `programs`
/// are the phone's own that the recovery keeps running: the
/// configuration's, and those the phone's partitions name for its keys.
pub fn run(cfg: &DeviceConfig, programs: &[Service], font: &Path, mono: &Path, request: bcb::Request, start: Screen, dump: Option<&Path>) -> Result<()> {
    skyward_ui::parallel::configure_render_cpus(&cfg.display.render_cpus);
    let mut pages = Pages::open(cfg, programs, font, mono, request, start, dump)?;
    pages.begin()?;
    // The phone sleeps while its screen is off and nothing needs it awake.
    let sleeper = Sleeper::start()?;
    // A uevent may be a charger or a computer attached or taken away: the
    // battery is read at once, and the phone stays awake until it is.
    let uevents = uevent::Listener::open()?;
    if pages.startup_until.is_some() {
        pages.finish_startup()?;
        let battery = skyward_info::battery_now();
        untaken(&mut pages.unread.battery, "the battery", battery.as_ref().err())?;
        if let Ok(battery) = battery
            && battery != pages.info.battery
        {
            pages.info.battery = battery;
            pages.app.refresh();
        }
        plug(&mut pages.app, &None, &pages.info.battery, monotonic_ms())?;
    }
    loop {
        pages.turn(&sleeper, &uevents)?;
    }
}

/// The pages, and all the loop that runs them holds from one turn to the
/// next: the panel and what is drawn on it, what the phone tells of
/// itself, the request from misc, and the work under way, each on a thread
/// of its own.
struct WlanAttempt {
    id: u64,
    network: SavedNetwork,
    password: Secret,
    authenticated: bool,
    save: bool,
}

type AutoPatchBaseline = Arc<Mutex<Option<Result<[u8; 32], String>>>>;

struct Pages<'a> {
    cfg: &'a DeviceConfig,
    raphael_waiting_for_rom: bool,
    /// The phone's own programs that the recovery keeps running.
    programs: &'a [Service],
    /// What misc asked for as the recovery started.
    request: bcb::Request,
    /// Where each frame shown is written as well.
    dump: Option<&'a Path>,
    app: App,
    info: skyward_info::DeviceInfo,
    unread: Untaken,
    fonts: Fonts,
    aera_stock_fonts: Option<(Fonts, bool)>,
    aera_font_checked: Option<bool>,
    surface: KmsSurface,
    /// The frame last drawn.
    screen: Canvas,
    startup_until: Option<Instant>,
    boot_frames: u8,
    inputs: Inputs,
    started: Instant,
    /// Whether the wait for a touch panel to come up is over.
    touch_known: bool,
    /// adbd and fastbootd ask over it to go over to fastboot and back.
    control: Option<Control>,
    twrp: Option<crate::recovery_cli::Server>,
    twrp_install: Option<twrp_commands::Install>,
    cli_backup: Option<crate::recovery_cli::Reply>,
    cli_boot_profile: Option<crate::recovery_cli::Reply>,
    cli_about: Option<crate::recovery_cli::Reply>,
    cli_update_check: Option<crate::recovery_cli::Reply>,
    cli_update: Option<crate::recovery_cli::Reply>,
    cli_update_offer: Option<skyward_net::github::Build>,
    skyward_update_written: bool,
    twrp_erase: Option<crate::recovery_cli::Reply>,
    twrp_data: Option<twrp_commands::DataRequest>,
    twrp_usb_at: Option<u64>,
    haptics: Option<Haptics>,
    backlight: Backlight,
    keeper: Keeper,
    shown_clock: String,
    /// The page shown first, until it has been told it shows.
    arriving: Option<Incoming>,
    /// The readings are taken again on a thread of their own; those taken
    /// here as work ends say how it left the phone, and readings started
    /// before them are out of date.
    readings: Readings,
    read_at: Instant,
    /// When the battery was asked for at once, after a uevent; the phone
    /// stays awake until it is read.
    asked: Option<Instant>,
    /// Whether the panel's frame memory has been blacked out for an off
    /// panel; cleared once a real frame is shown again.
    blanked: bool,
    /// When the panel gone dark began to rest.
    rested_at: Option<Instant>,
    /// Last standby decision logged while the panel was dark.
    standby_status: Option<&'static str>,
    /// Started for fastboot, the port goes to the phone's own fastbootd. The
    /// page says whether it came up and how far a computer has the port;
    /// why it did not come up goes to the kernel log and on screen.
    fastboot: bool,
    port_at: Instant,
    /// File transfer runs while its switch is on, and offers internal
    /// storage while that is open; one that does not start says why on
    /// screen, and the recovery carries on.
    transfer: Option<Transfer>,
    wifi_transfer: Option<crate::wifi_transfer::Server>,
    /// A sideload has the port, which goes back to rest once it ends.
    sideloading: bool,
    misc: PathBuf,
    /// Work the request asks for that goes on keeps the request in misc,
    /// so a restart halfway comes back to it, until it is done or the user
    /// leaves it for somewhere else.
    kept: bool,
    /// Once the work the system asked for is done, the page shows it for a
    /// moment; then the phone starts the system, or powers off where the
    /// request says to.
    leave: Target,
    leave_at: Option<u64>,
    installer: Option<Installer>,
    /// The install the system asked for, until the data partition it is in
    /// opens, or the user whose own files hold it unlocks them.
    pending: Option<Pending>,
    /// Where rescue asked the phone to leave for, once it lets USB go.
    rescue_leaves: Option<(Target, bool)>,
    eraser: Option<Eraser>,
    /// Erasing the system asked for leaves on its own once it is done, as
    /// does erasing an update asked for, sideloaded with a restart after it;
    /// what the user chose waits for them.
    erase_leaves: bool,
    /// Erasing all user data rescue asked for, whose end goes back to rescue
    /// rather than to a page of its own.
    rescue_erasing: bool,
    /// Opening the data partition, or a user's own files in it, under way,
    /// and the users whose own files are still closed once it is open.
    decryptor: Option<Decryptor>,
    media: Option<crate::media::Worker>,
    aera_catalog: Option<crate::aera::Catalog>,
    aera: crate::aera::SessionPool,
    aera_browser: Option<crate::aera::browser::BrowserSession>,
    aera_browser_selection: Option<usize>,
    aera_frame_sample: Option<(Instant, u32, u32, [u64; 5])>,
    aera_receive_us: (u64, u64),
    pending_media: Option<(String, skyward_ui::media::Kind)>,
    closed: Vec<Closed>,
    remembered_credentials: Credentials,
    read_remembered: bool,
    session_credentials: Credentials,
    credentials_dirty: bool,
    credentials_retry_at: Option<u64>,
    remembered_enabled: bool,
    pending_unlock: Option<(u32, Credential, bool)>,
    /// Work on whole partitions under way.
    part_worker: Option<partwork::Worker>,
    boot_scanner: Option<crate::raphael_boot::Scanner>,
    root_worker: Option<skyward_sys::worker::Worker<crate::root_management::Event>>,
    root_boot_active: bool,
    root_module_write_active: bool,
    root_boot_unsafe: bool,
    auto_patch_baseline: Option<AutoPatchBaseline>,
    auto_patch_outcome: Option<skyward_install::Outcome>,
    layout_restart_required: bool,
    /// Copying, moving or deleting under way.
    worker: Option<filework::Worker>,
    /// Giving the data partition's files their SELinux labels under way.
    relabeler: Option<filework::Worker>,
    /// Backing up or restoring under way.
    backuper: Option<backup::Worker>,
    restore_remaps_system: bool,
    /// The DNS servers the network joined gave, for looking names up.
    servers: Servers,
    /// The WLAN, on a phone whose driver the recovery brings up.
    wlan: Option<wlan::Worker>,
    saved_wlan: Option<settings::SavedWlan>,
    wlan_read_failed: bool,
    wlan_attempt: Option<WlanAttempt>,
    wlan_attempt_id: u64,
    scanned_at: Instant,
    /// Asking GitHub for Skyward's newest release, and updating to it.
    skyward_checker: Option<updates::Worker>,
    skyward_updater: Option<updates::Worker>,
    /// The terminal page's shell, from when the page first asks for one.
    shell: Option<pty::Shell>,
    /// The USB drive plugged in, looked for each second.
    plugged: Option<Plugged>,
    seen: Option<Drive>,
    drive_at: Instant,
}

impl<'a> Pages<'a> {
    /// Bring up the panel, the touchscreen and the pages, as the settings
    /// kept from the starts before leave them, with none of the work the
    /// request asks for started yet.
    fn open(cfg: &'a DeviceConfig, programs: &'a [Service], font: &Path, mono: &Path, request: bcb::Request, start: Screen, dump: Option<&'a Path>) -> Result<Pages<'a>> {
        if cfg.display.density == 0 {
            return Err(anyhow!("{}: [display] density is required to lay out the UI", cfg.device.codename));
        }
        // The pages come up without a battery that cannot be read, as while no
        // driver for it is loaded; the readings taken each second bring it in
        // once it can.
        let mut unread = Untaken::default();
        let battery = skyward_info::battery_now();
        untaken(&mut unread.battery, "the battery", battery.as_ref().err())?;
        let fonts = Fonts::load(font, 0, mono)?;
        let mut surface = KmsSurface::open("/dev/dri/card0", cfg.display.synchronous_kms)?;
        let (w, h) = surface.size();
        let mut screen = Canvas::new(w, h);
        let mut backlight = Backlight::open(cfg.display.stock_backlight_range)?;
        // A touch controller that follows the panel wakes as the panel goes
        // from rest to running, and at no other time. The recovery service
        // running again finds it as the earlier run left it, at rest where the
        // panel rested then, so the panel is put to rest and woken with a dark
        // frame, as every later wake wakes it, before the touchscreen is taken
        // in and told its settings: a controller at rest answers none of them.
        let startup_panel = cfg.raphael_dual_layout && matches!(request.work, Work::Menu | Work::Fastboot) && dump.is_none();
        let startup = startup_panel && matches!(request.work, Work::Menu);
        if startup_panel {
            if cfg.display.keep_kms_active {
                // Some Raphael kernels do not recover reliably after the
                // display pipeline is powered down. A normal startup replaces
                // the bootloader frame below; fastboot blanks it before the
                // backlight is lowered, so a failed commit cannot leave a
                // working display dark.
                if !startup {
                    surface.present(&screen)?;
                    surface.settle()?;
                    backlight.show(None)?;
                }
            } else {
                backlight.show(None)?;
                surface.turn_off()?;
                if !startup {
                    surface.present(&screen)?;
                    surface.settle()?;
                }
            }
        } else if skyward_sys::runs_again() {
            if !cfg.display.keep_kms_active {
                surface.rest()?;
            }
            surface.present(&screen)?;
            surface.settle()?;
        }
        let raphael = cfg.device.codename == "raphael";
        let custom_splash = match settings::read_splash(raphael, (w, h)) {
            Ok(splash) => splash,
            Err(error) => {
                let _ = skyward_sys::kmsg(&format!("custom startup splash unavailable, using default: {error:#}"));
                None
            }
        };
        let startup_until = if startup {
            Some(Self::present_startup(cfg, &mut surface, &mut backlight, &mut screen, &fonts, custom_splash.as_ref().map(|(_, paper)| paper))?)
        } else {
            None
        };
        let info = skyward_info::collect_with(cfg, battery.unwrap_or_default())?;
        eprintln!("display {}", surface.describe());
        let inputs = Inputs::open(w, h, cfg.touch.writes.clone())?;
        let started = Instant::now();
        let control = Control::open()?;
        let twrp = control.as_ref().and_then(|_| match crate::recovery_cli::Server::open() {
            Ok(server) => Some(server),
            Err(error) => {
                eprintln!("could not start the recovery CLI service: {error:#}");
                None
            }
        });
        let haptics = cfg.haptics.as_ref().and_then(|cfg| match Haptics::open(cfg) {
            Ok(haptics) => Some(haptics),
            Err(error) => {
                eprintln!("haptics unavailable: {error:#}");
                None
            }
        });
        let first = match &request.work {
            Work::Fastboot => Screen::Fastboot,
            Work::PromptWipeData => Screen::CantStart,
            Work::Unsupported(_) => Screen::Unhandled,
            Work::Menu
            | Work::Exit
            | Work::Update(_)
            | Work::WipeData { .. }
            | Work::WipeCache { .. }
            | Work::WipeAb { .. }
            | Work::Sideload { .. }
            | Work::Rescue
            | Work::UnshareBlocks => start,
        };
        let mut app = App::new(first, w, h, cfg.display.density as f32 / 160.0);
        if startup {
            app.show_startup_decrypt();
        }
        if cfg.raphael_dual_layout {
            app.enable_wake_lock();
        }
        app.state.raphael_layout = cfg.raphael_dual_layout.then_some(cfg.raphael_retrofit);
        app.state.raphael_security = raphael;
        app.state.raphael_boot_switch = crate::raphael_boot::supported(cfg);
        app.state.multi_android.supported = app.state.raphael_boot_switch && crate::raphael_resize::multi_android_supported(cfg);
        if cfg.raphael_dual_layout {
            match crate::raphael_resize::choices() {
                Ok(sizes) => app.state.layout_sizes = Some(sizes),
                Err(error) => skyward_sys::kmsg(&format!("Raphael GPT capacity options unavailable: {error:#}"))?,
            }
        }
        app.state.wlan_needs_rom = cfg.raphael_dual_layout && cfg.raphael_waiting_for_rom
            && !cfg.wlan.as_ref().is_some_and(|wlan| wlan.raphael_standalone_radio);
        app.set_screen_corners(cfg.display.corner_radius as f32);
        // The settings kept from the starts before are back before the first
        // frame. The pages speak the language chosen then, or else the one the
        // system named with the work it asks for, or the one the installed
        // system is built to start in, or else the one they last spoke.
        let kept = settings::read(cfg.device.codename == "raphael")?;
        let mut named = None;
        for locale in [request.locale.as_deref(), info.locale.as_deref()].into_iter().flatten() {
            match Lang::for_locale(locale.trim()) {
                Ok(lang) => {
                    named = Some((locale, lang));
                    break;
                }
                Err(error) => {
                    let _ = skyward_sys::kmsg(&format!("the startup locale is not followed: {error:#}"));
                }
            }
        }
        app.take_settings(kept.settings(), named.map(|(_, lang)| lang));
        match settings::read_wallpaper((w, h)) {
            Ok(wallpaper) => app.state.wallpaper = wallpaper,
            Err(error) => eprintln!("saved wallpaper not loaded: {error:#}"),
        }
        app.state.splash = custom_splash.map(|(name, _)| name);
        let remembered_enabled = app.state.remember_credential;
        match backup::Layout::for_device(cfg) {
            backup::Layout::RaphaelRetrofit => {
                app.enable_raphael_backup(true);
                app.set_system_backup_available(!cfg.raphael_waiting_for_rom
                    && crate::retrofit::system_backings().is_ok());
            }
            backup::Layout::RaphaelStandard => {
                app.enable_raphael_backup(false);
                app.set_system_backup_available(!cfg.raphael_waiting_for_rom);
            }
            backup::Layout::Static => app.enable_stock_backup(),
        }
        if app.state.only_a_internal_backup {
            match crate::raphael_parts::backup_choices(cfg.raphael_retrofit, cfg.raphael_waiting_for_rom) {
                Ok(choices) => app.state.backup_images = choices,
                Err(error) => skyward_sys::kmsg(&format!("Raphael custom partition choices: {error:#}"))?,
            }
        }
        let keeper = Keeper::new(&kept);
        skyward_sys::kmsg(&format!(
            "the pages speak {:?}, {}, and the locale named is {}",
            app.state.lang,
            if app.state.language_chosen { "the language chosen" } else { "with none chosen" },
            named.map_or("none", |(locale, _)| locale)
        ))?;
        // The clock follows the time zone the installed system was last
        // seen set to, or else the one it is built to start in, until the
        // data partition opens and tells which it is set to now. A phone
        // with no system names none, and keeps the zone chosen.
        if app.state.system_zone.is_none() {
            follow_system_zone(&mut app, None, &info)?;
        }
        app.set_now(unix_now()?);
        // The home page tells of a restart into the slot the system does not
        // run from now: an update or a switch left for the next boot.
        app.set_asked(asked(&request));
        // A page sliding over another draws on three screens' worth of canvas
        // besides the panel's: made ready now, the first slide finds them so.
        Canvas::keep_ready(w, h, 3);
        let readings = Readings::start(cfg)?;
        let read_at = Instant::now();
        let fastboot = first == Screen::Fastboot;
        let port_at = Instant::now();
        if fastboot {
            if let Err(e) = skyward_sys::usb::switch("fastboot", USB_TIMEOUT) {
                skyward_sys::kmsg(&format!("fastbootd has not taken the port: {e:#}"))?;
                app.report(&format!("{e:#}"), monotonic_ms());
            }
            let (running, link) = fastboot_status()?;
            app.set_fastboot(running, link);
        }
        // The wipe page offers the cache partition where the phone's table has
        // one; a table that does not read leaves it out, and the page still
        // works.
        app.state.cache_partition = match wipe::cache_for_layout(reset_layout(cfg)) {
            Ok(cache) => cache.is_some(),
            Err(e) => {
                skyward_sys::kmsg(&format!("whether the phone has a cache partition is not known: {e:#}"))?;
                false
            }
        };
        app.state.phone_logs = cfg.wipe.logs.len();
        // fastbootd may write the boot partitions, which the installed system's
        // boot set goes back into first, and finds /metadata as it was; why the
        // boot set could not go back is shown, and fastboot goes on, as the way
        // left to repair the phone.
        Ok(Pages {
            cfg,
            raphael_waiting_for_rom: cfg.raphael_waiting_for_rom,
            programs,
            dump,
            app,
            info,
            unread,
            fonts,
            aera_stock_fonts: None,
            aera_font_checked: None,
            surface,
            screen,
            startup_until,
            boot_frames: if cfg.raphael_dual_layout { 20 } else { 0 },
            inputs,
            started,
            touch_known: false,
            control,
            twrp,
            twrp_install: None,
            cli_backup: None,
            cli_boot_profile: None,
            cli_about: None,
            cli_update_check: None,
            cli_update: None,
            cli_update_offer: None,
            skyward_update_written: false,
            twrp_erase: None,
            twrp_data: None,
            twrp_usb_at: None,
            haptics,
            backlight,
            keeper,
            shown_clock: String::new(),
            arriving: Some(Incoming::Arrived),
            readings,
            read_at,
            asked: None,
            blanked: false,
            rested_at: None,
            standby_status: None,
            fastboot,
            port_at,
            transfer: None,
            wifi_transfer: None,
            sideloading: false,
            misc: bcb::misc(),
            kept: request.work.lasts(),
            leave: if request.shutdown_after { Target::PowerOff } else { Target::System },
            leave_at: None,
            request,
            installer: None,
            pending: None,
            rescue_leaves: None,
            eraser: None,
            erase_leaves: false,
            rescue_erasing: false,
            decryptor: None,
            media: None,
            aera_catalog: None,
            aera: crate::aera::SessionPool::default(),
            aera_browser: None,
            aera_browser_selection: None,
            aera_frame_sample: None,
            aera_receive_us: (0, 0),
            pending_media: None,
            closed: Vec::new(),
            remembered_credentials: Credentials::new(),
            read_remembered: remembered_enabled,
            session_credentials: Credentials::new(),
            credentials_dirty: false,
            credentials_retry_at: None,
            remembered_enabled,
            pending_unlock: None,
            part_worker: None,
            boot_scanner: None,
            root_worker: None,
            root_boot_active: false,
            root_module_write_active: false,
            root_boot_unsafe: false,
            auto_patch_baseline: None,
            auto_patch_outcome: None,
            layout_restart_required: false,
            worker: None,
            relabeler: None,
            backuper: None,
            restore_remaps_system: false,
            servers: Arc::new(Mutex::new(Vec::new())),
            wlan: None,
            saved_wlan: None,
            wlan_read_failed: false,
            wlan_attempt: None,
            wlan_attempt_id: 0,
            scanned_at: Instant::now(),
            skyward_checker: None,
            skyward_updater: None,
            shell: None,
            plugged: None,
            seen: None,
            drive_at: Instant::now(),
        })
    }

    /// Start the work the request in misc asks for, take up what an earlier
    /// start left under way, and bring the port and the WLAN to where the
    /// pages start from.
    fn begin(&mut self) -> Result<()> {
        let cfg = self.cfg;
        self.start_wlan()?;
        if !self.fastboot && matches!(&self.request.work, Work::Menu | Work::Sideload { .. }) {
            self.prewarm_recovery(matches!(&self.request.work, Work::Menu));
        }
        match &self.request.work {
            Work::WipeData { reformat } => {
                let interlock = self.wlan.as_ref().and_then(wlan::Worker::interlock);
                self.eraser = Some(factory_reset(
                    &mut self.app, &self.cfg, self.request.keep_memtag_mode, true, reformat.clone(), interlock,
                )?);
                self.erase_leaves = true;
            }
            Work::WipeCache { reformat } => {
                self.eraser = Some(parts_wipe(
                    &mut self.app, cfg, vec![Step::Cache], true, reformat.clone(), None,
                )?);
                self.erase_leaves = true;
            }
            Work::Sideload { .. } => {
                self.app.start_sideload();
                let (detach, options) = self.installer_options();
                self.installer = Some(Installer::start(detach, options)?);
                self.sideloading = true;
            }
            Work::Rescue => {
                self.app.start_rescue();
                let (detach, options) = self.installer_options();
                self.installer = Some(Installer::rescue(detach, options)?);
                self.sideloading = true;
            }
            Work::Update(update) => {
                self.app.start_asked(update.security, update.package.clone());
                let retry = update.retry > 0;
                if !retry && panicked() {
                    skyward_sys::kmsg("the phone came here after its kernel stopped, so the update asked for is not installed")?;
                    self.app.install(skyward_install::Event::Finished(skyward_install::Outcome::Refused(skyward_install::Refusal::Panicked)), monotonic_ms());
                    bcb::clear(&self.misc)?;
                    self.kept = false;
                } else {
                    let (package, needs) = asked::locate(&update.package, self.app.state.cache_partition);
                    skyward_sys::kmsg(&format!("the update asked for is {package:?}, which needs {needs:?}"))?;
                    let wanted = Pending { package, needs, retry };
                    match needs {
                        Needs::Data | Needs::User(_) => {
                            self.app.asked_opening();
                            self.decryptor = Some(Decryptor::start(decrypt::Job::Open {
                                raphael: self.cfg.device.codename == "raphael",
                                allow_old_userdata: false, raphael_retrofit: self.cfg.raphael_retrofit,
                                raphael_dual_layout: self.cfg.raphael_dual_layout,
                                read_remembered: self.read_remembered,
                            })?);
                            self.pending = Some(wanted);
                        }
                        Needs::Nothing | Needs::Cache => {
                            let (detach, options) = self.installer_options();
                            self.installer = Some(install_asked(detach, options, wanted)?);
                        }
                    }
                }
            }
            Work::Menu | Work::Exit | Work::Fastboot | Work::PromptWipeData | Work::Unsupported(_) => {}
            Work::WipeAb { .. } | Work::UnshareBlocks => {
                anyhow::bail!("unsupported request for an unslotted recovery")
            }
        }
        // A switch asked for finishes one cut off before itself; fastboot leaves
        // /metadata to fastbootd until the recovery's pages come up.
        self.scanned_at = Instant::now();
        self.drive_at = Instant::now();
        Ok(())
    }

    fn present_startup(
        cfg: &DeviceConfig,
        surface: &mut KmsSurface,
        backlight: &mut Backlight,
        screen: &mut Canvas,
        fonts: &Fonts,
        custom: Option<&skyward_ui::wallpaper::Wallpaper>,
    ) -> Result<Instant> {
        let _affinity = RenderAffinity::enter(&cfg.display.render_cpus);
        App::draw_startup_with(screen, fonts, cfg.display.density as f32 / 160.0, custom);
        surface.present(screen)?;
        surface.settle()?;
        backlight.show(Some(skyward_ui::app::SLIDER_START))?;
        let shown = Instant::now();
        let _ = skyward_sys::kmsg("startup splash presented");
        surface.speed_up()?;
        Ok(shown + STARTUP_HOLD)
    }

    fn finish_startup(&mut self) -> Result<()> {
        if let Some(until) = self.startup_until.take() {
            std::thread::sleep(until.saturating_duration_since(Instant::now()));
            self.inputs.read()?;
            self.show(monotonic_ms())?;
            self.surface.settle()?;
            let _ = skyward_sys::kmsg("startup page presented after splash");
        }
        Ok(())
    }

    fn prewarm_recovery(&self, keys: bool) {
        if self.dump.is_some() {
            return;
        }
        if keys && self.cfg.device.codename == "raphael" && self.raphael_rom_mounts() && !self.raphael_waiting_for_rom
            && let Err(error) = crate::raphael_keys::Services::prewarm(self.cfg.raphael_retrofit)
        {
            let _ = skyward_sys::kmsg(&format!("Raphael Keymaster prewarm not queued: {error:#}"));
        }
    }

    fn start_wlan(&mut self) -> Result<()> {
        let cfg = self.cfg;
        // The WLAN starts off. Without the bundle of the vendor interface's
        // libraries the supplicant does not start, and the WLAN page says why.
        if let Some(w) = &cfg.wlan {
            self.app.state.wlan = Some(Wlan::default());
            let modules = cfg.modules.sources.iter().map(|s| skyward_modules::source_dir(s)).collect::<Result<Vec<_>>>()?;
            let libraries = w.service.as_ref().and_then(|_| {
                secure::libraries().unwrap_or_else(|e| {
                    let _ = skyward_sys::kmsg(&format!("the vendor interface's libraries are not open: {e:#}"));
                    None
                })
            });
            self.wlan = Some(wlan::Worker::start(w.clone(), cfg.uses_raphael_ramdisk_for_wlan(), modules, libraries, self.servers.clone())?);
        }
        Ok(())
    }

    /// One turn of the loop: the page is shown as it stands, the loop waits
    /// for something to happen, and what happened is taken in. What the work
    /// under way told comes first, so a touch acts on the page as it now
    /// stands.
    fn turn(&mut self, sleeper: &Sleeper, uevents: &uevent::Listener) -> Result<()> {
        let now = monotonic_ms();
        if self.leave_at.is_some_and(|at| now >= at) {
            self.leave_at = None;
            if self.can_leave_for(self.leave, now)? {
                if self.leave == Target::System {
                    self.auto_recovery_protect();
                }
                self.stop_wifi_transfer(true);
                skyward_sys::power(power_target(self.leave))?;
            }
        }
        if !self.touch_known && self.started.elapsed() >= TOUCH_WAIT {
            self.touch_known = true;
            if !self.inputs.has_panel() {
                skyward_sys::kmsg("no touch panel came up; the pages are worked with the keys")?;
                self.app.touchscreen_missing();
            }
        }
        self.tick(now)?;
        self.take_readings(now)?;
        // In fastboot the page follows fastbootd and the cable each second.
        if self.fastboot && self.port_at.elapsed().as_secs() >= 1 {
            let (running, link) = fastboot_status()?;
            self.app.set_fastboot(running, link);
            self.port_at = Instant::now();
        }
        let (lit, shown) = self.show(now)?;
        self.wait(sleeper, uevents, now, lit, shown)?;
        let now = monotonic_ms();
        for slept in sleeper.slept() {
            match slept {
                Slept::Woke => skyward_sys::kmsg("the phone slept and woke")?,
                Slept::Refused(why) => skyward_sys::kmsg(&format!("the phone did not sleep: {why}"))?,
            }
        }
        if self.layout_restart_required {
            uevents.heard()?;
            self.parts_told(now)?;
            self.twrp_told(now);
            return self.take_in(None, now);
        }
        let uevent_heard = uevents.heard()?;
        if uevent_heard {
            self.readings.ask();
            self.asked = Some(Instant::now());
        }
        let mut drive_told = None;
        // Keep the mount in place until a backup using paths on it ends.
        let usb_backup = self.backuper.is_some() && self.app.state.backup_job.as_ref().is_some_and(|job| job.place == Place::UsbDrive);
        if !usb_backup && (uevent_heard || ((lit || self.seen.is_some()) && self.drive_at.elapsed().as_secs() >= 1)) {
            drive_told = look_for_drive(&mut self.plugged, &mut self.seen)?;
            self.drive_at = Instant::now();
        }
        self.installer_told(now)?;
        self.eraser_told(now)?;
        self.files_told(now)?;
        self.relabel_told(now);
        self.parts_told(now)?;
        self.backup_told(now);
        self.wlan_told(now)?;
        self.keep_settings(now)?;
        self.skyward_told(now)?;
        self.decrypt_told(now)?;
        self.twrp_told(now);
        self.media_told(now);
        self.aera_told(now)?;
        self.shell_told()?;
        self.take_in(drive_told, now)?;
        self.boot_targets_told(now);
        self.root_told(now);
        if self.app.screen() != Screen::Media || self.settings_busy() {
            self.pending_media = None;
            if let Some(media) = &self.media { media.cancel(); }
        }
        self.offer_storage(now)
    }

    /// What time passing asks for: the motor's clicks and ticks, and the
    /// status bar's clock drawn again as its minute turns.
    fn tick(&mut self, now: u64) -> Result<()> {
        self.app.clock_boottime(monotonic_ms(), boottime_ms());
        for fx in self.app.tick(now) {
            match fx {
                Effect::Haptic => self.haptic(false),
                // The power key held past its wait for volume down turns
                // the screen off.
                Effect::Ticks => self.haptic(true),
                other => unreachable!("time passing asks for nothing but the motor, not {other:?}"),
            }
        }
        self.read_clock()
    }

    /// Read the system clock for the pages, and have the status bar's
    /// clock drawn again where it shows another minute.
    fn read_clock(&mut self) -> Result<()> {
        let unix = unix_now()?;
        self.app.set_now(unix);
        let time = skyward_ui::fmt::clock(unix, self.app.state.zone());
        if time != self.shown_clock {
            self.shown_clock = time;
            self.app.redraw();
        }
        Ok(())
    }

    /// Vibrate if the motor works; keep the screen usable if it doesn't.
    fn haptic(&mut self, ticks: bool) {
        if let Some(motor) = &mut self.haptics {
            let result = if ticks { motor.ticks() } else { motor.click(self.app.state.vibration) };
            if let Err(error) = result {
                eprintln!("haptics disabled: {error:#}");
                self.haptics = None;
            }
        }
    }

    /// Take in the readings taken since the last turn.
    fn take_readings(&mut self, now: u64) -> Result<()> {
        for reading in self.readings.taken() {
            match reading {
                Reading::Battery(battery, at) => {
                    if self.asked.is_some_and(|asked| at >= asked) {
                        self.asked = None;
                    }
                    untaken(&mut self.unread.battery, "the battery", battery.as_ref().err())?;
                    if let Ok(battery) = battery
                        && battery != self.info.battery
                    {
                        plug(&mut self.app, &self.info.battery, &battery, now)?;
                        self.info.battery = battery;
                        self.app.refresh();
                    }
                }
                Reading::All(all, at) => {
                    if self.asked.is_some_and(|asked| at >= asked) {
                        self.asked = None;
                    }
                    untaken(&mut self.unread.details, "the phone's details", all.as_ref().as_ref().err())?;
                    if let Ok(all) = *all
                        && at >= self.read_at
                        && all != self.info
                    {
                        plug(&mut self.app, &self.info.battery, &all.battery, now)?;
                        self.info = all;
                        self.app.refresh();
                    }
                }
                Reading::SystemKernel(kernel) => {
                    if let Err(error) = &kernel {
                        let _ = skyward_sys::kmsg(&format!("installed kernel release unavailable: {error:#}"));
                    }
                    self.app.state.system_kernel = match kernel {
                        Ok(Some(release)) => skyward_ui::app::SystemKernel::Release(release),
                        _ => skyward_ui::app::SystemKernel::Unavailable,
                    };
                    if self.app.screen() == Screen::Specs {
                        self.app.refresh();
                    }
                    if let Some(reply) = self.cli_about.take() {
                        self.defer_twrp_usb();
                        reply.send(Ok(self.cli_about_text()));
                    }
                }
            }
        }
        Ok(())
    }

    /// Put the page on the panel where it changed, and light the panel,
    /// rest it or turn it off as the page asks. Gives whether the panel is
    /// lit, and whether a frame was shown.
    fn show(&mut self, now: u64) -> Result<(bool, bool)> {
        let panel = self.app.panel(now);
        let mut shown = false;
        if panel.is_some() {
            if self.cfg.raphael_dual_layout && !self.surface.is_on() {
                self.boot_frames = 12;
            }
            // A blanked display needs a whole frame, even if KMS stayed on.
            let full = self.blanked || !self.surface.is_on();
            let browser_pixels = self.app.aera_pixels_pending() && self.app.screen() == Screen::Aera;
            let damage = (!full).then(|| self.app.aera_viewport_damage(now)).flatten();
            let track_damage = (!full).then(|| self.app.track_damage(now)).flatten();
            if self.app.take_dirty() || full {
                let t0 = Instant::now();
                let (compose_time, buffer_time, commit_time) = {
                    let _affinity = RenderAffinity::enter(&self.cfg.display.render_cpus);
                    if let Some(viewport) = damage {
                        self.app.paint_aera_viewport_damage(&mut self.screen, viewport);
                    } else if let Some(track) = track_damage {
                        self.app.paint_track_damage(&mut self.screen, &self.fonts, track);
                    } else {
                        self.app.compose(&mut self.screen, &self.fonts, &self.info, &self.shown_clock, now);
                    }
                    let elapsed = t0.elapsed();
                    let (buffer, commit) = self.surface.present_damage(&self.screen, damage.or(track_damage))?;
                    (elapsed, buffer, commit)
                };
                if browser_pixels {
                    let (since, count, partial, times) = self.aera_frame_sample
                        .get_or_insert_with(|| (t0, 0, 0, [0; 5]));
                    *count += 1;
                    let (copy, diff) = self.aera_receive_us;
                    for (sum, sample) in times.iter_mut().zip([
                        copy, diff, compose_time.as_micros() as u64,
                        buffer_time.as_micros() as u64, commit_time.as_micros() as u64,
                    ]) { *sum += sample; }
                    *partial += u32::from(damage.is_some());
                    if since.elapsed() >= Duration::from_secs(2) {
                        let elapsed = since.elapsed().as_millis();
                        let [copy, diff, compose, buffer, commit] = times.map(|sum| sum / u64::from(*count));
                        let _ = skyward_sys::kmsg(&format!("AERA frames: {count} in {elapsed} ms ({partial} viewport), average us: SHM {copy}, diff {diff}, compose {compose}, DRM copy {buffer}, DRM commit {commit}"));
                        self.aera_frame_sample = None;
                    }
                } else if !matches!(self.app.screen(), Screen::Media | Screen::Aera) {
                    eprintln!("frame {:?} in {} ms", self.app.screen(), t0.elapsed().as_millis());
                }
                if self.boot_frames > 0 {
                    self.boot_frames -= 1;
                    let composed_ms = compose_time.as_millis();
                    let _ = skyward_sys::kmsg(&format!("frame {:?}: compose {composed_ms} ms, present {} ms", self.app.screen(), t0.elapsed().as_millis().saturating_sub(composed_ms)));
                }
                if let Some(path) = self.dump {
                    fs::write(path, &self.screen.data).with_context(|| format!("write {}", path.display()))?;
                }
                shown = true;
            }
            self.blanked = false;
        } else if !self.blanked {
            // Black out the panel's frame memory before the backlight goes
            // to 0 and the display off, so an OLED that floors the backlight
            // above zero rather than cutting it shows nothing as it goes off.
            self.screen.data.fill(0);
            self.surface.present(&self.screen)?;
            self.surface.settle()?;
            self.blanked = true;
        }
        // After the frame is on the panel, so a panel coming back on lights
        // with what it should show now, never with what it showed when it
        // went off.
        if self.backlight.level == 0 && panel.is_some() {
            self.surface.settle()?;
        }
        self.backlight.show(panel)?;
        if panel.is_some() {
            // Lit, a panel that came on again switches to its fastest
            // refresh.
            self.surface.speed_up()?;
            self.rested_at = None;
        } else if self.cfg.display.keep_kms_active {
            // Leave the DRM pipeline on after blanking and setting brightness to zero.
            return Ok((false, shown));
        } else if self.surface.is_on() {
            // With the backlight off, the panel rests, and the touch
            // controller following it stops drawing power.
            self.surface.rest()?;
            self.rested_at = Some(Instant::now());
        } else if self.rested_at.is_some_and(|at| at.elapsed() >= REST) {
            // Rested long enough, the display goes off: the panel and the
            // display processor feeding it stop drawing power.
            self.surface.turn_off()?;
            self.rested_at = None;
        }
        Ok((panel.is_some(), shown))
    }

    /// Wait until something the loop listens to has something, or the page
    /// is due to change; the phone is let sleep meanwhile where nothing
    /// needs it awake. `lit` and `shown` are as [`Pages::show`] gave them.
    fn wait(&mut self, sleeper: &Sleeper, uevents: &uevent::Listener, now: u64, lit: bool, shown: bool) -> Result<()> {
        // A page at rest draws the rows it has yet to while nothing else
        // is to be done, a band at a time, looking for input between bands.
        let ahead = lit && !shown && {
            let _affinity = RenderAffinity::enter(&self.cfg.display.render_cpus);
            self.app.draw_ahead(&self.fonts, &self.info)
        };
        // A frame shown has waited for the one before it to reach the
        // panel, which keeps the loop to the panel's pace; otherwise the CPU
        // gets at least a millisecond.
        let floor = if shown { 0 } else { 1 };
        let until_due = self.app.deadline(now).map(|d| d.saturating_sub(now) as i32);
        // A resting panel turns off once its rest is over.
        let rest_left = self.rested_at.map(|at| REST.saturating_sub(at.elapsed()).as_millis() as i32);
        let browser_wait = self.aera_browser.as_ref().filter(|browser| browser.is_closing()).map(|_| 50);
        let leave_left = self.leave_at.map(|at| at.saturating_sub(now) as i32);
        let periodic = lit || self.fastboot || self.seen.is_some();
        let usb_left = self.twrp_usb_at.map(|at| at.saturating_sub(now) as i32);
        let due = until_due.into_iter().chain(rest_left).chain(browser_wait).chain(leave_left).chain(usb_left).min();
        let timeout = if ahead {
            0
        } else if let Some(t) = due {
            if periodic { t.clamp(floor, 1000) } else { t.max(floor) }
        } else if periodic {
            1000
        } else {
            -1
        };
        self.readings.set_active(lit);
        if !lit
            && self.cfg.device.codename == "raphael"
            && self.app.state.data.storage_open()
            && self.decryptor.is_none()
            && self.closed.iter().all(|c| c.made_up)
            && !self.credentials_dirty
            && crate::raphael_keys::Services::is_active()
        {
            match crate::raphael_keys::Services::stop() {
                Ok(()) => { let _ = skyward_sys::kmsg("Raphael Keymaster services released for standby"); }
                Err(error) => { let _ = skyward_sys::kmsg(&format!("Raphael Keymaster standby release failed: {error:#}")); }
            }
        }
        if let Some(wlan) = &mut self.wlan {
            wlan.set_telemetry(lit);
        }
        let blocker = self.standby_blocker(lit)?;
        let status = (!lit).then_some(blocker.unwrap_or("ready to suspend"));
        if self.standby_status != status {
            self.standby_status = status;
            if let Some(status) = status {
                let _ = skyward_sys::kmsg(&format!("standby: {status}"));
            }
        }
        sleeper.allow(blocker.is_none());
        let mut fds = vec![self.inputs.fd(), uevents.fd(), sleeper.fd()];
        if let Some(i) = &self.installer {
            fds.push(i.fd());
        }
        if !self.layout_restart_required && let Some(c) = &self.control {
            fds.push(c.fd());
        }
        if let Some(twrp) = &self.twrp {
            fds.push(twrp.fd());
        }
        if let Some(e) = &self.eraser {
            fds.push(e.fd());
        }
        if let Some(sh) = &self.shell {
            fds.extend(sh.fds());
        }
        if let Some(w) = &self.worker {
            fds.push(w.fd());
        }
        if let Some(r) = &self.relabeler {
            fds.push(r.fd());
        }
        if let Some(b) = &self.backuper {
            fds.push(b.fd());
        }
        if let Some(d) = &self.decryptor {
            fds.push(d.fd());
        }
        if let Some(media) = &self.media {
            fds.push(media.fd());
        }
        fds.extend(self.aera.poll_fds());
        if let Some(browser) = &self.aera_browser && !browser.is_closing() { fds.push(browser.fd()); }
        if let Some(p) = &self.part_worker {
            fds.push(p.fd());
        }
        if let Some(scanner) = &self.boot_scanner {
            fds.push(scanner.fd());
        }
        if let Some(worker) = &self.root_worker {
            fds.push(worker.fd());
        }
        if let Some(w) = &self.wlan {
            fds.push(w.fd());
        }
        if let Some(c) = &self.skyward_checker {
            fds.push(c.fd());
        }
        if let Some(u) = &self.skyward_updater {
            fds.push(u.fd());
        }
        fds.push(self.readings.fd());
        let waiting = wait(&fds, timeout);
        // Process input and newly started work before granting leave again.
        sleeper.allow(false);
        waiting
    }

    /// A reason to keep the phone awake, after `show` has settled any black
    /// frame and applied the requested brightness.
    fn standby_blocker(&self, lit: bool) -> Result<Option<&'static str>> {
        if lit || !self.blanked || self.backlight.level != 0 {
            return Ok(Some("waiting for the display to go dark"));
        }
        let display = &self.cfg.display;
        if !display.can_suspend(self.blanked, self.backlight.level == 0, self.surface.is_off()) {
            return Ok(Some(if display.keep_kms_active { "system suspend disabled while KMS is active" }
                else { "waiting for the display pipeline to power off" }));
        }
        for (active, why) in [
            (self.installer.is_some(), "installation in progress"),
            (self.eraser.is_some(), "wipe in progress"),
            (self.worker.is_some(), "file operation in progress"),
            (self.backuper.is_some(), "backup or restore in progress"),
            (self.decryptor.is_some(), "decryption in progress"),
            (!self.aera.is_empty() || self.aera_browser.is_some(), "AERA session active"),
            (self.part_worker.is_some(), "partition operation in progress"),
            (self.root_worker.is_some(), "root operation in progress"),
            (self.skyward_checker.is_some() || self.skyward_updater.is_some() || self.relabeler.is_some() || self.ab_busy(), "system or update operation in progress"),
            (self.fastboot, "fastboot in use"),
            (self.sideloading, "sideload in use"),
            (self.wifi_transfer.is_some(), "Wi-Fi file transfer active"),
            (self.leave_at.is_some(), "power action pending"),
        ] {
            if active {
                return Ok(Some(why));
            }
        }
        let joining = self.app.state.wlan.as_ref().and_then(|w| w.joined.as_ref()).is_some_and(|j| matches!(j.stage, Joining::Joining | Joining::Addressing));
        if joining {
            return Ok(Some("Wi-Fi connecting"));
        }
        if let Some(sh) = &self.shell && !sh.waiting()? {
            return Ok(Some("terminal command running"));
        }
        if self.asked.is_some() {
            return Ok(Some("battery reading pending after a device event"));
        }
        Ok(match usb_link() {
            Ok(UsbLink::Connected) => Some("USB host connected"),
            Err(_) => Some("USB connection state unavailable"),
            Ok(_) => None,
        })
    }

    fn ab_busy(&self) -> bool {
        false
    }

    /// The request in misc is done with: a restart from here on starts the
    /// system rather than coming back to what it asked.
    fn done_with_request(&mut self) -> Result<()> {
        if self.kept {
            bcb::clear(&self.misc)?;
            self.kept = false;
        }
        Ok(())
    }

    /// The mount page shows the partitions as they are when it opens and
    /// after each change; why they cannot be read is the page's to say.
    fn mounts(&self) -> Result<Vec<skyward_ui::app::MountRow>, String> {
        read_mounts(self.cfg, self.programs, self.app.state.lang).map_err(|e| format!("{e:#}"))
    }
}

/// What the work under way told since the last turn, each kind of work
/// taken in by a method of its own.
impl Pages<'_> {
    /// What the installer told: its page follows it, and its end starts
    /// what the package, the request or rescue asked for after it.
    fn installer_told(&mut self, now: u64) -> Result<()> {
        use skyward_install::{Event as Told, Outcome};
        let told = self.installer.as_ref().map(Installer::events).unwrap_or_default();
        for ev in told {
            self.twrp_install_event(&ev)?;
            let finished = matches!(ev, Told::Finished(_));
            let installed = matches!(ev, Told::Finished(Outcome::Ran { .. }));
            let script_cache = matches!(ev, Told::Finished(Outcome::Ran { wipe_cache: true, .. }));
            let cli_result = match &ev {
                Told::Finished(outcome) => self.take_twrp_install_result(outcome),
                _ => None,
            };
            eprintln!("install {ev:?}");
            match &ev {
                // Rescue's own erasing tells rescue how it went once it
                // ends; file transfer that will not let internal
                // storage go keeps it from starting.
                Told::Wipe => {
                    ensure!(self.eraser.is_none(), "erasing is under way already");
                    self.stop_wifi_transfer(true);
                    if withhold(&mut self.transfer, &mut self.app, now)? {
                        let interlock = self.wlan.as_ref().and_then(wlan::Worker::interlock);
                        self.eraser = Some(rescue_wipe(&mut self.app, &self.cfg, interlock)?);
                        self.rescue_erasing = true;
                    } else {
                        self.installer.as_ref().context("rescue asked for erasing")?.wiped(false);
                    }
                }
                Told::Reboot(target) => self.rescue_leaves = Some(rescue_target(target)),
                Told::GptWriting => self.layout_restart_required = true,
                _ => {}
            }
            let patch_outcome = match &ev {
                Told::Finished(outcome) => {
                    let baseline = self.auto_patch_baseline.take();
                    baseline.filter(|_| !self.layout_restart_required && crate::root_management::post_install_boot_candidate(outcome))
                        .map(|baseline| (baseline, outcome.clone()))
                }
                _ => None,
            };
            if patch_outcome.is_none() {
                self.app.install(ev, now);
            }
            if finished {
                let finished_installer = self.installer.take();
                self.sideloading = false;
                if self.layout_restart_required {
                    drop(finished_installer);
                    self.closed.clear();
                    self.app.data_unmounted();
                    self.done_with_request()?;
                    if let Some((reply, result)) = cli_result {
                        self.defer_twrp_usb();
                        reply.send(result);
                    }
                    if installed {
                        self.leave = Target::Recovery;
                        self.leave_at = Some(now + LEAVE_AFTER_MS);
                    }
                    continue;
                }
                if self.raphael_rom_mounts() && let Err(error) = crate::prepare_unslotted(self.cfg, true) {
                    skyward_sys::kmsg(&format!("Raphael ROM mounts and services not restored after installing: {error:#}"))?;
                }
                if self.raphael_rom_mounts() {
                    if !self.cfg.raphael_retrofit && self.app.state.data.storage_open()
                        && !mount::is_mount_point(Path::new(skyward_crypto::data::SDCARD))? {
                        if mount::is_mount_point(Path::new(skyward_crypto::data::MOUNT))? {
                            self.app.data_mounted();
                        } else {
                            self.app.data_unmounted();
                        }
                    }
                    self.read_at = Instant::now();
                    read_details(self.cfg, &mut self.info, &mut self.unread.details)?;
                    self.app.refresh();
                }
                drop(finished_installer);
                if self.cfg.raphael_retrofit || (installed && self.raphael_waiting_for_rom) {
                    match crate::standalone::rom_ready(self.cfg) {
                        Ok(true) => {
                            self.raphael_waiting_for_rom = false;
                            self.app.state.wlan_needs_rom = false;
                            self.app.set_system_backup_available(!self.cfg.raphael_retrofit
                                || crate::retrofit::system_backings().is_ok());
                            if self.app.state.only_a_internal_backup {
                                match crate::raphael_parts::backup_choices(self.cfg.raphael_retrofit, false) {
                                    Ok(choices) => self.app.state.backup_images = choices,
                                    Err(error) => skyward_sys::kmsg(&format!("Raphael custom partition choices: {error:#}"))?,
                                }
                            }
                            self.app.refresh();
                        }
                        result => {
                            self.raphael_waiting_for_rom = true;
                            self.app.set_system_backup_available(false);
                            self.app.state.backup_images = crate::raphael_parts::backup_choices(self.cfg.raphael_retrofit, true)
                                .unwrap_or_default();
                            self.app.refresh();
                            match result {
                                Err(error) => skyward_sys::kmsg(&format!("Raphael ROM could not be confirmed after installing: {error:#}"))?,
                                _ => skyward_sys::kmsg("Raphael still awaits a ROM after installing")?,
                            }
                        }
                    }
                }
                // A sideload or an update the system asked for is done
                // with however it went, and so is rescue, once its page
                // is left or the computer asks the phone to leave. A
                // sideload asked to leaves on its own after it, and an
                // update that went in does, once what the package or the
                // request asked to be erased is.
                if matches!(self.request.work, Work::Sideload { .. } | Work::Update(_) | Work::Rescue) {
                    self.done_with_request()?;
                }
                let (leaves, cache_after) = match &self.request.work {
                    Work::Sideload { auto_reboot } => (*auto_reboot, script_cache),
                    Work::Update(update) => (installed, script_cache || (installed && update.wipe_cache)),
                    _ => (false, script_cache),
                };
                if cache_after && !self.app.state.cache_partition {
                    skyward_sys::kmsg("the install asked for the cache partition to be erased, and the phone has none")?;
                }
                if installed {
                    self.auto_recovery_protect();
                }
                if let Some((baseline, outcome)) = patch_outcome {
                    // A script that needs a subsequent wipe must finish that work normally.
                    // Do not store a Boot rollback on a volume about to be erased.
                    if !leaves && !(cache_after && self.app.state.cache_partition) {
                        self.start_post_install_patch(baseline, outcome, now);
                    } else {
                        self.app.state.root.post_install_message = Some(self.app.state.lang.among(
                            "刷机要求清理或重启，已跳过自动修补。",
                            "刷機要求清理或重新啟動，已略過自動修補。",
                            "Install requested a wipe or reboot; automatic patch skipped.",
                        ).into());
                        self.app.install(Told::Finished(outcome), now);
                    }
                }
                if cache_after && self.app.state.cache_partition {
                    ensure!(self.eraser.is_none(), "erasing is under way already");
                    self.eraser = Some(parts_wipe(
                        &mut self.app, self.cfg, vec![Step::Cache], false, None, None,
                    )?);
                    self.erase_leaves = leaves;
                } else if leaves {
                    self.leave_at = Some(now + LEAVE_AFTER_MS);
                }
                if let Some((reply, result)) = cli_result {
                    if cache_after && self.app.state.cache_partition && result.is_ok() {
                        self.twrp_erase = Some(reply);
                    } else {
                        self.defer_twrp_usb();
                        reply.send(result);
                    }
                }
                // Rescue asked to come back is told so in misc, as
                // Android's own recovery tells it.
                if let Some((target, again)) = self.rescue_leaves.take()
                    && self.can_leave_for(target, now)?
                {
                    if target == Target::System {
                        self.auto_recovery_protect();
                    }
                    if again {
                        bcb::write(&self.misc, &bcb::Bcb { command: "boot-rescue".into(), args: Vec::new() })?;
                    }
                    skyward_sys::power(power_target(target))?;
                }
            }
        }
        Ok(())
    }

    /// What the eraser told: its page follows it, or rescue's does, and
    /// its end is the end of what asked for it.
    fn eraser_told(&mut self, now: u64) -> Result<()> {
        let told = self.eraser.as_ref().map(Eraser::events).unwrap_or_default();
        let mut erased = false;
        for ev in told {
            match ev {
                // Rescue's page says only that erasing is under way.
                wipe::Event::At(_) | wipe::Event::Progress(..) if self.rescue_erasing => {}
                wipe::Event::At(step) => self.app.erase_at(part(step)),
                wipe::Event::Progress(done, total) => self.app.erase_progress(done, total),
                // Rescue stays on: its request stays in misc, and the
                // computer hears how erasing went.
                wipe::Event::Ended(outcome) if self.rescue_erasing => {
                    let said = outcome.as_ref().map_or_else(wipe::said, |_| "done".to_string());
                    skyward_sys::kmsg(&format!("erasing for rescue ended: {said}"))?;
                    self.installer.as_ref().context("rescue waits for erasing to end")?.wiped(outcome.is_ok());
                    self.app.rescue_wiped(outcome.map_err(erase_stop), now);
                    if self.app.state.data == Data::Erased {
                        self.closed.clear();
                    }
                    self.rescue_erasing = false;
                    erased = true;
                }
                wipe::Event::DataReset { reopenable } => {
                    self.session_credentials.clear();
                    self.remembered_credentials.clear();
                    self.credentials_dirty = true;
                    self.credentials_retry_at = None;
                    self.saved_wlan = None;
                    self.wlan_read_failed = false;
                    self.wlan_attempt = None;
                    self.app.set_saved_wlan(Vec::new());
                    self.closed.clear();
                    self.app.data_reset(reopenable);
                }
                wipe::Event::Opened(opening) => {
                    if let Some(mounted) = &opening.mounted {
                        log_mounted(mounted)?;
                    }
                    self.closed = opening.closed;
                    show_closed(&mut self.app, &self.closed)?;
                    follow_system_language(&mut self.app, self.request.locale.as_deref())?;
                    follow_system_zone(&mut self.app, kept_time_zone()?.as_deref(), &self.info)?;
                }
                wipe::Event::Ended(outcome) => {
                    let said = outcome.as_ref().map_or_else(wipe::said, |_| "done".to_string());
                    let succeeded = outcome.is_ok();
                    skyward_sys::kmsg(&format!("erasing ended: {said}"))?;
                    // As with the phone's own recovery, the request is
                    // done with either way, so a restart starts the
                    // system rather than erasing again. A factory
                    // reset done is what an update that asked for one
                    // asked, too.
                    self.done_with_request()?;
                    if outcome.is_ok() && self.app.state.erase.reset {
                        bcb::clear(&self.misc)?;
                    }
                    if outcome.is_ok() && self.erase_leaves {
                        self.leave_at = Some(now + LEAVE_AFTER_MS);
                    }
                    self.app.erase_ended(outcome.map_err(erase_stop), now);
                    if self.cfg.raphael_image() && self.app.state.erase.reset && self.app.state.data != Data::Erased
                        && !mount::is_mount_point(Path::new(skyward_crypto::data::MOUNT))?
                    {
                        self.closed.clear();
                        self.app.data_unmounted();
                    }
                    // Users of a data partition erased whole have no
                    // files left to open.
                    if self.app.state.data == Data::Erased {
                        self.closed.clear();
                    }
                    if let Some(reply) = self.twrp_erase.take() {
                        self.defer_twrp_usb();
                        reply.send(if succeeded { Ok(String::new()) } else { Err(anyhow!("{said}")) });
                    }
                    erased = true;
                }
            }
        }
        // Erasing all data makes /metadata afresh, and the settings with it
        // are written there again.
        if erased {
            self.eraser = None;
            self.keeper.remade();
        }
        Ok(())
    }

    /// What copying, moving or deleting told; once it has ended, the
    /// folder shown is read again for what the work changed.
    fn files_told(&mut self, now: u64) -> Result<()> {
        let told = self.worker.as_ref().map(filework::Worker::events).unwrap_or_default();
        let mut worked = false;
        for ev in told {
            match ev {
                filework::Event::Progress(p) => self.app.file_progress((p.bytes, p.total_bytes), (p.entries, p.total_entries)),
                filework::Event::Relabeling(_) => unreachable!("work on files gives no labels"),
                filework::Event::Ended(end) => {
                    self.app.file_job_ended(job_end(end), now);
                    worked = true;
                }
            }
        }
        if worked {
            self.worker = None;
            let folder = self.app.state.files.path.clone();
            list(&mut self.app, folder)?;
        }
        Ok(())
    }

    /// What giving the data partition's files their labels told.
    fn relabel_told(&mut self, now: u64) {
        let told = self.relabeler.as_ref().map(filework::Worker::events).unwrap_or_default();
        let mut relabeled = false;
        for ev in told {
            match ev {
                filework::Event::Relabeling(p) => self.app.relabel_progress(p.checked, p.total, p.changed),
                filework::Event::Progress(_) => unreachable!("relabeling moves no bytes"),
                filework::Event::Ended(end) => {
                    self.app.relabel_ended(job_end(end), now);
                    relabeled = true;
                }
            }
        }
        if relabeled {
            self.relabeler = None;
        }
    }

    /// Whether a finished multi-Android run left the phone set to start
    /// another system, with no pending firmware choice to make first: then
    /// the phone restarts into it on its own, as boot profile switching does.
    fn multi_android_should_restart_system(&self) -> bool {
        let multi = &self.app.state.multi_android;
        multi.switch_after && !multi.restart && !self.app.multi_android_firmware_pending()
    }

    /// What the work on whole partitions told.
    fn parts_told(&mut self, now: u64) -> Result<()> {
        let told = self.part_worker.as_ref().map(partwork::Worker::events).unwrap_or_default();
        let mut parted = false;
        for ev in told {
            match ev {
                partwork::Event::Listed(names) => self.app.part_listed(names),
                partwork::Event::At(index) => self.app.part_at(index),
                partwork::Event::LayoutStage(stage) => self.app.layout_stage(stage),
                partwork::Event::LayoutBlocked => {
                    self.layout_restart_required = false;
                    if !mount::is_mount_point(Path::new(skyward_crypto::data::MOUNT))? {
                        self.closed.clear();
                        self.app.data_unmounted();
                    }
                }
                partwork::Event::GptAlreadyStock => {
                    self.layout_restart_required = false;
                    self.app.gpt_already_stock(now);
                    self.part_worker = None;
                }
                partwork::Event::BootSwitchBlocked => self.app.state.boot_switch_recovery_only = true,
                partwork::Event::MultiAndroidStage(stage) => {
                    self.app.state.multi_android.progress = stage;
                    self.app.refresh();
                }
                partwork::Event::MultiAndroidOutput(line) => self.app.multi_android_output(line),
                partwork::Event::MultiAndroidFirmware(parts) => self.app.multi_android_firmware(parts),
                partwork::Event::MultiAndroidFirmwareDone(outcome) => {
                    self.part_worker = None;
                    if let Err(error) = &outcome {
                        let _ = skyward_sys::kmsg(&format!("multi-Android firmware: {error}"));
                    }
                    let done_ok = outcome.is_ok();
                    self.app.multi_android_firmware_done(outcome);
                    if done_ok && self.multi_android_should_restart_system() {
                        self.leave = Target::System;
                        self.leave_at = Some(now + LEAVE_AFTER_MS);
                    }
                }
                partwork::Event::MultiAndroidDone { outcome, gpt } => {
                    self.part_worker = None;
                    let restart = gpt && (outcome.is_ok() || bcb::read(&self.misc).map_or(true, |message| crate::raphael_resize::multi_system::pending(&message)));
                    self.layout_restart_required = restart;
                    if !mount::is_mount_point(Path::new(skyward_crypto::data::MOUNT))? {
                        self.closed.clear();
                        self.app.data_unmounted();
                    }
                    if gpt && !restart && let Err(error) = crate::prepare_unslotted(self.cfg, false) {
                        let _ = skyward_sys::kmsg(&format!("restore ROM mounts after multiboot: {error:#}"));
                    }
                    if !restart {
                        self.read_multi_android_groups();
                    }
                    self.app.multi_android_finished(outcome, restart);
                    if matches!(self.app.state.multi_android.work, Some(Ok(()))) && self.multi_android_should_restart_system() {
                        // A switch is complete once the boot images are written:
                        // start the system chosen, as the boot profile page does.
                        self.leave = Target::System;
                        self.leave_at = Some(now + LEAVE_AFTER_MS);
                    }
                }
                partwork::Event::MultiAndroidPreflight { package, data_gib, backing, outcome } => {
                    self.part_worker = None;
                    self.app.set_multi_android_capacity(&package, data_gib, backing, outcome);
                }
                partwork::Event::BootProfile(result) => {
                    self.part_worker = None;
                    if let Some(reply) = self.cli_boot_profile.take() {
                        self.defer_twrp_usb();
                        reply.send(result.map_err(anyhow::Error::msg));
                    }
                    if self.app.screen() == Screen::BootSwitch {
                        self.effect(Effect::ReadBootTargets, now)?;
                    }
                }
                partwork::Event::Ended(index, item, said) => {
                    skyward_sys::kmsg(&format!("partition work: item {index} ended as {item:?}"))?;
                    self.app.part_ended(index, item_end(item), &said);
                }
                partwork::Event::Done(done) => {
                    skyward_sys::kmsg(&format!("partition work ended: {done:?}"))?;
                    let work = self.app.state.part_work.as_ref().context("partition work shows on its page")?;
                    let whole = done.is_ok() && !work.items.iter().any(|(_, s)| matches!(s, ItemState::Ended(ItemEnd::Failed(_))));
                    let data = work.items.iter().any(|(name, _)| name == DATA_PARTITION);
                    let asked = work.asked;
                    let switching = matches!(work.kind, PartKind::SwitchLayout);
                    let boot_switch = matches!(work.kind, PartKind::BootSwitch(_));
                    let boot_already_current = boot_switch && work.layout_stage == 0;
                    // What the system asked for is done with either way,
                    // and the phone leaves on its own once it went
                    // through every partition.
                    if asked {
                        self.done_with_request()?;
                        if whole {
                            self.leave_at = Some(now + LEAVE_AFTER_MS);
                        }
                    }
                    let data_still_mounted = self.cfg.raphael_image() && !self.layout_restart_required
                        && !whole && (data || switching) && mount::is_mount_point(Path::new(skyward_crypto::data::MOUNT))?;
                    let previous_data = data_still_mounted.then(|| self.app.state.data.clone());
                    if (data && !data_still_mounted) || (switching && self.layout_restart_required) {
                        self.closed.clear();
                    }
                    if switching && whole {
                        self.leave = Target::Recovery;
                        self.leave_at = Some(now + LEAVE_AFTER_MS);
                    }
                    if boot_switch && whole {
                        self.leave = Target::System;
                        self.leave_at = Some(if boot_already_current { now } else { now + LEAVE_AFTER_MS });
                    }
                    if boot_switch && !whole && !self.app.state.boot_switch_recovery_only {
                        self.layout_restart_required = false;
                    }
                    self.app.part_work_ended(done.map_err(part_stop), now);
                    if let Some(previous_data) = previous_data {
                        self.app.state.data = previous_data;
                        self.app.refresh();
                    }
                    parted = true;
                }
            }
        }
        // Work on whole partitions may have erased or made afresh the one
        // the settings are kept on.
        if parted {
            self.part_worker = None;
            self.keeper.remade();
        }
        Ok(())
    }

    /// What backing up or restoring told.
    fn backup_told(&mut self, now: u64) {
        let told = self.backuper.as_ref().map(backup::Worker::events).unwrap_or_default();
        let mut backed = false;
        let mut cli_result = None;
        for ev in told {
            match ev {
                backup::Event::Plan(plan) => self.app.backup_plan(plan),
                backup::Event::At { item, done, of, checking } => self.app.backup_at(BackupAt { item, done, of, checking }),
                backup::Event::RemapSystem => self.restore_remaps_system = true,
                backup::Event::Ended(end) => {
                    if self.cli_backup.is_some() {
                        cli_result = Some(match &end {
                            backup::End::Saved(folder) => Ok(folder.display().to_string()),
                            backup::End::Restored { unmade } if unmade.is_empty() => Ok("Restore completed".into()),
                            backup::End::Restored { unmade } => Ok(format!("Restore completed with {} skipped paths", unmade.len())),
                            backup::End::Stopped => Err(anyhow!("backup or restore cancelled")),
                            backup::End::Refused(reason) => Err(anyhow!("{reason}")),
                            backup::End::Failed(error) => Err(anyhow!("{error}")),
                        });
                    }
                    self.app.backup_ended(backup_end(end), now);
                    backed = true;
                }
            }
        }
        if backed {
            let _finished_restore = self.backuper.take();
            if std::mem::take(&mut self.restore_remaps_system) {
                if let Err(error) = crate::prepare_unslotted(self.cfg, true) {
                    self.app.report(&format!("{error:#}"), now);
                    if cli_result.as_ref().is_some_and(Result::is_ok) {
                        cli_result = Some(Err(error.context("restore completed but ROM mounts could not be refreshed")));
                    }
                }
                self.read_at = Instant::now();
                if let Err(error) = read_details(self.cfg, &mut self.info, &mut self.unread.details) {
                    self.app.report(&format!("{error:#}"), now);
                }
                self.app.refresh();
            }
        }
        if let Some(result) = cli_result {
            self.defer_twrp_usb();
            if let Some(reply) = self.cli_backup.take() {
                reply.send(result);
            }
        }
    }



    /// What the WLAN told; its page scans again now and then while it
    /// shows, as the stock settings do. A system clock set to the time a
    /// server gave shows in the status bar at once.
    fn wlan_told(&mut self, now: u64) -> Result<()> {
        if let Some((told, traffic, authenticated, clock_set)) = self.wlan.as_ref().map(wlan::Worker::told) {
            if let Some(w) = told {
                if matches!(w.power, WlanPower::Off | WlanPower::Failed(_))
                    || w.joined.as_ref().is_some_and(|joined| joined.stage == Joining::WrongPassword) {
                    self.wlan_attempt = None;
                }
                self.app.set_wlan(w);
            }
            if let Some(t) = traffic {
                self.app.set_traffic(t);
            }
            if let Some(attempt) = self.wlan_attempt.as_mut().filter(|attempt| Some(attempt.id) == authenticated) {
                attempt.authenticated = true;
                if attempt.save && self.saved_wlan.is_none() && !self.app.state.data.storage_open() {
                    let text = self.app.state.lang.among("存储解锁后保存网络", "儲存空間解鎖後儲存網路", "Unlock storage to save this network");
                    self.app.saved_wlan_notice(text, now);
                }
            }
            if clock_set {
                self.read_clock()?;
            }
        }
        let wlan_on = self.app.state.wlan.as_ref().is_some_and(|w| w.power == WlanPower::On);
        if self.app.screen() == Screen::Wlan && wlan_on && self.scanned_at.elapsed() >= SCAN_EVERY {
            self.scanned_at = Instant::now();
            wlan_worker(&self.wlan)?.send(wlan::Command::Scan);
        }
        Ok(())
    }

    fn join_wlan(&mut self, ssid: Vec<u8>, name: String, security: Security, password: Secret, save: bool) -> Result<()> {
        self.wlan_attempt_id = self.wlan_attempt_id.wrapping_add(1);
        let id = self.wlan_attempt_id;
        self.wlan_attempt = security.password().then(|| WlanAttempt {
            id, network: SavedNetwork { ssid: ssid.clone(), security }, password: password.clone(), authenticated: false, save,
        });
        wlan_worker(&self.wlan)?.send(wlan::Command::Join { ssid, name, security, password: password.0, attempt: id });
        Ok(())
    }

    fn set_wlan_saved(&mut self, network: SavedNetwork, save: bool, disconnect: bool, now: u64) {
        let result = (|| -> Result<()> {
            let current = self.saved_wlan.as_ref().context("saved WLAN storage is not available")?;
            let mut entries = current.clone();
            if save {
                let attempt = self.wlan_attempt.as_ref().filter(|attempt| attempt.authenticated && attempt.network == network)
                    .context("the network has not authenticated with a password in this session")?;
                if let Some((_, password)) = entries.iter_mut().find(|(key, _)| *key == network) {
                    *password = attempt.password.clone();
                } else {
                    ensure!(entries.len() < settings::WLAN_LIMIT, "the saved WLAN list is full");
                    entries.push((network.clone(), attempt.password.clone()));
                }
            } else {
                entries.retain(|(key, _)| *key != network);
            }
            if entries != *current {
                ensure!(!self.settings_busy() && settings::write_wlan(&entries, self.app.state.data.storage_open())?, "saved WLAN storage is not writable");
                self.app.set_saved_wlan(entries.iter().map(|(network, _)| network.clone()).collect());
                self.saved_wlan = Some(entries);
            }
            if !save {
                if let Some(attempt) = self.wlan_attempt.as_mut().filter(|attempt| {
                    attempt.network.ssid == network.ssid && network.connection_security(attempt.network.security).is_some()
                }) {
                    attempt.save = false;
                }
                if disconnect && self.app.state.wlan.as_ref().and_then(|wlan| wlan.joined.as_ref()).is_some_and(|joined| {
                    joined.ssid == network.ssid && network.connection_security(joined.security).is_some()
                }) {
                    self.wlan_attempt = None;
                    if let Some(wlan) = &self.wlan {
                        wlan.send(wlan::Command::Leave);
                    }
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            let _ = skyward_sys::kmsg(&format!("saved WLAN change failed: {error:#}"));
            let lang = self.app.state.lang;
            let text = if save {
                lang.among("无法保存网络，请检查存储或清理已保存的网络", "無法儲存網路，請檢查儲存空間或清理已儲存的網路", "Could not save network; check storage or forget an old network")
            } else {
                lang.among("无法删除已保存的网络", "無法刪除已儲存的網路", "Could not forget saved network")
            };
            self.app.saved_wlan_notice(text, now);
        }
    }

    fn keep_wlan(&mut self, now: u64) {
        if self.wlan.is_none() {
            return;
        }
        if self.saved_wlan.is_none() && !self.wlan_read_failed {
            match settings::read_wlan(self.app.state.data.storage_open()) {
                Ok(Some(entries)) => {
                    self.app.set_saved_wlan(entries.iter().map(|(network, _)| network.clone()).collect());
                    self.saved_wlan = Some(entries);
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = skyward_sys::kmsg(&format!("saved WLAN networks were not read: {error:#}"));
                    self.wlan_read_failed = true;
                }
            }
        }
        if (self.saved_wlan.is_some() || self.wlan_read_failed)
            && let Some(attempt) = self.wlan_attempt.as_mut().filter(|attempt| attempt.authenticated && attempt.save)
        {
            attempt.save = false;
            let network = attempt.network.clone();
            self.set_wlan_saved(network, true, false, now);
        }
    }

    fn settings_busy(&self) -> bool {
        self.fastboot || self.installer.is_some() || self.eraser.is_some() || self.backuper.is_some()
            || self.part_worker.is_some() || self.root_worker.is_some() || self.relabeler.is_some() || self.ab_busy()
    }

    /// Settings changed go into their file a moment after the last change,
    /// while nothing else has /metadata: not in fastboot, whose fastbootd
    /// may, nor while an install, a merge, erasing, a backup or work on
    /// whole partitions is under way.
    fn keep_settings(&mut self, now: u64) -> Result<()> {
        if self.remembered_enabled != self.app.state.remember_credential {
            if self.app.state.remember_credential {
                self.remembered_credentials.clone_from(&self.session_credentials);
                self.credentials_dirty |= !self.remembered_credentials.is_empty();
            } else {
                self.read_remembered = false;
                self.remembered_credentials.clear();
                self.credentials_dirty = true;
            }
            self.credentials_retry_at = None;
        }
        self.remembered_enabled = self.app.state.remember_credential;
        let metadata_busy = self.settings_busy() || self.decryptor.is_some();
        if !metadata_busy {
            self.keep_wlan(now);
        }
        if !metadata_busy
            && let Some(due) = self.keeper.due(self.app.settings(), now)
        {
            match settings::write(&due, self.cfg.device.codename == "raphael") {
                Ok(()) => {
                    skyward_sys::kmsg("the settings are kept")?;
                    self.keeper.written(due);
                }
                Err(e) => {
                    skyward_sys::kmsg(&format!("the settings were not kept: {e:#}"))?;
                    self.keeper.failed();
                }
            }
        }
        if !metadata_busy && self.credentials_dirty && self.credentials_retry_at.is_none_or(|retry_at| now >= retry_at) {
            match settings::write_credentials(&self.remembered_credentials, self.cfg.device.codename == "raphael") {
                Ok(()) => {
                    self.credentials_dirty = false;
                    self.credentials_retry_at = None;
                }
                Err(error) => {
                    let first_failure = self.credentials_retry_at.is_none();
                    self.credentials_retry_at = Some(monotonic_ms().saturating_add(5_000));
                    if first_failure {
                        skyward_sys::kmsg(&format!("remembered credentials were not kept: {error:#}"))?;
                        self.app.report(self.app.state.lang.among(
                            "无法更新已保存的解密密码。", "無法更新已儲存的解密密碼。", "Could not update the saved decryption password."), now);
                    }
                }
            }
        }
        Ok(())
    }


    /// What asking GitHub for Skyward's newest release, and updating to it,
    /// told.
    fn skyward_told(&mut self, now: u64) -> Result<()> {
        let told = self.skyward_checker.as_ref().map(updates::Worker::events).unwrap_or_default();
        let mut asked = false;
        for ev in told {
            let updates::Event::SkywardChecked(answer) = ev else { unreachable!("asking GitHub downloads nothing") };
            skyward_sys::kmsg(&format!("GitHub told of Skyward's newest release: {answer:?}"))?;
            self.reply_to_cli_update_check(&answer);
            self.app.skyward_checked(answer);
            asked = true;
        }
        if asked {
            self.skyward_checker = None;
        }
        let told = self.skyward_updater.as_ref().map(updates::Worker::events).unwrap_or_default();
        let mut updated = false;
        for ev in told {
            match ev {
                updates::Event::Progress(progress, rate) => self.app.skyward_progress(SkywardStage::Download(progress), rate),
                updates::Event::Writing { done, total } => self.app.skyward_progress(SkywardStage::Write { done, total }, 0),
                updates::Event::Ended(end) => {
                    let end = match end {
                        updates::End::Updated => SkywardEnd::Updated,
                        updates::End::Stopped => SkywardEnd::Stopped,
                        updates::End::Failed(why) => SkywardEnd::Download(why),
                        updates::End::NotWritten(why) => SkywardEnd::NotWritten(why),
                        updates::End::WriteFailed(why) => SkywardEnd::WriteFailed(why),
                        updates::End::Downloaded => unreachable!("Skyward's build is written once it is downloaded"),
                    };
                    self.skyward_update_written |= end == SkywardEnd::Updated;
                    if let Some(reply) = self.cli_update.take() {
                        let result = match &end {
                            SkywardEnd::Updated => Ok("Skyward updated. Reboot into recovery to start the new build.".into()),
                            SkywardEnd::Stopped => Ok("Update cancelled".into()),
                            SkywardEnd::Download(why) => Err(anyhow!("Skyward download failed: {why:?}")),
                            SkywardEnd::NotWritten(why) => Err(anyhow!(why.clone())),
                            SkywardEnd::WriteFailed(why) => Err(anyhow!("writing recovery failed: {why}")),
                        };
                        self.defer_twrp_usb();
                        reply.send(result);
                    }
                    skyward_sys::kmsg(&format!("updating Skyward ended: {end:?}"))?;
                    self.app.skyward_ended(end, now);
                    updated = true;
                }
                updates::Event::SkywardChecked(_) => unreachable!("an update asks nothing of its own"),
            }
        }
        if updated {
            self.skyward_updater = None;
        }
        Ok(())
    }

    fn start_skyward_check(&mut self) -> Result<()> {
        ensure!(self.skyward_checker.is_none(), "an update check is already running");
        ensure!(!self.skyward_update_written, "reboot into recovery to start the installed Skyward update");
        let probe = self.cfg.wlan.as_ref().context("this recovery has no WLAN configuration")?.probe.clone();
        let task = updates::Task::CheckSkyward {
            probe,
            codename: self.cfg.device.codename.clone(),
            profile: skyward_install::upgrade::Profile::for_device(self.cfg),
            installed_build: self.cfg.raphael_ota_build,
            channel: self.app.state.skyward_channel,
        };
        self.skyward_checker = Some(updates::Worker::start(task, self.servers.clone())?);
        Ok(())
    }

    fn start_skyward_online(&mut self, build: skyward_net::github::Build) -> Result<()> {
        skyward_sys::kmsg(&format!("updating Skyward to {}", build.name))?;
        let path = Path::new(skyward_sys::RUN).join(&build.name);
        self.start_skyward_update(updates::Task::UpdateSkyward {
            path, build,
            codename: self.cfg.device.codename.clone(),
            profile: skyward_install::upgrade::Profile::for_device(self.cfg),
            installed_build: self.cfg.raphael_ota_build,
        })
    }

    fn start_skyward_update(&mut self, task: updates::Task) -> Result<()> {
        ensure!(!self.skyward_update_written, "reboot into recovery to start the installed Skyward update");
        ensure!(self.skyward_updater.is_none(), "Skyward is being updated already");
        ensure!(!self.settings_busy() && self.leave_at.is_none() && !self.layout_restart_required,
            "finish the active recovery operation before updating");
        self.skyward_updater = Some(updates::Worker::start(task, self.servers.clone())?);
        Ok(())
    }

    /// How opening the data partition, or a user's own files in it, ended.
    fn decrypt_told(&mut self, now: u64) -> Result<()> {
        let Some(ended) = self.decryptor.as_ref().and_then(Decryptor::ended) else { return Ok(()) };
        self.decryptor = None;
        let cli_result = self.twrp_data.as_ref().map(|_| match &ended {
            decrypt::Ended::Opened(result, _) => result.as_ref().map(|_| true).map_err(String::clone),
            decrypt::Ended::Unlocked(result) => result.as_ref().map(|_| false).map_err(String::clone),
        });
        match ended {
            decrypt::Ended::Opened(Ok(opening), remembered) => {
                if let Some(remembered) = remembered.filter(|_| self.read_remembered && self.app.state.remember_credential) {
                    self.read_remembered = false;
                    match remembered {
                        Ok((credentials, legacy)) => {
                            self.app.state.data_has_credential |= !credentials.is_empty();
                            self.remembered_credentials = credentials;
                            self.credentials_dirty |= legacy;
                        }
                        Err(why) => skyward_sys::kmsg(&format!("remembered credentials were not read: {why}"))?,
                    }
                }
                if let Some(mounted) = &opening.mounted {
                    log_mounted(mounted)?;
                }
                self.closed = opening.closed;
                if crate::standalone::enabled(self.cfg) && self.old_userdata_mapped()? {
                    self.app.select_old_userdata_backup();
                }
                show_closed(&mut self.app, &self.closed)?;
                self.try_remembered_unlock(now)?;
                follow_system_language(&mut self.app, self.request.locale.as_deref())?;
                follow_system_zone(&mut self.app, kept_time_zone()?.as_deref(), &self.info)?;
            }
            decrypt::Ended::Opened(Err(why), _) => {
                skyward_sys::kmsg(&format!("the data partition stays closed: {why}"))?;
                // The update the system asked for cannot be read, and
                // is done with.
                if self.pending.take().is_some() {
                    let failed = skyward_install::Outcome::Failed(skyward_install::Failure::Unreadable(why.clone()));
                    self.app.install(skyward_install::Event::Finished(failed), now);
                    self.done_with_request()?;
                }
                self.app.data_failed(why);
            }
            decrypt::Ended::Unlocked(Ok(still)) => {
                if let Some((user, credential, _)) = self.pending_unlock.take() {
                    if self.app.state.remember_credential && self.remembered_credentials.get(&user) != Some(&credential) {
                        self.remembered_credentials.insert(user, credential.clone());
                        self.credentials_dirty = true;
                        self.credentials_retry_at = None;
                    }
                    self.session_credentials.insert(user, credential);
                }
                self.closed = still;
                show_closed(&mut self.app, &self.closed)?;
                self.try_remembered_unlock(now)?;
            }
            decrypt::Ended::Unlocked(Err(why)) => {
                skyward_sys::kmsg(&format!("what was entered did not open the user's files: {why}"))?;
                if let Some((user, _, true)) = self.pending_unlock.take() {
                    self.session_credentials.remove(&user);
                    self.credentials_dirty |= self.remembered_credentials.remove(&user).is_some();
                    self.credentials_retry_at = None;
                    let lang = self.app.state.lang;
                    self.app.unlock_failed(lang.among(
                        "已保存的密码无法解锁，请输入当前锁屏密码。若系统限制重试，请稍等再试。",
                        "已儲存的密碼無法解鎖，請輸入目前的鎖定密碼。若系統限制重試，請稍後再試。",
                        "The saved password could not unlock Data. Enter the current screen lock; wait if Android limits retries.",
                    ).into(), now);
                } else {
                    self.app.unlock_failed(why, now);
                }
            }
        }
        // Screenshots taken while internal storage was closed go into
        // the gallery's once it opens.
        if self.app.state.place_open(Place::Storage)
            && !self.old_userdata_mapped()?
            && let Err(e) = keep_held_screenshots()
        {
            let why = format!("{e:#}");
            skyward_sys::kmsg(&format!("the screenshots held did not go into the gallery's: {why}"))?;
            self.app.screenshots_not_kept(&why, now);
        }
        // The update the system asked for starts once what holds it is
        // open; until the user whose own files hold it unlocks them,
        // its page says to.
        if let Some(wanted) = self.pending.take() {
            match wanted.needs {
                Needs::User(user) if self.closed.iter().any(|c| c.user == user) => {
                    self.app.asked_locked(user, now);
                    self.pending = Some(wanted);
                }
                _ => {
                    let (detach, options) = self.installer_options();
                    self.installer = Some(install_asked(detach, options, wanted)?);
                }
            }
        }
        if let Some(result) = cli_result {
            self.finish_twrp_data(result);
        }
        Ok(())
    }

    fn try_remembered_unlock(&mut self, now: u64) -> Result<()> {
        if self.twrp_data.is_some() || !self.app.state.remember_credential {
            return Ok(());
        }
        let user = match self.app.state.data {
            Data::Locked { user, .. } => user,
            _ => return Ok(()),
        };
        let Some(closed) = self.closed.iter().find(|closed| closed.user == user && !closed.made_up) else { return Ok(()) };
        if remembered::take_stale(&mut self.remembered_credentials, user, &closed.protector) {
            self.session_credentials.remove(&user);
            self.credentials_dirty = true;
            self.credentials_retry_at = None;
            let lang = self.app.state.lang;
            self.app.report(lang.among("锁屏密码已变更，请输入当前密码。", "鎖定密碼已變更，請輸入目前的密碼。",
                "The screen lock changed. Enter the current credential."), now);
            return Ok(());
        }
        let Some(credential) = self.remembered_credentials.get(&user).cloned() else { return Ok(()) };
        let effects = self.app.unlock_cached(credential.code.clone());
        self.pending_unlock = Some((user, credential, true));
        for effect in effects {
            self.effect(effect, now)?;
        }
        Ok(())
    }

    /// What the terminal's shell wrote, and its end.
    fn shell_told(&mut self) -> Result<()> {
        let Some(sh) = &mut self.shell else { return Ok(()) };
        let wrote = sh.read()?;
        if !wrote.is_empty() {
            self.app.term_output(&wrote);
        }
        if let Some(status) = sh.ended()? {
            // What it wrote last shows before its end does.
            let last = sh.read()?;
            if !last.is_empty() {
                self.app.term_output(&last);
            }
            self.app.term_ended(pty::how(status));
            self.shell = None;
        }
        Ok(())
    }

    /// Internal storage goes to the computer while it is open, and no
    /// erasing or installing could take it away. File transfer that does
    /// not follow, or whose service ended, stops, and the page says why.
    fn can_offer_storage(&self) -> bool {
        self.app.state.data.storage_open() && self.eraser.is_none() && self.installer.is_none()
            && self.backuper.is_none() && self.part_worker.is_none() && !self.layout_restart_required && !self.root_boot_active
    }

    fn offer_storage(&mut self, now: u64) -> Result<()> {
        let on = self.app.state.file_transfer_on();
        if self.twrp_usb_at.is_some_and(|at| now >= at) {
            self.twrp_usb_at = None;
        }
        if on != self.transfer.is_some() && !self.twrp_holds_usb() {
            self.file_transfer(on, now)?;
        }
        let offer = self.can_offer_storage();
        let kept = match &mut self.transfer {
            Some(t) if !t.service.running() => Err(anyhow!("the file transfer service ended")),
            Some(t) => {
                t.offer(offer, self.app.state.lang).and_then(|()| {
                    if &t.zone != self.app.state.zone() {
                        t.zone = self.app.state.zone().clone();
                        t.service.set_zone(t.zone.clone())?;
                    }
                    Ok(())
                })
            }
            None => Ok(()),
        };
        if let Err(e) = kept {
            // An ended service's own error says more than its ending does.
            let why = match self.transfer.take().expect("only file transfer that runs fails").stop(!self.fastboot && !self.sideloading) {
                Err(cause) => cause,
                Ok(()) => e,
            };
            skyward_sys::kmsg(&format!("file transfer stops: {why:#}"))?;
            self.app.file_transfer_failed(false, &skyward_ui::fmt::transfer_stopped(self.app.state.lang, &format!("{why:#}")), now);
        }
        self.sync_wifi_transfer(now);
        Ok(())
    }

    pub(super) fn stop_wifi_transfer(&mut self, clear_switch: bool) {
        if let Some(server) = self.wifi_transfer.take() {
            server.stop();
            let _ = skyward_sys::kmsg("Wi-Fi file transfer stopped");
        }
        if clear_switch && self.app.state.wifi_transfer {
            self.app.state.wifi_transfer = false;
            self.app.refresh();
        }
    }

    fn sync_wifi_transfer(&mut self, now: u64) {
        let want = self.app.state.wifi_transfer_on() && self.can_offer_storage() && !self.fastboot && !self.sideloading;
        if !want {
            self.stop_wifi_transfer(false);
            return;
        }
        if self.wifi_transfer.as_ref().is_some_and(|server| !server.running()) {
            self.stop_wifi_transfer(false);
            let lang = self.app.state.lang;
            let msg = lang.among("Wi-Fi 无线传输服务已停止", "Wi-Fi 無線傳輸服務已停止", "Wi-Fi transfer stopped");
            self.app.wifi_transfer_failed(false, msg, now);
            return;
        }
        if self.wifi_transfer.is_none() {
            match crate::wifi_transfer::Server::start(PathBuf::from(SDCARD)) {
                Ok(server) => {
                    let port = server.port();
                    self.wifi_transfer = Some(server);
                    self.app.wifi_transfer_started(port);
                    let _ = skyward_sys::kmsg(&format!("Wi-Fi file transfer started on port {port}"));
                }
                Err(error) => {
                    let _ = skyward_sys::kmsg(&format!("Wi-Fi file transfer failed to start: {error:#}"));
                    let lang = self.app.state.lang;
                    let reason = format!(
                        "{}: {error:#}",
                        lang.among("无法开启 Wi-Fi 无线传输", "無法開啟 Wi-Fi 無線傳輸", "Could not start Wi-Fi transfer")
                    );
                    self.app.wifi_transfer_failed(false, &reason, now);
                }
            }
        }
    }
}

/// What comes in to the pages, and what they ask for in answer.
impl Pages<'_> {
    /// Hand the pages what came in since the last turn: the first page
    /// showing, a USB drive plugged in or pulled out, what programs asked on
    /// the recovery socket, each answered as the recovery stands when its
    /// turn comes, and touches and keys. What the pages ask for is done in
    /// the order they ask.
    fn take_in(&mut self, drive_told: Option<Option<UsbDrive>>, now: u64) -> Result<()> {
        let requests = if !self.layout_restart_required && let Some(control) = &self.control {
            control.requests()?
        } else {
            Vec::new()
        };
        let incoming = self
            .arriving
            .take()
            .into_iter()
            .chain(drive_told.map(Incoming::Drive))
            .chain(requests.into_iter().map(Incoming::Asked))
            .chain(self.inputs.read()?.into_iter().map(Incoming::Input));
        for came in incoming {
            let effects = match came {
                Incoming::Arrived => self.app.arrive(),
                Incoming::Drive(drive) => self.app.set_usb_drive(drive),
                Incoming::Asked(asked) => {
                    skyward_sys::kmsg(&format!("asked on the recovery socket: {asked:?}"))?;
                    answer(asked, self.fastboot)
                }
                Incoming::Input(Event::Touch(t, at)) => self.app.touch(t, &self.fonts, at),
                Incoming::Input(Event::Key(k, true)) => self.app.key(k, now),
                Incoming::Input(Event::Key(k, false)) => self.app.key_up(k, now),
            };
            // What the pages ask for in answer to the work done goes on
            // after it.
            let mut queue = VecDeque::from(effects);
            while let Some(fx) = queue.pop_front() {
                match &fx {
                    Effect::Unlock { user, .. } => eprintln!("effect Unlock {{ user: {user}, code: [redacted] }}"),
                    _ => eprintln!("effect {fx:?}"),
                }
                queue.extend(self.effect(fx, now)?);
            }
        }
        Ok(())
    }

    /// Do what a page asks for, and give what the pages ask for in answer
    /// to it.
    fn effect(&mut self, fx: Effect, now: u64) -> Result<Vec<Effect>> {
        // Do not start work against Boot or Data while a Root write owns them.
        if (self.root_boot_active || self.root_module_write_active) && !matches!(fx, Effect::Haptic | Effect::Ticks | Effect::PlanMultiAndroid { .. }) {
            return Ok(Vec::new());
        }
        if self.layout_restart_required && !matches!(fx, Effect::Haptic | Effect::Ticks | Effect::PlanMultiAndroid { .. })
            && !(self.part_worker.is_none() && matches!(fx, Effect::Reboot(Target::Recovery)))
        {
            return Ok(Vec::new());
        }
        let cfg = self.cfg;
        match fx {
            Effect::ScanAera => {
                if self.app.screen() == Screen::Tools && self.app.state.allow_aera_plugins {
                    self.aera_catalog = None;
                    let lang = self.app.state.lang;
                    let locale = self.aera_locale();
                    let scan = if self.aera_available() {
                        crate::aera::Catalog::scan_localized(Path::new(SDCARD), self.app.state.allow_unofficial_aera_plugins, Some(locale))
                            .map_err(|error| format!("{error:#}"))
                    } else {
                        Err(lang.among("内部存储当前不可用。", "內部儲存空間目前無法使用。", "Internal storage is not available right now.").into())
                    };
                    let bg_ids = self.aera.background_ids();
                    self.app.aera_set_background_plugins(bg_ids.clone());
                    self.app.set_aera_catalog(scan.map(|catalog| {
                        let view = skyward_ui::app::AeraCatalog {
                            plugins: catalog.plugins().map(|plugin| {
                                let mut details = format!("{}  ·  {}", plugin.id, plugin.version);
                                if !plugin.official {
                                    details.push_str(lang.among("  ·  非官方", "  ·  非官方", "  ·  Unofficial"));
                                }
                                let launchable = plugin.kind.launchable();
                                if plugin.kind == crate::aera::Kind::Font {
                                    details.push_str(lang.among("  ·  字体", "  ·  字型", "  ·  Font"));
                                } else if plugin.kind == crate::aera::Kind::Gallery {
                                    details.push_str(lang.among("  ·  相册", "  ·  相簿", "  ·  Gallery"));
                                } else if plugin.kind == crate::aera::Kind::Telegram {
                                    details.push_str(lang.among("  ·  登录宿主未适配", "  ·  登入宿主未適配", "  ·  Login host not supported"));
                                } else if !launchable {
                                    details.push_str(lang.among("  ·  当前不支持", "  ·  目前不支援", "  ·  Unsupported"));
                                }
                                let background = bg_ids.iter().any(|id| id == &plugin.id);
                                skyward_ui::app::AeraCatalogEntry {
                                    id: plugin.id.clone(),
                                    name: plugin.name.clone(),
                                    details,
                                    launchable,
                                    background,
                                }
                            }).collect(),
                            rejected: catalog.rejected,
                            rejected_unsigned: catalog.rejected_unsigned,
                            truncated: catalog.truncated,
                        };
                        self.aera_catalog = Some(catalog);
                        view
                    }));
                }
            }
            Effect::SelectAera(index) => {
                if self.app.screen() == Screen::Tools && self.aera_available() {
                    let lang = self.app.state.lang;
                    let locale = self.aera_locale();
                    let changed = lang.among("插件不可用或已更改，请重新扫描。", "外掛無法使用或已變更，請重新掃描。", "The plugin is unavailable or changed. Rescan to refresh the list.");
                    let selected = self.aera_catalog.as_ref().context(changed).and_then(|catalog| {
                        catalog.select_localized(Path::new(SDCARD), index, self.app.state.allow_unofficial_aera_plugins, Some(locale))
                    });
                    let Ok(package) = selected else {
                        self.aera_catalog = None;
                        self.app.set_aera_catalog(Err(changed.into()));
                        return Ok(Vec::new());
                    };
                    if package.plugin.kind == crate::aera::Kind::Gallery {
                        let mut package = package;
                        match package.verify_capability_payload() {
                            Ok(()) => {
                                let gallery_dir = [
                                    format!("{SDCARD}/DCIM"),
                                    format!("{SDCARD}/Pictures"),
                                    SDCARD.to_owned(),
                                ]
                                .into_iter()
                                .find(|path| Path::new(path).is_dir())
                                .unwrap_or_else(|| SDCARD.to_owned());
                                let mut queue = std::collections::VecDeque::from(self.app.open_aera_gallery(gallery_dir));
                                while let Some(fx) = queue.pop_front() {
                                    queue.extend(self.effect(fx, now)?);
                                }
                            }
                            Err(error) => self.app.report(&format!("{error:#}"), now),
                        }
                        return Ok(Vec::new());
                    }
                    if package.plugin.kind == crate::aera::Kind::Font {
                        let result = self.aera_catalog.as_ref().context(changed).and_then(|catalog| catalog.font_selection(index))
                            .and_then(|selection| {
                                self.activate_aera_font(package)?;
                                self.app.state.aera_font_selection = Some(selection);
                                Ok(())
                            });
                        match result {
                            Ok(()) => {
                                self.app.report(lang.among("已应用字体", "已套用字型", "Font applied"), now);
                            }
                            Err(error) => self.app.report(&format!("{error:#}"), now),
                        }
                        return Ok(Vec::new());
                    }
                    let title = package.plugin.name.clone();
                    let starting = lang.among("正在启动…", "正在啟動…", "Starting…");
                    self.app.open_aera(skyward_ui::app::AeraPage {
                        plugin_id: package.plugin.id.clone(),
                        title: title.clone(),
                        status: starting.into(),
                        ..Default::default()
                    });
                    if package.plugin.kind == crate::aera::Kind::RetroArch {
                        let volume = self.cfg.raphael_image().then(|| (self.app.state.media_volume * 100.0).round() as u8);
                        let launch = if self.aera_browser.is_none() {
                            crate::aera::browser::BrowserSession::start_retro(package, volume)
                        } else {
                            Err(anyhow::anyhow!("{}", lang.among("上一次插件会话仍在关闭。", "上一次外掛工作階段仍在關閉。", "The previous plugin session is still closing.")))
                        };
                        match launch {
                            Ok(session) => {
                                self.aera_browser = Some(session);
                                self.app.begin_aera_retro(starting.into());
                            }
                            Err(error) => self.app.aera_page(skyward_ui::app::AeraPage { title, status: format!("{error:#}"), ..Default::default() }),
                        }
                        return Ok(Vec::new());
                    }
                    if package.plugin.kind == crate::aera::Kind::Browser {
                        let notice = if self.aera_browser.is_some() {
                            lang.among("上一次浏览器会话仍在释放资源，请退出本页后重试。", "上一次瀏覽器工作階段仍在釋放資源，請退出本頁後再試。", "The previous browser is still releasing resources. Leave this page and retry.").into()
                        } else {
                            match self.launch_aera_browser(package, None) {
                                Ok(()) => {
                                    self.aera_browser_selection = Some(index);
                                    self.app.begin_aera_browser(starting.into());
                                    return Ok(Vec::new());
                                }
                                Err(error) => format!("{error:#}"),
                            }
                        };
                        self.app.aera_page(skyward_ui::app::AeraPage { title, status: notice, ..Default::default() });
                        return Ok(Vec::new());
                    }
                    match self.aera.open_or_resume(package, locale) {
                        Ok(mut page) => {
                            if page.status.is_empty() && page.buttons.is_empty() && page.rows.is_empty() {
                                page.status = starting.into();
                            }
                            self.app.aera_page(page);
                        }
                        Err(error) => self.app.aera_page(skyward_ui::app::AeraPage { title, status: format!("{error:#}"), ..Default::default() }),
                    }
                }
            }
            Effect::ResetAeraFont => {
                self.app.state.aera_font_selection = None;
                self.unload_aera_font();
            }
            Effect::Aera(aera_fx) => {
                use skyward_ui::app::AeraEffect;
                match aera_fx {
                    AeraEffect::Button(id) => {
                        if let Some(session) = self.aera.active() && let Err(error) = session.action(id) {
                            self.app.report(&format!("{error:#}"), now);
                        }
                    }
                    AeraEffect::TextInputSubmit { field_id, value } => {
                        if let Some(session) = self.aera.active_mut() && let Err(error) = session.submit_text_input(field_id, value) {
                            self.app.report(&format!("{error:#}"), now);
                        }
                    }
                    AeraEffect::TextInputCancel { field_id } => {
                        if let Some(session) = self.aera.active() {
                            let _ = session.cancel_text_input(field_id);
                        }
                    }
                    AeraEffect::OperationDecision { request_id, approved } => {
                        if let Some((pending_id, op)) = self.aera.active().and_then(crate::aera::Session::pending_operation)
                            && pending_id == request_id
                        {
                            let (ok, message) = if approved {
                                let plugin = self.aera.active().unwrap().plugin().clone();
                                let current = self.app.settings();
                                let mut restored_settings = None;
                                let outcome = crate::aera::operations::run_operation(
                                    &plugin,
                                    op,
                                    self.cfg.device.codename == "raphael",
                                    Some(&current),
                                    &mut |restored| restored_settings = Some(restored),
                                );
                                if let Some(restored) = restored_settings {
                                    self.app.take_settings(Some(&restored), None);
                                    self.keeper.written(restored);
                                }
                                outcome
                            } else {
                                (false, "Host operation cancelled by the user.".into())
                            };
                            if let Some(session) = self.aera.active_mut() {
                                match session.finish_operation(request_id, ok, &message) {
                                    Ok(Some(page)) => self.app.aera_page(page),
                                    Ok(None) => (),
                                    Err(error) => self.app.report(&format!("{error:#}"), now),
                                }
                            }
                        }
                    }
                    AeraEffect::FilePickerBrowse { directory } => {
                        if let Some(picker) = self.app.state.aera.as_ref().and_then(|page| page.file_picker.as_ref()) {
                            let entries = crate::aera::file_picker::list_directory(
                                &directory,
                                picker.folders,
                                &picker.extensions,
                            );
                            self.app.aera_update_file_picker(directory, entries);
                        }
                    }
                    AeraEffect::FilePickerSelect { request_id, path } => {
                        if let Some(session) = self.aera.active_mut() && let Err(error) = session.select_file_picker(request_id, &path) {
                            self.app.report(&format!("{error:#}"), now);
                        }
                    }
                    AeraEffect::FilePickerCancel { request_id } => {
                        if let Some(session) = self.aera.active_mut() {
                            let _ = session.cancel_file_picker(request_id);
                        }
                    }
                    AeraEffect::CancelActivity => {
                        match self.aera.cancel_active_activity() {
                            Ok(Some(page)) => self.app.aera_page(page),
                            Ok(None) => (),
                            Err(error) => self.app.report(&format!("{error:#}"), now),
                        }
                    }
                    AeraEffect::StopBackground => {
                        let lang = self.app.state.lang;
                        self.aera.stop_active();
                        self.app.aera_set_background_plugins(self.aera.background_ids());
                        self.app.aera_page(skyward_ui::app::AeraPage {
                            status: lang.among("后台插件已停止", "背景外掛已停止", "Background plugin stopped").into(),
                            ..Default::default()
                        });
                    }
                }
            }
            Effect::AeraButton(id) => {
                if let Some(session) = self.aera.active() && let Err(error) = session.action(id) {
                    self.app.report(&format!("{error:#}"), now);
                }
            }
            Effect::CloseAera => {
                self.aera.detach_active();
                self.app.aera_set_background_plugins(self.aera.background_ids());
                self.aera_browser_selection = None;
                if let Some(browser) = &mut self.aera_browser { browser.close(); }
            }
            Effect::RetryAeraBrowser(address) => {
                if self.app.screen() == Screen::Aera && self.aera_available() && self.aera_browser.is_none()
                    && self.app.state.aera_browser.as_ref().is_some_and(|browser| browser.stopped)
                {
                    let lang = self.app.state.lang;
                    let locale = self.aera_locale();
                    let changed = lang.among("浏览器插件不可用或已更改，请返回插件列表重新扫描。", "瀏覽器外掛無法使用或已變更，請返回外掛清單重新掃描。", "Browser plugin is unavailable or changed. Return to the plugin list and rescan.");
                    let result = self.aera_browser_selection.zip(self.aera_catalog.as_ref()).context(changed)
                        .and_then(|(index, catalog)| {
                            catalog.select_localized(Path::new(SDCARD), index, self.app.state.allow_unofficial_aera_plugins, Some(locale)).context(changed)
                        })
                        .and_then(|package| self.launch_aera_browser(package, address));
                    match result {
                        Ok(()) => self.app.restart_aera_browser(lang.among("正在启动…", "正在啟動…", "Starting…").into()),
                        Err(error) => self.app.end_aera_browser(format!("{error:#}")),
                    }
                }
            }
            Effect::WebInput(input) => {
                if let Some(browser) = &mut self.aera_browser && let Err(error) = browser.input(input) {
                    browser.fail(error);
                }
            }
            Effect::SavePicture { target, picture } => match target {
                skyward_ui::app::PictureTarget::Wallpaper => {
                    let applied = settings::set_wallpaper(picture).map_err(|error| format!("{error:#}"));
                    self.app.wallpaper_applied(applied, now);
                }
                skyward_ui::app::PictureTarget::Splash => {
                    let raphael = self.cfg.device.codename == "raphael";
                    let applied = settings::set_splash(raphael, picture.as_ref()).map_err(|error| format!("{error:#}"));
                    self.app.splash_applied(applied, now);
                }
            },
            // Leaving is the user's answer to whatever the request
            // still kept in misc asked.
            Effect::Reboot(target) => {
                self.stop_wifi_transfer(true);
                self.aera.stop_all();
                if let Some(browser) = &mut self.aera_browser {
                    browser.close();
                    let lang = self.app.state.lang;
                    self.app.report(lang.among("浏览器正在释放硬件资源，请稍后重试。", "瀏覽器正在釋放硬體資源，請稍後再試。", "The browser is releasing hardware resources. Try again shortly."), now);
                    return Ok(Vec::new());
                }
                if self.can_leave_for(target, now)? {
                    if target == Target::System {
                        self.auto_recovery_protect();
                    }
                    self.done_with_request()?;
                    skyward_sys::power(power_target(target))?;
                }
            }
            Effect::ReadBootTargets => {
                self.boot_scanner = None;
                if self.app.state.multi_android.supported {
                    self.read_multi_android_groups();
                }
                self.app.find_boot_targets();
                // With multi-Android the boot image profiles live on their own
                // page; the system list needs no scan of them.
                let profiles = !self.app.state.multi_android.supported || self.app.screen() == Screen::BootProfiles;
                let ready = self.app.state.raphael_boot_switch && self.app.state.data.storage_open() && profiles;
                if ready {
                    let root = in_place(Place::Storage, skyward_ui::app::BOOT_TARGET_FOLDER);
                    match crate::raphael_boot::Scanner::start(root) {
                        Ok(scanner) => self.boot_scanner = Some(scanner),
                        Err(error) => self.boot_discovery_failed(error, now),
                    }
                }
            }
            Effect::InstallMultiAndroid { package, data_gib, options } => {
                ensure!(self.app.screen() == Screen::MultiAndroidPlan && self.app.state.multi_android.supported
                    && self.app.state.place_open(package.place), "the ROM storage is unavailable");
                let task = partwork::Task::InstallMultiAndroid {
                    cfg: Box::new(cfg.clone()), input: in_place(package.place, &package.path),
                    from_data: package.place == Place::Storage, data_gib, options,
                };
                self.start_multi_android(task, now)?;
            }
            Effect::ManageMultiAndroid { id, delete } => {
                ensure!(self.app.screen() == Screen::MultiAndroidGroup(id) && self.app.state.multi_android.managed,
                    "the multi-Android group is no longer available");
                let task = partwork::Task::ManageMultiAndroid { cfg: Box::new(cfg.clone()), id, delete };
                self.start_multi_android(task, now)?;
            }
            Effect::UpdateMultiAndroid { id, package, options } => {
                ensure!(self.app.screen() == Screen::MultiAndroidPlan && self.app.state.multi_android.managed
                    && self.app.state.multi_android.update_target == Some(id) && self.app.state.place_open(package.place),
                    "the update source or target is unavailable");
                let task = partwork::Task::UpdateMultiAndroid {
                    cfg: Box::new(cfg.clone()), id, input: in_place(package.place, &package.path), options,
                };
                self.start_multi_android(task, now)?;
            }
            Effect::MultiAndroidFirmware { apply } => {
                ensure!(self.app.screen() == Screen::MultiAndroidWork && self.part_worker.is_none(),
                    "the firmware choice is no longer available");
                match partwork::Worker::start(partwork::Task::MultiAndroidFirmware { apply }) {
                    Ok(worker) => self.part_worker = Some(worker),
                    Err(error) => self.app.multi_android_firmware_done(Err(format!("{error:#}"))),
                }
            }
            Effect::RenameMultiAndroid { id, label } => {
                ensure!(self.app.screen() == Screen::MultiAndroidLabel(Some(id)) && self.app.state.multi_android.managed
                    && !self.settings_busy(), "the group label cannot be changed while the device is busy");
                crate::raphael_resize::multi_system::rename(id, &label)?;
                self.read_multi_android_groups();
                self.app.multi_android_label_saved(now);
            }
            Effect::PlanMultiAndroid { package, data_gib, backing } => {
                let lang = self.app.state.lang;
                let can_read = self.app.screen() == Screen::MultiAndroidPlan && self.app.state.multi_android.supported
                    && self.app.state.place_open(package.place) && !self.settings_busy() && self.decryptor.is_none()
                    && self.leave_at.is_none() && !self.layout_restart_required && !self.root_boot_active && !self.root_module_write_active;
                if can_read {
                    let task = partwork::Task::MultiAndroidPreflight { input: in_place(package.place, &package.path), package: package.clone(), data_gib, backing };
                    match partwork::Worker::start(task) {
                        Ok(worker) => self.part_worker = Some(worker),
                        Err(error) => self.app.set_multi_android_capacity(&package, data_gib, backing, Err(format!("{error:#}"))),
                    }
                } else {
                    let message = lang.among("存储不可用或设备正忙，请重试。", "儲存空間無法使用或裝置正忙，請重試。", "Storage unavailable or device busy. Try again.");
                    self.app.set_multi_android_capacity(&package, data_gib, backing, Err(message.into()));
                }
            }
            Effect::ReadRoot => {
                if self.root_worker.is_none() {
                    self.app.state.root.target = skyward_ui::app::RootTarget::Unchecked;
                    self.app.state.root.rollback = false;
                    self.app.state.root.magisk = Default::default();
                    self.app.state.root.kernelsu = Default::default();
                    if self.app.state.raphael_boot_switch && !self.settings_busy() && !self.raphael_waiting_for_rom {
                        let data = self.app.state.data.storage_open();
                        match crate::root_management::read(data) {
                            Ok(worker) => self.root_worker = Some(worker),
                            Err(error) => { let _ = skyward_sys::kmsg(&format!("Root detection: {error:#}")); }
                        }
                    }
                    self.app.state.root.busy = self.root_worker.is_some();
                    self.app.refresh();
                }
            }
            Effect::ReadRootModules => {
                if matches!(self.app.screen(), Screen::RootModules | Screen::RootModule)
                    && self.root_worker.is_none()
                    && self.app.state.raphael_boot_switch && self.app.state.data.storage_open()
                    && !self.settings_busy() && self.decryptor.is_none()
                {
                    match crate::root_management::module_job(None) {
                        Ok(worker) => {
                            self.root_worker = Some(worker);
                            self.app.state.root.busy = true;
                            self.app.refresh();
                        }
                        Err(error) => self.root_modules_read(Err(error)),
                    }
                }
            }
            Effect::ChangeRootModule { id, action } => {
                if self.app.screen() == Screen::RootModule
                    && self.app.state.selected_root_module().is_some_and(|module| {
                        module.id == id && self.app.state.can_change_root_module(module, action)
                    })
                {
                    let started = (|| -> Result<_> {
                        // A queued Android install does not own Data until an
                        // installer actually starts. Module markers need Data mounted.
                        if let Some(reason) = self.preflight_op(OpSpec {
                            name: "root-module",
                            release_storage: false,
                            require_storage_open: true,
                            require_rom_ready: false,
                            protect_old_userdata: false,
                            min_battery_40: false,
                            mtp: MtpRelease::Keep,
                        }, now)? {
                            anyhow::bail!("{reason}");
                        }
                        crate::root_management::module_job(Some((id, action)))
                    })();
                    match started {
                        Ok(worker) => {
                            self.root_worker = Some(worker);
                            self.root_module_write_active = true;
                            self.app.state.root.busy = true;
                            self.app.refresh();
                        }
                        Err(error) => self.root_module_write_error(error, now),
                    }
                }
            }
            Effect::SyncRoot(provider) => {
                if self.app.screen() == Screen::RootProvider(provider) && self.app.state.can_sync_root()
                    && self.root_worker.is_none() && !self.settings_busy() && self.decryptor.is_none()
                {
                    match crate::root_management::download(provider, in_place(Place::Storage, ""), self.servers.clone()) {
                        Ok(worker) => {
                            self.root_worker = Some(worker);
                            self.app.state.root.busy = true;
                            self.app.refresh();
                        }
                        Err(error) => self.root_error(error, now),
                    }
                }
            }
            Effect::RootBoot { restore } => {
                let result = self.start_root_boot(restore, now);
                if let Err(error) = result { self.root_boot_error(error, now); }
            }
            Effect::BootSwitch(target) => {
                if let Err(error) = self.switch_raphael_boot(target, now) {
                    let _ = skyward_sys::kmsg(&format!("Raphael boot switch: {error:#}"));
                    self.app.report(&format!("{error:#}"), now);
                }
            }
            Effect::SwitchLayout(dynamic) => {
                if let Err(error) = self.switch_raphael_layout(partwork::LayoutChange::Switch(dynamic), now) {
                    skyward_sys::kmsg(&format!("Raphael layout switch: {error:#}"))?;
                    self.app.report(&format!("{error:#}"), now);
                }
            }
            Effect::ResizeLayout { dynamic, expected, target } => {
                if let Err(error) = self.switch_raphael_layout(partwork::LayoutChange::Resize { dynamic, expected, target }, now) {
                    skyward_sys::kmsg(&format!("Raphael layout resize: {error:#}"))?;
                    self.app.report(&format!("{error:#}"), now);
                }
            }
            Effect::ReadGptRestore => {
                let result = crate::raphael_resize::stock_restore_status().map(|(bytes, already_stock)| GptRestoreInfo {
                    bytes,
                    detected: crate::raphael_gpt::stock_capacity(bytes),
                    compatible: GPT_CAPACITIES.map(|capacity| crate::raphael_gpt::stock_capacity_matches(bytes, capacity)),
                    already_stock,
                });
                self.app.state.gpt_restore = Some(result.map_err(|err| format!("{err:#}")));
                self.app.refresh();
            }
            Effect::RestoreGpt { bytes, capacity } => {
                if let Err(error) = self.switch_raphael_layout(partwork::LayoutChange::RestoreStock { bytes, capacity }, now) {
                    let _ = skyward_sys::kmsg(&format!("Raphael GPT restore: {error:#}"));
                    self.app.report(&format!("{error:#}"), now);
                }
            }
            Effect::Dismiss => self.done_with_request()?,
            Effect::FactoryReset => self.reset_asked(now)?,
            Effect::Wipe(chosen) => self.wipe(chosen, false, now)?,
            Effect::PostInstallWipe { data, cache } => {
                if data || cache {
                    self.wipe(vec![if data { Wipe::All } else { Wipe::Cache }], cache, now)?;
                }
            }
            Effect::Install => self.installer.as_ref().context("no installer holds an update")?.install(),
            Effect::StartShell(folder) => self.start_shell(&folder, now)?,
            Effect::ForceCloseShell => {
                if let Some(shell) = &mut self.shell && let Err(error) = shell.force_close() {
                    self.app.report(&format!("{error:#}"), now);
                }
            }
            // A shell that will not take keys is the page's to report; the
            // recovery carries on.
            Effect::TermInput(bytes) => {
                let sh = self.shell.as_mut().context("keys went to a shell that has ended")?;
                if let Err(e) = sh.write(&bytes) {
                    self.app.report(&format!("{e:#}"), now);
                }
            }
            Effect::ShellTo(folder) => self.shell_to(&folder, now)?,
            Effect::Haptic => self.haptic(false),
            Effect::Ticks => self.haptic(true),
            // The panel shows the last frame drawn, which is what is
            // saved; one that cannot be is the page's to report.
            Effect::Screenshot { storage } => {
                let t0 = Instant::now();
                let saved = save_screenshot(&self.screen, storage, self.app.state.zone()).map_err(|e| format!("{e:#}"));
                eprintln!("screenshot {saved:?} in {} ms", t0.elapsed().as_millis());
                self.app.screenshot_saved(saved, now);
            }
            Effect::Sideload => {
                if self.may_install(now)? {
                    let (detach, options) = self.interactive_installer_options();
                    self.installer = Some(Installer::start(detach, options)?);
                    self.sideloading = true;
                }
            }
            Effect::InstallFile(place, path) => {
                if self.may_install(now)? {
                    let (detach, options) = self.interactive_installer_options();
                    self.installer = Some(Installer::open(in_place(place, &path), detach, options)?);
                }
            }
            Effect::InstallPath(path) => {
                if self.may_install(now)? {
                    let (detach, options) = self.interactive_installer_options();
                    self.installer = Some(Installer::open(PathBuf::from(path), detach, options)?);
                }
            }
            Effect::Flash { partition } => self.installer.as_ref().context("no installer holds an image")?.flash(partition),
            Effect::Cancel => self.cancel_install(now)?,
            Effect::ReadMounts => self.app.set_mounts(self.mounts()),
            // An install still under way may yet write the boot
            // partitions; a switch waits for it.
            // The decrypt page shows meanwhile that the work is
            // under way, and takes nothing more until it is done.
            Effect::OpenData => {
                if self.decryptor.is_some() {
                    return Ok(Vec::new());
                }
                if self.settings_busy() || self.skyward_updater.is_some() {
                    self.app.data_unmounted();
                    self.app.report(self.raphael_partition_notice(), now);
                    return Ok(Vec::new());
                }
                self.decryptor = Some(Decryptor::start(decrypt::Job::Open {
                    raphael: cfg.device.codename == "raphael",
                    raphael_retrofit: cfg.raphael_retrofit,
                    raphael_dual_layout: cfg.raphael_dual_layout,
                    read_remembered: self.read_remembered,
                    allow_old_userdata: self.installer.is_none() && self.eraser.is_none() && self.part_worker.is_none() && !self.fastboot,
                })?);
            }
            Effect::CloseData => self.close_data(now)?,
            Effect::Unlock { user, code } => {
                if self.decryptor.is_some() {
                    return Ok(Vec::new());
                }
                if self.raphael_partition_busy() {
                    self.pending_unlock = None;
                    self.app.unlock_failed(self.raphael_partition_notice().into(), now);
                    return Ok(Vec::new());
                }
                let Some(closed) = self.closed.iter().find(|closed| closed.user == user && !closed.made_up) else {
                    self.pending_unlock = None;
                    show_closed(&mut self.app, &self.closed)?;
                    return Ok(Vec::new());
                };
                if self.pending_unlock.as_ref().is_none_or(|(pending, _, automatic)| *pending != user || !*automatic) {
                    self.pending_unlock = Some((user, Credential { protector: closed.protector, code: code.clone() }, false));
                }
                let job = decrypt::Job::Unlock {
                    closed: self.closed.clone(), user, credential: code.into_bytes(),
                    static_raphael: self.cfg.raphael_dual_layout && !self.cfg.raphael_retrofit,
                };
                match Decryptor::start(job) {
                    Ok(worker) => self.decryptor = Some(worker),
                    Err(error) => {
                        self.pending_unlock = None;
                        self.app.unlock_failed(format!("{error:#}"), now);
                    }
                }
            }
            Effect::ReadDir(folder) => list(&mut self.app, folder)?,
            Effect::Torch(on) => {
                if self.cfg.raphael_dual_layout {
                    match crate::raphael::torch::set(on) {
                        Ok(()) => {
                            self.app.state.torch_on = on;
                            self.app.refresh();
                        }
                        Err(error) => self.app.report(&format!("{error:#}"), now),
                    }
                }
            }
            Effect::ReadPlace(place, folder) => list_place(&mut self.app, place, folder)?,
            Effect::Paste { op, path, into, clash } => self.paste(op, path, into, clash, now)?,
            Effect::Delete(path) => {
                ensure!(self.worker.is_none(), "work on files is under way already");
                self.worker = Some(filework::Worker::start(filework::Task::Delete { path: PathBuf::from(&path) })?);
                self.app.file_job_started(FileTask::Delete { path });
            }
            Effect::Archive { path, action } => {
                let started = (|| -> Result<_> {
                    if let Some(reason) = self.op_blocker(false) { anyhow::bail!("{reason}"); }
                    let source = PathBuf::from(&path);
                    let ownership = ownership(source.parent().context("archive source has no parent folder")?)?;
                    filework::Worker::start(filework::Task::Archive { path: source, action, ownership })
                })();
                match started {
                    Ok(worker) => {
                        self.worker = Some(worker);
                        self.app.file_job_started(FileTask::Archive { path, action });
                    }
                    Err(error) => self.app.report(&format!("{error:#}"), now),
                }
            }
            Effect::StopJob => self.worker.as_ref().context("there is no work on files to stop")?.stop(),
            Effect::ReadSystemKernel => self.readings.ask_system_kernel(),
            Effect::ReadAvb if self.app.state.raphael_security => self.read_avb(),
            Effect::DisableAvb if self.app.state.raphael_security => self.disable_avb(now),
            Effect::ReadRecoveryProtect => self.read_recovery_protect(),
            Effect::RunRecoveryProtect => self.run_recovery_protect(now),
            Effect::ReadSelinux if self.app.state.raphael_security => self.read_selinux(),
            Effect::SetSelinux(enforcing) if self.app.state.raphael_security => self.set_selinux(enforcing, now),
            Effect::ReadAvb | Effect::DisableAvb | Effect::ReadSelinux | Effect::SetSelinux(_) => {}
            Effect::Relabel => self.relabel(now)?,
            Effect::StopRelabel => self.relabeler.as_ref().context("there is no relabeling to stop")?.stop(),
            // Partitions that cannot be read are the page's to say.
            Effect::ReadFilesystems => self.app.set_filesystems(read_filesystems(self.cfg).map_err(|e| format!("{e:#}"))),
            Effect::Filesystem { name, action } => self.filesystem(&name, action, now)?,
            Effect::Backup { parts, place, compress, image_direct, verify } => self.back_up(parts, Vec::new(), place, compress, image_direct, verify, None, now)?,
            Effect::BackupWithImages { parts, images, place, compress, image_direct, verify } => self.back_up(parts, images, place, compress, image_direct, verify, None, now)?,
            Effect::BackupProtected { parts, images, place, compress, image_direct, verify, password } => self.back_up(parts, images, place, compress, image_direct, verify, Some(password), now)?,
            Effect::Restore { place, name, parts } => self.restore(place, &name, parts, Vec::new(), None, now)?,
            Effect::RestoreProtected { place, name, parts, password } => self.restore(place, &name, parts, Vec::new(), Some(password), now)?,
            Effect::RestoreWithImages { place, name, parts, images, password } => self.restore(place, &name, parts, images, password, now)?,
            Effect::FindBackups { storage, usb } => find_backups(&mut self.app, storage, usb, now),
            Effect::DeleteBackup { place, name } => {
                let deleted = delete_backup(place, &backups_in(place).join(&name)).map_err(|e| format!("{e:#}"));
                return Ok(self.app.backup_deleted(deleted, now));
            }
            Effect::StopBackup => self.backuper.as_ref().context("there is no backup or restore to stop")?.stop(),
            Effect::Wlan(true) if self.raphael_rom_mounts() && (self.installer.is_some() || self.pending.is_some()) => {
                self.app.set_wlan(Wlan::default());
                self.app.report(self.app.state.lang.pick(INSTALL_UNFINISHED), now);
            }
            Effect::Wlan(true) => wlan_worker(&self.wlan)?.enable(),
            Effect::Wlan(false) => {
                self.wlan_attempt = None;
                wlan_worker(&self.wlan)?.send(wlan::Command::Off);
            }
            Effect::ScanWlan => {
                self.scanned_at = Instant::now();
                wlan_worker(&self.wlan)?.send(wlan::Command::Scan);
            }
            Effect::JoinWlan { ssid, name, security, password, save } => self.join_wlan(ssid, name, security, password, save)?,
            Effect::JoinSavedWlan { saved, security } => {
                if let Some(security) = saved.connection_security(security)
                    && let Some((_, password)) = self.saved_wlan.as_ref().and_then(|entries| entries.iter().find(|(key, _)| *key == saved)) {
                    let name = String::from_utf8_lossy(&saved.ssid).into_owned();
                    self.join_wlan(saved.ssid, name, security, password.clone(), false)?;
                }
            }
            Effect::SetWlanSaved { network, save, disconnect } => self.set_wlan_saved(network, save, disconnect, now),
            Effect::LeaveWlan => {
                self.wlan_attempt = None;
                wlan_worker(&self.wlan)?.send(wlan::Command::Leave);
            }
            Effect::CheckSkyward => {
                if let Err(error) = self.start_skyward_check() {
                    self.app.skyward_checked(Err(skyward_net::github::Unanswered::Failed(format!("{error:#}"))));
                }
            }
            // The zip goes into the recovery's own folder, which is
            // in memory, before its image goes into the recovery
            // partitions.
            Effect::UpdateSkyward(build) => {
                if let Err(error) = self.start_skyward_online(build) {
                    self.app.skyward_ended(SkywardEnd::NotWritten(format!("{error:#}")), now);
                }
            }
            Effect::StopSkywardUpdate => self.skyward_updater.as_ref().context("Skyward is not being updated")?.stop(),
            // Logs that cannot be saved are the page's to report;
            // the recovery carries on.
            Effect::ExportLogs { recovery, kernel, place } => {
                let into = place.map_or_else(|| PathBuf::from(TMP_LOGS), |place| in_place(place, STORAGE_LOGS));
                let save = || export_logs(recovery, kernel, &into, self.app.state.zone());
                let exported = if place == Some(Place::UsbDrive) {
                    let drive = Path::new(USB_DRIVE);
                    crate::usb_output::check(drive, &into).and_then(|()| crate::usb_output::writable(drive, save))
                } else {
                    save()
                };
                match exported {
                    Ok(folder) => self.app.report(&skyward_ui::fmt::exported(self.app.state.lang, &folder.display().to_string()), now),
                    Err(e) => self.app.report(&skyward_ui::fmt::export_failed(self.app.state.lang, &format!("{e:#}")), now),
                }
            }
            Effect::SetMode { path, mode } => {
                let outcome = skyward_files::set_mode(Path::new(&path), mode).map_err(|e| format!("{e:#}"));
                self.app.mode_set(mode, outcome, now);
            }
            Effect::OpenText(path) => {
                let read = skyward_files::read_up_to(Path::new(&path), skyward_ui::editor::MAX_BYTES).map_err(|e| format!("{e:#}"));
                self.app.text_opened(&self.fonts, path, read, now);
            }
            Effect::OpenMedia { path, kind } => {
                self.open_media(path, kind);
            }
            Effect::PauseVideo(paused) | Effect::PauseAudio(paused) => {
                if let Some(media) = &self.media { media.pause(paused); }
            }
            Effect::SeekVideo { position, generation } | Effect::SeekAudio { position, generation } => {
                if let Some(media) = &self.media { media.seek(position, generation); }
            }
            // The folder is listed again, for the file's new size
            // and time.
            Effect::SaveText { path, text } => match skyward_files::replace(Path::new(&path), text.as_bytes()) {
                Ok(()) => {
                    self.app.text_saved(Ok(()), now);
                    let folder = self.app.state.files.path.clone();
                    list(&mut self.app, folder)?;
                }
                Err(e) => self.app.text_saved(Err(format!("{e:#}")), now),
            },
            Effect::Rename { path, name } => match skyward_files::rename(Path::new(&path), &name) {
                Ok(_) => {
                    self.app.renamed(Ok(()), now);
                    let folder = self.app.state.files.path.clone();
                    list(&mut self.app, folder)?;
                }
                Err(e) if e.is::<skyward_files::Taken>() => self.app.renamed(Err(RenameRefused::Taken), now),
                Err(e) => self.app.renamed(Err(RenameRefused::Failed(format!("{e:#}"))), now),
            },
            Effect::CreateFolder { parent, name } => {
                let directory = Path::new(&parent);
                let result = ownership(directory).and_then(|owner| skyward_files::make_named_folder(directory, &name, owner));
                match result {
                    Ok(()) => {
                        self.app.folder_created(Ok(()), now);
                        list(&mut self.app, parent)?;
                    }
                    Err(error) if error.is::<skyward_files::Taken>() => self.app.folder_created(Err(RenameRefused::Taken), now),
                    Err(error) => self.app.folder_created(Err(RenameRefused::Failed(format!("{error:#}"))), now),
                }
            }
            // A partition that will not mount, or is in use, is the
            // page's to report; the recovery carries on.
            Effect::Mount(base) => {
                let change = if self.raphael_partition_busy() {
                    Err(anyhow!("wait for the current partition operation to finish"))
                } else {
                    change_mount(self.cfg, &base, true)
                };
                if let Err(e) = change {
                    self.app.mount_failed(MountFailure { mounting: true, base, detail: format!("{e:#}") });
                }
                self.app.set_mounts(self.mounts());
            }
            Effect::Unmount(base) => {
                let change = if self.raphael_partition_busy() {
                    Err(anyhow!("wait for the current partition operation to finish"))
                } else {
                    change_mount(self.cfg, &base, false)
                };
                if let Err(e) = change {
                    self.app.mount_failed(MountFailure { mounting: false, base, detail: format!("{e:#}") });
                }
                self.app.set_mounts(self.mounts());
            }
            Effect::EnterRecovery => self.enter_recovery()?,
        }
        Ok(Vec::new())
    }


    fn old_userdata_mapped(&self) -> Result<bool> {
        Ok(self.cfg.device.codename == "raphael"
            && skyward_block::dm::status(skyward_crypto::data::OLD_USERDATA)?.is_some())
    }

    fn close_data(&mut self, now: u64) -> Result<()> {
        use skyward_crypto::data::{MOUNT, SDCARD};
        if self.settings_busy() || self.decryptor.is_some() || self.worker.is_some()
            || self.skyward_updater.is_some()
        {
            self.app.report(self.raphael_partition_notice(), now);
            return Ok(());
        }
        let (data_path, shared_path) = (Path::new(MOUNT), Path::new(SDCARD));
        let data = mount::visible(data_path)?;
        let shared = mount::visible(shared_path)?;
        if let Some(shared) = &shared
            && !data.as_ref().is_some_and(|data| data.device == shared.device && data.root == Path::new("/") && shared.root != data.root)
        {
            self.app.report(self.app.state.lang.among(
                "共享存储由其他挂载占用，无法卸载 Data。", "共用儲存空間由其他掛載佔用，無法卸載 Data。", "Another mount holds shared storage; Data cannot be unmounted."), now);
            return Ok(());
        }
        self.stop_wifi_transfer(true);
        if !withhold(&mut self.transfer, &mut self.app, now)? {
            return Ok(());
        }
        let result = skyward_crypto::data::close();
        if !mount::is_mount_point(data_path)? {
            self.closed.clear();
            self.pending_unlock = None;
            self.app.data_unmounted();
        } else if let Some(shared) = shared
            && !mount::is_mount_point(shared_path)?
        {
            let source = data_path.join(shared.root.strip_prefix("/")?);
            if let Err(error) = mount::bind(&source, shared_path) {
                skyward_sys::kmsg(&format!("shared storage could not be restored after Data unmount failed: {error:#}"))?;
                self.app.data_mounted();
            }
        }
        if let Err(error) = result {
            skyward_sys::kmsg(&format!("Data unmount failed: {error:#}"))?;
            let lang = self.app.state.lang;
            let reason = format!("{}: {error:#}", lang.among("卸载 Data 失败", "卸載 Data 失敗", "Could not unmount Data"));
            self.app.report(&reason, now);
        }
        Ok(())
    }

    fn old_userdata_notice(&self) -> &'static str {
        match self.app.state.lang {
            Lang::Hans => "旧 data 已以只读方式打开。请先备份文件，再重启 Recovery。",
            Lang::Hant => "舊 data 已以唯讀方式開啟。請先備份檔案，再重新啟動 Recovery。",
            _ => "Old userdata is open read-only. Back up your files, then restart recovery.",
        }
    }

    fn installer_options(&self) -> (Detach, Options) {
        let mut options = install_options(&self.app, self.cfg.device.codename == "raphael");
        use crate::raphael_resize::multi_system::{MainAccess, check_main};
        if self.cfg.raphael_dual_layout && self.cfg.device.codename == "raphael" {
            options.prepare_raphael_gpt = Some(crate::raphael_resize::prepare_gpt_zip);
        }
        if self.cfg.raphael_image() {
            options.prepare_raphael_physical = Some(crate::raphael_unmount::check_physical_write);
        }
        if self.app.state.multi_android.supported {
            options.check_raphael_script = Some(|gpt| check_main(if gpt { MainAccess::ChangeLayout } else { MainAccess::Boot }));
            options.prepare_raphael_physical = Some(|partition, number, source| {
                if let Some(access) = MainAccess::partition(partition) {
                    check_main(access)?;
                }
                crate::raphael_unmount::check_physical_write(partition, number, source)
            });
        }
        if let Some(wifi) = self.wifi_interlock() {
            options.before_raphael_write = Some(std::sync::Arc::new(move || Ok(Box::new(wlan::pause_for(Some(&wifi), "install")?))));
        }
        let detach = if self.cfg.raphael_retrofit {
            options.prepare_raphael_system = Some(crate::retrofit::prepare_script_system);
            options.raphael_install_mounts = Some(crate::retrofit::install_mounts);
            options.check_raphael_legacy_ota = Some(crate::retrofit::check_legacy_ota);
            options.prepare_raphael_legacy_ota = Some(crate::retrofit::prepare_legacy_ota);
            options.prepare_raphael_cust_pool = Some(crate::retrofit::prepare_cust_pool);
            Box::new(crate::retrofit::release_for_install)
        } else if self.cfg.device.codename == "raphael" && crate::standalone::enabled(self.cfg) {
            options.check_raphael_static = Some(crate::standalone::check_raphael_static_install);
            options.raphael_install_mounts = Some(crate::standalone::install_mounts);
            options.prepare_raphael_static = Some(crate::standalone::release_for_install);
            options.release_raphael_static_script_mounts = Some(crate::standalone::release_script_mounts);
            options.prepare_external_raphael_script = Some(crate::raphael_unmount::release_empty_install_staging);
            detach(self.programs.to_vec())
        } else {
            detach(self.programs.to_vec())
        };
        (detach, options)
    }

    fn interactive_installer_options(&mut self) -> (Detach, Options) {
        let (detach, mut options) = self.installer_options();
        self.auto_patch_baseline = None;
        if self.app.state.root.patch_after_install && crate::raphael_boot::supported(self.cfg) {
            let baseline = Arc::new(Mutex::new(None));
            self.auto_patch_baseline = Some(Arc::clone(&baseline));
            let pause = options.before_raphael_write.take();
            options.before_raphael_write = Some(Arc::new(move || {
                *baseline.lock().expect("Boot baseline lock") = Some(
                    crate::root_management::boot_hash().map_err(|error| format!("{error:#}")),
                );
                match &pause {
                    Some(pause) => pause(),
                    None => Ok(Box::new(())),
                }
            }));
        }
        (detach, options)
    }

    /// Whether an install may start: none runs, and file transfer has let
    /// internal storage go, which the page is told otherwise.
    fn install_preflight(&mut self, now: u64) -> Result<Option<String>> {
        self.preflight_op(OpSpec {
            name: "install",
            release_storage: true,
            require_storage_open: false,
            require_rom_ready: false,
            protect_old_userdata: true,
            min_battery_40: false,
            mtp: MtpRelease::Withhold,
        }, now)
    }

    fn may_install(&mut self, now: u64) -> Result<bool> {
        if let Some(reason) = self.install_preflight(now)? {
            self.app.install(skyward_install::Event::Finished(skyward_install::Outcome::Failed(
                skyward_install::Failure::Error(reason),
            )), now);
            return Ok(false);
        }
        Ok(true)
    }

    /// Erase all user data, as the page the system's request showed asks.
    fn reset_asked(&mut self, now: u64) -> Result<()> {
        if let Some(reason) = self.preflight_op(OpSpec {
            name: "factory-reset",
            release_storage: true,
            require_storage_open: false,
            require_rom_ready: false,
            protect_old_userdata: true,
            min_battery_40: false,
            mtp: MtpRelease::Withhold,
        }, now)? {
            self.app.report(&reason, now);
            return Ok(());
        }
        let interlock = self.wifi_interlock();
        self.eraser = Some(factory_reset(
            &mut self.app, &self.cfg, self.request.keep_memtag_mode, true, None, interlock,
        )?);
        self.erase_leaves = true;
        Ok(())
    }

    /// Erase what the wipe page chose. Opening the data partition and
    /// erasing it are not to cross; the page says to wait for the one under
    /// way.
    fn wipe(&mut self, chosen: Vec<Wipe>, cache_on_reset: bool, now: u64) -> Result<()> {
        if let Some(reason) = self.start_wipe(chosen, cache_on_reset, now)? {
            self.app.report(&reason, now);
        }
        Ok(())
    }

    fn start_wipe(&mut self, chosen: Vec<Wipe>, cache_on_reset: bool, now: u64) -> Result<Option<String>> {
        if let Some(reason) = self.preflight_op(OpSpec {
            name: "wipe",
            release_storage: chosen.iter().any(|&w| w != Wipe::Cache),
            require_storage_open: false,
            require_rom_ready: false,
            protect_old_userdata: true,
            min_battery_40: false,
            mtp: MtpRelease::Withhold,
        }, now)? {
            return Ok(Some(reason));
        }
        self.erase_leaves = false;
        if chosen.contains(&Wipe::All) {
            let interlock = self.wifi_interlock();
            let plan = wipe::reset_plan(None, reset_layout(self.cfg), cache_on_reset);
            self.eraser = Some(start_reset(&mut self.app, plan, false, false, interlock)?);
        } else if chosen.iter().any(|&w| w != Wipe::Cache) && self.app.state.data == Data::Erased {
            self.app.erase_started(false, false, Vec::new());
            self.app.erase_ended(Err(EraseStop::Erased), now);
        } else {
            let steps = chosen.into_iter().map(step).collect();
            let interlock = self.wifi_interlock();
            self.eraser = Some(parts_wipe(&mut self.app, self.cfg, steps, false, None, interlock)?);
        }
        Ok(None)
    }

    /// Start the terminal's shell in `folder`. A shell that will not start
    /// is the page's to report; the recovery carries on.
    fn start_shell(&mut self, folder: &str, now: u64) -> Result<()> {
        ensure!(self.shell.is_none(), "a shell runs already");
        let (rows, cols) = self.app.term_size(&self.fonts);
        match pty::Shell::start(rows, cols, &self.cfg.device.codename, Path::new(folder)) {
            Ok(sh) => {
                self.shell = Some(sh);
                self.app.term_started(rows, cols);
            }
            Err(e) => {
                skyward_sys::kmsg(&format!("no shell for the terminal: {e:#}"))?;
                self.app.report(&format!("{e:#}"), now);
            }
        }
        Ok(())
    }

    /// Have the terminal's shell go to `folder`, while it waits for a
    /// command; one that will not is the page's to report.
    fn shell_to(&mut self, folder: &str, now: u64) -> Result<()> {
        let sh = self.shell.as_mut().context("a folder went to a shell that has ended")?;
        let went = match sh.waiting() {
            Ok(true) => sh.change_to(folder),
            Ok(false) => {
                self.app.report(self.app.state.lang.pick(skyward_ui::fmt::TERMINAL_BUSY), now);
                Ok(())
            }
            Err(e) => Err(e),
        };
        if let Err(e) = went {
            self.app.report(&format!("{e:#}"), now);
        }
        Ok(())
    }

    /// Stop waiting for the computer, for where an image goes, or for an
    /// update to be agreed to.
    fn cancel_install(&mut self, now: u64) -> Result<()> {
        match &self.installer {
            Some(i) => i.cancel()?,
            // The update the system asked for, waiting on the
            // lock of the user whose files hold it, is given up
            // as its page is left, and is done with.
            None => {
                ensure!(self.pending.take().is_some(), "no installer to cancel");
                skyward_sys::kmsg("the update asked for is given up, its page left")?;
                self.done_with_request()?;
                let cancelled = skyward_install::Event::Finished(skyward_install::Outcome::Cancelled);
                self.app.install(cancelled, now);
            }
        }
        Ok(())
    }

    /// Copy or move `path` into the folder `into`. A name taken where an
    /// entry goes is the user's to decide on before anything is written.
    fn paste(&mut self, op: FileOp, path: String, into: String, clash: Option<ClashChoice>, now: u64) -> Result<()> {
        ensure!(self.worker.is_none(), "work on files is under way already");
        let clash = match clash {
            Some(choice) => clash_rule(choice),
            None => match skyward_files::clashes(&[PathBuf::from(&path)], Path::new(&into)) {
                Ok(taken) if taken.is_empty() => skyward_files::Clash::Refuse,
                Ok(taken) => {
                    let names = taken.iter().map(|t| t.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())).collect();
                    // A folder can go into the folder of its name.
                    let is_folder = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
                    let folders = is_folder(Path::new(&path)) && taken.iter().all(|t| is_folder(t));
                    self.app.file_clash(op, path, into, names, folders);
                    return Ok(());
                }
                Err(e) => {
                    self.app.report(&format!("{e:#}"), now);
                    return Ok(());
                }
            },
        };
        let ownership = match ownership(Path::new(&into)) {
            Ok(ownership) => ownership,
            Err(e) => {
                self.app.report(&format!("{e:#}"), now);
                return Ok(());
            }
        };
        let (from, to) = (PathBuf::from(&path), PathBuf::from(&into));
        let (task, shown) = match op {
            FileOp::Copy => (filework::Task::Copy { from, into: to, clash, ownership }, FileTask::Copy { path, into }),
            FileOp::Move => (filework::Task::Move { from, into: to, clash, ownership }, FileTask::Move { path, into }),
        };
        self.worker = Some(filework::Worker::start(task)?);
        self.app.file_job_started(shown);
        Ok(())
    }

    /// Give the data partition's files the labels the installed system's
    /// rules give them. Rules kept on a partition that is not mounted are
    /// the page's to report, with what to do first.
    fn relabel(&mut self, now: u64) -> Result<()> {
        ensure!(self.relabeler.is_none(), "relabeling is under way already");
        let rules = if self.app.state.raphael_security {
            if let Some(reason) = self.op_blocker(false) {
                self.app.report(reason, now);
                return Ok(());
            }
            relabel::raphael_rule_files(self.cfg.raphael_retrofit)
        } else {
            anyhow::bail!("SELinux relabeling is unavailable on this device");
        };
        match rules {
            Ok(rules) => {
                self.relabeler = Some(filework::Worker::start(filework::Task::Relabel { rules })?);
                self.app.relabel_started();
            }
            Err(e) => match e.downcast_ref::<relabel::Unmounted>() {
                Some(relabel::Unmounted(base)) => self.app.report(&skyward_ui::fmt::mount_first(self.app.state.lang, base), now),
                None => self.app.report(&skyward_ui::fmt::rules_unread(self.app.state.lang, &format!("{e:#}")), now),
            },
        }
        Ok(())
    }

    /// Repair the filesystem of the partition `name`, or make it afresh.
    /// The data partition made afresh as another filesystem is a factory
    /// reset, as the system asks for one; the rest is work on one
    /// partition. Opening the data partition and working on it are not to
    /// cross, and file transfer lets internal storage go first.
    fn filesystem(&mut self, name: &str, action: FsAction, now: u64) -> Result<()> {
        let raphael = self.cfg.raphael_image();
        use crate::raphael_resize::multi_system::MainAccess;
        let access = match (name, &action) {
            (DATA_PARTITION, FsAction::Remake(_)) => Some(MainAccess::ResetData),
            ("metadata", FsAction::Remake(_)) => Some(MainAccess::ReplaceMetadata),
            ("cache", _) => Some(MainAccess::ReplaceCache),
            _ => None,
        };
        if let Some(access) = access && let Some(reason) = self.main_system_blocker(access) {
            self.app.report(&reason, now);
            return Ok(());
        }
        if let Some(reason) = self.preflight_op(OpSpec {
            name: "filesystem",
            release_storage: name != "cache",
            require_storage_open: false,
            require_rom_ready: false,
            protect_old_userdata: true,
            min_battery_40: false,
            mtp: if raphael || name == DATA_PARTITION { MtpRelease::Withhold } else { MtpRelease::Keep },
        }, now)? {
            self.app.report(&reason, now);
            return Ok(());
        }
        let wifi = self.wifi_interlock();
        let extra = raphael && !matches!(name, DATA_PARTITION | "metadata" | "cache");
        if extra {
            let part = partwork::Part::RaphaelFormat { name: name.into(), dynamic: self.cfg.raphael_retrofit };
            let (kind, format) = match action {
                FsAction::Repair if crate::raphael_parts::extra_filesystem(name) => (PartKind::Repair, None),
                FsAction::Repair => anyhow::bail!("{name} cannot be repaired here"),
                FsAction::Remake(filesystem) => {
                    ensure!(crate::raphael_parts::formats(self.cfg.raphael_retrofit).contains(&filesystem.as_str())
                        && crate::raphael_parts::format_allowed(self.cfg.raphael_retrofit, name)?, "{name} cannot be formatted here");
                    (PartKind::Remake(filesystem.clone()), Some(filesystem))
                }
            };
            self.app.part_work_started(kind, false);
            self.part_worker = Some(partwork::Worker::start(partwork::Task::Filesystem { part, format, raphael, wifi })?);
            return Ok(());
        }
        let mut part = fs_part(self.cfg, name)?;
        if self.cfg.raphael_image() && let FsAction::Remake(filesystem) = &action {
            ensure!((matches!(name, "data" | "cache") || name == "metadata" && filesystem == "ext4")
                && REFORMATS.contains(&filesystem.as_str()),
                "{filesystem} is not a supported format for {name}");
            let entries = if self.cfg.raphael_dual_layout && !self.cfg.raphael_retrofit && name == "cache" {
                crate::retrofit::standard_cache_entries()?
            } else { crate::retrofit::physical_entries(name)? };
            let entry = entries.into_iter().find(|entry| &entry.filesystem == filesystem)
                .with_context(|| format!("{filesystem} is not a supported format for {name}"))?;
            if matches!(name, "cache" | "metadata") {
                part = partwork::Part::Entry(entry);
            }
        }
        let (kind, format) = match action {
            FsAction::Remake(filesystem) if name == DATA_PARTITION => {
                self.erase_leaves = false;
                let interlock = self.wifi_interlock();
                self.eraser = Some(factory_reset(
                    &mut self.app, &self.cfg, false, false, Some(filesystem), interlock,
                )?);
                return Ok(());
            }
            FsAction::Repair => (PartKind::Repair, None),
            FsAction::Remake(filesystem) => (PartKind::Remake(filesystem.clone()), Some(filesystem)),
        };
        skyward_sys::kmsg(&format!("{kind:?} the filesystem of {name}, as the filesystem page asked"))?;
        self.app.part_work_started(kind, false);
        self.part_worker = Some(partwork::Worker::start(partwork::Task::Filesystem { part, format, raphael, wifi })?);
        Ok(())
    }

    /// Back the parts chosen up into `place`. An install still stopping may
    /// yet write; a backup waits for it.
    fn back_up(&mut self, parts: [bool; 5], images: Vec<String>, place: Place, compress: bool, image_direct: bool, verify: bool,
        password: Option<skyward_ui::app::BackupPassword>, now: u64) -> Result<()> {
        if let Some(reason) = self.start_backup(parts, images, place, compress, image_direct, verify, password, None, now)? {
            self.app.report(&reason, now);
        }
        Ok(())
    }

    fn start_backup(&mut self, parts: [bool; 5], images: Vec<String>, place: Place, compress: bool, image_direct: bool, verify: bool,
        password: Option<skyward_ui::app::BackupPassword>, name: Option<String>, now: u64) -> Result<Option<String>> {
        if let Some(reason) = self.preflight_op(OpSpec {
            name: "backup",
            release_storage: false,
            require_storage_open: false,
            require_rom_ready: false,
            protect_old_userdata: false,
            min_battery_40: false,
            mtp: MtpRelease::Keep,
        }, now)? {
            return Ok(Some(reason));
        }
        let into = backups_in(place);
        let there = into.ancestors().find(|p| p.exists()).context("the root is always there")?;
        let ownership = match ownership(there) {
            Ok(ownership) => ownership,
            Err(e) => return Ok(Some(format!("{e:#}"))),
        };
        let made = unix_now()?;
        let layout = backup::Layout::for_device(self.cfg);
        let task = backup::BackupTask {
            parts,
            images,
            layout,
            stamp: name.unwrap_or_else(|| skyward_ui::fmt::stamp(made, self.app.state.zone())),
            into,
            ownership,
            compress,
            image_direct,
            verify,
            password,
            remount: (place == Place::UsbDrive).then(|| PathBuf::from(USB_DRIVE)),
            made,
            device: self.cfg.device.codename.clone(),
            system: self.info.os_version.clone(),
            android: self.info.android.clone(),
            skipped: self.cfg.backup.data_skipped.clone(),
        };
        self.backuper = Some(backup::Worker::start(backup::Task::Backup(task))?);
        self.app.backup_started(false, place, verify);
        Ok(None)
    }

    /// Restore the parts chosen of the backup `name` in `place`. An install
    /// still stopping may yet write; a restore waits for it.
    fn restore(&mut self, place: Place, name: &str, parts: [bool; 5], images: Vec<String>,
        password: Option<skyward_ui::app::BackupPassword>, now: u64) -> Result<()> {
        if let Some(reason) = self.start_restore(place, name, parts, images, password, now)? {
            self.app.report(&reason, now);
        }
        Ok(())
    }

    fn start_restore(&mut self, place: Place, name: &str, parts: [bool; 5], images: Vec<String>,
        password: Option<skyward_ui::app::BackupPassword>, now: u64) -> Result<Option<String>> {
        let layout = backup::Layout::for_device(self.cfg);
        let old_data_overlap = parts[1] || parts[2] || parts[3]
            || images.iter().any(|name| skyward_backup::raphael_image_needs_rom(name));
        if old_data_overlap && self.old_userdata_mapped()? {
            return Ok(Some(self.app.state.lang.among(
                "旧 data 与 system 共用空间。请先备份到 USB OTG，再初始化新 userdata 后恢复。",
                "舊 data 與 system 共用空間。請先備份到 USB OTG，再初始化新 userdata 後還原。",
                "Old userdata overlaps system. Back up to USB OTG and initialize the new userdata before restoring.",
            ).into()));
        }
        if let Some(reason) = self.preflight_op(OpSpec {
            name: "restore",
            release_storage: true,
            require_storage_open: false,
            require_rom_ready: false,
            protect_old_userdata: false,
            min_battery_40: false,
            mtp: MtpRelease::Withhold,
        }, now)? {
            return Ok(Some(reason));
        }
        // The restore worker pauses WLAN only when the selected targets need it.
        let detach = if layout == backup::Layout::RaphaelStandard {
            Box::new(crate::standalone::release_for_install) as Detach
        } else { self.installer_options().0 };
        let task = backup::RestoreTask {
            layout,
            folder: backups_in(place).join(name),
            parts,
            images,
            password,
            device: self.cfg.device.codename.clone(),
            android: self.info.android.clone(),
            skipped: self.cfg.backup.data_skipped.clone(),
            detach,
            wifi: self.wifi_interlock(),
        };
        self.backuper = Some(backup::Worker::start(backup::Task::Restore(task))?);
        self.app.backup_started(true, place, true);
        Ok(None)
    }



    /// Leave fastboot for the recovery's pages. init stops fastbootd as the
    /// port goes through "none"; then the slot's partitions come up as at
    /// boot.
    fn enter_recovery(&mut self) -> Result<()> {
        let startup = self.cfg.raphael_dual_layout && self.dump.is_none();
        if startup {
            skyward_sys::usb::set("none", USB_TIMEOUT)?;
            if skyward_sys::prop("init.svc.fastbootd").is_some() {
                skyward_sys::wait_prop("init.svc.fastbootd", "stopped", USB_TIMEOUT)?;
            }
            skyward_sys::usb::set(skyward_sys::usb::resting(), USB_TIMEOUT)?;
            let _ = skyward_sys::kmsg("Raphael recovery resumed from fastbootd");
            let custom_splash = settings::read_splash(self.cfg.device.codename == "raphael", (self.screen.w, self.screen.h))
                .ok()
                .flatten();
            self.startup_until = Some(Self::present_startup(
                self.cfg,
                &mut self.surface,
                &mut self.backlight,
                &mut self.screen,
                &self.fonts,
                custom_splash.as_ref().map(|(_, paper)| paper),
            )?);
            self.boot_frames = 20;
        } else {
            skyward_sys::usb::switch(skyward_sys::usb::resting(), USB_TIMEOUT)?;
        }
        if let Err(e) = crate::prepare_unslotted(self.cfg, false) {
            skyward_sys::kmsg(&format!("unslotted ROM mounts and services not prepared: {e:#}"))?;
        }
        self.prewarm_recovery(true);
        self.read_at = Instant::now();
        read_details(self.cfg, &mut self.info, &mut self.unread.details)?;
        self.fastboot = false;
        self.app.enter_recovery();
        self.finish_startup()?;
        Ok(())
    }

    /// Turn file transfer on or off. A port that something else has takes
    /// file transfer on, or leaves it, when it comes back to rest.
    fn file_transfer(&mut self, on: bool, now: u64) -> Result<()> {
        let rests = !self.fastboot && !self.sideloading;
        match (on, self.transfer.take()) {
            (true, None) => match Transfer::start(self.cfg, &self.info, self.app.state.zone()).and_then(|mut transfer| {
                // Publish storage before USB enumerates so a new host session already sees it.
                let offer = self.can_offer_storage();
                if let Err(error) = transfer.offer(offer, self.app.state.lang) {
                    let _ = transfer.stop(false);
                    return Err(error);
                }
                Ok(transfer)
            }) {
                Ok(t) => {
                    self.transfer = Some(t);
                    if rests
                        && let Err(e) = skyward_sys::usb::switch(skyward_sys::usb::resting(), USB_TIMEOUT)
                    {
                        skyward_sys::kmsg(&format!("the port did not take file transfer: {e:#}"))?;
                        self.app.report(&format!("{e:#}"), now);
                    }
                }
                Err(e) => {
                    skyward_sys::kmsg(&format!("file transfer did not start: {e:#}"))?;
                    self.app.file_transfer_failed(false, &skyward_ui::fmt::transfer_failed(self.app.state.lang, &format!("{e:#}")), now);
                }
            },
            (false, Some(t)) => {
                if let Err(e) = t.stop(rests) {
                    skyward_sys::kmsg(&format!("file transfer did not stop cleanly: {e:#}"))?;
                    self.app.report(&skyward_ui::fmt::transfer_left_on(self.app.state.lang, &format!("{e:#}")), now);
                }
            }
            (on, t) => unreachable!("the switch turned file transfer {on} while it was {}", t.is_some()),
        }
        Ok(())
    }
}
