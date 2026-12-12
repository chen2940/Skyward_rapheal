use crate::backup;
use crate::decrypt::{self, Decryptor};
use crate::filework;
use crate::haptics::Haptics;
#[cfg(feature = "ab")]
use crate::relabel;
use crate::input::{boottime_ms, monotonic_ms, Event, Inputs};
#[cfg(feature = "ab")]
use crate::merge;
use crate::partwork;
use crate::pty;
use crate::readings::{Reading, Readings};
use crate::secure;
use crate::remembered::{self, Credential, Credentials};
#[cfg(feature = "ab")]
use crate::services;
use crate::settings;
#[cfg(feature = "ab")]
use crate::systems;
use crate::updates;
use crate::wipe::{self, Eraser, Step};
use crate::wlan;
use anyhow::{anyhow, ensure, Context, Result};
use skyward_block::fsck::Fixed;
use skyward_block::{fstab, mount, probe};
use skyward_config::{DeviceConfig, Service};
use skyward_crypto::data::{Closed, Opened, SDCARD};
use skyward_install::asked::{self, Needs};
use skyward_install::{Detach, Installer, Options};
use skyward_sys::bcb::{self, Work, REFORMATS};
use skyward_sys::control::{Control, Request};
use skyward_sys::Power;
use skyward_files::Ownership;
use skyward_block::usb::{self, Drive};
#[cfg(feature = "ab")]
use skyward_net::download::{self, Failure};
use skyward_net::http::Servers;
use skyward_net::supplicant::Security;
#[cfg(feature = "ab")]
use skyward_net::release::{Installed, Release, Unanswered};
use skyward_net::wlan::{Power as WlanPower, Stage as Joining, Wlan};
use skyward_sys::sleep::{Sleeper, Slept};
use skyward_sys::uevent;
#[cfg(feature = "ab")]
use skyward_systems::Who;
#[cfg(feature = "ab")]
use skyward_ui::app::{DownloadEnd, Have, DOWNLOADS};
use skyward_ui::app::{
    App, Asked, BackupAt, BackupEnd, BackupEntry, BackupRefusal, ClashChoice, Data, Effect, EraseStop, FileKind, FileOp,
    FileRow, FileTask, FsAction, FsRow, Held, ItemEnd, ItemState, JobEnd, Keys, MountFailure, Part, PartKind, PartStop, Place,
    RenameRefused, SavedNetwork, Screen, Secret, Shot, SkywardEnd, SkywardStage, Target, UsbDrive, UsbLink, Wipe, DATA_OPENING, DATA_PARTITION,
    INSTALL_UNFINISHED, USB_DRIVE,
};
use skyward_ui::fmt::TimeZone;
use skyward_ui::settings::Keeper;
use skyward_ui::surface::kms::KmsSurface;
use skyward_ui::{Canvas, Fonts, Lang, Surface};
#[cfg(feature = "ab")]
use skyward_vab::{Merge, Standing};
use std::collections::VecDeque;
#[cfg(feature = "ab")]
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long init may take to hand the USB port to another function: the
/// program behind the new one has to start and get ready first.
const USB_TIMEOUT: Duration = Duration::from_secs(5);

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

/// Where logs saved to the temporary folder go, in the recovery service's
/// own folder, and where in internal storage the others do.
const TMP_LOGS: &str = "/skyward/run/logs";
const STORAGE_LOGS: &str = "Skyward/logs";

/// The folder of internal storage the system saves its own screenshots in,
/// which the gallery shows as its screenshots, and where in the recovery
/// service's own folder a screenshot waits for internal storage to open.
const SCREENSHOTS: &str = "DCIM/Screenshots";
const HELD_SCREENSHOTS: &str = "/skyward/run/screenshots";

/// Restore the UI thread's previous CPU affinity before it takes input or
/// starts a worker, which would otherwise inherit the narrower mask.
struct RenderAffinity(libc::cpu_set_t);

impl RenderAffinity {
    fn enter(cpus: &[usize]) -> Option<Self> {
        if cpus.is_empty() {
            return None;
        }
        let size = std::mem::size_of::<libc::cpu_set_t>();
        let (mut previous, mut render) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        // A pid of zero applies to the calling thread only.
        if unsafe { libc::sched_getaffinity(0, size, &mut previous) } != 0 {
            return None;
        }
        for &cpu in cpus {
            if cpu < libc::CPU_SETSIZE && unsafe { libc::CPU_ISSET(cpu, &previous) } {
                unsafe { libc::CPU_SET(cpu, &mut render) };
            }
        }
        if unsafe { libc::CPU_COUNT(&render) == 0 || libc::CPU_EQUAL(&previous, &render) } {
            return None;
        }
        if unsafe { libc::sched_setaffinity(0, size, &render) } != 0 {
            return None;
        }
        Some(Self(previous))
    }
}

impl Drop for RenderAffinity {
    fn drop(&mut self) {
        let size = std::mem::size_of::<libc::cpu_set_t>();
        if unsafe { libc::sched_setaffinity(0, size, &self.0) } != 0 {
            let error = std::io::Error::last_os_error();
            let _ = skyward_sys::kmsg(&format!("restore the UI thread's CPU affinity: {error}"));
        }
    }
}

/// The panel backlight under /sys/class/backlight.
struct Backlight {
    path: PathBuf,
    /// The raw level at the top of the slider: the panel's normal maximum.
    top: u32,
    stock_range: bool,
    /// The raw level last written; at first the one the bootloader left.
    level: u32,
}

impl Backlight {
    fn open(stock_range: bool) -> Result<Self> {
        let mut dirs: Vec<PathBuf> = fs::read_dir("/sys/class/backlight")
            .context("read /sys/class/backlight")?
            .map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<_>>()?;
        dirs.sort();
        // Qualcomm panels expose panel0-backlight; take it when present.
        let dir = dirs
            .iter()
            .find(|d| d.file_name().is_some_and(|n| n == "panel0-backlight"))
            .or(dirs.first())
            .ok_or_else(|| anyhow!("no backlight device"))?
            .clone();
        let read = |name: &str| -> Result<u32> {
            fs::read_to_string(dir.join(name))
                .with_context(|| format!("read {}/{name}", dir.display()))?
                .trim()
                .parse()
                .with_context(|| format!("parse {name}"))
        };
        let max = read("max_brightness")?;
        let top = if stock_range { max } else { normal_max(max)? };
        let level = read("brightness")?;
        Ok(Backlight { path: dir.join("brightness"), top, level, stock_range })
    }

    /// Light the panel at `level` of its normal maximum, or turn it off
    /// with `None`. The file is written only when the raw level changes.
    fn show(&mut self, level: Option<f32>) -> Result<()> {
        let raw = crate::backlight::level(level, self.top, self.stock_range);
        if raw != self.level {
            fs::write(&self.path, raw.to_string()).with_context(|| format!("write {}", self.path.display()))?;
            eprintln!("backlight {raw}");
            self.level = raw;
        }
        Ok(())
    }
}

/// How a panel's node in the device tree may give its normal maximum: the
/// property holding it, and the one holding the whole range on the same
/// scale. The 13 Ultra's panel gives both on a finer scale of its own that
/// spans the same light as the backlight's range; the 17 Ultra's gives them
/// on the backlight's own scale. The panels of the Xiaomi 13 and 15, of the
/// 14 and the K80 series and one of the K90's give it only as the level
/// their factory tests drive the panel to, on the backlight's own scale:
/// the 13 Ultra's panels give that level as well, and it comes to the same
/// half of their range as the normal maximum they give.
const NORMAL_MAX: [(&str, &str); 3] = [
    ("mi,normal-max-brightness-clone", "mi,max-brightness-clone"),
    ("mi,max-brightness-normal", "qcom,mdss-dsi-bl-max-level"),
    ("mi,mdss-dsi-fac-bl-max-level", "qcom,mdss-dsi-bl-max-level"),
];

/// The raw backlight level, out of `max`, at the panel's normal maximum.
/// Above it the panel runs in high brightness mode, which the stock system
/// keeps for strong sunlight and its slider does not reach. The panel the
/// display driver booted with gives that maximum in the device tree.
fn normal_max(max: u32) -> Result<u32> {
    let param = "/sys/module/msm_drm/parameters/dsi_display0";
    let boot = fs::read_to_string(param).with_context(|| format!("read {param}"))?;
    // The panel's node, then its configuration after a colon, as in
    // "qcom,mdss_dsi_m1_42_02_0a_dsc_cmd:"; the driver takes no name
    // without the colon either.
    let (name, _) = boot.trim().split_once(':').with_context(|| format!("{param} names no panel: {boot:?}"))?;
    let soc = Path::new("/proc/device-tree/soc");
    let node = fs::read_dir(soc)
        .with_context(|| format!("read {}", soc.display()))?
        .map(|e| e.map(|e| e.path().join(name)))
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .find(|p| p.is_dir())
        .ok_or_else(|| anyhow!("panel {name} is not in the device tree"))?;
    let cell = |prop: &str| -> Result<u32> {
        let path = node.join(prop);
        let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let cell: [u8; 4] = bytes.as_slice().try_into().map_err(|_| anyhow!("{} is not one cell", path.display()))?;
        Ok(u32::from_be_bytes(cell))
    };
    let (normal, full) = NORMAL_MAX
        .iter()
        .find(|(normal, _)| node.join(normal).exists())
        .with_context(|| format!("panel {name} gives its normal maximum as none of {NORMAL_MAX:?}"))?;
    let (normal, full) = (cell(normal)?, cell(full)?);
    ensure!(normal > 0 && normal <= full, "panel {name}: normal maximum {normal} out of {full}");
    Ok((f64::from(max) * f64::from(normal) / f64::from(full)).round() as u32)
}

fn power_target(target: Target) -> Power {
    match target {
        Target::System => Power::System,
        Target::Recovery => Power::Recovery,
        Target::Fastboot => Power::Fastboot,
        Target::Bootloader => Power::Bootloader,
        Target::Edl => Power::Edl,
        Target::PowerOff => Power::Off,
    }
}

/// File transfer: the service offering internal storage to a computer over
/// USB, whether it offers the storage now, and the zone it tells the times
/// of files in.
struct Transfer {
    service: skyward_mtp::Service,
    offered: bool,
    zone: TimeZone,
}

impl Transfer {
    /// Serve file transfer; the port offers it from when it next rests.
    fn start(cfg: &DeviceConfig, info: &skyward_info::DeviceInfo, zone: &TimeZone) -> Result<Transfer> {
        let device = skyward_mtp::Device {
            manufacturer: cfg.device.brand.clone(),
            model: info.model.clone(),
            version: format!("Skyward {}", skyward_info::VERSION),
            serial: skyward_sys::prop("ro.serialno").unwrap_or_default(),
            name: info.model.clone(),
            battery: Box::new(|| skyward_info::battery_now().ok().flatten().map(|b| b.level)),
        };
        let service = skyward_mtp::Service::start(device, zone.clone())?;
        skyward_sys::usb::set_mtp(true);
        Ok(Transfer { service, offered: false, zone: zone.clone() })
    }

    /// Offer internal storage, named for the computer in `lang`, or take it
    /// back. Once this returns, nothing the computer had under way in it
    /// goes on.
    fn offer(&mut self, offer: bool, lang: Lang) -> Result<()> {
        if offer != self.offered {
            let description = skyward_ui::fmt::storage_name(lang).into();
            let storage = if offer {
                let read_only = mount::visible(Path::new(skyward_crypto::data::MOUNT))?.is_some_and(|data| data.read_only);
                Some(skyward_mtp::Storage { top: PathBuf::from(skyward_crypto::data::SDCARD), description, read_only })
            } else {
                None
            };
            self.service.offer(storage)?;
            self.offered = offer;
        }
        Ok(())
    }

    /// Stop serving: a port at rest goes back to adb alone first.
    fn stop(self, rests: bool) -> Result<()> {
        skyward_sys::usb::set_mtp(false);
        let switched = if rests { skyward_sys::usb::switch("adb", USB_TIMEOUT) } else { Ok(()) };
        let stopped = self.service.stop();
        switched.and(stopped)
    }
}

/// Take internal storage back from file transfer, if it is on, before work
/// that erases or rewrites the data partition, or installs; whether that
/// work can start, which the page is told otherwise.
fn withhold(transfer: &mut Option<Transfer>, app: &mut App, now: u64) -> Result<bool> {
    let Some(t) = transfer else { return Ok(true) };
    match t.offer(false, app.state.lang) {
        Ok(()) => Ok(true),
        Err(e) => {
            skyward_sys::kmsg(&format!("file transfer kept internal storage: {e:#}"))?;
            app.report(&skyward_ui::fmt::transfer_kept(app.state.lang, &format!("{e:#}")), now);
            Ok(false)
        }
    }
}

/// Whether the phone's fastbootd runs, as init tells it, and how far a
/// computer has the port, as the USB controller tells it.
fn fastboot_status() -> Result<(bool, UsbLink)> {
    let running = skyward_sys::prop("init.svc.fastbootd").as_deref() == Some("running");
    Ok((running, usb_link()?))
}

/// Light the panel, as on a cable going in or out, when the battery as it
/// `was` and as it `is` disagree on whether a charger or a computer powers
/// the phone.
fn plug(app: &mut App, was: &Option<skyward_info::Battery>, is: &Option<skyward_info::Battery>, now: u64) -> Result<()> {
    let plugged = |b: &Option<skyward_info::Battery>| b.as_ref().is_some_and(|b| b.plugged);
    if plugged(was) != plugged(is) {
        skyward_sys::kmsg(if plugged(is) { "a charger or a computer powers the phone" } else { "the phone runs on its battery" })?;
        app.plugged(now, plugged(is));
    }
    Ok(())
}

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

/// How far a computer has the USB port, as the port's controller tells.
fn usb_link() -> Result<UsbLink> {
    let controller = skyward_sys::prop("sys.usb.controller").context("init names no USB controller")?;
    let path = Path::new("/sys/class/udc").join(controller).join("state");
    let state = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    Ok(match state.trim() {
        "configured" => UsbLink::Connected,
        "not attached" => UsbLink::Unplugged,
        _ => UsbLink::Connecting,
    })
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

/// Read a folder for the file manager, as it is now.
fn list(app: &mut App, folder: String) -> Result<()> {
    let files = read_folder(Path::new(&folder)).map_err(|e| format!("{e:#}"));
    app.set_files(folder, files, unix_now()?);
    Ok(())
}

/// Read a folder of `place` to choose a file to install in, as it is now;
/// `folder` is its path from the place's top.
fn list_place(app: &mut App, place: Place, folder: String) -> Result<()> {
    let files = read_folder(&in_place(place, &folder)).map_err(|e| format!("{e:#}"));
    app.set_place(place, folder, files, unix_now()?);
    Ok(())
}

/// Where `path`, from the top of `place`, is: internal storage is the
/// owner's shared storage, where the data partition shows it.
fn in_place(place: Place, path: &str) -> PathBuf {
    let top = match place {
        Place::Storage => Path::new(skyward_crypto::data::SDCARD),
        Place::UsbDrive => Path::new(USB_DRIVE),
    };
    if path.is_empty() {
        top.to_path_buf()
    } else {
        top.join(path)
    }
}

/// Save the logs chosen into a folder of their own in `into`, named by when
/// they were saved in the zone the settings chose: the recovery's own, with
/// what update_engine wrote while it last installed an update and what the
/// last install script wrote, and the kernel's. Each file is owned as a
/// copy into the folder would be. Gives the folder.
fn export_logs(recovery: bool, kernel: bool, into: &Path, zone: &TimeZone) -> Result<PathBuf> {
    let there = into.ancestors().find(|p| p.exists()).context("the root is always there")?;
    let ownership = ownership(there)?;
    let folder = into.join(skyward_ui::fmt::stamp(unix_now()?, zone));
    skyward_files::make_folders(into, ownership)?;
    skyward_files::make_new_folder(&folder, ownership)?;
    let save = |name: &str, contents: &[u8]| -> Result<()> {
        let path = folder.join(name);
        let mut file = skyward_files::make_file(&path, ownership)?;
        file.write_all(contents).with_context(|| format!("write {}", path.display()))?;
        file.sync_all().with_context(|| format!("write {}", path.display()))
    };
    let saved = (|| -> Result<()> {
        if recovery {
            save("recovery.log", &fs::read(skyward_sys::LOG).with_context(|| format!("read {}", skyward_sys::LOG))?)?;
            for (name, path) in [("update_engine.log", skyward_install::ENGINE_LOG), ("install-script.log", skyward_install::SCRIPT_LOG)] {
                match fs::read(path) {
                    Ok(log) => save(name, &log)?,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e).with_context(|| format!("read {path}")),
                }
            }
        }
        if kernel {
            save("kernel.log", skyward_sys::kernel_log()?.as_bytes())?;
        }
        Ok(())
    })();
    if let Err(error) = saved {
        return match fs::remove_dir_all(&folder) {
            Ok(()) => Err(error),
            Err(cleanup) => Err(error.context(format!("remove {}: {cleanup}", folder.display()))),
        };
    }
    Ok(folder)
}

/// Save `frame`, what the panel shows, as a picture named for when it was
/// taken: into the gallery's screenshots where internal storage is open, as
/// `storage` says, and otherwise into the recovery's own memory until it
/// opens. Each is made as the system makes what it saves there.
fn save_screenshot(frame: &Canvas, storage: bool, zone: &TimeZone) -> Result<Shot> {
    let (folder, shot) = match storage {
        true => (Path::new(skyward_crypto::data::SDCARD).join(SCREENSHOTS), Shot::Album),
        false => (PathBuf::from(HELD_SCREENSHOTS), Shot::Held),
    };
    let there = folder.ancestors().find(|p| p.exists()).context("the root is always there")?;
    let ownership = ownership(there)?;
    skyward_files::make_folders(&folder, ownership)?;
    let path = folder.join(skyward_ui::fmt::screenshot_name(unix_ms_now()?, zone));
    let file = skyward_files::make_file(&path, ownership)?;
    let mut out = std::io::BufWriter::new(&file);
    frame.write_png(&mut out).with_context(|| format!("write {}", path.display()))?;
    out.flush().with_context(|| format!("write {}", path.display()))?;
    drop(out);
    file.sync_all().with_context(|| format!("write {}", path.display()))?;
    skyward_sys::kmsg(&format!("screenshot saved as {}", path.display()))?;
    Ok(shot)
}

/// Move the screenshots held while internal storage was closed into the
/// gallery's, now that it is open: each keeps its name, and is made there
/// as the system makes what it saves.
fn keep_held_screenshots() -> Result<()> {
    let held = Path::new(HELD_SCREENSHOTS);
    let shots = match fs::read_dir(held) {
        Ok(entries) => entries.map(|e| e.map(|e| e.path())).collect::<std::io::Result<Vec<_>>>().with_context(|| format!("read {}", held.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("read {}", held.display())),
    };
    if shots.is_empty() {
        return Ok(());
    }
    let album = Path::new(skyward_crypto::data::SDCARD).join(SCREENSHOTS);
    let there = album.ancestors().find(|p| p.exists()).context("the root is always there")?;
    let ownership = ownership(there)?;
    skyward_files::make_folders(&album, ownership)?;
    let stop = std::sync::atomic::AtomicBool::new(false);
    skyward_files::move_into(&shots, &album, skyward_files::Clash::KeepBoth, ownership, &stop, &mut |_| {})?;
    skyward_sys::kmsg(&format!("{} screenshots held in {} moved into {}", shots.len(), held.display(), album.display()))
}

fn prepare_storage_folders() -> Result<()> {
    let sdcard = Path::new(skyward_crypto::data::SDCARD);
    if !mount::visible(sdcard)?.is_some_and(|volume| !volume.read_only) {
        return Ok(());
    }
    let wallpaper = Path::new(skyward_ui::wallpaper::SOURCE).strip_prefix(sdcard)?;
    for folder in [Path::new(STORAGE_LOGS), Path::new(skyward_backup::FOLDER), wallpaper, Path::new(SCREENSHOTS),
        Path::new(crate::aera::DIRECTORY), Path::new("Skyward/Download"), Path::new(skyward_ui::app::BOOT_TARGET_FOLDER)] {
        let at = sdcard.join(folder);
        if let Err(error) = crate::usb_output::ensure_storage_dirs(sdcard, &at, |path| {
            skyward_files::make_new_folder(path, Ownership::Shared)
        }) {
            let _ = skyward_sys::kmsg(&format!("could not prepare {}: {error:#}", at.display()));
        }
    }
    Ok(())
}

/// The folder backups go in and are found in, in `place`.
fn backups_in(place: Place) -> PathBuf {
    in_place(place, skyward_backup::FOLDER)
}

/// The backups in `place`: each folder in its backups folder, with what its
/// manifest records or why that cannot be read. A place with no backups
/// folder has none.
fn backups_at(place: Place) -> Result<Vec<BackupEntry>> {
    let folder = backups_in(place);
    let entries = match fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("read {}", folder.display())),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("read {}", folder.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !entry.file_type().with_context(|| format!("look at {}", entry.path().display()))?.is_dir() {
            continue;
        }
        let held = skyward_backup::Manifest::read(&entry.path()).map(|m| held(&m)).map_err(|e| format!("{e:#}"));
        found.push(BackupEntry { place, name, held });
    }
    Ok(found)
}

/// What a backup's manifest records, as the pages show it.
fn held(m: &skyward_backup::Manifest) -> Held {
    let mut images = Vec::new();
    for item in &m.items {
        let name = match item.part {
            skyward_backup::Part::Image => Some(item.name.strip_prefix("image-").unwrap_or(&item.name)),
            skyward_backup::Part::Efs if item.name == "persist" => Some("persist"),
            _ => None,
        };
        if let Some(name) = name && !images.iter().any(|image| image == name) {
            images.push(name.to_owned());
        }
    }
    Held {
        encrypted: m.sealed.is_some(),
        made: m.made,
        size: m.size(),
        parts: m.parts(),
        contents: skyward_backup::Part::ALL.map(|part| m.items.iter()
            .filter(|item| item.part == part).map(|item| item.name.clone()).collect()),
        images,
        device: m.device.clone(),
        system: m.system.clone(),
        slot: skyward_vab::Slot::from_suffix(&m.slot),
        raphael_layout: match m.slot.as_str() {
            skyward_backup::RAPHAEL_STANDARD_SLOT => Some(false),
            skyward_backup::RAPHAEL_RETROFIT_SLOT => Some(true),
            _ => None,
        },
    }
}

/// Look for backups in the places asked, the restore page showing what is
/// found and saying why a place could not be looked in.
fn find_backups(app: &mut App, storage: bool, usb: bool, now: u64) {
    let mut found = Vec::new();
    for (place, look) in [(Place::Storage, storage), (Place::UsbDrive, usb)] {
        if look {
            match backups_at(place) {
                Ok(mut there) => found.append(&mut there),
                Err(e) => app.report(&format!("{e:#}"), now),
            }
        }
    }
    app.set_backups(found);
}

/// Delete the backup in `folder` of `place`; a USB drive, shown read-only,
/// is made writable for it and read-only again after.
fn delete_backup(place: Place, folder: &Path) -> Result<()> {
    let drive = Path::new(USB_DRIVE);
    if place == Place::UsbDrive {
        skyward_block::mount::remount_writable(drive, true)?;
    }
    let deleted = fs::remove_dir_all(folder).with_context(|| format!("delete {}", folder.display()));
    if place == Place::UsbDrive {
        let read_only = skyward_block::mount::remount_writable(drive, false);
        deleted?;
        return read_only;
    }
    deleted
}

/// How backing up or restoring ended, as its page tells it.
fn backup_end(end: backup::End) -> BackupEnd {
    match end {
        backup::End::Saved(folder) => {
            BackupEnd::Saved(folder.file_name().expect("a backup's folder has a name").to_string_lossy().into_owned())
        }
        backup::End::Restored { unmade } => BackupEnd::Restored { unmade: unmade.iter().map(|p| p.display().to_string()).collect() },
        backup::End::Stopped => BackupEnd::Stopped,
        backup::End::Refused(refusal) => BackupEnd::Refused(match refusal {
            backup::Refusal::Room { needed, free } => BackupRefusal::Room { needed, free },
            backup::Refusal::UnlockBackup => BackupRefusal::UnlockBackup,
            #[cfg(feature = "ab")]
            backup::Refusal::Update(state) => BackupRefusal::Update(state),
            backup::Refusal::OtherPhone(device) => BackupRefusal::OtherPhone(device),
            #[cfg(feature = "ab")]
            backup::Refusal::Resized(name) => BackupRefusal::Resized(name),
            backup::Refusal::OlderAndroid { was, now } => BackupRefusal::OlderAndroid { was, now },
        }),
        backup::End::Failed(why) => BackupEnd::Failed(why),
    }
}

/// Now, in Unix seconds.
fn unix_now() -> Result<i64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH).context("the clock is before 1970")?.as_secs() as i64)
}

/// Now, in Unix milliseconds.
fn unix_ms_now() -> Result<i64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH).context("the clock is before 1970")?.as_millis() as i64)
}

/// The USB drive plugged in, and whether it is shown at [`USB_DRIVE`] or
/// why it could not be.
struct Plugged {
    drive: Drive,
    shown: Result<(), String>,
}

/// Look for the USB drive plugged in: one gone is taken away from where it
/// was shown, even with files on it still open, and one found in two looks
/// running is shown, the kernel having listed its partitions by then.
/// `seen` is a drive found by the look before that is not shown yet. What
/// the pages are told comes back when it changed.
fn look_for_drive(plugged: &mut Option<Plugged>, seen: &mut Option<Drive>) -> Result<Option<Option<UsbDrive>>> {
    let drives = usb::drives()?;
    if let Some(p) = plugged {
        if p.drive.is_listed_in(&drives) {
            return Ok(None);
        }
        if p.shown.is_ok() {
            skyward_block::mount::umount_detach(Path::new(USB_DRIVE))?;
        }
        skyward_sys::kmsg(&format!("USB drive {} is gone", p.drive.disk))?;
        *plugged = None;
        *seen = None;
        return Ok(Some(None));
    }
    let Some(drive) = drives.into_iter().find(Drive::ready) else {
        *seen = None;
        return Ok(None);
    };
    if seen.as_ref() != Some(&drive) {
        *seen = Some(drive);
        return Ok(None);
    }
    let shown = match usb::mount(&drive, Path::new(USB_DRIVE)) {
        Ok((part, filesystem)) => {
            skyward_sys::kmsg(&format!("USB drive {part} shown at {USB_DRIVE} as {filesystem}"))?;
            Ok(())
        }
        Err(e) => {
            skyward_sys::kmsg(&format!("USB drive {} not shown: {e:#}", drive.disk))?;
            Err(format!("{e:#}"))
        }
    };
    let told = match &shown {
        Ok(()) => UsbDrive::Shown,
        Err(why) => UsbDrive::Unreadable(why.clone()),
    };
    *plugged = Some(Plugged { drive, shown });
    *seen = None;
    Ok(Some(Some(told)))
}

/// What a choice on the clash page asks of the work on files.
fn clash_rule(choice: ClashChoice) -> skyward_files::Clash {
    match choice {
        ClashChoice::Replace => skyward_files::Clash::Replace,
        ClashChoice::Skip => skyward_files::Clash::Skip,
        ClashChoice::KeepBoth => skyward_files::Clash::KeepBoth,
    }
}

/// What a copy or move into the folder `into` gives the entries it makes.
/// On the data partition each takes the owner, group and label the folder
/// gives its own, as the system makes them there; in shared storage, the
/// folder's permissions as well. Elsewhere each keeps what it had.
fn ownership(into: &Path) -> Result<Ownership> {
    use skyward_crypto::data;
    let at = Path::new(data::MOUNT);
    if !skyward_block::mount::is_mount_point(at)? {
        return Ok(Ownership::Kept);
    }
    let here = fs::metadata(into).with_context(|| format!("look at {}", into.display()))?;
    if here.dev() != fs::metadata(at).with_context(|| format!("look at {}", at.display()))?.dev() {
        return Ok(Ownership::Kept);
    }
    let real = fs::canonicalize(into).with_context(|| format!("find {}", into.display()))?;
    let shared = [data::SHARED_STORAGE, data::SDCARD].iter().any(|s| real.starts_with(s));
    Ok(if shared { Ownership::Shared } else { Ownership::Folder })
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
        wipe::Stop::Refused(wipe::Refusal::Update(hold)) => EraseStop::Update(hold),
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
    } else if cfg.raphael_image() || (cfg.standalone_vendor && cfg.device.codename == "raphael" && !cfg.device.ab) {
        wipe::ResetLayout::RaphaelStandard
    } else {
        wipe::ResetLayout::Generic
    }
}

fn pause_wlan(interlock: Option<wlan::Interlock>, step: Step) -> Result<Option<wlan::Paused>, wipe::Stop> {
    interlock.map(|interlock| interlock.pause()).transpose().map_err(|error| wipe::Stop::Failed(step, error))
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
    app: &mut App, steps: Vec<Step>, logs: &[String], asked: bool, reformat: Option<String>, interlock: Option<wlan::Interlock>,
) -> Result<Eraser> {
    let retrofit = app.state.raphael_retrofit;
    let data_step = steps.iter().copied().find(|step| *step != Step::Cache);
    match wipe::parts(steps, logs, reformat) {
        Ok(parts) => {
            app.erase_started(false, asked, parts.steps().into_iter().map(part).collect());
            Eraser::start(move |tell| {
                let _paused = match data_step {
                    Some(step) => pause_wlan(interlock, step)?,
                    None => None,
                };
                parts.carry_out(retrofit, tell)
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
        #[cfg(feature = "ab")]
        partwork::Item::Erased => ItemEnd::Erased,
        #[cfg(feature = "ab")]
        partwork::Item::Unshared => ItemEnd::Unshared,
        #[cfg(feature = "ab")]
        partwork::Item::NotShared(filesystem) => ItemEnd::NotShared(filesystem),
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
        #[cfg(feature = "ab")]
        partwork::Stop::Refused(refusal) => PartStop::Refused(refusal),
        #[cfg(feature = "ab")]
        partwork::Stop::Unmounted(base) => PartStop::Unmounted(base),
        partwork::Stop::Failed(why) => PartStop::Failed(why),
    }
}

/// The partitions the filesystem page lists, in this order, where the
/// phone's table has them: the data partition, /metadata and the cache
/// partition. Each comes with what it holds now, its size, and the other
/// filesystems the table lists for it that the recovery makes. The data
/// partition reads only through its decryption, so what it holds is known
/// only once it is open; until then, any of the table's filesystems may be
/// it, and where the table lists one, it is that. Raphael may rebuild
/// metadata as ext4 only after Data and metadata have been unmounted.
fn read_filesystems(cfg: &DeviceConfig) -> Result<Vec<FsRow>> {
    let mut rows = Vec::new();
    let standard = cfg.raphael_dual_layout && !cfg.raphael_retrofit;
    for (name, point) in [(DATA_PARTITION, "/data"), ("metadata", "/metadata"), ("cache", "/cache")] {
        let entries = if standard && name == "cache" { crate::retrofit::standard_cache_entries()? }
            else if cfg.raphael_image() { crate::retrofit::physical_entries(name)? } else { fstab::read(point)? };
        let Some(entry) = entries.first() else { continue };
        let device = fstab::device(entry)?;
        let size = skyward_block::size_bytes(&device)?;
        let mut listed: Vec<String> = Vec::new();
        for e in &entries {
            if REFORMATS.contains(&e.filesystem.as_str()) && !listed.contains(&e.filesystem) {
                listed.push(e.filesystem.clone());
            }
        }
        let filesystem = match name {
            DATA_PARTITION => match mount::visible(Path::new(point))? {
                Some(v) => Some(v.filesystem),
                None if cfg.raphael_retrofit => probe::filesystem(Path::new(&device))?,
                None => None,
            },
            _ => probe::filesystem(Path::new(&device))?,
        };
        let others = match (name, &filesystem) {
            ("metadata", _) if cfg.raphael_image() => listed.into_iter().filter(|fs| fs == "ext4").collect(),
            ("metadata", _) => Vec::new(),
            ("cache", _) if cfg.raphael_image() => listed,
            (_, Some(held)) => listed.into_iter().filter(|fs| fs != held).collect(),
            (_, None) if listed.len() > 1 => listed,
            (_, None) => Vec::new(),
        };
        rows.push(FsRow { name: name.to_string(), mount_point: point.to_string(), filesystem, size, others, inspect_only: false });
    }
    if standard {
        let ready = crate::standalone::rom_ready(cfg)?;
        for (name, point) in [("system", "/system_root"), ("vendor", "/vendor"), ("cust", "/cust")] {
            if !crate::standalone::present(name)? { continue; }
            let path = crate::standalone::device(name)?;
            let size = skyward_block::size_bytes(&path)?;
            let filesystem = if ready {
                if name == "system" && crate::standalone::old_system_needed(&path)? {
                    Some("ext4 (legacy)".to_string())
                } else { probe::filesystem(&path)? }
            } else { None };
            let wipe = ready && crate::raphael_parts::format_allowed(false, name)?;
            rows.push(FsRow { name: name.into(), mount_point: point.into(), filesystem, size,
                others: if wipe { crate::raphael_parts::formats(false).iter().map(|&fs| fs.into()).collect() } else { Vec::new() }, inspect_only: !wipe });
        }
    } else if cfg.raphael_retrofit {
        rows.extend(crate::retrofit::filesystem_rows()?);
    }
    if cfg.raphael_image() {
        rows.extend(crate::raphael_parts::filesystem_rows(cfg.raphael_retrofit)?);
    }
    Ok(rows)
}

/// The filesystem page's partition `name` for its work: the data partition,
/// or the table's first entry for another.
fn fs_part(cfg: &DeviceConfig, name: &str) -> Result<partwork::Part> {
    if cfg.raphael_image() {
        let entries = if cfg.raphael_dual_layout && !cfg.raphael_retrofit && name == "cache" {
            crate::retrofit::standard_cache_entries()?
        } else { crate::retrofit::physical_entries(name)? };
        let entry = entries.into_iter().next().with_context(|| format!("no fstab entries for {name}"))?;
        return Ok(if name == DATA_PARTITION { partwork::Part::Data } else { partwork::Part::Entry(entry) });
    }
    if name == DATA_PARTITION {
        return Ok(partwork::Part::Data);
    }
    let point = format!("/{name}");
    let entry = fstab::read(&point)?.into_iter().next().with_context(|| format!("the phone's table has no {point}"))?;
    Ok(partwork::Part::Entry(entry))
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

/// What the file manager lists for a folder: its entries, folders and
/// links to folders first, then by name ignoring case, each folder with how
/// many entries it holds. An entry gone by the time it is looked at, as
/// processes in /proc go, is left out.
fn read_folder(path: &Path) -> Result<Vec<FileRow>> {
    let gone = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    let mut rows = Vec::new();
    for entry in fs::read_dir(path).with_context(|| format!("read {}", path.display()))? {
        let full = entry.with_context(|| format!("read {}", path.display()))?.path();
        let meta = match fs::symlink_metadata(&full) {
            Ok(meta) => meta,
            Err(e) if gone(&e) => continue,
            Err(e) => return Err(e).with_context(|| format!("stat {}", full.display())),
        };
        let kind = if meta.file_type().is_symlink() {
            let target = fs::read_link(&full).with_context(|| format!("read the link {}", full.display()))?;
            // A link to nothing leads to no folder.
            let folder = match fs::metadata(&full) {
                Ok(to) => to.is_dir(),
                Err(e) if gone(&e) => false,
                Err(e) => return Err(e).with_context(|| format!("follow {}", full.display())),
            };
            FileKind::Link { target: target.to_string_lossy().into_owned(), folder }
        } else if meta.is_dir() {
            // A folder that may not be read shows that in place of a count.
            let items = match fs::read_dir(&full) {
                Ok(inside) => Some(inside.count()),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => None,
                Err(e) if gone(&e) => continue,
                Err(e) => return Err(e).with_context(|| format!("read {}", full.display())),
            };
            FileKind::Folder { items }
        } else if meta.is_file() {
            FileKind::File
        } else {
            FileKind::Special
        };
        let name = full.file_name().with_context(|| format!("{} has no name", full.display()))?.to_string_lossy().into_owned();
        rows.push(FileRow { name, kind, size: meta.len(), modified: meta.mtime(), mode: meta.mode(), uid: meta.uid(), gid: meta.gid() });
    }
    rows.sort_by_key(|r| (!matches!(r.kind, FileKind::Folder { .. } | FileKind::Link { folder: true, .. }), r.name.to_lowercase()));
    Ok(rows)
}

/// The slot's logical partitions and how each shows now, for the mount page.
/// A mounted partition is in use when a program holds it, or when one of
/// `services` this phone's build of the hardware runs is run from it: those
/// are started again from there whenever they end.
fn read_mounts(cfg: &DeviceConfig, _services: &[Service], lang: Lang) -> Result<Vec<skyward_ui::app::MountRow>> {
    use skyward_ui::app::MountRow;
    if cfg.raphael_retrofit {
        let mut rows = crate::retrofit::rows()?;
        rows.extend(crate::raphael_parts::mount_rows(true)?);
        return Ok(rows);
    }
    if crate::standalone::enabled(cfg) {
        let raphael = cfg.device.codename == "raphael";
        let partitions = if crate::standalone::rom_ready(cfg)? { crate::standalone::partitions(raphael)? } else { Vec::new() };
        let holders = skyward_block::mount::holders()?;
        let mut rows = partitions.iter().filter(|part| !cfg.raphael_image() || part.name != "cache").map(|part| {
            let device = crate::standalone::device(part.name)?;
            let number = skyward_block::devnum(&device)?;
            let mut using = holders.get(&number).cloned().unwrap_or_default();
            let preferred = Path::new(part.point);
            let visible = skyward_block::mount::visible(preferred)?;
            let legacy = if raphael && part.name == "system" {
                match &visible {
                    Some(shown) => crate::standalone::old_system_loop(shown)?.is_some(),
                    None => crate::standalone::old_system_needed(&device)?,
                }
            } else { false };
            let points = skyward_block::mount::points_of(number)?;
            let mut point = points.iter().find(|point| point.as_path() == preferred).map(PathBuf::as_path)
                .or_else(|| points.first().map(PathBuf::as_path));
            if legacy && let Some(shown) = &visible {
                point = Some(preferred);
                using.extend(holders.get(&shown.device).into_iter().flatten().cloned());
            }
            if let Some(point) = point {
                let managed = point == preferred && (legacy || visible.as_ref()
                    .is_some_and(|shown| shown.device == number && shown.read_only && shown.root == Path::new("/")
                        && crate::standalone::allows_physical_filesystem(raphael, part.name, &shown.filesystem)));
                if part.pinned || !managed {
                    using.insert("recovery".into());
                }
            }
            let label = if legacy {
                match lang {
                    Lang::Hans => "/system_root (\u{65e7} MIUI\u{ff0c}\u{53ea}\u{8bfb})",
                    Lang::Hant => "/system_root (\u{820a} MIUI\u{ff0c}\u{552f}\u{8b80})",
                    _ => "/system_root (old MIUI, read-only)",
                }.into()
            } else {
                point.unwrap_or(preferred).display().to_string()
            };
            Ok(MountRow {
                base: part.name.into(),
                point: label,
                mounted: point.is_some(),
                holders: using.into_iter().collect(),
            })
        }).collect::<Result<Vec<_>>>()?;
        if cfg.raphael_image() {
            rows.extend(crate::retrofit::physical_rows()?);
            rows.extend(crate::raphael_parts::mount_rows(false)?);
        }
        return Ok(rows);
    }
    #[cfg(not(feature = "ab"))]
    anyhow::bail!("no Raphael mount handler");
    #[cfg(feature = "ab")]
    read_slotted_mounts(_services)
}

#[cfg(feature = "ab")]
fn read_slotted_mounts(services: &[Service]) -> Result<Vec<skyward_ui::app::MountRow>> {
    use skyward_ui::app::MountRow;
    let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
    let shown = skyward_vab::mounted_partitions(slot)?;
    let holders = skyward_block::mount::holders()?;
    let props = skyward_info::installed_props(slot)?;
    let services: Vec<&Service> = services.iter().filter(|s| s.runs_on(&props)).collect();
    let mut rows = Vec::new();
    for base in skyward_vab::slot_bases(slot)? {
        let point = skyward_vab::mount_point(&base);
        let name = format!("{base}{}", slot.suffix());
        let mounted = shown.iter().find(|m| m.partition == name);
        let mut using = BTreeSet::new();
        if let Some(m) = mounted {
            using.extend(holders.get(&skyward_block::devnum(&m.device)?).into_iter().flatten().cloned());
            for s in services.iter().filter(|s| !s.oneshot && s.uses(&point)) {
                let program = Path::new(&s.path).file_name().with_context(|| format!("{} names no program", s.path))?;
                using.insert(program.to_string_lossy().into_owned());
            }
        }
        rows.push(MountRow {
            base,
            point: point.display().to_string(),
            mounted: mounted.is_some(),
            holders: using.into_iter().collect(),
        });
    }
    Ok(rows)
}

fn change_mount(cfg: &DeviceConfig, name: &str, mounting: bool) -> Result<()> {
    if cfg.raphael_image() && crate::raphael_parts::aux_name(name)
        && crate::raphael_parts::change_mount(cfg.raphael_retrofit, name, mounting)? {
        return Ok(());
    }
    if cfg.raphael_retrofit || cfg.raphael_image() && matches!(name, "cache" | "metadata") {
        return crate::retrofit::change(name, mounting);
    }
    if crate::standalone::enabled(cfg) {
        return crate::standalone::change(cfg.device.codename == "raphael", name, mounting);
    }
    #[cfg(feature = "ab")]
    {
        let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
        if mounting { skyward_vab::mount_one(slot, name).map(|_| ()) } else { skyward_vab::unmount_one(slot, name) }
    }
    #[cfg(not(feature = "ab"))]
    anyhow::bail!("no Raphael mount handler");
}

/// What the phone's boot control holds of the slots, or why it cannot be
/// asked.
#[cfg(feature = "ab")]
fn read_slots() -> Result<skyward_vab::BootSlots, String> {
    let read = || -> Result<skyward_vab::BootSlots> {
        let (binder, hardware) = (skyward_binder::driver::Binder::open()?, skyward_binder::driver::Binder::hardware()?);
        let control = skyward_vab::boot::BootControl::open(&binder, &hardware)?;
        control.slots()
    };
    read().map_err(|e| format!("{e:#}"))
}

/// Have the bootloader start `slot` next and give what the boot control
/// holds of the slots then, unless an update is in flight: it set the
/// slot it needs itself.
#[cfg(feature = "ab")]
fn set_slot(slot: skyward_vab::Slot) -> Result<skyward_vab::BootSlots, String> {
    let set = || -> Result<skyward_vab::BootSlots> {
        let state = skyward_vab::snapshot_state()?;
        ensure!(state == skyward_vab::SnapshotState::None, "an update is in flight ({state:?}), and it set the slot it needs");
        // The second system starts only from the slot its boot set was put
        // in, and the installed system's goes back there first.
        skyward_systems::install::ensure_installed()?;
        let (binder, hardware) = (skyward_binder::driver::Binder::open()?, skyward_binder::driver::Binder::hardware()?);
        let control = skyward_vab::boot::BootControl::open(&binder, &hardware)?;
        control.set_active(slot)?;
        skyward_sys::kmsg(&format!("slot {} starts next", slot.letter()))?;
        control.slots()
    };
    set().map_err(|e| format!("{e:#}"))
}

/// What has to happen before an update writes over the installed system's
/// partitions: the files the phone's own programs run from stay in memory,
/// and the booted slot's partitions come off.
#[cfg(feature = "ab")]
fn detach(services: Vec<Service>) -> Detach {
    Box::new(move || {
        let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
        let mounted = skyward_vab::mounted_partitions(slot)?;
        let busy = services::pin(&services, &mounted)?;
        skyward_vab::release_partitions(slot, &busy)
    })
}

#[cfg(not(feature = "ab"))]
fn detach(_services: Vec<Service>) -> Detach {
    Box::new(|| anyhow::bail!("no Raphael logical partition detach handler"))
}

/// What an install does besides installing, as the install page's switches
/// are set: puts Skyward back into the recovery partitions it writes over,
/// on a phone that has them, and checks a zip's signature before its
/// install script runs.
fn install_options(app: &App, raphael: bool) -> Options {
    Options {
        keep: app.state.keep_recovery && app.state.recovery_partitions,
        check_signature: app.state.check_signature,
        raphael_ota_keys: raphael,
        ..Options::default()
    }
}

/// How often the WLAN page scans while it shows.
const SCAN_EVERY: Duration = Duration::from_secs(10);

fn wlan_worker(w: &Option<wlan::Worker>) -> Result<&wlan::Worker> {
    w.as_ref().context("the phone's WLAN is not brought up")
}

/// The installed system, as the update server is told of it.
#[cfg(feature = "ab")]
fn installed(cfg: &DeviceConfig, info: &skyward_info::DeviceInfo) -> Result<Installed> {
    let slot = info.slot.context("only an A/B phone is updated")?;
    let props = skyward_info::installed_props(slot)?;
    let prop = |name: &str| props.get(name).cloned().with_context(|| format!("the installed system says no {name}"));
    Ok(Installed {
        device: prop("ro.product.mod_device")?,
        version: prop(&cfg.device.os_version_prop)?,
        android: prop("ro.build.version.release")?,
        unlocked: skyward_block::boot_param("androidboot.flash.locked")?.as_deref() == Some("0"),
    })
}

/// Where `release`'s full package is downloaded to.
#[cfg(feature = "ab")]
fn downloaded(release: &Release) -> PathBuf {
    Path::new(skyward_crypto::data::SDCARD).join(DOWNLOADS).join(&release.name)
}

/// What internal storage holds of `release`'s full package; nothing while it
/// cannot be read.
#[cfg(feature = "ab")]
fn have(app: &App, release: &Release) -> Have {
    if !app.state.data.storage_open() {
        return Have::Nothing;
    }
    let path = downloaded(release);
    let size = |p: &Path| match fs::metadata(p) {
        Ok(m) => Some(m.len()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            let _ = skyward_sys::kmsg(&format!("read {}: {e}", p.display()));
            None
        }
    };
    match (size(&path), size(&download::partial(&path))) {
        (Some(whole), _) => Have::Whole(whole),
        (None, Some(part)) => Have::Part(part),
        (None, None) => Have::Nothing,
    }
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
    /// Started for fastboot, the port goes to the phone's own fastbootd. The
    /// page says whether it came up and how far a computer has the port;
    /// why it did not come up goes to the kernel log and on screen.
    fastboot: bool,
    port_at: Instant,
    /// File transfer runs while its switch is on, and offers internal
    /// storage while that is open; one that does not start says why on
    /// screen, and the recovery carries on.
    transfer: Option<Transfer>,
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
    aera: Option<crate::aera::Session>,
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
    #[cfg(feature = "ab")]
    relabeler: Option<filework::Worker>,
    /// Backing up or restoring under way.
    backuper: Option<backup::Worker>,
    restore_remaps_system: bool,
    /// An update's merge followed: one the recovery found under way, which
    /// the kernel took up again as the snapshots were mapped, or one started
    /// on the update page.
    #[cfg(feature = "ab")]
    merger: Option<merge::Merger>,
    /// The second system's work, on a phone that can hold one.
    #[cfg(feature = "ab")]
    systems_worker: Option<systems::Worker>,
    /// A switch the system asked for, under way; then the phone starts the
    /// system switched to.
    #[cfg(feature = "ab")]
    switch_asked: bool,
    /// A switch went through and the phone is restarting into the system.
    #[cfg(feature = "ab")]
    switched: bool,
    /// The DNS servers the network joined gave, for looking names up.
    servers: Servers,
    /// The WLAN, on a phone whose driver the recovery brings up.
    wlan: Option<wlan::Worker>,
    saved_wlan: Option<settings::SavedWlan>,
    wlan_read_failed: bool,
    wlan_attempt: Option<WlanAttempt>,
    wlan_attempt_id: u64,
    scanned_at: Instant,
    /// Asking the update server, and downloading the full package.
    #[cfg(feature = "ab")]
    checker: Option<updates::Worker>,
    #[cfg(feature = "ab")]
    downloader: Option<updates::Worker>,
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
        let startup_until = if startup {
            Some(Self::present_startup(cfg, &mut surface, &mut backlight, &mut screen, &fonts)?)
        } else {
            None
        };
        let info = skyward_info::collect_with(cfg, battery.unwrap_or_default())?;
        eprintln!("display {}", surface.describe());
        let inputs = Inputs::open(w, h, cfg.touch.writes.clone())?;
        let started = Instant::now();
        let control = Control::open()?;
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
            | Work::UnshareBlocks
            | Work::SwitchSystem { .. }
            | Work::SystemStopped => start,
        };
        let mut app = App::new(first, w, h, cfg.display.density as f32 / 160.0);
        if startup {
            app.show_startup_decrypt();
        }
        if cfg.raphael_dual_layout {
            app.enable_wake_lock();
        }
        app.state.raphael_layout = cfg.raphael_dual_layout.then_some(cfg.raphael_retrofit);
        app.state.raphael_boot_switch = crate::raphael_boot::supported(cfg);
        if cfg.raphael_dual_layout {
            match crate::raphael_resize::choices() {
                Ok((profile, valid)) => {
                    app.state.layout_resize_choices = [(valid[1] || valid[3]).then_some(profile.system), (valid[2] || valid[3]).then_some(profile.cust)];
                    app.state.layout_resize_valid = valid;
                }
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
        let locale = request.locale.as_deref().or(info.locale.as_deref());
        let named = locale.map(Lang::for_locale).transpose()?;
        app.take_settings(kept.settings(), named);
        match settings::read_wallpaper((w, h)) {
            Ok(wallpaper) => app.state.wallpaper = wallpaper,
            Err(error) => eprintln!("saved wallpaper not loaded: {error:#}"),
        }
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
            backup::Layout::Slotted => {}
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
            locale.unwrap_or("none")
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
        #[cfg(feature = "ab")]
        if info.slot.is_some() {
            app.set_boot_slots(read_slots());
        }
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
        app.state.cache_partition = match wipe::cache() {
            Ok(cache) => cache.is_some(),
            Err(e) => {
                skyward_sys::kmsg(&format!("whether the phone has a cache partition is not known: {e:#}"))?;
                false
            }
        };
        app.state.phone_logs = cfg.wipe.logs.len();
        // Skyward lives in a recovery partition of each slot where the phone
        // has them, and the install page then offers to keep it there. Such a
        // phone holds a second system where it also has boot and init_boot
        // partitions in both slots, which a switch writes.
        #[cfg(feature = "ab")]
        let devices = Path::new(skyward_block::BY_NAME);
        #[cfg(feature = "ab")]
        let both = |base: &str| -> Result<bool> { Ok(devices.join(format!("{base}_a")).try_exists()? && devices.join(format!("{base}_b")).try_exists()?) };
        #[cfg(feature = "ab")]
        {
            app.state.recovery_partitions = cfg.device.ab && both("recovery")?;
            app.state.dual_boot = app.state.recovery_partitions && both("boot")? && both("init_boot")?;
        }
        // The second system's work; the systems are read at once, for the home
        // page to name the one that starts, once a switch cut off before is
        // finished.
        #[cfg(feature = "ab")]
        let systems_worker = match app.state.dual_boot {
            true => Some(systems::Worker::start(cfg.device.os_version_prop.clone())?),
            false => None,
        };
        // fastbootd may write the boot partitions, which the installed system's
        // boot set goes back into first, and finds /metadata as it was; why the
        // boot set could not go back is shown, and fastboot goes on, as the way
        // left to repair the phone.
        #[cfg(feature = "ab")]
        if fastboot && app.state.dual_boot {
            let metadata = Path::new("/metadata");
            let mounted = mount::is_mount_point(metadata)?;
            let put_back = skyward_systems::install::ensure_installed();
            if !mounted && mount::is_mount_point(metadata)? {
                mount::umount(metadata)?;
            }
            if let Err(e) = put_back {
                skyward_sys::kmsg(&format!("the installed system's boot set did not go back before fastboot: {e:#}"))?;
                app.report(&format!("{e:#}"), monotonic_ms());
            }
        }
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
            fastboot,
            port_at,
            transfer: None,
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
            aera: None,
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
            #[cfg(feature = "ab")]
            relabeler: None,
            backuper: None,
            restore_remaps_system: false,
            #[cfg(feature = "ab")]
            merger: None,
            #[cfg(feature = "ab")]
            systems_worker,
            #[cfg(feature = "ab")]
            switch_asked: false,
            #[cfg(feature = "ab")]
            switched: false,
            servers: Arc::new(Mutex::new(Vec::new())),
            wlan: None,
            saved_wlan: None,
            wlan_read_failed: false,
            wlan_attempt: None,
            wlan_attempt_id: 0,
            scanned_at: Instant::now(),
            #[cfg(feature = "ab")]
            checker: None,
            #[cfg(feature = "ab")]
            downloader: None,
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
                    &mut self.app, vec![Step::Cache], &cfg.wipe.logs, true, reformat.clone(), None,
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
            #[cfg(feature = "ab")]
            Work::WipeAb { package_size } => {
                self.app.part_work_started(PartKind::Disable, true);
                self.part_worker = Some(partwork::Worker::start(partwork::Task::Disable { package_size: *package_size })?);
            }
            #[cfg(feature = "ab")]
            Work::UnshareBlocks => {
                let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
                self.app.part_work_started(PartKind::Unshare, true);
                self.part_worker = Some(partwork::Worker::start(partwork::Task::Unshare { slot })?);
            }
            // The installed system is asked for by a word, and the second by
            // its id.
            #[cfg(feature = "ab")]
            Work::SwitchSystem { to } => match self.systems_worker.as_mut() {
                Some(worker) => {
                    self.app.switch_asked(if to == "installed" { Who::Installed } else { Who::Other });
                    worker.send(systems::Task::SwitchNamed(to.clone()));
                    self.switch_asked = true;
                }
                // A phone that cannot hold a second system has none to switch
                // to, and the request is done with.
                None => {
                    skyward_sys::kmsg(&format!("asked to switch to the system {to:?}, which this phone cannot hold"))?;
                    bcb::clear(&self.misc)?;
                    self.kept = false;
                }
            },
            // The second system's start stopped and brought the recovery up to
            // say why; it still starts next, unless the user switches.
            #[cfg(feature = "ab")]
            Work::SystemStopped => {
                let why = self.request.reason.clone().unwrap_or_default();
                skyward_sys::kmsg(&format!("the second system's start stopped: {why}"))?;
                if self.app.state.dual_boot {
                    self.app.system_stopped(why);
                }
            }
            Work::Menu | Work::Exit | Work::Fastboot | Work::PromptWipeData | Work::Unsupported(_) => {}
            #[cfg(not(feature = "ab"))]
            Work::WipeAb { .. } | Work::UnshareBlocks | Work::SwitchSystem { .. } | Work::SystemStopped => {
                anyhow::bail!("unsupported request for an unslotted recovery")
            }
        }
        // A switch asked for finishes one cut off before itself; fastboot leaves
        // /metadata to fastbootd until the recovery's pages come up.
        #[cfg(feature = "ab")]
        if let (Some(worker), false, false) = (self.systems_worker.as_mut(), self.switch_asked, self.fastboot) {
            worker.send(systems::Task::Resume);
        }
        #[cfg(feature = "ab")]
        if let Some(slot) = self.info.slot {
            let standing = skyward_vab::standing(slot)?;
            if matches!(standing, Standing::Merging(_)) && skyward_vab::snapshots_mapped(slot)? {
                skyward_sys::kmsg("the update's merge goes on")?;
                self.merger = Some(merge::Merger::start(slot, false)?);
            }
            self.app.set_update(standing);
        }
        self.scanned_at = Instant::now();
        self.app.state.update_server = cfg!(feature = "ab") && cfg.update.is_some();
        self.drive_at = Instant::now();
        Ok(())
    }

    fn present_startup(cfg: &DeviceConfig, surface: &mut KmsSurface, backlight: &mut Backlight, screen: &mut Canvas, fonts: &Fonts) -> Result<Instant> {
        let _affinity = RenderAffinity::enter(&cfg.display.render_cpus);
        App::draw_startup(screen, fonts, cfg.display.density as f32 / 160.0);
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
        if let Some(wlan) = &self.wlan {
            wlan.warm();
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
            return self.take_in(None, now);
        }
        if uevents.heard()? {
            self.readings.ask();
            self.asked = Some(Instant::now());
        }
        let mut drive_told = None;
        // Keep the mount in place until a backup using paths on it ends.
        let usb_backup = self.backuper.is_some() && self.app.state.backup_job.as_ref().is_some_and(|job| job.place == Place::UsbDrive);
        if !usb_backup && self.drive_at.elapsed().as_secs() >= 1 {
            drive_told = look_for_drive(&mut self.plugged, &mut self.seen)?;
            self.drive_at = Instant::now();
        }
        self.installer_told(now)?;
        self.eraser_told(now)?;
        self.files_told(now)?;
        #[cfg(feature = "ab")]
        #[cfg(feature = "ab")]
        self.relabel_told(now);
        self.parts_told(now)?;
        self.backup_told(now);
        #[cfg(feature = "ab")]
        self.merge_told(now)?;
        #[cfg(feature = "ab")]
        self.systems_told(now)?;
        self.wlan_told(now)?;
        self.keep_settings(now)?;
        #[cfg(feature = "ab")]
        self.updates_told(now)?;
        self.skyward_told(now)?;
        self.decrypt_told(now)?;
        self.media_told(now);
        self.aera_told();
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
            // A display turned off comes on again with a frame drawn for it.
            let browser_pixels = self.app.aera_pixels_pending() && self.app.screen() == Screen::Aera;
            let damage = self.surface.is_on().then(|| self.app.aera_viewport_damage(now)).flatten();
            let track_damage = self.surface.is_on().then(|| self.app.track_damage(now)).flatten();
            if self.app.take_dirty() || !self.surface.is_on() {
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
        let timeout = if ahead { 0 } else { until_due.into_iter().chain(rest_left).chain(browser_wait).min().map_or(1000, |t| t.clamp(floor, 1000)) };
        sleeper.allow(self.may_sleep()?);
        let mut fds = vec![self.inputs.fd(), uevents.fd(), sleeper.fd()];
        if let Some(i) = &self.installer {
            fds.push(i.fd());
        }
        if !self.layout_restart_required && let Some(c) = &self.control {
            fds.push(c.fd());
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
        #[cfg(feature = "ab")]
        if let Some(r) = &self.relabeler {
            fds.push(r.fd());
        }
        if let Some(b) = &self.backuper {
            fds.push(b.fd());
        }
        #[cfg(feature = "ab")]
        if let Some(m) = &self.merger {
            fds.push(m.fd());
        }
        if let Some(d) = &self.decryptor {
            fds.push(d.fd());
        }
        if let Some(media) = &self.media {
            fds.push(media.fd());
        }
        if let Some(plugin) = &self.aera { fds.push(plugin.fd()); }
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
        #[cfg(feature = "ab")]
        if let Some(c) = &self.checker {
            fds.push(c.fd());
        }
        #[cfg(feature = "ab")]
        if let Some(d) = &self.downloader {
            fds.push(d.fd());
        }
        if let Some(c) = &self.skyward_checker {
            fds.push(c.fd());
        }
        if let Some(u) = &self.skyward_updater {
            fds.push(u.fd());
        }
        #[cfg(feature = "ab")]
        if let Some(s) = &self.systems_worker {
            fds.push(s.fd());
        }
        fds.push(self.readings.fd());
        wait(&fds, timeout)
    }

    /// Whether the phone may sleep. With the display off, it sleeps unless
    /// something needs it awake: work under way, fastboot or sideload, a
    /// restart on its way, a command running in the terminal, a network
    /// being joined, the battery read after a uevent, or a computer on the
    /// USB port, whose adb and file transfer stay up.
    fn may_sleep(&self) -> Result<bool> {
        let busy = self.installer.is_some()
            || self.eraser.is_some()
            || self.worker.is_some()
            || self.backuper.is_some()
            || self.decryptor.is_some()
            || self.aera.is_some()
            || self.aera_browser.is_some()
            || self.part_worker.is_some()
            || self.root_worker.is_some()
            || self.skyward_checker.is_some()
            || self.skyward_updater.is_some()
            || self.ab_busy();
        let joining = self.app.state.wlan.as_ref().and_then(|w| w.joined.as_ref()).is_some_and(|j| matches!(j.stage, Joining::Joining | Joining::Addressing));
        let running = match &self.shell {
            Some(sh) => !sh.waiting()?,
            None => false,
        };
        Ok(self.surface.is_off()
            && !busy
            && !self.fastboot
            && !self.sideloading
            && self.leave_at.is_none()
            && !joining
            && !running
            && self.asked.is_none()
            && usb_link()? != UsbLink::Connected)
    }

    fn ab_busy(&self) -> bool {
        #[cfg(feature = "ab")]
        return self.merger.is_some() || self.relabeler.is_some() || self.checker.is_some() || self.downloader.is_some()
            || self.systems_worker.as_ref().is_some_and(systems::Worker::busy);
        #[cfg(not(feature = "ab"))]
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
            let finished = matches!(ev, Told::Finished(_));
            let installed = matches!(ev, Told::Finished(Outcome::Installed { .. } | Outcome::Ran { .. }));
            let wipe_after = matches!(ev, Told::Finished(Outcome::Installed { wipe: true, .. }));
            let script_cache = matches!(ev, Told::Finished(Outcome::Ran { wipe_cache: true, .. }));
            // A second system installed is read for the pages to show.
            if matches!(ev, Told::Done(Outcome::SystemInstalled { .. }) | Told::Finished(Outcome::SystemInstalled { .. })) {
                #[cfg(feature = "ab")]
                self.systems_worker.as_mut().context("a second system went in on a phone that cannot hold one")?.send(systems::Task::Read);
            }
            eprintln!("install {ev:?}");
            match &ev {
                // Rescue's own erasing tells rescue how it went once it
                // ends; file transfer that will not let internal
                // storage go keeps it from starting.
                Told::Wipe => {
                    ensure!(self.eraser.is_none(), "erasing is under way already");
                    if withhold(&mut self.transfer, &mut self.app, now)? {
                        let interlock = self.wlan.as_ref().and_then(wlan::Worker::interlock);
                        self.eraser = Some(rescue_wipe(&mut self.app, &self.cfg, interlock)?);
                        self.rescue_erasing = true;
                    } else {
                        self.installer.as_ref().context("rescue asked for erasing")?.wiped(false);
                    }
                }
                Told::Reboot(target) => self.rescue_leaves = Some(rescue_target(target)),
                _ => {}
            }
            let patch_outcome = match &ev {
                Told::Finished(outcome) => {
                    let baseline = self.auto_patch_baseline.take();
                    baseline.filter(|_| crate::root_management::post_install_boot_candidate(outcome))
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
                if self.raphael_rom_mounts() && let Err(error) = crate::prepare_unslotted(self.cfg, true) {
                    skyward_sys::kmsg(&format!("Raphael ROM mounts and services not restored after installing: {error:#}"))?;
                }
                if self.raphael_rom_mounts() {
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
                if let Some((baseline, outcome)) = patch_outcome {
                    // A script that needs a subsequent wipe must finish that work normally.
                    // Do not store a Boot rollback on a volume about to be erased.
                    if !leaves && !wipe_after && !(cache_after && self.app.state.cache_partition) {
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
                if wipe_after {
                    ensure!(self.eraser.is_none(), "erasing is under way already");
                    let interlock = self.wlan.as_ref().and_then(wlan::Worker::interlock);
                    self.eraser = Some(factory_reset(&mut self.app, &self.cfg, false, false, None, interlock)?);
                    self.erase_leaves = leaves;
                } else if cache_after && self.app.state.cache_partition {
                    ensure!(self.eraser.is_none(), "erasing is under way already");
                    self.eraser = Some(parts_wipe(
                        &mut self.app, vec![Step::Cache], &self.cfg.wipe.logs, false, None, None,
                    )?);
                    self.erase_leaves = leaves;
                } else if leaves {
                    self.leave_at = Some(now + LEAVE_AFTER_MS);
                }
                // Rescue asked to come back is told so in misc, as
                // Android's own recovery tells it.
                if let Some((target, again)) = self.rescue_leaves.take()
                    && self.can_leave_for(target, now)?
                {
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
                    follow_system_zone(&mut self.app, kept_time_zone()?.as_deref(), &self.info)?;
                }
                wipe::Event::Ended(outcome) => {
                    let said = outcome.as_ref().map_or_else(wipe::said, |_| "done".to_string());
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
                    // Users of a data partition erased whole have no
                    // files left to open.
                    if self.app.state.data == Data::Erased {
                        self.closed.clear();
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
                #[cfg(feature = "ab")]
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
    #[cfg(feature = "ab")]
    fn relabel_told(&mut self, now: u64) {
        let told = self.relabeler.as_ref().map(filework::Worker::events).unwrap_or_default();
        let mut relabeled = false;
        for ev in told {
            match ev {
                #[cfg(feature = "ab")]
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

    /// What the work on whole partitions told.
    fn parts_told(&mut self, now: u64) -> Result<()> {
        let told = self.part_worker.as_ref().map(partwork::Worker::events).unwrap_or_default();
        let mut parted = false;
        for ev in told {
            match ev {
                partwork::Event::Listed(names) => self.app.part_listed(names),
                partwork::Event::At(index) => self.app.part_at(index),
                partwork::Event::LayoutStage(stage) => self.app.layout_stage(stage),
                partwork::Event::LayoutBlocked => self.layout_restart_required = false,
                partwork::Event::BootSwitchBlocked => self.app.state.boot_switch_recovery_only = true,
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
                    // What the system asked for is done with either way,
                    // and the phone leaves on its own once it went
                    // through every partition.
                    if asked {
                        self.done_with_request()?;
                        if whole {
                            self.leave_at = Some(now + LEAVE_AFTER_MS);
                        }
                    }
                    // Work on the data partition leaves it closed.
                    if data || (switching && self.layout_restart_required) {
                        self.closed.clear();
                    }
                    if switching && whole {
                        self.leave = Target::Recovery;
                        self.leave_at = Some(now + LEAVE_AFTER_MS);
                    }
                    if boot_switch && whole {
                        self.leave = Target::System;
                        self.leave_at = Some(now + LEAVE_AFTER_MS);
                    }
                    if boot_switch && !whole && !self.app.state.boot_switch_recovery_only {
                        self.layout_restart_required = false;
                    }
                    self.app.part_work_ended(done.map_err(part_stop), now);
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
        for ev in told {
            match ev {
                backup::Event::Plan(plan) => self.app.backup_plan(plan),
                backup::Event::At { item, done, of, checking } => self.app.backup_at(BackupAt { item, done, of, checking }),
                backup::Event::RemapSystem => self.restore_remaps_system = true,
                backup::Event::Ended(end) => {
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
                }
                self.read_at = Instant::now();
                if let Err(error) = read_details(self.cfg, &mut self.info, &mut self.unread.details) {
                    self.app.report(&format!("{error:#}"), now);
                }
                self.app.refresh();
            }
        }
    }

    /// What the merge followed told.
    #[cfg(feature = "ab")]
    fn merge_told(&mut self, now: u64) -> Result<()> {
        let Some(m) = &self.merger else { return Ok(()) };
        let slot = self.info.slot.context("only an A/B phone merges an update")?;
        for ev in m.events() {
            match ev {
                merge::Event::Looked(look) => {
                    eprintln!("merge {look:?}");
                    self.app.set_update(match look {
                        Merge::Going(done) => Standing::Merging(done),
                        Merge::Done | Merge::NeedsReboot => Standing::Merged,
                        Merge::Failed(code) => Standing::Failed(code),
                        Merge::Cancelled | Merge::Idle(_) => skyward_vab::standing(slot)?,
                    });
                }
                merge::Event::Failed(why) => {
                    skyward_sys::kmsg(&format!("the update did not merge: {why}"))?;
                    self.app.report(&skyward_ui::fmt::merge_failed(self.app.state.lang, &why), now);
                    self.app.set_update(skyward_vab::standing(slot)?);
                }
            }
        }
        // Merged or not, the phone's readings say where the update
        // stands now.
        if m.ended() {
            self.merger = None;
            self.read_at = Instant::now();
            read_details(self.cfg, &mut self.info, &mut self.unread.details)?;
            self.app.refresh();
        }
        Ok(())
    }

    /// What the work on the two systems told.
    #[cfg(feature = "ab")]
    fn systems_told(&mut self, now: u64) -> Result<()> {
        let Some(worker) = &mut self.systems_worker else { return Ok(()) };
        for ev in worker.events() {
            let lang = self.app.state.lang;
            match ev {
                systems::Event::Resumed(to) => {
                    skyward_sys::kmsg(&format!("a switch cut off before is finished, and the {to:?} system starts next"))?;
                    self.app.report(skyward_ui::fmt::switch_resumed(lang), now);
                }
                systems::Event::NotResumed(why) => {
                    skyward_sys::kmsg(&format!("a switch cut off before is not finished: {why}"))?;
                    self.app.report(&skyward_ui::fmt::switch_unfinished(lang, &why), now);
                }
                systems::Event::Switched(to) => {
                    skyward_sys::kmsg(&format!("the {to:?} system starts next"))?;
                    // A switch the system asked for is done with.
                    if self.switch_asked {
                        self.done_with_request()?;
                    }
                    self.switch_asked = false;
                    if self.can_leave_for(Target::System, now)? {
                        self.switched = true;
                        skyward_sys::power(Power::System)?;
                    }
                }
                systems::Event::Failed(why) => {
                    skyward_sys::kmsg(&format!("work on the systems failed: {why}"))?;
                    if self.switch_asked {
                        self.done_with_request()?;
                    }
                    self.switch_asked = false;
                    self.app.systems_work_failed(&why, now);
                }
                // The page stays as it is while the phone restarts.
                systems::Event::Read(read) => {
                    if !self.switched {
                        self.app.set_systems(read);
                    }
                }
            }
        }
        Ok(())
    }

    /// What the WLAN told; its page scans again now and then while it
    /// shows, as the stock settings do.
    fn wlan_told(&mut self, now: u64) -> Result<()> {
        if let Some((told, traffic, authenticated)) = self.wlan.as_ref().map(wlan::Worker::told) {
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
            || self.part_worker.is_some() || self.root_worker.is_some() || self.ab_busy()
    }

    fn aera_available(&self) -> bool {
        self.app.state.allow_aera_plugins && self.app.state.data.storage_open()
            && !self.settings_busy() && self.decryptor.is_none() && self.skyward_updater.is_none()
    }

    fn launch_aera_browser(&mut self, package: crate::aera::Package, address: Option<String>) -> Result<()> {
        let lang = self.app.state.lang;
        let dns = self.servers.lock().ok().and_then(|servers| servers.iter().copied().find(|server| !server.is_unspecified()))
            .context(lang.among("请先连接提供 DNS 的 Wi-Fi。", "請先連線到提供 DNS 的 Wi-Fi。", "Connect to Wi-Fi with DNS first."))?;
        let font = self.aera_stock_fonts.as_ref().map(|_| (self.fonts.ui_font_bytes(), self.fonts.info.family.as_str()));
        let volume = self.cfg.raphael_image().then(|| (self.app.state.media_volume * 100.0).round() as u8);
        self.aera_browser = Some(crate::aera::browser::BrowserSession::start(package, dns, address, font, volume)?);
        Ok(())
    }

    fn activate_aera_font(&mut self, mut package: crate::aera::Package) -> Result<()> {
        let fonts = self.fonts.with_ui_font(package.font_bytes()?)?;
        self.app.state.aera_font = Some(fonts.info.family.clone());
        let prior = std::mem::replace(&mut self.fonts, fonts);
        if let Some((_, official)) = self.aera_stock_fonts.as_mut() {
            *official = package.plugin.official;
        } else {
            self.aera_stock_fonts = Some((prior, package.plugin.official));
        }
        self.app.refresh();
        Ok(())
    }

    fn unload_aera_font(&mut self) {
        if let Some((stock, _)) = self.aera_stock_fonts.take() {
            self.fonts = stock;
            self.app.state.aera_font = None;
            self.app.refresh();
        }
    }

    fn restore_aera_font(&mut self) {
        if !self.app.state.allow_aera_plugins || !self.app.state.data.storage_open() {
            self.aera_font_checked = None;
            self.unload_aera_font();
            return;
        }
        let allow_unofficial = self.app.state.allow_unofficial_aera_plugins;
        if self.aera_stock_fonts.as_ref().is_some_and(|(_, official)| !official && !allow_unofficial) {
            self.unload_aera_font();
        }
        if self.aera_font_checked == Some(allow_unofficial) || !self.aera_available() {
            return;
        }
        self.aera_font_checked = Some(allow_unofficial);
        if self.aera_stock_fonts.is_none()
            && let Some(saved) = self.app.state.aera_font_selection.as_ref().filter(|saved| saved.official || allow_unofficial)
            && let Err(error) = crate::aera::reopen_font(Path::new(SDCARD), saved, allow_unofficial)
                .and_then(|package| self.activate_aera_font(package))
        {
            let _ = skyward_sys::kmsg(&format!("saved AERA font not loaded: {error:#}"));
        }
    }

    fn aera_told(&mut self) {
        self.restore_aera_font();
        let available = self.aera_available();
        let browser_visible = available && self.app.screen() == Screen::Aera && self.app.state.aera_browser.is_some();
        if !available || self.app.screen() != Screen::Aera { self.aera_browser_selection = None; }
        if let Some(browser) = &mut self.aera_browser {
            if !browser_visible { browser.close(); }
            match browser.reap() {
                Ok(Some(status)) => {
                    let report = browser_visible.then(|| browser.exit_report());
                    self.aera_browser = None;
                    self.aera_frame_sample = None;
                    if let Some(report) = report {
                        let lang = self.app.state.lang;
                        let notice = match status.code() {
                            Some(0) => lang.among("浏览器连接意外结束，运行时未报告退出原因。", "瀏覽器連線意外結束，執行階段未回報原因。", "Browser channel closed unexpectedly; no exit reason was reported."),
                            Some(78) => lang.among("浏览器运行时拒绝了隔离环境 (78)。", "瀏覽器執行階段拒絕了隔離環境 (78)。", "Browser runtime rejected the sandbox (78)."),
                            Some(79) => lang.among("无法建立浏览器隔离环境 (79)。", "無法建立瀏覽器隔離環境 (79)。", "Could not set up the browser sandbox (79)."),
                            Some(80) => lang.among("找不到浏览器所需的 GPU 或内存分配设备 (80)。", "找不到瀏覽器所需的 GPU 或記憶體配置裝置 (80)。", "Required GPU or memory allocator device not found (80)."),
                            Some(81) => lang.among("隔离账户无法访问 GPU 或内存分配设备 (81)。", "隔離帳戶無法存取 GPU 或記憶體配置裝置 (81)。", "Sandbox account cannot access the GPU or memory allocator (81)."),
                            Some(82) => lang.among("无法执行浏览器运行时，请检查文件权限和动态加载器 (82)。", "無法執行瀏覽器執行階段，請檢查檔案權限與動態載入器 (82)。", "Cannot execute browser runtime. Check file permissions and the dynamic loader (82)."),
                            _ => "",
                        };
                        let (kind, notice) = if report.web_process_stopped {
                            ("web-process-stopped", lang.among("网页进程已终止。", "網頁程序已終止。", "The web process stopped.").into())
                        } else if let Some(error) = report.host_error {
                            ("host-error", error)
                        } else if let Some(error) = report.worker_error {
                            ("worker-error", format!("AERA Browser ({status}): {error}"))
                        } else if notice.is_empty() {
                            ("abnormal-exit", format!("AERA Browser: {status}"))
                        } else {
                            (if status.success() { "unexpected-eof" } else { "launcher-exit" }, notice.into())
                        };
                        let _ = skyward_sys::kmsg(&format!("AERA Browser: {kind} ({status})"));
                        self.app.end_aera_browser(notice);
                    }
                }
                Ok(None) if browser_visible => match browser.update() {
                    Ok(view) => {
                        let frame = view.frame.is_some();
                        let at = Instant::now();
                        self.app.aera_browser_update(view.frame, view.uri, view.notice, view.keyboard);
                        if frame { self.aera_receive_us = (view.copy_us, at.elapsed().as_micros() as u64); }
                        if let Some((loading, percent)) = view.progress { self.app.aera_browser_progress(loading, percent); }
                        self.app.aera_browser_downloads(view.downloads);
                    }
                    Err(error) => browser.fail(error),
                },
                Ok(None) => (),
                Err(error) => browser.fail(error),
            }
        }
        if !available || !matches!(self.app.screen(), Screen::AeraCatalog | Screen::Aera) {
            self.aera_catalog = None;
        }
        if !available || self.app.screen() != Screen::Aera {
            self.aera = None;
            return;
        }
        let Some(session) = &mut self.aera else { return };
        match session.update() {
            Ok((page, false)) => if let Some(page) = page { self.app.aera_page(page); },
            result => {
                self.aera = None;
                let lang = self.app.state.lang;
                let status = result.err().map_or_else(|| lang.among("插件已退出", "外掛已結束", "Plugin exited").into(), |error| format!("{error:#}"));
                self.app.aera_page(skyward_ui::app::AeraPage { status, ..Default::default() });
            }
        }
    }

    fn media_told(&mut self, now: u64) {
        let Some(media) = &self.media else { return };
        for event in media.events() {
            if self.pending_media.is_some() && !matches!(&event, crate::media::Event::Done(_)) { continue }
            match event {
                crate::media::Event::Frame(frame) => self.app.media_frame(frame),
                crate::media::Event::Duration(duration) => self.app.video_duration(duration),
                crate::media::Event::VideoReady => unreachable!("media worker resolves the video mailbox"),
                crate::media::Event::VideoFrame { frame, position, generation } => self.app.video_frame(frame, position, generation, now),
                crate::media::Event::VideoEnd { position, generation } => self.app.video_ended(position, generation, now),
                crate::media::Event::AudioDuration(duration) => self.app.audio_duration(duration),
                crate::media::Event::AudioProgress { position, generation, ended } => self.app.audio_progress(position, generation, ended),
                crate::media::Event::Done(result) => {
                    self.media = None;
                    if let Some((path, kind)) = self.pending_media.take() {
                        self.open_media(path, kind);
                    } else if self.app.screen() == Screen::Media {
                        let lang = self.app.state.lang;
                        if let Err(error) = result {
                            let _ = skyward_sys::kmsg(&format!("media: playback failed: {error:#}"));
                            self.app.video_failed();
                            self.app.audio_failed(format!("{}: {error:#}", lang.among("无法打开媒体", "無法開啟媒體", "Could not open media")));
                        } else if self.app.state.media.as_ref().is_some_and(|view| view.kind == skyward_ui::media::Kind::Audio) {
                            self.app.audio_failed(lang.among("播放已停止", "播放已停止", "Playback stopped").into());
                        }
                    }
                }
            }
        }
    }

    fn open_media(&mut self, path: String, kind: skyward_ui::media::Kind) {
        if self.app.screen() != Screen::Media || self.settings_busy() || self.skyward_updater.is_some() { return }
        if let Some(media) = &self.media {
            self.pending_media = Some((path, kind));
            media.cancel();
        } else {
            let bounds = (self.screen.w, self.screen.h);
            let volume = (self.app.state.media_volume * 100.0).round() as u8;
            match crate::media::Worker::start(path, kind, bounds, self.cfg.raphael_image(), volume) {
                Ok(worker) => self.media = Some(worker),
                Err(error) => self.app.audio_failed(format!("{error:#}")),
            }
        }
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

    /// What asking the update server, and downloading the system's full
    /// package, told.
    #[cfg(feature = "ab")]
    fn updates_told(&mut self, now: u64) -> Result<()> {
        let told = self.checker.as_ref().map(updates::Worker::events).unwrap_or_default();
        let mut checked = false;
        for ev in told {
            let updates::Event::Checked(answer) = ev else { unreachable!("asking the server downloads nothing") };
            let have = match &answer {
                Ok(Some(release)) => have(&self.app, release),
                _ => Have::Nothing,
            };
            self.app.update_checked(answer, have);
            checked = true;
        }
        if checked {
            self.checker = None;
        }
        let told = self.downloader.as_ref().map(updates::Worker::events).unwrap_or_default();
        let mut fetched = false;
        for ev in told {
            match ev {
                updates::Event::Progress(progress, rate) => self.app.download_progress(progress, rate),
                updates::Event::Ended(end) => {
                    let release = self.app.state.newest().context("a download is of the newest system")?.clone();
                    let end = match end {
                        updates::End::Downloaded => DownloadEnd::Downloaded,
                        updates::End::Stopped => DownloadEnd::Stopped,
                        updates::End::Failed(why) => DownloadEnd::Failed(why),
                        updates::End::Updated(_) | updates::End::NotWritten(_) | updates::End::WriteFailed(..) => {
                            unreachable!("a system's full package is only downloaded")
                        }
                    };
                    skyward_sys::kmsg(&format!("downloading {} ended: {end:?}", release.name))?;
                    let have = have(&self.app, &release);
                    self.app.download_ended(end, have, now);
                    fetched = true;
                }
                updates::Event::Checked(_) | updates::Event::SkywardChecked(_) | updates::Event::Writing { .. } => {
                    unreachable!("a download asks nothing of its own, and writes nothing")
                }
            }
        }
        if fetched {
            self.downloader = None;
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
                        updates::End::Updated(slots) => SkywardEnd::Updated(slots),
                        updates::End::Stopped => SkywardEnd::Stopped,
                        updates::End::Failed(why) => SkywardEnd::Download(why),
                        updates::End::NotWritten(why) => SkywardEnd::NotWritten(why),
                        updates::End::WriteFailed(slots, why) => SkywardEnd::WriteFailed(slots, why),
                        updates::End::Downloaded => unreachable!("Skyward's build is written once it is downloaded"),
                    };
                    skyward_sys::kmsg(&format!("updating Skyward ended: {end:?}"))?;
                    self.app.skyward_ended(end, now);
                    updated = true;
                }
                #[cfg(feature = "ab")]
                updates::Event::Checked(_) => unreachable!("an update asks nothing of its own"),
                updates::Event::SkywardChecked(_) => unreachable!("an update asks nothing of its own"),
            }
        }
        if updated {
            self.skyward_updater = None;
        }
        Ok(())
    }

    /// How opening the data partition, or a user's own files in it, ended.
    fn decrypt_told(&mut self, now: u64) -> Result<()> {
        let Some(ended) = self.decryptor.as_ref().and_then(Decryptor::ended) else { return Ok(()) };
        self.decryptor = None;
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
        Ok(())
    }

    fn try_remembered_unlock(&mut self, now: u64) -> Result<()> {
        if !self.app.state.remember_credential {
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
            && self.backuper.is_none() && !self.root_boot_active
    }

    fn offer_storage(&mut self, now: u64) -> Result<()> {
        let on = self.app.state.file_transfer_on();
        if on != self.transfer.is_some() {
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
        Ok(())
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
        if (self.root_boot_active || self.root_module_write_active) && !matches!(fx, Effect::Haptic | Effect::Ticks) {
            return Ok(Vec::new());
        }
        if self.layout_restart_required && !matches!(fx, Effect::Haptic | Effect::Ticks)
            && !(self.part_worker.is_none() && matches!(fx, Effect::Reboot(Target::Recovery)))
        {
            return Ok(Vec::new());
        }
        let cfg = self.cfg;
        match fx {
            Effect::ScanAera => {
                if self.app.screen() == Screen::AeraCatalog && self.app.state.allow_aera_plugins {
                    self.aera_catalog = None;
                    let lang = self.app.state.lang;
                    let scan = if self.aera_available() {
                        crate::aera::Catalog::scan(Path::new(SDCARD), self.app.state.allow_unofficial_aera_plugins)
                            .map_err(|error| format!("{error:#}"))
                    } else {
                        Err(lang.among("内部存储当前不可用。", "內部儲存空間目前無法使用。", "Internal storage is not available right now.").into())
                    };
                    self.app.set_aera_catalog(scan.map(|catalog| {
                        let view = skyward_ui::app::AeraCatalog {
                            plugins: catalog.plugins().map(|plugin| {
                                let mut details = format!("{}  ·  {}", plugin.id, plugin.version);
                                if !plugin.official {
                                    details.push_str(lang.among("  ·  非官方", "  ·  非官方", "  ·  Unofficial"));
                                }
                                let launchable = plugin.kind != crate::aera::Kind::Unsupported;
                                if plugin.kind == crate::aera::Kind::Font {
                                    details.push_str(lang.among("  ·  字体", "  ·  字型", "  ·  Font"));
                                } else if !launchable {
                                    details.push_str(lang.among("  ·  当前不支持", "  ·  目前不支援", "  ·  Unsupported"));
                                }
                                skyward_ui::app::AeraCatalogEntry { name: plugin.name.clone(), details, launchable }
                            }).collect(),
                            rejected: catalog.rejected,
                            truncated: catalog.truncated,
                        };
                        self.aera_catalog = Some(catalog);
                        view
                    }));
                }
            }
            Effect::SelectAera(index) => {
                if self.app.screen() == Screen::AeraCatalog && self.aera_available() {
                    let lang = self.app.state.lang;
                    let changed = lang.among("插件不可用或已更改，请重新扫描。", "外掛無法使用或已變更，請重新掃描。", "The plugin is unavailable or changed. Rescan to refresh the list.");
                    let selected = self.aera_catalog.as_ref().context(changed).and_then(|catalog| {
                        catalog.select(Path::new(SDCARD), index, self.app.state.allow_unofficial_aera_plugins)
                    });
                    let Ok(package) = selected else {
                        self.aera_catalog = None;
                        self.app.set_aera_catalog(Err(changed.into()));
                        return Ok(Vec::new());
                    };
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
                        title: title.clone(), status: starting.into(), ..Default::default()
                    });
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
                    match crate::aera::Session::start(package, lang.among("zh_CN", "zh_TW", "en_US")) {
                        Ok(session) => self.aera = Some(session),
                        Err(error) => self.app.aera_page(skyward_ui::app::AeraPage { title, status: format!("{error:#}"), ..Default::default() }),
                    }
                }
            }
            Effect::ResetAeraFont => {
                self.app.state.aera_font_selection = None;
                self.unload_aera_font();
            }
            Effect::AeraButton(id) => {
                if let Some(session) = &self.aera && let Err(error) = session.action(id) {
                    self.app.report(&format!("{error:#}"), now);
                }
            }
            Effect::CloseAera => {
                self.aera = None;
                self.aera_browser_selection = None;
                if let Some(browser) = &mut self.aera_browser { browser.close(); }
            }
            Effect::RetryAeraBrowser(address) => {
                if self.app.screen() == Screen::Aera && self.aera_available() && self.aera_browser.is_none()
                    && self.app.state.aera_browser.as_ref().is_some_and(|browser| browser.stopped)
                {
                    let lang = self.app.state.lang;
                    let changed = lang.among("浏览器插件不可用或已更改，请返回插件列表重新扫描。", "瀏覽器外掛無法使用或已變更，請返回外掛清單重新掃描。", "Browser plugin is unavailable or changed. Return to the plugin list and rescan.");
                    let result = self.aera_browser_selection.zip(self.aera_catalog.as_ref()).context(changed)
                        .and_then(|(index, catalog)| {
                            catalog.select(Path::new(SDCARD), index, self.app.state.allow_unofficial_aera_plugins).context(changed)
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
            Effect::ReadWallpapers => {
                let listed = if self.app.state.data.storage_open() {
                    settings::list_wallpapers().map_err(|error| format!("{error:#}"))
                } else {
                    Ok(Vec::new())
                };
                self.app.wallpaper_list(listed);
            }
            Effect::SetWallpaper(name) => {
                let applied = if name.is_none() || self.app.state.data.storage_open() {
                    settings::set_wallpaper(name, (self.screen.w, self.screen.h)).map_err(|error| format!("{error:#}"))
                } else {
                    Err(self.app.state.lang.among("内部存储未解锁", "內部儲存空間未解鎖", "Internal storage is locked").into())
                };
                self.app.wallpaper_applied(applied, now);
            }
            // Leaving is the user's answer to whatever the request
            // still kept in misc asked.
            Effect::Reboot(target) => {
                if let Some(browser) = &mut self.aera_browser {
                    browser.close();
                    let lang = self.app.state.lang;
                    self.app.report(lang.among("浏览器正在释放硬件资源，请稍后重试。", "瀏覽器正在釋放硬體資源，請稍後再試。", "The browser is releasing hardware resources. Try again shortly."), now);
                    return Ok(Vec::new());
                }
                if self.can_leave_for(target, now)? {
                    self.done_with_request()?;
                    skyward_sys::power(power_target(target))?;
                }
            }
            Effect::ReadBootTargets => {
                self.boot_scanner = None;
                self.app.find_boot_targets();
                let ready = self.app.state.raphael_boot_switch && self.app.state.data.storage_open();
                if ready {
                    let root = in_place(Place::Storage, skyward_ui::app::BOOT_TARGET_FOLDER);
                    match crate::raphael_boot::Scanner::start(root) {
                        Ok(scanner) => self.boot_scanner = Some(scanner),
                        Err(error) => self.boot_discovery_failed(error, now),
                    }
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
                        ensure!(!self.settings_busy() && self.decryptor.is_none() && self.skyward_updater.is_none()
                            && !self.sideloading && self.pending.is_none() && self.worker.is_none()
                            && self.shell.is_none() && self.aera.is_none() && self.aera_browser.is_none()
                            && self.leave_at.is_none(), "another operation is active");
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
                let result = self.start_root_boot(restore);
                if let Err(error) = result { self.root_boot_error(error, now); }
            }
            Effect::BootSwitch(target) => {
                if let Err(error) = self.switch_raphael_boot(target, now) {
                    let _ = skyward_sys::kmsg(&format!("Raphael boot switch: {error:#}"));
                    self.app.report(&format!("{error:#}"), now);
                }
            }
            Effect::SwitchLayout(dynamic) => {
                if let Err(error) = self.switch_raphael_layout(dynamic, None) {
                    skyward_sys::kmsg(&format!("Raphael layout switch: {error:#}"))?;
                    self.app.report(&format!("{error:#}"), now);
                }
            }
            Effect::ResizeLayout { dynamic, changes } => {
                if let Err(error) = self.switch_raphael_layout(dynamic, Some(changes)) {
                    skyward_sys::kmsg(&format!("Raphael layout resize: {error:#}"))?;
                    self.app.report(&format!("{error:#}"), now);
                }
            }
            Effect::Dismiss => self.done_with_request()?,
            Effect::FactoryReset => self.reset_asked(now)?,
            Effect::Wipe(chosen) => self.wipe(chosen, true, now)?,
            Effect::PostInstallWipe { data, cache } => {
                if data || cache {
                    self.wipe(vec![if data { Wipe::All } else { Wipe::Cache }], cache, now)?;
                }
            }
            Effect::Install => self.installer.as_ref().context("no installer holds an update")?.install(),
            Effect::StartShell(folder) => self.start_shell(&folder, now)?,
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
            Effect::Flash { partition, place, pick: _pick } => {
                let slots = if matches!(place, skyward_install::image::Place::Single | skyward_install::image::Place::RetrofitLogical) {
                    Vec::new()
                } else {
                    #[cfg(not(feature = "ab"))]
                    anyhow::bail!("Raphael does not flash boot slots");
                    #[cfg(feature = "ab")]
                    {
                        let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
                        _pick.slots(place, slot)
                    }
                };
                self.installer.as_ref().context("no installer holds an image")?.flash(partition, slots);
            }
            Effect::Cancel => self.cancel_install(now)?,
            Effect::ReadMounts => self.app.set_mounts(self.mounts()),
            #[cfg(feature = "ab")]
            Effect::ReadSlots => self.app.set_boot_slots(read_slots()),
            #[cfg(feature = "ab")]
            Effect::SetSlot(slot) => self.app.slot_switched(set_slot(slot), now),
            #[cfg(feature = "ab")]
            Effect::ReadSystems => self.systems()?.send(systems::Task::Read),
            // An install still under way may yet write the boot
            // partitions; a switch waits for it.
            #[cfg(feature = "ab")]
            Effect::SwitchSystem(to) => {
                if self.installer.is_some() {
                    self.app.systems_work_failed(self.app.state.lang.pick(INSTALL_UNFINISHED), now);
                } else {
                    skyward_sys::kmsg(&format!("switching to the {to:?} system, as the systems page asked"))?;
                    self.systems()?.send(systems::Task::Switch(to));
                }
            }
            #[cfg(feature = "ab")]
            Effect::RemoveSystem => {
                if self.installer.is_some() {
                    self.app.systems_work_failed(self.app.state.lang.pick(INSTALL_UNFINISHED), now);
                } else {
                    skyward_sys::kmsg("removing the second system, as the systems page asked")?;
                    self.systems()?.send(systems::Task::Remove);
                }
            }
            #[cfg(feature = "ab")]
            Effect::InstallSystem { size } => self.installer.as_ref().context("no installer holds a system")?.install_system(size),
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
                let job = decrypt::Job::Unlock { closed: self.closed.clone(), user, credential: code.into_bytes() };
                match Decryptor::start(job) {
                    Ok(worker) => self.decryptor = Some(worker),
                    Err(error) => {
                        self.pending_unlock = None;
                        self.app.unlock_failed(format!("{error:#}"), now);
                    }
                }
            }
            Effect::ReadDir(folder) => list(&mut self.app, folder)?,
            Effect::ReadPlace(place, folder) => list_place(&mut self.app, place, folder)?,
            Effect::Paste { op, path, into, clash } => self.paste(op, path, into, clash, now)?,
            Effect::Delete(path) => {
                ensure!(self.worker.is_none(), "work on files is under way already");
                self.worker = Some(filework::Worker::start(filework::Task::Delete { path: PathBuf::from(&path) })?);
                self.app.file_job_started(FileTask::Delete { path });
            }
            Effect::StopJob => self.worker.as_ref().context("there is no work on files to stop")?.stop(),
            #[cfg(feature = "ab")]
            Effect::Relabel => self.relabel(now)?,
            #[cfg(feature = "ab")]
            Effect::StopRelabel => self.relabeler.as_ref().context("there is no relabeling to stop")?.stop(),
            // Partitions that cannot be read are the page's to say.
            Effect::ReadFilesystems => self.app.set_filesystems(read_filesystems(self.cfg).map_err(|e| format!("{e:#}"))),
            Effect::Filesystem { name, action } => self.filesystem(&name, action, now)?,
            Effect::Backup { parts, place, compress, verify } => self.back_up(parts, Vec::new(), place, compress, verify, None, now)?,
            Effect::BackupWithImages { parts, images, place, compress, verify } => self.back_up(parts, images, place, compress, verify, None, now)?,
            Effect::BackupProtected { parts, images, place, compress, verify, password } => self.back_up(parts, images, place, compress, verify, Some(password), now)?,
            Effect::Restore { place, name, parts } => self.restore(place, &name, parts, Vec::new(), None, now)?,
            Effect::RestoreProtected { place, name, parts, password } => self.restore(place, &name, parts, Vec::new(), Some(password), now)?,
            Effect::RestoreWithImages { place, name, parts, images, password } => self.restore(place, &name, parts, images, password, now)?,
            Effect::FindBackups { storage, usb } => find_backups(&mut self.app, storage, usb, now),
            Effect::DeleteBackup { place, name } => {
                let deleted = delete_backup(place, &backups_in(place).join(&name)).map_err(|e| format!("{e:#}"));
                return Ok(self.app.backup_deleted(deleted, now));
            }
            Effect::StopBackup => self.backuper.as_ref().context("there is no backup or restore to stop")?.stop(),
            Effect::ReadUpdate => {
                #[cfg(feature = "ab")]
                // The update page can also open on a single-slot phone.
                if let Some(slot) = self.info.slot {
                    // A merge in progress reports its own status.
                    if self.merger.is_none() {
                        let standing = skyward_vab::standing(slot).unwrap_or_else(|error| {
                            let _ = skyward_sys::kmsg(&format!("read update status: {error:#}"));
                            Standing::Unknown
                        });
                        self.app.set_update(standing);
                    }
                    // An update in the other slot starts with that slot,
                    // which a system's updater may not have set yet.
                    self.app.set_boot_slots(read_slots());
                }
            }
            #[cfg(feature = "ab")]
            Effect::Merge => {
                ensure!(self.merger.is_none(), "the update is being merged already");
                let slot = self.info.slot.context("only an A/B phone merges an update")?;
                skyward_sys::kmsg("merging the update, as the update page asked")?;
                self.merger = Some(merge::Merger::start(slot, true)?);
            }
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
            #[cfg(feature = "ab")]
            Effect::CheckUpdate => self.check_update()?,
            #[cfg(feature = "ab")]
            Effect::Download(release) => self.download(release, now)?,
            #[cfg(feature = "ab")]
            Effect::StopDownload => self.downloader.as_ref().context("there is no download to stop")?.stop(),
            #[cfg(not(feature = "ab"))]
            Effect::ReadSlots | Effect::SetSlot(_) | Effect::ReadSystems | Effect::SwitchSystem(_) | Effect::RemoveSystem
            | Effect::InstallSystem { .. } | Effect::Merge | Effect::Relabel | Effect::StopRelabel
            | Effect::CheckUpdate | Effect::Download(_) | Effect::StopDownload => {
                anyhow::bail!("this feature requires an A/B build")
            }
            Effect::CheckSkyward => {
                ensure!(self.skyward_checker.is_none(), "GitHub is being asked already");
                let probe = cfg.wlan.as_ref().context("the phone's WLAN is not brought up")?.probe.clone();
                let task = updates::Task::CheckSkyward { probe, codename: cfg.device.codename.clone(), profile: skyward_install::upgrade::Profile::for_device(cfg) };
                self.skyward_checker = Some(updates::Worker::start(task, self.servers.clone())?);
            }
            // The zip goes into the recovery's own folder, which is
            // in memory, before its image goes into the recovery
            // partitions.
            Effect::UpdateSkyward(build) => {
                if self.wait_for_raphael_partition(now) {
                    return Ok(Vec::new());
                }
                ensure!(self.skyward_updater.is_none(), "Skyward is being updated already");
                ensure!(self.installer.is_none(), "an installer is running already");
                skyward_sys::kmsg(&format!("updating Skyward to {}", build.name))?;
                let path = Path::new(skyward_sys::RUN).join(&build.name);
                let task = updates::Task::UpdateSkyward { build, codename: cfg.device.codename.clone(), path, profile: skyward_install::upgrade::Profile::for_device(cfg) };
                self.skyward_updater = Some(updates::Worker::start(task, self.servers.clone())?);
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

    /// The second system's work, which only a phone that can hold a second
    /// system has.
    #[cfg(feature = "ab")]
    fn systems(&mut self) -> Result<&mut systems::Worker> {
        self.systems_worker.as_mut().context("this phone holds no second system")
    }

    fn old_userdata_mapped(&self) -> Result<bool> {
        Ok(self.cfg.device.codename == "raphael"
            && skyward_block::dm::status(skyward_crypto::data::OLD_USERDATA)?.is_some())
    }

    fn close_data(&mut self, now: u64) -> Result<()> {
        use skyward_crypto::data::{MOUNT, SDCARD};
        if self.settings_busy() || self.decryptor.is_some() || self.worker.is_some()
            || self.app.state.downloading() || self.skyward_updater.is_some()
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

    fn protect_old_userdata(&mut self, now: u64) -> Result<bool> {
        if !self.old_userdata_mapped()? {
            return Ok(false);
        }
        self.app.report(self.old_userdata_notice(), now);
        Ok(true)
    }

    fn installer_options(&self) -> (Detach, Options) {
        let mut options = install_options(&self.app, self.cfg.device.codename == "raphael");
        if let Some(wifi) = self.wlan.as_ref().and_then(wlan::Worker::interlock) {
            options.before_raphael_write = Some(std::sync::Arc::new(move || Ok(Box::new(wifi.pause()?))));
        }
        let detach = if self.cfg.raphael_retrofit {
            options.prepare_raphael_system = Some(crate::retrofit::prepare_script_system);
            options.prepare_raphael_legacy_ota = Some(crate::retrofit::prepare_legacy_ota);
            options.prepare_raphael_cust_pool = Some(crate::retrofit::prepare_cust_pool);
            Box::new(crate::retrofit::release_for_install)
        } else if self.cfg.device.codename == "raphael" && crate::standalone::enabled(self.cfg) {
            options.check_raphael_static = Some(crate::standalone::check_raphael_static_install);
            options.prepare_raphael_static = Some(crate::standalone::release_for_install);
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

    fn start_post_install_patch(&mut self, baseline: AutoPatchBaseline,
        outcome: skyward_install::Outcome, now: u64,
    ) {
        use skyward_ui::app::Install;
        self.auto_patch_outcome = Some(outcome);
        self.app.state.root.target = skyward_ui::app::RootTarget::Unchecked;
        self.app.state.root.kernelsu = Default::default();
        self.app.state.root.rollback = false;
        let baseline = baseline.lock().expect("Boot baseline lock").take();
        let start = baseline.context("pre-install Boot snapshot unavailable")
            .and_then(|hash| hash.map_err(anyhow::Error::msg))
            .and_then(|hash| self.launch_root_boot(false, Some(hash)));
        match start {
            Ok(()) => {
                self.app.state.install = Install::PatchingBoot;
                self.app.refresh();
            }
            Err(error) => {
                let message = self.root_boot_error(error, now);
                self.finish_post_install_patch(message, now);
            }
        }
    }

    fn finish_post_install_patch(&mut self, message: String, now: u64) {
        if let Some(outcome) = self.auto_patch_outcome.take() {
            self.app.state.root.post_install_message = Some(message);
            self.app.install(skyward_install::Event::Finished(outcome), now);
        }
    }

    fn root_told(&mut self, now: u64) {
        use crate::root_management::Event;
        let Some(worker) = &self.root_worker else { return };
        let events = worker.events();
        if events.is_empty() { return; }
        self.root_worker = None;
        self.root_module_write_active = false;
        self.app.state.root.busy = false;
        let mut boot_read = false;
        for event in events {
            match event {
                Event::Read(Ok(found)) => {
                    boot_read = true;
                    let open = self.app.state.data.storage_open();
                    self.app.state.root.target = found.target;
                    self.app.state.root.rollback = found.rollback && open;
                    self.app.state.root.magisk = found.magisk;
                    self.app.state.root.kernelsu = found.kernelsu;
                    if !open {
                        self.app.state.root.magisk.zygisk = Default::default();
                        self.app.state.root.kernelsu.managers.clear();
                    }
                }
                Event::Read(Err(error)) => {
                    boot_read = true;
                    self.app.state.root.target = skyward_ui::app::RootTarget::Unsupported;
                    self.app.state.root.kernelsu = Default::default();
                    let _ = skyward_sys::kmsg(&format!("Root detection: {error:#}"));
                }
                Event::Modules(result) => self.root_modules_read(result),
                Event::ModuleChanged(action, result, listed) => {
                    use skyward_ui::app::ModuleAction;
                    self.root_modules_read(listed);
                    match result {
                        Ok(()) => {
                            let l = self.app.state.lang;
                            self.app.report(match action {
                                ModuleAction::SetEnabled(true) => l.among("已启用，下次启动生效。", "已啟用，下次啟動生效。", "Enabled for the next boot."),
                                ModuleAction::SetEnabled(false) => l.among("已停用，下次启动生效。", "已停用，下次啟動生效。", "Disabled for the next boot."),
                                ModuleAction::Remove => l.among("已标记，下次启动时卸载。", "已標記，下次啟動時解除安裝。", "Marked for removal on the next boot."),
                                ModuleAction::CancelRemoval => l.among("已取消卸载。", "已取消解除安裝。", "Removal cancelled."),
                            }, now);
                        }
                        Err(error) => self.root_module_write_error(error, now),
                    }
                }
                Event::Synced(provider, Ok((version, filename))) => {
                    let lang = self.app.state.lang;
                    self.app.report(&format!("{}: Skyward/Download/{filename}", lang.among("已保存", "已儲存", "Saved")), now);
                    self.app.state.root.synced = Some((provider, version, filename));
                }
                Event::Synced(_, Err(error)) => self.root_error(error, now),
                Event::Boot { restore, result } => {
                    self.root_boot_active = false;
                    match result {
                        Ok(target) => {
                            self.root_boot_unsafe = false;
                            self.app.state.root.target = target;
                            self.app.state.root.kernelsu = Default::default();
                            self.app.state.root.rollback = !restore;
                            self.app.state.root.magisk = if restore {
                                Default::default()
                            } else {
                                skyward_ui::app::MagiskStatus {
                                    boot_ramdisk: Some(true),
                                    patch_version: Some(crate::root_management::PATCH_VERSION),
                                    zygisk: Default::default(),
                                }
                            };
                            let lang = self.app.state.lang;
                            let message = if restore {
                                lang.among("原始 Boot 已恢复并校验。", "原始 Boot 已還原並驗證。", "Original Boot restored and verified.")
                            } else {
                                lang.among("当前 Boot 已修补，原始镜像已保存。", "目前 Boot 已修補，原始映像已保存。", "Boot patched; original image saved for rollback.")
                            };
                            self.app.report(message, now);
                            self.finish_post_install_patch(message.into(), now);
                        }
                        Err((error, unsafe_boot)) => {
                            self.root_boot_unsafe |= unsafe_boot;
                            let message = self.root_boot_error(error, now);
                            self.finish_post_install_patch(message, now);
                        }
                    }
                }
                Event::BootUnchanged => {
                    self.root_boot_active = false;
                    let message = self.app.state.lang.among("Boot 未变化，已跳过自动修补。", "Boot 未變更，已略過自動修補。", "Boot did not change; automatic patch skipped.");
                    self.finish_post_install_patch(message.into(), now);
                }
            }
        }
        if boot_read && self.app.screen() == Screen::RootModules {
            let _ = self.effect(Effect::ReadRootModules, now);
        }
        if matches!(self.app.screen(), Screen::Root | Screen::RootModules | Screen::RootModule | Screen::RootProvider(_)) { self.app.refresh(); }
    }

    fn root_modules_read(&mut self, result: Result<Vec<skyward_ui::app::RootModule>>) {
        self.app.state.root.modules = match result {
            Ok(modules) if self.app.state.data.storage_open() => Some(modules),
            Ok(_) => None,
            Err(error) => {
                let _ = skyward_sys::kmsg(&format!("Root modules: {error:#}"));
                None
            }
        };
        self.app.refresh();
    }

    fn root_module_write_error(&mut self, error: anyhow::Error, now: u64) {
        let _ = skyward_sys::kmsg(&format!("Root module change: {error:#}"));
        let l = self.app.state.lang;
        self.app.report(&format!("{}: {error}", l.among("模块操作失败", "模組操作失敗", "Module action failed")), now);
    }

    fn root_boot_error(&mut self, error: anyhow::Error, now: u64) -> String {
        let _ = skyward_sys::kmsg(&format!("Root Boot operation: {error:#}"));
        let lang = self.app.state.lang;
        let message = if self.root_boot_unsafe {
            lang.among("Boot 写入和自动恢复均失败，已阻止启动系统。", "Boot 寫入和自動還原均失敗，已阻止啟動系統。", "Boot write and automatic recovery failed. System reboot blocked.")
        } else {
            lang.among("Boot 操作未完成；未保留任何未经校验的写入。", "Boot 操作未完成；未保留任何未驗證的寫入。", "Boot operation did not complete; no unverified write was kept.")
        };
        let message = if self.root_boot_unsafe { message.into() } else { format!("{message}\n{error}") };
        self.app.report(&message, now);
        message
    }

    fn start_root_boot(&mut self, restore: bool) -> Result<()> {
        use skyward_ui::app::RootProvider;
        ensure!(self.app.screen() == Screen::RootProvider(RootProvider::Magisk)
            && if restore { self.app.state.can_restore_boot() } else { self.app.state.can_patch_boot() }, "Boot action is not available");
        self.launch_root_boot(restore, None)
    }

    fn launch_root_boot(&mut self, restore: bool, before_install: Option<[u8; 32]>) -> Result<()> {
        let l = self.app.state.lang;
        ensure!(self.decryptor.is_none(), "{}", l.among("正在解锁 Data。", "正在解鎖 Data。", "Data unlock is running."));
        ensure!(self.app.state.data.storage_open(), "{}", l.among("请先解锁内部存储。", "請先解鎖內部儲存空間。", "Unlock internal storage first."));
        ensure!(!self.raphael_waiting_for_rom, "{}", l.among("当前布局还没有可用的 Android ROM。", "目前配置還沒有可用的 Android ROM。", "This layout does not have a ready Android ROM."));
        let conflict = [
            (self.fastboot, l.among("Fastboot", "Fastboot", "Fastboot")),
            (self.installer.is_some() || self.sideloading || self.pending.is_some(), l.among("刷机", "刷機", "Install")),
            (self.eraser.is_some(), l.among("清除分区", "清除分割區", "Partition wipe")),
            (self.backuper.is_some(), l.among("备份或恢复", "備份或還原", "Backup or restore")),
            (self.part_worker.is_some() || self.ab_busy(), l.among("分区或系统任务", "分割區或系統工作", "Partition or system task")),
            (self.root_worker.is_some(), l.among("Root 任务", "Root 工作", "Root task")),
            (self.skyward_updater.is_some(), l.among("Skyward 更新", "Skyward 更新", "Skyward update")),
            (self.worker.is_some(), l.among("文件操作", "檔案操作", "File operation")),
            (self.shell.is_some(), l.among("终端会话", "終端機工作階段", "Terminal session")),
            (self.aera.is_some() || self.aera_browser.is_some(), "AERA"),
            (self.leave_at.is_some() || self.layout_restart_required, l.among("等待重启", "等待重新啟動", "Pending reboot")),
        ];
        if let Some((_, name)) = conflict.into_iter().find(|(active, _)| *active) {
            anyhow::bail!("{} {name}", l.among("当前冲突：", "目前衝突：", "Conflicting operation:"));
        }
        ensure!(crate::raphael_layout::battery_ready()?, "Boot operation requires 40% battery");
        if let Some(transfer) = &mut self.transfer {
            transfer.offer(false, l).with_context(|| l.among("MTP 未释放内部存储。", "MTP 未釋放內部儲存空間。", "MTP did not release internal storage."))?;
        }
        self.boot_scanner = None;
        self.root_worker = Some(crate::root_management::boot_job(self.cfg, restore, self.servers.clone(), before_install)?);
        self.root_boot_active = true;
        self.app.state.root.busy = true;
        self.app.refresh();
        Ok(())
    }

    fn root_error(&mut self, error: anyhow::Error, now: u64) {
        let _ = skyward_sys::kmsg(&format!("Root release sync: {error:#}"));
        let lang = self.app.state.lang;
        self.app.report(lang.among("同步官方 Root 包失败。", "同步官方 Root 套件失敗。", "Could not sync the official Root package."), now);
    }

    fn boot_targets_told(&mut self, now: u64) {
        use crate::raphael_boot::Discovery;
        if self.app.screen() != Screen::BootSwitch || !self.app.state.data.storage_open() {
            self.boot_scanner = None;
            return;
        }
        let events = self.boot_scanner.as_ref().map(|scanner| scanner.events()).unwrap_or_default();
        for event in events {
            match event {
                Discovery::Listed(catalog) => self.app.set_boot_targets(catalog),
                Discovery::Done(result) => {
                    self.boot_scanner = None;
                    match result {
                        Ok(current) => self.app.set_current_boot(current),
                        Err(error) => self.boot_discovery_failed(error, now),
                    }
                }
            }
        }
    }

    fn boot_discovery_failed(&mut self, error: anyhow::Error, now: u64) {
        let _ = skyward_sys::kmsg(&format!("Boot catalog: {error:#}"));
        if self.app.state.boot_discovering {
            self.app.set_boot_targets(Default::default());
            let lang = self.app.state.lang;
            self.app.report(lang.among("无法读取启动配置。", "無法讀取啟動設定。", "Could not read boot profiles."), now);
        }
    }

    fn switch_raphael_boot(&mut self, target: String, now: u64) -> Result<()> {
        let lang = self.app.state.lang;
        ensure!(self.app.screen() == Screen::BootSwitch && crate::raphael_boot::supported(self.cfg)
            && self.app.state.data.storage_open(), "{}", lang.among("当前无法切换目标系统。", "目前無法切換目標系統。", "Boot switching is not available now."));
        ensure!(!self.settings_busy() && !self.sideloading && self.pending.is_none() && self.decryptor.is_none()
            && self.skyward_updater.is_none() && self.worker.is_none() && self.shell.is_none() && self.leave_at.is_none(),
            "{}", self.raphael_partition_notice());
        if !self.can_leave_for(Target::System, now)? {
            return Ok(());
        }
        if let Some(browser) = &mut self.aera_browser {
            browser.close();
            anyhow::bail!("{}", lang.among("请等待浏览器结束后重试。", "請等待瀏覽器結束後重試。", "Wait for the browser to close and try again."));
        }
        ensure!(crate::raphael_layout::battery_ready()?, "{}", lang.among(
            "电量必须达到 40% 才能切换系统。", "電量必須達到 40% 才能切換系統。", "At least 40% battery is required to switch systems.",
        ));
        if let Some(transfer) = self.transfer.take() {
            self.app.state.file_transfer = false;
            transfer.stop(true).context("stop file transfer before switching boot images")?;
        }
        self.done_with_request()?;
        let root = in_place(Place::Storage, skyward_ui::app::BOOT_TARGET_FOLDER);
        let profile = self.app.state.boot_catalog.profiles.iter().find(|p| p.name == target)
            .context("boot profile no longer listed")?.clone();
        self.boot_scanner = None;
        let worker = partwork::Worker::start(partwork::Task::BootSwitch { current: Box::new(self.cfg.clone()), root, target: profile })?;
        self.app.part_work_started(PartKind::BootSwitch(target), false);
        self.part_worker = Some(worker);
        self.layout_restart_required = true;
        Ok(())
    }

    fn switch_raphael_layout(&mut self, dynamic: bool, resize: Option<[Option<bool>; 2]>) -> Result<()> {
        let lang = self.app.state.lang;
        ensure!(self.cfg.raphael_dual_layout && (resize.is_some() || self.cfg.raphael_retrofit != dynamic), "{}", lang.among(
            "请选择不同的目标分区类型。", "請選擇不同的目標分割區類型。", "Choose a different target partition layout.",
        ));
        ensure!(self.installer.is_none() && self.pending.is_none() && self.backuper.is_none() && self.eraser.is_none()
            && self.part_worker.is_none() && self.decryptor.is_none() && self.skyward_updater.is_none()
            && self.worker.is_none() && self.shell.is_none() && !self.ab_busy()
            && !self.fastboot && !self.sideloading, "{}", lang.among(
                "请等待恢复模式中的操作完成后再切换分区类型。", "請等待復原模式中的操作完成後再切換分割區類型。",
                "Wait for current recovery operations to finish before switching layouts.",
            ));
        ensure!(!self.wlan.as_ref().is_some_and(wlan::Worker::uses_partitions), "{}", lang.among(
            "请关闭 WLAN，并等待它完全停止后再切换分区类型。", "請關閉 WLAN，並等待它完全停止後再切換分割區類型。",
            "Turn off WLAN and wait for it to stop before switching layouts.",
        ));
        ensure!(crate::raphael_layout::battery_ready()?, "{}", lang.among(
            "电量必须达到 40% 才能切换分区类型。", "電量必須達到 40% 才能切換分割區類型。",
            "At least 40% battery is required to switch partition layouts.",
        ));
        if let Some(transfer) = self.transfer.take() {
            self.app.state.file_transfer = false;
            transfer.stop(true).context("stop file transfer before formatting Data")?;
        }
        self.done_with_request()?;
        let wifi = self.wlan.as_ref().and_then(wlan::Worker::interlock);
        let worker = partwork::Worker::start(partwork::Task::SwitchLayout { current: Box::new(self.cfg.clone()), dynamic, resize, wifi })?;
        self.app.part_work_started(PartKind::SwitchLayout, false);
        self.part_worker = Some(worker);
        self.layout_restart_required = true;
        Ok(())
    }

    /// Keep partition operations exclusive on retrofit, including the time a
    /// flashable ZIP holds its source open or a self-update is downloading.
    fn raphael_rom_mounts(&self) -> bool {
        self.cfg.raphael_retrofit || (self.cfg.device.codename == "raphael" && crate::standalone::enabled(self.cfg))
    }

    fn can_leave_for(&mut self, target: Target, now: u64) -> Result<bool> {
        if self.root_module_write_active {
            let l = self.app.state.lang;
            self.app.report(l.among("模块操作尚未完成。", "模組操作尚未完成。", "Module changes are still being saved."), now);
            return Ok(false);
        }
        if self.root_boot_active || (target == Target::System && self.root_boot_unsafe) {
            self.app.report(self.app.state.lang.among("当前不能启动系统：Boot 尚未通过校验。", "目前不能啟動系統：Boot 尚未通過驗證。", "Cannot boot the system: Boot has not been verified."), now);
            return Ok(false);
        }
        if crate::standalone::rom_allows_power(self.raphael_waiting_for_rom, power_target(target)) {
            return Ok(true);
        }
        skyward_sys::kmsg("system reboot stopped: Raphael is waiting for a matching ROM")?;
        self.app.report(self.app.state.lang.among(
            "请先安装与当前分区布局匹配的完整 ROM，再重启到系统。",
            "請先安裝與目前分割區配置相符的完整 ROM，再重新啟動至系統。",
            "Install a full ROM matching the current partition layout before rebooting to system.",
        ), now);
        Ok(false)
    }

    fn raphael_partition_busy(&self) -> bool {
        self.raphael_rom_mounts() && (self.installer.is_some() || self.backuper.is_some()
            || self.eraser.is_some() || self.part_worker.is_some() || self.root_worker.is_some() || self.skyward_updater.is_some())
    }

    fn wait_for_raphael_partition(&mut self, now: u64) -> bool {
        if !self.raphael_partition_busy() {
            return false;
        }
        self.app.report(self.raphael_partition_notice(), now);
        true
    }

    fn raphael_partition_notice(&self) -> &'static str {
        self.app.state.lang.among(
            "请等待当前分区操作结束。",
            "請等待目前的分割區操作結束。",
            "Wait for the current partition operation to finish.",
        )
    }

    /// Whether an install may start: none runs, and file transfer has let
    /// internal storage go, which the page is told otherwise.
    fn may_install(&mut self, now: u64) -> Result<bool> {
        ensure!(self.installer.is_none(), "an installer is running already");
        if self.backuper.is_some() {
            self.app.install(skyward_install::Event::Finished(skyward_install::Outcome::Failed(
                skyward_install::Failure::Error(self.app.state.lang.among(
                    "请等待备份或恢复结束。",
                    "請等待備份或還原結束。",
                    "Wait until the backup or restore finishes.",
                ).into()),
            )), now);
            return Ok(false);
        }
        if self.raphael_partition_busy() {
            let reason = self.raphael_partition_notice();
            self.app.install(skyward_install::Event::Finished(skyward_install::Outcome::Failed(
                skyward_install::Failure::Error(reason.into()),
            )), now);
            return Ok(false);
        }
        if self.raphael_rom_mounts() && self.wlan.as_ref().is_some_and(wlan::Worker::uses_partitions) {
            let reason = self.app.state.lang.among(
                "请关闭 Wi-Fi，等无线服务停止后再安装。",
                "請關閉 Wi-Fi，等無線服務停止後再安裝。",
                "Turn off Wi-Fi and wait for it to stop before installing.",
            );
            let outcome = skyward_install::Outcome::Failed(skyward_install::Failure::Error(reason.into()));
            self.app.install(skyward_install::Event::Finished(outcome), now);
            return Ok(false);
        }
        if self.decryptor.is_some() {
            self.app.report(self.app.state.lang.pick(DATA_OPENING), now);
            return Ok(false);
        }
        if self.old_userdata_mapped()? {
            let reason = self.old_userdata_notice().to_owned();
            let outcome = skyward_install::Outcome::Failed(skyward_install::Failure::Unreadable(reason));
            self.app.install(skyward_install::Event::Finished(outcome), now);
            return Ok(false);
        }
        withhold(&mut self.transfer, &mut self.app, now)
    }

    /// Erase all user data, as the page the system's request showed asks.
    fn reset_asked(&mut self, now: u64) -> Result<()> {
        if self.wait_for_raphael_partition(now) {
            return Ok(());
        }
        ensure!(self.eraser.is_none(), "erasing is under way already");
        if self.protect_old_userdata(now)? || !withhold(&mut self.transfer, &mut self.app, now)? {
            return Ok(());
        }
        let interlock = self.wlan.as_ref().and_then(wlan::Worker::interlock);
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
        if self.wait_for_raphael_partition(now) {
            return Ok(());
        }
        ensure!(self.eraser.is_none(), "erasing is under way already");
        if self.decryptor.is_some() {
            self.app.report(self.app.state.lang.pick(DATA_OPENING), now);
            return Ok(());
        }
        if self.protect_old_userdata(now)? || !withhold(&mut self.transfer, &mut self.app, now)? {
            return Ok(());
        }
        self.erase_leaves = false;
        if chosen.contains(&Wipe::All) {
            let interlock = self.wlan.as_ref().and_then(wlan::Worker::interlock);
            let plan = wipe::reset_plan(None, reset_layout(self.cfg), cache_on_reset);
            self.eraser = Some(start_reset(&mut self.app, plan, false, false, interlock)?);
        } else if chosen.iter().any(|&w| w != Wipe::Cache) && self.app.state.data == Data::Erased {
            self.app.erase_started(false, false, Vec::new());
            self.app.erase_ended(Err(EraseStop::Erased), now);
        } else {
            let steps = chosen.into_iter().map(step).collect();
            let interlock = self.wlan.as_ref().and_then(wlan::Worker::interlock);
            self.eraser = Some(parts_wipe(&mut self.app, steps, &self.cfg.wipe.logs, false, None, interlock)?);
        }
        Ok(())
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
                    self.app.file_clash(op, path, into, names);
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
    #[cfg(feature = "ab")]
    fn relabel(&mut self, now: u64) -> Result<()> {
        ensure!(self.relabeler.is_none(), "relabeling is under way already");
        let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
        match relabel::rule_files(slot) {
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
        if self.wait_for_raphael_partition(now) {
            return Ok(());
        }
        ensure!(self.eraser.is_none() && self.part_worker.is_none() && self.backuper.is_none() && self.installer.is_none(),
            "work on partitions is under way already");
        if self.decryptor.is_some() {
            self.app.report(self.app.state.lang.pick(DATA_OPENING), now);
            return Ok(());
        }
        if self.protect_old_userdata(now)? || (name == DATA_PARTITION && !withhold(&mut self.transfer, &mut self.app, now)?) {
            return Ok(());
        }
        let extra = self.cfg.raphael_image() && !matches!(name, DATA_PARTITION | "metadata" | "cache");
        if self.cfg.raphael_image() && name == "metadata" {
            ensure!(mount::visible(Path::new("/data"))?.is_none() && !mount::is_mount_point(Path::new("/metadata"))?,
                "unmount Data and metadata before repairing or formatting metadata");
            crate::raphael_unmount::prepare_data()?;
        }
        if extra {
            let part = partwork::Part::RaphaelFormat { name: name.into(), dynamic: self.cfg.raphael_retrofit };
            let (kind, task) = match action {
                FsAction::Repair if crate::raphael_parts::extra_filesystem(name) =>
                    (PartKind::Repair, partwork::Task::Repair(part)),
                FsAction::Repair => anyhow::bail!("{name} cannot be repaired here"),
                FsAction::Remake(filesystem) => {
                    ensure!(crate::raphael_parts::formats(self.cfg.raphael_retrofit).contains(&filesystem.as_str())
                        && crate::raphael_parts::format_allowed(self.cfg.raphael_retrofit, name)?, "{name} cannot be formatted here");
                    (PartKind::Remake(filesystem.clone()), partwork::Task::Remake(part, filesystem))
                }
            };
            self.app.part_work_started(kind, false);
            self.part_worker = Some(partwork::Worker::start(task)?);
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
        let (kind, task) = match action {
            FsAction::Remake(filesystem) if name == DATA_PARTITION => {
                self.erase_leaves = false;
                let interlock = self.wlan.as_ref().and_then(wlan::Worker::interlock);
                self.eraser = Some(factory_reset(
                    &mut self.app, &self.cfg, false, false, Some(filesystem), interlock,
                )?);
                return Ok(());
            }
            FsAction::Repair => (PartKind::Repair, partwork::Task::Repair(part)),
            FsAction::Remake(filesystem) => (PartKind::Remake(filesystem.clone()), partwork::Task::Remake(part, filesystem)),
        };
        skyward_sys::kmsg(&format!("{kind:?} the filesystem of {name}, as the filesystem page asked"))?;
        self.app.part_work_started(kind, false);
        self.part_worker = Some(partwork::Worker::start(task)?);
        Ok(())
    }

    /// Back the parts chosen up into `place`. An install still stopping may
    /// yet write; a backup waits for it.
    fn back_up(&mut self, parts: [bool; 5], images: Vec<String>, place: Place, compress: bool, verify: bool,
        password: Option<skyward_ui::app::BackupPassword>, now: u64) -> Result<()> {
        if self.wait_for_raphael_partition(now) {
            return Ok(());
        }
        ensure!(self.backuper.is_none(), "a backup or restore is under way already");
        if self.installer.is_some() || self.part_worker.is_some() || self.eraser.is_some() {
            self.app.report(self.app.state.lang.pick(INSTALL_UNFINISHED), now);
            return Ok(());
        }
        let into = backups_in(place);
        let there = into.ancestors().find(|p| p.exists()).context("the root is always there")?;
        let ownership = match ownership(there) {
            Ok(ownership) => ownership,
            Err(e) => {
                self.app.report(&format!("{e:#}"), now);
                return Ok(());
            }
        };
        let made = unix_now()?;
        let layout = backup::Layout::for_device(self.cfg);
        let task = backup::BackupTask {
            parts,
            images,
            layout,
            stamp: skyward_ui::fmt::stamp(made, self.app.state.zone()),
            into,
            ownership,
            compress,
            verify,
            password,
            remount: (place == Place::UsbDrive).then(|| PathBuf::from(USB_DRIVE)),
            made,
            device: self.cfg.device.codename.clone(),
            system: self.info.os_version.clone(),
            android: self.info.android.clone(),
            efs: self.cfg.backup.efs.clone(),
            skipped: self.cfg.backup.data_skipped.clone(),
        };
        self.backuper = Some(backup::Worker::start(backup::Task::Backup(task))?);
        self.app.backup_started(false, place, verify);
        Ok(())
    }

    /// Restore the parts chosen of the backup `name` in `place`. An install
    /// still stopping may yet write; a restore waits for it.
    fn restore(&mut self, place: Place, name: &str, parts: [bool; 5], images: Vec<String>,
        password: Option<skyward_ui::app::BackupPassword>, now: u64) -> Result<()> {
        if self.wait_for_raphael_partition(now) {
            return Ok(());
        }
        ensure!(self.backuper.is_none(), "a backup or restore is under way already");
        if self.installer.is_some() || self.part_worker.is_some() || self.eraser.is_some() {
            self.app.report(self.app.state.lang.pick(INSTALL_UNFINISHED), now);
            return Ok(());
        }
        let layout = backup::Layout::for_device(self.cfg);
        let old_data_overlap = parts[1] || parts[2] || parts[3]
            || images.iter().any(|name| skyward_backup::raphael_image_needs_rom(name));
        if layout.only_a() && old_data_overlap && self.old_userdata_mapped()? {
            self.app.report(self.app.state.lang.among(
                "旧 data 与 system 共用空间。请先备份到 USB OTG，再初始化新 userdata 后恢复。",
                "舊 data 與 system 共用空間。請先備份到 USB OTG，再初始化新 userdata 後還原。",
                "Old userdata overlaps system. Back up to USB OTG and initialize the new userdata before restoring.",
            ), now);
            return Ok(());
        }
        // The restore worker pauses WLAN only when the selected targets need it.
        if !withhold(&mut self.transfer, &mut self.app, now)? {
            return Ok(());
        }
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
            efs: self.cfg.backup.efs.clone(),
            android: self.info.android.clone(),
            skipped: self.cfg.backup.data_skipped.clone(),
            detach,
            wifi: self.wlan.as_ref().and_then(wlan::Worker::interlock),
        };
        self.backuper = Some(backup::Worker::start(backup::Task::Restore(task))?);
        self.app.backup_started(true, place, true);
        Ok(())
    }

    /// Ask the update server for the newest system. What the installed
    /// system is called is the page's to report when it cannot be read.
    #[cfg(feature = "ab")]
    fn check_update(&mut self) -> Result<()> {
        ensure!(self.checker.is_none(), "the update server is being asked already");
        let server = self.cfg.update.as_ref().context("the phone's update server is not known")?.server.clone();
        let probe = self.cfg.wlan.as_ref().context("the phone's WLAN is not brought up")?.probe.clone();
        match installed(self.cfg, &self.info) {
            Ok(installed) => {
                self.checker = Some(updates::Worker::start(updates::Task::Check { server, probe, installed }, self.servers.clone())?)
            }
            Err(e) => self.app.update_checked(Err(Unanswered::Failed(format!("{e:#}"))), Have::Nothing),
        }
        Ok(())
    }

    /// Download `release`'s full package into internal storage.
    #[cfg(feature = "ab")]
    fn download(&mut self, release: Release, now: u64) -> Result<()> {
        ensure!(self.downloader.is_none(), "the full package is being downloaded already");
        let server = self.cfg.update.as_ref().context("the phone's update server is not known")?.server.clone();
        let path = downloaded(&release);
        match installed(self.cfg, &self.info) {
            Ok(installed) => {
                let task = updates::Task::Download { server, installed, release, path };
                self.downloader = Some(updates::Worker::start(task, self.servers.clone())?);
            }
            Err(e) => {
                let have = have(&self.app, &release);
                self.app.download_ended(DownloadEnd::Failed(Failure::Other(format!("{e:#}"))), have, now);
            }
        }
        Ok(())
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
            self.startup_until = Some(Self::present_startup(self.cfg, &mut self.surface, &mut self.backlight, &mut self.screen, &self.fonts)?);
            self.boot_frames = 20;
        } else {
            skyward_sys::usb::switch(skyward_sys::usb::resting(), USB_TIMEOUT)?;
        }
        #[cfg(feature = "ab")]
        if self.cfg.device.ab {
            let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
            crate::prepare(self.cfg, slot)?;
        }
        if !self.cfg.device.ab && let Err(e) = crate::prepare_unslotted(self.cfg, false) {
            skyward_sys::kmsg(&format!("unslotted ROM mounts and services not prepared: {e:#}"))?;
        }
        self.prewarm_recovery(true);
        self.read_at = Instant::now();
        read_details(self.cfg, &mut self.info, &mut self.unread.details)?;
        self.fastboot = false;
        self.app.enter_recovery();
        self.finish_startup()?;
        #[cfg(feature = "ab")]
        if let Some(w) = self.systems_worker.as_mut() {
            w.send(systems::Task::Resume);
        }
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
