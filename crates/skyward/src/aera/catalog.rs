use super::{Package, Plugin};
use anyhow::{Context, Result, ensure};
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

impl Catalog {
    pub fn scan(shared: &Path) -> Result<Self> {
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
            match Package::open(&path.join(&filename)) {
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

    pub fn select(&self, shared: &Path, index: usize) -> Result<Package> {
        let entry = self.entries.get(index).context("unknown AERA plugin")?;
        let dir = plugin_dir(shared)?;
        let package = Package::open(&fd_path(&dir).join(&entry.filename))?;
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
        assert_eq!(Catalog::scan(&shared)?.plugins().count(), 0);
        fs::create_dir_all(&directory)?;
        fs::write(directory.join("unsigned.aerap"), b"not signed")?;
        fs::write(directory.join("plugin.toml"), b"legacy")?;
        symlink(directory.join("unsigned.aerap"), directory.join("alias.aerap"))?;
        let catalog = Catalog::scan(&shared)?;
        assert_eq!(catalog.rejected, 2);
        assert_eq!(catalog.plugins().count(), 0);
        fs::rename(&directory, root.path().join("moved"))?;
        symlink(root.path().join("moved"), &directory)?;
        assert!(Catalog::scan(&shared).is_err());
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
        let catalog = Catalog::scan(root.path())?;
        assert_eq!(catalog.rejected, PACKAGE_LIMIT);
        assert!(catalog.truncated);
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
        let catalog = Catalog::scan(root.path())?;
        assert_eq!(catalog.plugins().count(), 1);
        assert_eq!(&catalog.select(root.path(), 0)?.plugin, catalog.plugins().next().unwrap());
        fs::rename(&path, directory.join("moved"))?;
        assert!(catalog.select(root.path(), 0).is_err());
        symlink(directory.join("moved"), &path)?;
        assert!(catalog.select(root.path(), 0).is_err());
        Ok(())
    }
}
