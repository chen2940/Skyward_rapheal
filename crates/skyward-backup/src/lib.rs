//! Backups: what one holds, as the manifest in its folder records it, and
//! the files each of its parts is kept in.

pub mod archive;
pub mod protection;
pub mod store;

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use skyward_files::Ownership;
use std::io::Write;
use std::path::Path;

/// The file in a backup's folder that records what the backup holds. It is
/// written last, so a folder with one holds a whole backup.
pub const MANIFEST: &str = "backup.toml";

/// Where backups go, from the top of the place they are kept in.
pub const FOLDER: &str = "Skyward/backups";

/// Slot marker for a read-only rescue backup of physical Only-A partitions.
pub const STATIC_SLOT: &str = "only-a";
pub const RAPHAEL_STANDARD_SLOT: &str = "raphael-standard";
pub const RAPHAEL_RETROFIT_SLOT: &str = "raphael-retrofit";

/// The layout of a backup this recovery writes: its data partition's files
/// take in the apps' folders in internal storage, and the users' own files
/// there are a part of their own.
pub const FORMAT: u32 = 2;
pub const FORMAT_ENCRYPTED: u32 = 3;
const MAX_MANIFEST: u64 = 4 << 20;

/// The layout before it, which this recovery reads as well: its data
/// partition's files hold nothing of internal storage.
pub const FORMAT_WITHOUT_STORAGE: u32 = 1;

/// What a backup can hold, in the order the backup page lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    /// The slot's boot images, and the partitions that check what the
    /// phone starts.
    Boot,
    /// The slot's partitions in super.
    System,
    /// The data partition's files, with the apps' folders in internal
    /// storage.
    Data,
    /// The users' own files in internal storage.
    Media,
    /// The baseband's settings with the phone's own identity, and the
    /// sensors' calibration.
    Efs,
    /// A user-selected partition image.
    Image,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaphaelImageTarget {
    Physical,
    Logical,
}

pub const RAPHAEL_BOOT: &[&str] = &["boot", "recovery", "dtbo", "vbmeta"];
pub const RAPHAEL_SYSTEM: &[&str] = &["system", "vendor"];
pub const RAPHAEL_EFS: &[&str] = &["modemst1", "modemst2", "fsg", "fsc", "persist"];

pub fn raphael_image_needs_rom(name: &str) -> bool {
    matches!(name, "system" | "vendor" | "product" | "system_ext" | "odm" | "cust")
}

pub fn raphael_restore_groups(parts: [bool; 5], same_layout: bool, system_available: bool) -> [bool; 5] {
    let [boot, system, data, media, efs] = parts;
    [boot && same_layout, system && same_layout && system_available, data, media, efs && same_layout]
}

pub fn raphael_image_target(dynamic: bool, name: &str) -> Option<RaphaelImageTarget> {
    use RaphaelImageTarget::{Logical, Physical};
    match (dynamic, name) {
        (_, "boot" | "recovery" | "dtbo" | "vbmeta" | "cust" | "persist" | "logo" | "cache" | "metadata") => Some(Physical),
        (false, "system" | "vendor" | "odm" | "product" | "system_ext") => Some(Physical),
        (true, "system" | "vendor" | "odm" | "product" | "system_ext") => Some(Logical),
        _ => None,
    }
}

pub fn raphael_image_conflicts(name: &str, boot: bool, system: bool, efs: bool) -> bool {
    (boot && RAPHAEL_BOOT.contains(&name))
        || (system && (RAPHAEL_SYSTEM.contains(&name) || matches!(name, "odm" | "product" | "system_ext")))
        || (efs && RAPHAEL_EFS.contains(&name))
}

impl Part {
    pub const ALL: [Part; 5] = [Part::Boot, Part::System, Part::Data, Part::Media, Part::Efs];
}

/// What a backup holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    /// The phone it was made on, by its codename.
    pub device: String,
    /// When it was made, in Unix seconds.
    pub made: i64,
    /// The slot it was made from, by its suffix.
    pub slot: String,
    /// The system it was made from, as its version reads.
    pub system: Option<String>,
    /// The Android that system is, as its release reads.
    pub android: Option<String>,
    /// With the data partition's files, the reference of the key the
    /// partition encrypts with: one made afresh, as a factory reset makes
    /// it, has another.
    pub data_key: Option<String>,
    pub items: Vec<Item>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<String>,
}

/// One part of what a backup holds: a partition's image, or the files of
/// the data partition or of internal storage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub part: Part,
    /// The partition's name without its slot's suffix, `data`, or `media`.
    pub name: String,
    #[serde(flatten)]
    pub stored: store::Stored,
}

impl Manifest {
    pub fn raphael_restore_images<'a>(&'a self, layout: &str, names: &[String], boot: bool, system: bool, efs: bool)
        -> Result<Vec<(&'a Item, RaphaelImageTarget)>>
    {
        let mut selected = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for name in names {
            ensure!(self.device == "raphael" && self.slot == layout && matches!(layout, RAPHAEL_STANDARD_SLOT | RAPHAEL_RETROFIT_SLOT),
                "custom image restore requires the same Raphael layout as the backup");
            ensure!(seen.insert(name), "duplicate image selection: {name}");
            ensure!(!raphael_image_conflicts(name, boot, system, efs), "image {name} conflicts with a selected backup group");
            let target = raphael_image_target(layout == RAPHAEL_RETROFIT_SLOT, name)
                .with_context(|| format!("{name} is not a custom restore target on this layout"))?;
            let label = format!("image-{name}");
            let mut found = self.items.iter().filter(|item| item.part == Part::Image && item.name == label);
            // Older EFS backups already contain a separate, full persist image.
            if name == "persist" && found.clone().next().is_none() {
                let mut persist = self.items.iter().filter(|item| item.part == Part::Efs && item.name == "persist");
                let item = persist.next().context("the backup does not contain persist")?;
                ensure!(persist.next().is_none() && item.stored.size > 0, "invalid or duplicate persist image in the backup");
                selected.push((item, target));
                continue;
            }
            let item = found.next().with_context(|| format!("the backup does not contain {name}"))?;
            ensure!(found.next().is_none() && item.stored.size > 0, "invalid or duplicate {name} image in the backup");
            selected.push((item, target));
        }
        Ok(selected)
    }

    /// The manifest in the backup's `folder`.
    pub fn read(folder: &Path) -> Result<Manifest> {
        let path = folder.join(MANIFEST);
        use std::io::Read;
        let mut text = String::new();
        std::fs::File::open(&path).and_then(|file| file.take(MAX_MANIFEST + 1).read_to_string(&mut text))
            .with_context(|| format!("read {}", path.display()))?;
        ensure!(text.len() as u64 <= MAX_MANIFEST, "backup manifest is too large");
        let manifest: Manifest = toml::from_str(&text).with_context(|| format!("read {}", path.display()))?;
        ensure!(
            (FORMAT_WITHOUT_STORAGE..=FORMAT_ENCRYPTED).contains(&manifest.format),
            "{} is in layout {}, which this recovery does not read",
            path.display(),
            manifest.format
        );
        ensure!((manifest.format == FORMAT_ENCRYPTED) == manifest.sealed.is_some(), "invalid encrypted backup manifest");
        Ok(manifest)
    }

    /// Write it into the backup's `folder`, given what `ownership` says.
    pub fn write(&self, folder: &Path, ownership: Ownership) -> Result<()> {
        let path = folder.join(MANIFEST);
        let text = toml::to_string(self).context("write the manifest")?;
        ensure!(text.len() as u64 <= MAX_MANIFEST, "backup manifest is too large");
        let mut file = skyward_files::make_file(&path, ownership)?;
        file.write_all(text.as_bytes()).with_context(|| format!("write {}", path.display()))?;
        file.sync_all().with_context(|| format!("write {}", path.display()))
    }

    /// Which of [`Part::ALL`] it holds.
    pub fn parts(&self) -> [bool; 5] {
        Part::ALL.map(|p| self.items.iter().any(|i| i.part == p))
    }

    /// The bytes its files take.
    pub fn size(&self) -> u64 {
        self.items.iter().fold(0, |total, item| total.saturating_add(item.stored.stored))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::Stored;

    #[test]
    fn a_manifest_reads_back_as_written() {
        let at = std::env::temp_dir().join(format!("skyward-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&at).unwrap();
        let stored = |name: &str, size| Stored { files: vec![format!("{name}.000")], size, stored: size / 2, compressed: true, sha256: "ab".repeat(32) };
        let m = Manifest {
            sealed: None,
            format: FORMAT,
            device: "ishtar".into(),
            made: 1_792_561_872,
            slot: "_b".into(),
            system: Some("OS3.0.305.0.WMACNXM".into()),
            android: Some("16".into()),
            data_key: Some("00112233445566778899aabbccddeeff".into()),
            items: vec![
                Item { part: Part::Boot, name: "boot".into(), stored: stored("boot", 201_326_592) },
                Item { part: Part::Data, name: "data".into(), stored: stored("data", 9_000_000_000) },
                Item { part: Part::Media, name: "media".into(), stored: stored("media", 40_000_000_000) },
            ],
        };
        m.write(&at, Ownership::Kept).unwrap();
        assert_eq!(Manifest::read(&at).unwrap(), m);
        assert_eq!(m.parts(), [true, false, true, true, false]);
        assert_eq!(m.size(), 100_663_296 + 4_500_000_000 + 20_000_000_000);
        std::fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn a_backup_in_the_layout_before_reads_and_one_in_a_later_layout_does_not() {
        let at = std::env::temp_dir().join(format!("skyward-manifest-layouts-{}", std::process::id()));
        std::fs::create_dir_all(&at).unwrap();
        let before = "format = 1\ndevice = \"ishtar\"\nmade = 1792561872\nslot = \"_b\"\nsystem = \"OS3.0.305.0.WMACNXM\"\ndata_key = \"0011\"\n\n[[items]]\npart = \"data\"\nname = \"data\"\nfiles = [\"data.tar.000\"]\nsize = 9\nstored = 9\ncompressed = false\nsha256 = \"ab\"\n";
        std::fs::write(at.join(MANIFEST), before).unwrap();
        let m = Manifest::read(&at).unwrap();
        assert_eq!((m.format, m.android.as_deref(), m.parts()), (FORMAT_WITHOUT_STORAGE, None, [false, false, true, false, false]));
        std::fs::write(at.join(MANIFEST), before.replace("format = 1", "format = 3")).unwrap();
        assert!(Manifest::read(&at).unwrap_err().to_string().contains("invalid encrypted backup manifest"));
        std::fs::write(at.join(MANIFEST), before.replace("format = 1", "format = 4")).unwrap();
        let e = Manifest::read(&at).unwrap_err();
        assert!(e.to_string().ends_with("is in layout 4, which this recovery does not read"), "{e:#}");
        std::fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn custom_restore_uses_the_marked_layout_and_an_exact_whitelist() -> Result<()> {
        let item = |name: &str| Item { part: Part::Image, name: format!("image-{name}"), stored: store::Stored {
            files: vec![format!("{name}.000")], size: 4096, stored: 4096, compressed: false, sha256: "ab".repeat(32),
        } };
        let mut manifest = Manifest { format: FORMAT, device: "raphael".into(), made: 0, slot: RAPHAEL_STANDARD_SLOT.into(),
            system: None, android: None, data_key: None,
            items: ["boot", "system", "vendor", "odm", "product", "system_ext", "persist", "logo", "cache", "metadata", "modemst1", "super"].map(item).to_vec(), sealed: None };
        let standard = |manifest: &Manifest, name: &str| {
            manifest.raphael_restore_images(RAPHAEL_STANDARD_SLOT, &[name.into()], false, false, false).map(|chosen| chosen[0].1)
        };
        assert_eq!(standard(&manifest, "system")?, RaphaelImageTarget::Physical);
        assert_eq!(standard(&manifest, "persist")?, RaphaelImageTarget::Physical);
        for name in ["vendor", "odm", "product", "system_ext", "logo", "cache", "metadata"] {
            assert_eq!(standard(&manifest, name)?, RaphaelImageTarget::Physical, "{name}");
        }
        for name in ["modemst1", "super", "missing", "../system"] {
            assert!(standard(&manifest, name).is_err(), "{name}");
        }
        assert!(manifest.raphael_restore_images(RAPHAEL_STANDARD_SLOT, &["boot".into()], true, false, false).is_err());
        assert!(manifest.raphael_restore_images(RAPHAEL_RETROFIT_SLOT, &["boot".into()], false, false, false).is_err());
        let persist = vec!["persist".into()];
        let mut grouped_persist = item("persist");
        grouped_persist.part = Part::Efs;
        grouped_persist.name = "persist".into();
        manifest.items.push(grouped_persist.clone());
        for layout in [RAPHAEL_STANDARD_SLOT, RAPHAEL_RETROFIT_SLOT] {
            manifest.slot = layout.into();
            let chosen = manifest.raphael_restore_images(layout, &persist, false, false, false)?;
            assert_eq!(chosen[0].0.part, Part::Image);
            assert!(manifest.raphael_restore_images(layout, &persist, false, false, true).is_err());
        }
        manifest.items.retain(|item| item.name != "image-persist");
        for layout in [RAPHAEL_STANDARD_SLOT, RAPHAEL_RETROFIT_SLOT] {
            manifest.slot = layout.into();
            let chosen = manifest.raphael_restore_images(layout, &persist, false, false, false)?;
            assert_eq!(chosen, [(&grouped_persist, RaphaelImageTarget::Physical)]);
            assert!(manifest.raphael_restore_images(layout, &persist, false, false, true).is_err());
        }
        manifest.slot = STATIC_SLOT.into();
        assert!(manifest.raphael_restore_images(RAPHAEL_STANDARD_SLOT, &persist, false, false, false).is_err());
        manifest.slot = RAPHAEL_RETROFIT_SLOT.into();
        let names = vec!["system".into(), "product".into()];
        assert!(manifest.raphael_restore_images(RAPHAEL_RETROFIT_SLOT, &names, false, true, false).is_err());
        let chosen = manifest.raphael_restore_images(RAPHAEL_RETROFIT_SLOT, &names, false, false, false)?;
        assert_eq!(chosen.iter().map(|(_, target)| *target).collect::<Vec<_>>(), vec![RaphaelImageTarget::Logical; 2]);
        for name in ["vendor", "odm", "system_ext", "logo", "cache", "metadata"] {
            let choice = [name.into()];
            let restored = manifest.raphael_restore_images(RAPHAEL_RETROFIT_SLOT, &choice, false, false, false)?;
            let target = if matches!(name, "vendor" | "odm" | "system_ext") { RaphaelImageTarget::Logical } else { RaphaelImageTarget::Physical };
            assert_eq!(restored[0].1, target, "{name}");
        }
        assert!(manifest.raphael_restore_images(RAPHAEL_RETROFIT_SLOT, &["system".into(), "system".into()], false, false, false).is_err());
        manifest.items.push(item("system"));
        assert!(manifest.raphael_restore_images(RAPHAEL_RETROFIT_SLOT, &names, false, false, false).is_err());
        Ok(())
    }
}
