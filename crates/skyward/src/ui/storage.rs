//! Storage, filesystem, backup, log, and screenshot helpers for the Recovery UI.

use crate::backup;
use crate::partwork;
use anyhow::{Context, Result};
use skyward_block::{fstab, mount, probe};
use skyward_config::{DeviceConfig, Service};
use skyward_crypto::data::SDCARD;
use skyward_files::Ownership;
use skyward_sys::bcb::REFORMATS;
use skyward_ui::app::{
    App, BackupEnd, BackupEntry, BackupRefusal, ClashChoice, FileKind, FileRow, FsRow, Held, Place,
    Shot, DATA_PARTITION, USB_DRIVE,
};
use skyward_ui::fmt::TimeZone;
use skyward_ui::{Canvas, Lang};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Where logs saved to the temporary folder go, in the recovery service's
/// own folder, and where in internal storage the others do.
pub(super) const TMP_LOGS: &str = "/skyward/run/logs";
pub(super) const STORAGE_LOGS: &str = "Skyward/logs";

/// The folder of internal storage the system saves its own screenshots in,
/// which the gallery shows as its screenshots, and where in the recovery
/// service's own folder a screenshot waits for internal storage to open.
pub(super) const SCREENSHOTS: &str = "DCIM/Screenshots";
pub(super) const HELD_SCREENSHOTS: &str = "/skyward/run/screenshots";

/// Now, in Unix seconds.
pub(super) fn unix_now() -> Result<i64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH).context("the clock is before 1970")?.as_secs() as i64)
}

/// Now, in Unix milliseconds.
pub(super) fn unix_ms_now() -> Result<i64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH).context("the clock is before 1970")?.as_millis() as i64)
}

/// Read a folder for the file manager, as it is now.
pub(super) fn list(app: &mut App, folder: String) -> Result<()> {
    let files = read_folder(Path::new(&folder)).map_err(|e| format!("{e:#}"));
    app.set_files(folder, files, unix_now()?);
    Ok(())
}

/// Read a folder of `place` to choose a file to install in, as it is now;
/// `folder` is its path from the place's top.
pub(super) fn list_place(app: &mut App, place: Place, folder: String) -> Result<()> {
    let files = read_folder(&in_place(place, &folder)).map(|mut rows| {
        rows.sort_by_key(|r| (!matches!(r.kind, FileKind::Folder { .. } | FileKind::Link { folder: true, .. }), r.name.to_lowercase()));
        rows
    }).map_err(|e| format!("{e:#}"));
    app.set_place(place, folder, files, unix_now()?);
    Ok(())
}

/// Where `path`, from the top of `place`, is: internal storage is the
/// owner's shared storage, where the data partition shows it.
pub(super) fn in_place(place: Place, path: &str) -> PathBuf {
    let top = match place {
        Place::Storage => Path::new(SDCARD),
        Place::UsbDrive => Path::new(USB_DRIVE),
    };
    if path.is_empty() {
        top.to_path_buf()
    } else {
        top.join(path)
    }
}

/// Save the logs chosen into a folder of their own in `into`, named by when
/// they were saved in the zone the settings chose.
pub(super) fn export_logs(recovery: bool, kernel: bool, into: &Path, zone: &TimeZone) -> Result<PathBuf> {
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
            let path = skyward_install::SCRIPT_LOG;
            match fs::read(path) {
                Ok(log) => save("install-script.log", &log)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("read {path}")),
            }
            if let Some(log) = system_init_log() {
                save("system-init.log", &log)?;
            }
        }
        if kernel {
            save("kernel.log", skyward_sys::kernel_log()?.as_bytes())?;
            match previous_kernel_logs(&save) {
                Ok(0) => save("previous-boot-status.txt", b"No previous kernel logs found.\n")?,
                Ok(_) => {}
                Err(error) => save("previous-boot-status.txt", format!("{error:#}\n").as_bytes())?,
            }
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

/// What the first program of a secondary system logged on its last start,
/// kept on the cache partition, mounted read-only for the moment if needed.
fn system_init_log() -> Option<Vec<u8>> {
    let path = Path::new("/cache/skyward/system-init.log");
    if let Ok(bytes) = fs::read(path) {
        return Some(bytes);
    }
    let cache = Path::new("/cache");
    let mounted = mount::is_mount_point(cache).ok()?;
    if !mounted {
        let device = Path::new(skyward_block::BY_NAME).join("cache");
        fs::create_dir_all(cache).ok()?;
        mount::mount_ro(&device, cache).ok()?;
    }
    let bytes = fs::read(path).ok();
    if !mounted {
        let _ = mount::umount(cache);
    }
    bytes
}

fn previous_kernel_logs(save: &impl Fn(&str, &[u8]) -> Result<()>) -> Result<usize> {
    let pstore = Path::new("/sys/fs/pstore");
    let mut saved = 0;
    let read_log = |path: &Path, name: &str| -> Result<bool> {
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error).with_context(|| format!("open {}", path.display())),
        };
        let mut contents = Vec::new();
        file.take(8 << 20).read_to_end(&mut contents).with_context(|| format!("read {}", path.display()))?;
        save(name, &contents)?;
        Ok(true)
    };
    saved += usize::from(read_log(Path::new("/proc/last_kmsg"), "last_kmsg.log")?);
    if !pstore.is_dir() {
        return Ok(saved);
    }
    let mounted_here = match mount::visible(pstore)? {
        Some(at) if at.filesystem == "pstore" => false,
        Some(at) => anyhow::bail!("unexpected {} mount at {}", at.filesystem, pstore.display()),
        None => {
            mount::mount(Path::new("pstore"), pstore, "pstore", &[
                "ro".into(), "nosuid".into(), "nodev".into(), "noexec".into(),
            ])?;
            true
        }
    };
    let result = (|| -> Result<usize> {
        for entry in fs::read_dir(pstore).context("list previous kernel logs")? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if (name.starts_with("dmesg-") || name.starts_with("console-")) && entry.file_type()?.is_file() {
                saved += usize::from(read_log(&entry.path(), &format!("pstore-{name}.log"))?);
            }
        }
        Ok(saved)
    })();
    if mounted_here {
        let cleanup = mount::umount(pstore);
        result.and_then(|saved| cleanup.map(|()| saved))
    } else {
        result
    }
}

/// Save `frame`, what the panel shows, as a picture named for when it was
/// taken: into the gallery's screenshots where internal storage is open, as
/// `storage` says, and otherwise into the recovery's own memory until it
/// opens.
pub(super) fn save_screenshot(frame: &Canvas, storage: bool, zone: &TimeZone) -> Result<Shot> {
    let (folder, shot) = match storage {
        true => (Path::new(SDCARD).join(SCREENSHOTS), Shot::Album),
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
/// gallery's, now that it is open.
pub(super) fn keep_held_screenshots() -> Result<()> {
    let held = Path::new(HELD_SCREENSHOTS);
    let shots = match fs::read_dir(held) {
        Ok(entries) => entries.map(|e| e.map(|e| e.path())).collect::<std::io::Result<Vec<_>>>().with_context(|| format!("read {}", held.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("read {}", held.display())),
    };
    if shots.is_empty() {
        return Ok(());
    }
    let album = Path::new(SDCARD).join(SCREENSHOTS);
    let there = album.ancestors().find(|p| p.exists()).context("the root is always there")?;
    let ownership = ownership(there)?;
    skyward_files::make_folders(&album, ownership)?;
    let stop = std::sync::atomic::AtomicBool::new(false);
    skyward_files::move_into(&shots, &album, skyward_files::Clash::KeepBoth, ownership, &stop, &mut |_| {})?;
    skyward_sys::kmsg(&format!("{} screenshots held in {} moved into {}", shots.len(), held.display(), album.display()))
}

pub(super) fn prepare_storage_folders() -> Result<()> {
    let sdcard = Path::new(SDCARD);
    if !mount::visible(sdcard)?.is_some_and(|volume| !volume.read_only) {
        return Ok(());
    }
    for folder in [Path::new(STORAGE_LOGS), Path::new(skyward_backup::FOLDER), Path::new(SCREENSHOTS),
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
pub(super) fn backups_in(place: Place) -> PathBuf {
    in_place(place, skyward_backup::FOLDER)
}

/// The backups in `place`: each folder in its backups folder, with what its
/// manifest records or why that cannot be read.
pub(super) fn backups_at(place: Place) -> Result<Vec<BackupEntry>> {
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
        raphael_layout: match m.slot.as_str() {
            skyward_backup::RAPHAEL_STANDARD_SLOT => Some(false),
            skyward_backup::RAPHAEL_RETROFIT_SLOT => Some(true),
            _ => None,
        },
    }
}

/// Look for backups in the places asked, the restore page showing what is
/// found and saying why a place could not be looked in.
pub(super) fn find_backups(app: &mut App, storage: bool, usb: bool, now: u64) {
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
pub(super) fn delete_backup(place: Place, folder: &Path) -> Result<()> {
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
pub(super) fn backup_end(end: backup::End) -> BackupEnd {
    match end {
        backup::End::Saved(folder) => {
            BackupEnd::Saved(folder.file_name().expect("a backup's folder has a name").to_string_lossy().into_owned())
        }
        backup::End::Restored { unmade } => BackupEnd::Restored { unmade: unmade.iter().map(|p| p.display().to_string()).collect() },
        backup::End::Stopped => BackupEnd::Stopped,
        backup::End::Refused(refusal) => BackupEnd::Refused(match refusal {
            backup::Refusal::Room { needed, free } => BackupRefusal::Room { needed, free },
            backup::Refusal::UnlockBackup => BackupRefusal::UnlockBackup,
            backup::Refusal::OtherPhone(device) => BackupRefusal::OtherPhone(device),
            backup::Refusal::OlderAndroid { was, now } => BackupRefusal::OlderAndroid { was, now },
        }),
        backup::End::Failed(why) => BackupEnd::Failed(why),
    }
}

/// What a choice on the clash page asks of the work on files.
pub(super) fn clash_rule(choice: ClashChoice) -> skyward_files::Clash {
    match choice {
        ClashChoice::Replace => skyward_files::Clash::Replace,
        ClashChoice::Merge => skyward_files::Clash::Merge,
        ClashChoice::Skip => skyward_files::Clash::Skip,
        ClashChoice::KeepBoth => skyward_files::Clash::KeepBoth,
    }
}

/// What a copy or move into the folder `into` gives the entries it makes.
pub(super) fn ownership(into: &Path) -> Result<Ownership> {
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

/// What the file manager lists for a folder.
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
    Ok(rows)
}

/// The partitions the filesystem page lists, in this order, where the
/// phone's table has them.
pub(super) fn read_filesystems(cfg: &DeviceConfig) -> Result<Vec<FsRow>> {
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
            (DATA_PARTITION, held) if cfg.raphael_image() => {
                let layout = if cfg.raphael_retrofit { crate::wipe::ResetLayout::RaphaelDynamic }
                    else { crate::wipe::ResetLayout::RaphaelStandard };
                crate::wipe::raphael_data_formats(layout, &entries)?.into_iter()
                    .filter(|filesystem| held.as_ref() != Some(filesystem)).collect()
            }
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

/// The filesystem page's partition `name` for its work.
pub(super) fn fs_part(cfg: &DeviceConfig, name: &str) -> Result<partwork::Part> {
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

/// The slot's logical partitions and how each shows now, for the mount page.
pub(super) fn read_mounts(cfg: &DeviceConfig, _services: &[Service], lang: Lang) -> Result<Vec<skyward_ui::app::MountRow>> {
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
    anyhow::bail!("no Raphael mount handler");
}

pub(super) fn change_mount(cfg: &DeviceConfig, name: &str, mounting: bool) -> Result<()> {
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
    anyhow::bail!("no Raphael mount handler");
}
