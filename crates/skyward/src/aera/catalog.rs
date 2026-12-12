use super::{Package, Plugin};
use anyhow::{Context, Result, ensure};
use skyward_ui::settings::SavedAeraFont;
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
};

pub const DIRECTORY: &str = "Skyward/plugin";
const DIRECTORY_LIMIT: usize = 512;
const PACKAGE_LIMIT: usize = 32;

struct Entry {
    filename: OsString,
    plugin: Plugin,
}

#[derive(Default)]
pub struct Catalog {
    entries: Vec<Entry>,
    pub rejected: usize,
    pub truncated: bool,
}

fn directory(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(path)
}

fn fd_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn plugin_dir(shared: &Path) -> io::Result<File> {
    let mut parent = directory(shared)?;
    for name in DIRECTORY.split('/') {
        parent = directory(&fd_path(&parent).join(name))?;
    }
    Ok(parent)
}

pub fn reopen_font(shared: &Path, selection: &SavedAeraFont, allow_unofficial: bool) -> Result<Package> {
    let name = Path::new(&selection.filename);
    ensure!(name.file_name() == Some(name.as_os_str())
        && name.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("aerap")), "invalid saved AERA font filename");
    let dir = plugin_dir(shared)?;
    let package = Package::open(&fd_path(&dir).join(name), allow_unofficial)?;
    ensure!(package.plugin.kind == super::Kind::Font && package.plugin.manifest_hash == selection.manifest_hash
        && package.plugin.official == selection.official, "saved AERA font package changed; select it again");
    Ok(package)
}

impl Catalog {
    pub fn scan(shared: &Path, allow_unofficial: bool) -> Result<Self> {
        let mut catalog = Self::default();
        let dir = match plugin_dir(shared) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(catalog),
            Err(error) => return Err(error).context("open Skyward plugin directory"),
        };
        let path = fd_path(&dir);
        let mut candidates = Vec::new();
        for (index, entry) in fs::read_dir(&path)?.enumerate() {
            if index == DIRECTORY_LIMIT {
                catalog.truncated = true;
                break;
            }
            let entry = entry?;
            let filename = entry.file_name();
            if !Path::new(&filename).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("aerap")) {
                continue;
            }
            if entry.file_type()?.is_file() {
                candidates.push(filename);
            } else {
                catalog.rejected += 1;
            }
        }
        candidates.sort_unstable();
        catalog.truncated |= candidates.len() > PACKAGE_LIMIT;
        for filename in candidates.into_iter().take(PACKAGE_LIMIT) {
            match Package::open(&path.join(&filename), allow_unofficial) {
                Ok(package) => catalog.entries.push(Entry { filename, plugin: package.plugin }),
                Err(_) => catalog.rejected += 1,
            }
        }
        catalog.entries.sort_by(|left, right| {
            (&left.plugin.name, &left.plugin.id, &left.plugin.version, &left.filename)
                .cmp(&(&right.plugin.name, &right.plugin.id, &right.plugin.version, &right.filename))
        });
        Ok(catalog)
    }

    pub fn plugins(&self) -> impl Iterator<Item = &Plugin> {
        self.entries.iter().map(|entry| &entry.plugin)
    }

    pub fn font_selection(&self, index: usize) -> Result<SavedAeraFont> {
        let entry = self.entries.get(index).context("unknown AERA font")?;
        ensure!(entry.plugin.kind == super::Kind::Font, "not an AERA font extension");
        Ok(SavedAeraFont {
            filename: entry.filename.to_str().context("AERA font filename is not UTF-8")?.into(),
            manifest_hash: entry.plugin.manifest_hash,
            official: entry.plugin.official,
        })
    }

    pub fn select(&self, shared: &Path, index: usize, allow_unofficial: bool) -> Result<Package> {
        let entry = self.entries.get(index).context("unknown AERA plugin")?;
        ensure!(entry.plugin.kind != super::Kind::Unsupported, "AERA package requires an unsupported host interface");
        let dir = plugin_dir(shared)?;
        let package = Package::open(&fd_path(&dir).join(&entry.filename), allow_unofficial)?;
        ensure!(package.plugin == entry.plugin, "AERA package changed; rescan the plugin directory");
        Ok(package)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn scan_rejects_unsigned_packages_and_directory_links() -> Result<()> {
        let root = tempfile::tempdir()?;
        let shared = root.path().join("shared");
        let directory = shared.join(DIRECTORY);
        fs::create_dir_all(&shared)?;
        assert_eq!(Catalog::scan(&shared, false)?.plugins().count(), 0);
        fs::create_dir_all(&directory)?;
        fs::write(directory.join("unsigned.aerap"), b"not signed")?;
        fs::write(directory.join("plugin.toml"), b"legacy")?;
        symlink(directory.join("unsigned.aerap"), directory.join("alias.aerap"))?;
        let catalog = Catalog::scan(&shared, false)?;
        assert_eq!(catalog.rejected, 2);
        assert_eq!(catalog.plugins().count(), 0);
        fs::rename(&directory, root.path().join("moved"))?;
        symlink(root.path().join("moved"), &directory)?;
        assert!(Catalog::scan(&shared, true).is_err());
        Ok(())
    }

    #[test]
    fn scan_bounds_verification_work() -> Result<()> {
        let root = tempfile::tempdir()?;
        let directory = root.path().join(DIRECTORY);
        fs::create_dir_all(&directory)?;
        for index in 0..=PACKAGE_LIMIT {
            fs::write(directory.join(format!("{index}.aerap")), b"not signed")?;
        }
        let catalog = Catalog::scan(root.path(), false)?;
        assert_eq!(catalog.rejected, PACKAGE_LIMIT);
        assert!(catalog.truncated);
        Ok(())
    }

    #[test]
    fn unofficial_policy_requires_opt_in_at_scan_and_selection() -> Result<()> {
        use std::io::Write;
        let root = tempfile::tempdir()?;
        let directory = root.path().join(DIRECTORY);
        fs::create_dir_all(&directory)?;

        let path = directory.join("example.aerap");
        let pack = |manifest: &serde_json::Value, runtime: &[u8], extra: Option<(&str, &[u8])>| -> Result<()> {
            let mut zip = zip::ZipWriter::new(File::create(&path)?);
            for (name, content) in [("plugin.json", manifest.to_string().into_bytes()), (manifest["payload"].as_str().unwrap(), runtime.to_vec())] {
                zip.start_file(name, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored))?;
                zip.write_all(&content)?;
            }
            if let Some((name, contents)) = extra {
                zip.start_file(name, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored))?;
                zip.write_all(contents)?;
            }
            zip.finish()?;
            Ok(())
        };
        let manifest = serde_json::json!({
            "schema": 1, "type": "ui-runtime", "entry": "main", "min_host_api": 2, "protocol_version": 2,
            "executable": super::super::EXEC, "id": "example", "name": "Example", "version": "1.0",
            "permissions": ["display", "touch-input"], "payload": "runtime.xz", "payload_size": 3,
            "expanded_size": 12, "member_count": 1, "payload_sha256": "0".repeat(64), "expanded_sha256": "0".repeat(64)
        });
        pack(&manifest, b"bad", None)?;
        let denied = Catalog::scan(root.path(), false)?;
        assert_eq!(denied.rejected, 1);
        assert_eq!(denied.plugins().count(), 0);
        let allowed = Catalog::scan(root.path(), true)?;
        assert_eq!(allowed.plugins().count(), 1);
        assert!(!allowed.plugins().next().unwrap().official);
        assert!(allowed.select(root.path(), 0, false).is_err());
        let mut package = allowed.select(root.path(), 0, true)?;
        let stage_error = package.stage(tempfile::tempdir()?.path()).unwrap_err();
        assert!(stage_error.to_string().contains("payload hash"));

        let mut changed = manifest.clone();
        changed["version"] = "2.0".into();
        pack(&changed, b"bad", None)?;
        assert!(allowed.select(root.path(), 0, true).is_err());
        pack(&manifest, b"bad", Some(("unexpected", b"bad")))?;
        assert_eq!(Catalog::scan(root.path(), true)?.rejected, 1);

        use super::super::Kind;
        let mut browser = manifest.clone();
        browser["id"] = "another-browser".into();
        browser["type"] = "browser-runtime".into();
        browser["entry"] = "browser".into();
        browser["min_host_api"] = 1.into();
        browser["permissions"] = serde_json::json!(["display", "network"]);
        pack(&browser, b"bad", None)?;
        let catalog = Catalog::scan(root.path(), true)?;
        assert_eq!(catalog.select(root.path(), 0, true)?.plugin.kind, Kind::Browser);
        assert!(catalog.select(root.path(), 0, false).is_err());

        let mut legacy = manifest.clone();
        legacy["type"] = "app-runtime".into();
        legacy["entry"] = "emulator".into();
        legacy["min_host_api"] = 1.into();
        let mut future = manifest.clone();
        future["protocol_version"] = 3.into();
        let font = serde_json::json!({
            "schema": 1, "type": "theme-extension", "entry": "font", "min_host_api": 2, "protocol_version": 1,
            "id": "example-font", "name": "Example Font", "version": "1.0", "permissions": [],
            "payload": "font.ttf", "payload_size": 4, "payload_sha256": ::hex::encode(super::super::hash(b"\0\x01\0\0"))
        });
        for manifest in [&legacy, &future] {
            pack(manifest, b"bad", None)?;
            let catalog = Catalog::scan(root.path(), true)?;
            assert_eq!(catalog.rejected, 0);
            assert_eq!(catalog.plugins().next().unwrap().kind, Kind::Unsupported);
            assert!(catalog.select(root.path(), 0, true).is_err());
            let mut package = Package::open(&path, true)?;
            let runtime = tempfile::tempdir()?;
            assert!(package.stage(runtime.path()).unwrap_err().to_string().contains("unsupported"));
            assert_eq!(runtime.path().read_dir()?.count(), 0);
        }
        pack(&font, b"\0\x01\0\0", None)?;
        assert_eq!(Catalog::scan(root.path(), false)?.rejected, 1);
        let catalog = Catalog::scan(root.path(), true)?;
        let mut package = catalog.select(root.path(), 0, true)?;
        assert_eq!(package.plugin.kind, Kind::Font);
        assert_eq!(package.font_bytes()?, b"\0\x01\0\0");
        assert!(package.stage(tempfile::tempdir()?.path()).is_err());
        let saved = catalog.font_selection(0)?;
        assert!(reopen_font(root.path(), &saved, false).is_err());
        assert_eq!(reopen_font(root.path(), &saved, true)?.font_bytes()?, b"\0\x01\0\0");
        let mut unsafe_saved = saved.clone();
        unsafe_saved.filename.insert_str(0, "../");
        assert!(reopen_font(root.path(), &unsafe_saved, true).is_err());
        pack(&font, b"bad!", None)?;
        assert!(catalog.select(root.path(), 0, true)?.font_bytes().is_err());
        assert!(reopen_font(root.path(), &saved, true)?.font_bytes().is_err());
        let mut changed = font.clone();
        changed["version"] = "2.0".into();
        pack(&changed, b"\0\x01\0\0", None)?;
        assert!(reopen_font(root.path(), &saved, true).is_err());
        let mut privileged_font = font.clone();
        privileged_font["permissions"] = serde_json::json!(["network"]);
        pack(&privileged_font, b"\0\x01\0\0", None)?;
        assert_eq!(Catalog::scan(root.path(), true)?.plugins().next().unwrap().kind, Kind::Unsupported);
        Ok(())
    }

    #[test]
    #[ignore = "set SKYWARD_AERA_FIXTURE to a signed official .aerap package"]
    fn official_catalog_fixture() -> Result<()> {
        let fixture = std::env::var_os("SKYWARD_AERA_FIXTURE").context("missing official package fixture")?;
        let root = tempfile::tempdir()?;
        let directory = root.path().join(DIRECTORY);
        fs::create_dir_all(&directory)?;
        let path = directory.join("SysInfo.AERAP");
        fs::copy(&fixture, &path)?;
        let catalog = Catalog::scan(root.path(), false)?;
        assert_eq!(catalog.plugins().count(), 1);
        assert!(catalog.plugins().next().unwrap().official);
        assert_eq!(&catalog.select(root.path(), 0, false)?.plugin, catalog.plugins().next().unwrap());
        fs::rename(&path, directory.join("moved"))?;
        assert!(catalog.select(root.path(), 0, false).is_err());
        symlink(directory.join("moved"), &path)?;
        assert!(catalog.select(root.path(), 0, false).is_err());
        Ok(())
    }
}
