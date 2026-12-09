use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::{fd::AsRawFd, unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt}},
    path::{Path, PathBuf},
};

const API_VERSION: u32 = 1;
const MAX_PACKAGES: usize = 20;
const MAX_MANIFEST: u64 = 4096;
pub const MAX_DOCUMENT: u64 = 16 * 1024;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plugin {
    pub api_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    pub tool: Tool,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tool { TextDocument, MediaViewer, WebBrowser }

#[derive(Default, Debug)]
pub struct Catalog {
    pub plugins: Vec<Plugin>,
    pub skipped: usize,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 48 && id.as_bytes()[0].is_ascii_lowercase()
        && id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn label(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.len() <= max && !text.chars().any(|ch| ch.is_control())
}

fn fd_path(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn directory(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(path)
}

fn child(dir: &File, name: &str) -> std::io::Result<File> {
    directory(&fd_path(dir).join(name))
}

fn read_text(mut file: File, max: u64) -> Result<String> {
    let meta = file.metadata()?;
    ensure!(meta.is_file() && meta.len() <= max, "not a regular file within the size limit");
    let mut text = String::new();
    Read::by_ref(&mut file).take(max + 1).read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= max, "text exceeds the size limit");
    ensure!(!text.contains('\0'), "text contains a NUL character");
    Ok(text)
}

fn regular(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)
}

fn missing<Value>(result: std::io::Result<Value>) -> std::io::Result<Option<Value>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub struct Host<'a> {
    shared: &'a Path,
    state_parent: &'a Path,
}

impl<'a> Host<'a> {
    pub fn new(shared: &'a Path, state_parent: &'a Path) -> Self {
        Self { shared, state_parent }
    }

    fn packages(&self) -> Result<Option<File>> {
        let root = directory(self.shared)?;
        let Some(skyward) = missing(child(&root, "Skyward"))? else { return Ok(None) };
        Ok(missing(child(&skyward, "plugin"))?)
    }

    fn load(dir: &File, id: &str) -> Result<Plugin> {
        ensure!(valid_id(id), "invalid plugin directory name");
        let package = child(dir, id)?;
        let manifest = read_text(regular(&fd_path(&package).join("plugin.toml"))?, MAX_MANIFEST)?;
        let plugin: Plugin = toml::from_str(&manifest)?;
        ensure!(plugin.api_version == API_VERSION, "unsupported API version");
        ensure!(plugin.id == id, "manifest ID does not match directory");
        ensure!(label(&plugin.name, 96) && label(&plugin.version, 32), "invalid display fields");
        ensure!((id == "media") == (plugin.tool == Tool::MediaViewer), "media viewer must use the media ID");
        ensure!((id == "browser") == (plugin.tool == Tool::WebBrowser), "web browser must use the browser ID");
        Ok(plugin)
    }

    pub fn scan(&self) -> Result<Catalog> {
        let mut catalog = Catalog::default();
        let Some(dir) = self.packages()? else { return Ok(catalog) };
        for (index, entry) in fs::read_dir(fd_path(&dir))?.enumerate() {
            if index == MAX_PACKAGES {
                catalog.skipped += 1;
                break;
            }
            let plugin = entry.ok().and_then(|entry| {
                let name = entry.file_name();
                Self::load(&dir, name.to_str()?).ok()
            });
            match plugin {
                Some(plugin) => catalog.plugins.push(plugin),
                None => catalog.skipped += 1,
            }
        }
        catalog.plugins.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(catalog)
    }

    pub fn plugin(&self, id: &str) -> Result<Plugin> {
        Self::load(&self.packages()?.context("plugin directory missing")?, id)
    }

    fn private_child(parent: &File, name: &str, create: bool) -> Result<Option<File>> {
        let path = fd_path(parent).join(name);
        if create {
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => (),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error.into()),
            }
        }
        let Some(dir) = missing(child(parent, name))? else { return Ok(None) };
        let meta = dir.metadata()?;
        ensure!(meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0, "plugin state directory is not private");
        Ok(Some(dir))
    }

    fn state(&self, id: &str, create: bool) -> Result<Option<File>> {
        let parent = directory(self.state_parent)?;
        let Some(root) = Self::private_child(&parent, ".skyward-plugins", create)? else { return Ok(None) };
        Self::private_child(&root, id, create)
    }

    pub fn open(&self, id: &str) -> Result<(Plugin, String)> {
        let plugin = self.plugin(id)?;
        ensure!(plugin.tool == Tool::TextDocument, "not a document plugin");
        let text = match self.state(id, false)? {
            Some(dir) => match missing(regular(&fd_path(&dir).join("document.txt")))? {
                Some(file) => read_text(file, MAX_DOCUMENT)?,
                None => String::new(),
            },
            None => String::new(),
        };
        Ok((plugin, text))
    }

    pub fn save(&self, id: &str, text: &str) -> Result<()> {
        ensure!(self.plugin(id)?.tool == Tool::TextDocument, "not a document plugin");
        ensure!(text.len() as u64 <= MAX_DOCUMENT, "note exceeds the size limit");
        ensure!(!text.contains('\0'), "text contains a NUL character");
        let dir = self.state(id, true)?.context("plugin state directory missing")?;
        let path = fd_path(&dir);
        let mut temp = tempfile::NamedTempFile::new_in(&path)?;
        temp.write_all(text.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(path.join("document.txt"))?;
        dir.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn package(root: &Path, id: &str, manifest: &str) -> PathBuf {
        let package = root.join("Skyward/plugin").join(id);
        fs::create_dir_all(&package).unwrap();
        fs::write(package.join("plugin.toml"), manifest).unwrap();
        package
    }

    const NOTE: &str = "api_version = 1\nid = 'notes'\nname = '便签'\nversion = '1'\ntool = 'text_document'\n";

    #[test]
    fn browser_manifest_selects_the_browser_tool() -> Result<()> {
        let shared = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let manifest = NOTE.replace("'notes'", "'browser'").replace("text_document", "web_browser");
        package(shared.path(), "browser", &manifest);
        package(shared.path(), "other", &manifest.replace("'browser'", "'other'"));
        let host = Host::new(shared.path(), state.path());
        assert!(host.plugin("other").is_err());
        assert!(host.open("browser").is_err());
        assert_eq!(host.plugin("browser")?.tool, Tool::WebBrowser);
        Ok(())
    }

    #[test]
    fn media_manifest_cannot_grant_media_to_other_ids_or_open_document_state() -> Result<()> {
        let shared = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let host = Host::new(shared.path(), state.path());
        let manifest = NOTE.replace("'notes'", "'media'").replace("text_document", "media_viewer");
        package(shared.path(), "media", &manifest);
        package(shared.path(), "other", &manifest.replace("'media'", "'other'"));
        assert_eq!(host.plugin("media")?.tool, Tool::MediaViewer);
        assert!(host.plugin("other").is_err());
        assert!(host.open("media").is_err());
        assert!(host.save("media", "not a document").is_err());
        Ok(())
    }

    #[test]
    fn notes_round_trip_and_error_isolation() -> Result<()> {
        let shared = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let host = Host::new(shared.path(), state.path());
        assert!(host.scan()?.plugins.is_empty());
        let notes = package(shared.path(), "notes", NOTE);
        package(shared.path(), "broken", "bad = true");
        package(shared.path(), "wrong-id", NOTE);
        package(shared.path(), "future", &NOTE.replace("'notes'", "'future'").replace("= 1", "= 2"));
        package(shared.path(), "other", &NOTE.replace("'notes'", "'other'"));
        let catalog = host.scan()?;
        assert_eq!(catalog.skipped, 3);
        assert_eq!(catalog.plugins.iter().map(|plugin| plugin.id.as_str()).collect::<Vec<_>>(), ["notes", "other"]);
        assert_eq!(host.open("notes")?.1, "");
        host.save("notes", "测试\nNew line")?;
        assert_eq!(Host::new(shared.path(), state.path()).open("notes")?.1, "测试\nNew line");
        assert_eq!(host.open("other")?.1, "");
        assert!(!notes.join("document.txt").exists());
        assert!(host.save("notes", &"x".repeat(MAX_DOCUMENT as usize + 1)).is_err());
        assert_eq!(host.open("notes")?.1, "测试\nNew line");
        host.save("notes", "")?;
        assert_eq!(host.open("notes")?.1, "");
        Ok(())
    }

    #[test]
    fn rejects_links_and_executable_manifests() -> Result<()> {
        let shared = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let package_dir = package(shared.path(), "notes", NOTE);
        let root = package_dir.parent().unwrap();
        symlink(&package_dir, root.join("linked"))?;
        let bad = package(shared.path(), "exec", &NOTE.replace("'notes'", "'exec'").replace("'text_document'", "'native'"));
        package(shared.path(), "huge", &"x".repeat(MAX_MANIFEST as usize + 1));
        fs::create_dir(root.join("linked-file"))?;
        symlink(package_dir.join("plugin.toml"), root.join("linked-file/plugin.toml"))?;
        let host = Host::new(shared.path(), state.path());
        assert_eq!(host.scan()?.skipped, 4);
        assert!(host.open("../notes").is_err());
        symlink(outside.path(), state.path().join(".skyward-plugins"))?;
        assert!(host.save("notes", "must not write").is_err());
        assert!(host.open("notes").is_err());
        assert_eq!(fs::read_dir(outside.path())?.count(), 0);
        assert!(bad.is_dir());
        Ok(())
    }
}
