//! The owner media directory on plain Raphael retrofit userdata.

use anyhow::{Context, Result};
use std::path::Path;

pub(crate) const RAPHAEL_STAGING: &str = ".skyward-staging";

pub(crate) fn raphael_media_directory(standard_staging: bool) -> &'static str {
    if standard_staging { RAPHAEL_STAGING } else { "media" }
}

pub(crate) fn direct_directory(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            anyhow::ensure!(meta.is_dir(), "{} is not a direct directory", path.display());
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("stat {}", path.display())),
    }
}

/// Set up just the owner storage tree. The ROM uses media_rw (1023) for
/// both IDs. Leave Android's existing directories and their modes alone.
pub(crate) fn prepare_shared_dirs(media: &Path, owner: &Path, ids: (u32, u32)) -> Result<()> {
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt, lchown};

    let mkdir = |path: &Path, mode| -> Result<()> {
        fs::DirBuilder::new().mode(mode).create(path).with_context(|| format!("make {}", path.display()))
    };
    let configure = |path: &Path, mode| -> Result<()> {
        lchown(path, Some(ids.0), Some(ids.1))
            .and_then(|()| fs::set_permissions(path, fs::Permissions::from_mode(mode)))
            .with_context(|| format!("set owner and mode of {}", path.display()))
    };
    let new_media = !direct_directory(media)?;
    if new_media {
        mkdir(media, 0o700)?;
    }
    let result = (|| -> Result<()> {
        if !direct_directory(owner)? {
            mkdir(owner, 0o700)?;
            if let Err(e) = configure(owner, 0o2770) {
                let _ = fs::remove_dir(owner);
                return Err(e);
            }
        }
        if new_media {
            configure(media, 0o550)?;
        }
        Ok(())
    })();
    if result.is_err() && new_media {
        // A newly made tree is still private and empty. Remove it if
        // incomplete so the next open can retry its initial setup.
        let _ = fs::remove_dir(owner);
        let _ = fs::remove_dir(media);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raphael_standard_staging_leaves_the_android_media_tree_uncreated() -> Result<()> {
        use std::fs;
        use std::os::unix::fs::MetadataExt;

        let data = std::env::temp_dir().join(format!("skyward-standard-staging-{}", std::process::id()));
        fs::create_dir(&data)?;
        let staged = data.join(raphael_media_directory(true));
        let owner = staged.join("0");
        let result = (|| -> Result<()> {
            let root = fs::metadata(&data)?;
            let ids = (root.uid(), root.gid());
            prepare_shared_dirs(&staged, &owner, ids)?;
            fs::write(owner.join("update.zip"), b"test package")?;
            prepare_shared_dirs(&staged, &owner, ids)?;
            assert_eq!(fs::read(owner.join("update.zip"))?, b"test package");
            assert!(!data.join(raphael_media_directory(false)).exists());
            Ok(())
        })();
        if staged.is_dir() {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&staged, fs::Permissions::from_mode(0o700))?;
        }
        fs::remove_dir_all(data)?;
        result
    }

    #[test]
    fn creates_only_owner_storage_and_preserves_existing_files_and_modes() -> Result<()> {
        use std::fs;
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

        let data = std::env::temp_dir().join(format!("skyward-shared-storage-{}", std::process::id()));
        fs::create_dir(&data)?;
        let media = data.join("media");
        let owner = media.join("0");
        let result = (|| -> Result<()> {
            let root = fs::metadata(&data)?;
            let ids = (root.uid(), root.gid());
            let other = data.join("other");
            fs::create_dir(&other)?;
            symlink(&other, &media)?;
            assert!(prepare_shared_dirs(&media, &owner, ids).is_err());
            assert!(!other.join("0").exists());
            fs::remove_file(&media)?;

            prepare_shared_dirs(&media, &owner, ids)?;
            for (path, mode) in [(&media, 0o550), (&owner, 0o2770)] {
                let info = fs::metadata(path)?;
                assert_eq!(info.mode() & 0o7777, mode);
                assert_eq!((info.uid(), info.gid()), ids);
            }
            let package = owner.join("update.zip");
            fs::write(&package, b"test package")?;
            fs::set_permissions(&owner, fs::Permissions::from_mode(0o750))?;
            prepare_shared_dirs(&media, &owner, ids)?;
            assert_eq!(fs::read(package)?, b"test package");
            assert_eq!(fs::metadata(&owner)?.mode() & 0o7777, 0o750);
            Ok(())
        })();
        if fs::symlink_metadata(&media).is_ok_and(|meta| meta.is_dir()) {
            fs::set_permissions(&media, fs::Permissions::from_mode(0o700))?;
        }
        fs::remove_dir_all(data)?;
        result
    }

}
