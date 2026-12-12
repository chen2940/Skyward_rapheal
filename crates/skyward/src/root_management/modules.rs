use anyhow::{Context, Result, ensure};
use skyward_ui::app::{ModuleAction, RootModule};
use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const PROP_LIMIT: u64 = 16 << 10;
const DIR: i32 = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 96 && !id.starts_with('.')
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn open_at(dir: &File, name: &str, flags: i32) -> io::Result<File> {
    let name = CString::new(name)?;
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC, 0o600) };
    if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(unsafe { File::from_raw_fd(fd) }) }
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn marker(dir: &File, name: &str) -> Result<bool> {
    let Some(file) = optional(open_at(dir, name, libc::O_PATH | libc::O_NOFOLLOW))? else { return Ok(false) };
    ensure!(file.metadata()?.is_file(), "{name}: module marker is not a regular file");
    Ok(true)
}

#[derive(Default)]
struct ModuleProperties {
    title: String,
    version: String,
    author: String,
    description: String,
}

fn properties(dir: &File) -> Result<ModuleProperties> {
    let path = open_at(dir, "module.prop", libc::O_PATH | libc::O_NOFOLLOW)?;
    ensure!(path.metadata()?.is_file(), "module.prop is not a regular file");
    let file = File::open(format!("/proc/self/fd/{}", path.as_raw_fd()))?;
    let mut bytes = Vec::new();
    file.take(PROP_LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= PROP_LIMIT, "module.prop exceeds the size limit");
    let text = String::from_utf8_lossy(&bytes);
    let mut props = ModuleProperties::default();
    let mut version_code = String::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        if let Some((key, value)) = line.split_once('=') {
            let field = match key.trim() {
                "name" => &mut props.title,
                "version" => &mut props.version,
                "versionCode" => &mut version_code,
                "author" => &mut props.author,
                "description" => &mut props.description,
                _ => continue,
            };
            *field = value.trim().chars().map(|ch| if ch.is_control() { ' ' } else { ch }).collect();
        }
    }
    if props.version.is_empty() { props.version = version_code; }
    Ok(props)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn reads_latest_active_properties_and_falls_back_to_id() -> Result<()> {
        let data = tempfile::tempdir()?;
        let active = data.path().join("adb/modules/sample");
        let malformed = data.path().join("adb/modules/oversized");
        let staged = data.path().join("adb/modules_update/sample");
        for dir in [&active, &staged, &malformed] { fs::create_dir_all(dir)?; }
        fs::write(active.join("module.prop"),
            "\u{feff}id=other\r\nname=状态模块\r\nversion = v2.1\r\nversionCode=21\r\nauthor=开发者\r\ndescription=状态=运行中\r\n")?;
        fs::write(staged.join("module.prop"),
            "name=Pending\nversion=v3\nauthor=Other\ndescription=Not the current description\n")?;
        fs::write(malformed.join("module.prop"), vec![b'x'; PROP_LIMIT as usize + 1])?;
        let store = Store::open(data.path())?;
        let result = store.list()?;
        assert_eq!(result[0].title, "oversized");
        assert!(result[0].description.is_empty());
        assert!(result[0].version.is_empty() && result[0].author.is_empty());
        assert_eq!((&*result[1].id, &*result[1].title, &*result[1].description), ("sample", "状态模块", "状态=运行中"));
        assert_eq!((&*result[1].version, &*result[1].author), ("v2.1", "开发者"));
        fs::write(active.join("module.prop"), "name=状态模块\nversion= \t\nversionCode=22\ndescription=状态=暂停\n")?;
        let refreshed = store.list()?;
        assert_eq!((&*refreshed[1].version, &*refreshed[1].author, &*refreshed[1].description), ("22", "", "状态=暂停"));
        fs::write(active.join("module.prop"), "name=状态模块\n")?;
        let refreshed = store.list()?;
        assert!(refreshed[1].version.is_empty() && refreshed[1].author.is_empty());
        Ok(())
    }

    #[test]
    fn toggles_and_schedules_removal_for_installed_and_staged_copies() -> Result<()> {
        let data = tempfile::tempdir()?;
        let active = data.path().join("adb/modules/sample");
        let staged = data.path().join("adb/modules_update/sample");
        let staged_only = data.path().join("adb/modules_update/new");
        for dir in [&active, &staged, &staged_only] { fs::create_dir_all(dir)?; }
        fs::write(active.join("uninstall.sh"), "exit 1\n")?;
        let store = Store::open(data.path())?;
        store.change("sample", ModuleAction::SetEnabled(false))?;
        store.change("sample", ModuleAction::SetEnabled(false))?;
        assert!(active.join("disable").is_file() && staged.join("disable").is_file());
        assert!(store.list()?[1].disabled);
        store.change("sample", ModuleAction::Remove)?;
        assert!(active.join("remove").is_file() && staged.join("remove").is_file());
        assert!(active.join("uninstall.sh").is_file());
        assert!(store.list()?[1].pending_removal);
        assert!(store.change("sample", ModuleAction::SetEnabled(true)).is_err());
        store.change("sample", ModuleAction::CancelRemoval)?;
        assert!(!active.join("remove").exists() && !staged.join("remove").exists());
        assert!(store.list()?[1].disabled);
        store.change("sample", ModuleAction::SetEnabled(true))?;
        assert!(!active.join("disable").exists() && !staged.join("disable").exists());
        store.change("new", ModuleAction::Remove)?;
        assert!(staged_only.join("remove").is_file());
        assert!(store.list()?[0].staged);
        Ok(())
    }

    #[test]
    fn rejects_traversal_and_links_without_modifying_other_copies() -> Result<()> {
        let data = tempfile::tempdir()?;
        let active = data.path().join("adb/modules/sample");
        let staged = data.path().join("adb/modules_update/sample");
        let outside = data.path().join("outside");
        for dir in [&active, &staged, &outside] { fs::create_dir_all(dir)?; }
        fs::write(outside.join("module.prop"), "name=Private\n")?;
        symlink(&outside, active.with_file_name("alias"))?;
        symlink(outside.join("module.prop"), active.join("module.prop"))?;
        symlink(outside.join("disable"), staged.join("disable"))?;
        let store = Store::open(data.path())?;
        let list = store.list()?;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "sample");
        assert!(list[0].invalid_markers);
        for id in ["../outside", "/outside", "alias", "sample"] {
            assert!(store.change(id, ModuleAction::SetEnabled(false)).is_err());
        }
        assert!(!active.join("disable").exists() && !outside.join("disable").exists());
        let fake = tempfile::tempdir()?;
        symlink(data.path().join("adb"), fake.path().join("adb"))?;
        assert!(Store::open(fake.path()).is_err());
        Ok(())
    }
}

pub(super) struct Store {
    active: Option<File>,
    staged: Option<File>,
}

impl Store {
    pub(super) fn open(data: &Path) -> Result<Self> {
        let data = OpenOptions::new().read(true).custom_flags(DIR).open(data)?;
        let adb = optional(open_at(&data, "adb", DIR))?;
        let child = |name| -> Result<Option<File>> {
            Ok(match &adb { Some(adb) => optional(open_at(adb, name, DIR))?, None => None })
        };
        Ok(Self { active: child("modules")?, staged: child("modules_update")? })
    }

    fn copies(&self, id: &str) -> Result<[Option<File>; 2]> {
        ensure!(valid_id(id), "invalid module ID");
        let child = |root: &Option<File>| -> Result<Option<File>> {
            Ok(match root { Some(root) => optional(open_at(root, id, DIR))?, None => None })
        };
        Ok([child(&self.active)?, child(&self.staged)?])
    }

    pub(super) fn list(&self) -> Result<Vec<RootModule>> {
        let mut ids = BTreeSet::new();
        for root in [&self.active, &self.staged].into_iter().flatten() {
            // Enumerate the pinned directory, not a newly resolved module path.
            for entry in fs::read_dir(format!("/proc/self/fd/{}", root.as_raw_fd()))? {
                let entry = entry?;
                if entry.file_type()?.is_dir() && let Ok(id) = entry.file_name().into_string() && valid_id(&id) {
                    ids.insert(id);
                    ensure!(ids.len() <= 512, "too many root module directories");
                }
            }
        }
        let mut entries = Vec::new();
        for id in ids {
            let Ok(copies) = self.copies(&id) else { continue };
            // The UI should show the active copy's props even when an update is staged.
            let ModuleProperties { mut title, version, author, description } = copies.iter().flatten()
                .next().and_then(|dir| properties(dir).ok()).unwrap_or_default();
            if title.is_empty() { title = id.clone(); }
            let state = |name| -> Result<bool> {
                let mut present = false;
                for dir in copies.iter().flatten() { present |= marker(dir, name)?; }
                Ok(present)
            };
            let (disabled, removed) = (state("disable"), state("remove"));
            entries.push(RootModule {
                id, title, version, author, description,
                disabled: disabled.as_ref().is_ok_and(|&v| v),
                pending_removal: removed.as_ref().is_ok_and(|&v| v),
                invalid_markers: disabled.is_err() || removed.is_err(),
                staged: copies[1].is_some(),
            });
        }
        Ok(entries)
    }

    pub(super) fn change(&self, id: &str, action: ModuleAction) -> Result<()> {
        let copies = self.copies(id)?;
        let dirs: Vec<_> = copies.iter().flatten().collect();
        ensure!(!dirs.is_empty(), "module is no longer present");
        let (name, create) = match action {
            ModuleAction::SetEnabled(enabled) => ("disable", !enabled),
            ModuleAction::Remove => ("remove", true),
            ModuleAction::CancelRemoval => ("remove", false),
        };
        let mut existing = Vec::new();
        for dir in &dirs {
            let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
            if unsafe { libc::fstatvfs(dir.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
                return Err(io::Error::last_os_error()).context("check module filesystem");
            }
            ensure!(unsafe { stat.assume_init() }.f_flag & libc::ST_RDONLY as libc::c_ulong == 0, "module filesystem is read-only");
            let disabled = marker(dir, "disable")?;
            let removed = marker(dir, "remove")?;
            ensure!(action != ModuleAction::SetEnabled(true) || !removed, "cancel pending removal before enabling");
            existing.push(if name == "disable" { disabled } else { removed });
        }
        let c_name = CString::new(name)?;
        for (&dir, exists) in dirs.iter().zip(existing) {
            if create && !exists {
                open_at(dir, name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW)?.sync_all()?;
            } else if !create && exists && unsafe { libc::unlinkat(dir.as_raw_fd(), c_name.as_ptr(), 0) } != 0 {
                return Err(io::Error::last_os_error()).with_context(|| format!("clear {name} marker"));
            }
            dir.sync_all()?;
        }
        Ok(())
    }
}
