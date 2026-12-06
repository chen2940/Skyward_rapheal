//! A newer build of Skyward, as its release zips it: the image in the zip,
//! checked to be Skyward for this phone, and the recovery partitions it
//! goes into, those of the slot that starts next and of any other slot
//! that holds Skyward.

use crate::image;
use anyhow::{ensure, Context, Result};
use skyward_vab::Slot;
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

const PARTITION: &str = "recovery";
const MAX_RELEASE_IMAGE: u64 = 128 << 20;
const RAPHAEL_RECOVERY_SIZE: u64 = 64 << 20;

/// The image the zip at `path` holds, its only entry, read whole.
pub fn unzip(path: &Path) -> Result<Vec<u8>> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file).with_context(|| format!("read {} as a zip", path.display()))?;
    ensure!(zip.len() == 1, "{} holds {} entries, and a release's zip holds its image alone", path.display(), zip.len());
    let entry = zip.by_index(0).context("open the image in the zip")?;
    let name = entry.name().context("decode the recovery image name")?;
    ensure!(name.ends_with(".img"), "the zip holds {name}, which is not an image");
    let expected = entry.size();
    ensure!(expected > 0 && expected <= MAX_RELEASE_IMAGE, "invalid release image size {expected}");
    let mut image = Vec::with_capacity(expected as usize);
    entry.take(expected + 1).read_to_end(&mut image).context("unzip the image")?;
    ensure!(image.len() as u64 == expected, "release image did not match its declared size");
    Ok(image)
}

/// Check that `image` is Skyward, packed for the phone `codename` names.
pub fn check(image: &[u8], codename: &str) -> Result<()> {
    let config = image::device_config(&mut Cursor::new(image)).context("look into the image")?.context("the image is not Skyward")?;
    let config = std::str::from_utf8(&config).context("the image's device configuration is not text")?;
    let named = skyward_config::codename(config).context("read the image's device configuration")?;
    ensure!(named == codename, "the image is Skyward for {named}, not for {codename}");
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    Slotted,
    RaphaelRetrofit,
    RaphaelDual,
}

impl Profile {
    pub fn for_device(config: &skyward_config::DeviceConfig) -> Self {
        if config.raphael_dual_layout { Self::RaphaelDual }
        else if config.raphael_retrofit { Self::RaphaelRetrofit }
        else { Self::Slotted }
    }

    pub fn release_device(self) -> Option<&'static str> {
        match self {
            Self::Slotted => None,
            Self::RaphaelRetrofit => Some("raphael-dynamic"),
            Self::RaphaelDual => Some("raphael-dual"),
        }
    }
}

pub fn check_raphael(image: &[u8], profile: Profile) -> Result<()> {
    let config = image::device_config(&mut Cursor::new(image)).context("look into the image")?.context("the image is not Skyward")?;
    let config = skyward_config::DeviceConfig::parse(std::str::from_utf8(&config)?).context("read the image's device configuration")?;
    ensure!(profile.release_device().is_some() && config.device.codename == "raphael" && !config.device.ab
        && Profile::for_device(&config) == profile, "the image is not Skyward for {profile:?}");
    ensure!(image.len() as u64 == RAPHAEL_RECOVERY_SIZE, "Raphael requires a full 64 MiB recovery image");
    Ok(())
}

pub fn write_raphael(dir: &Path, image: &[u8], progress: &mut dyn FnMut(u64, u64)) -> Result<()> {
    use skyward_block::{devnum, mount, size_bytes};
    ensure!(image.len() as u64 == RAPHAEL_RECOVERY_SIZE, "Raphael requires a full 64 MiB recovery image");
    ensure!(skyward_block::slot_suffix()?.is_none(), "Raphael requires an unslotted device");
    for name in ["recovery_a", "recovery_b", "boot_a", "boot_b", "super"] {
        ensure!(!dir.join(name).try_exists()?, "{name} indicates a different layout");
    }
    let device = dir.join(PARTITION);
    let number = devnum(&device)?;
    ensure!(size_bytes(&device)? == RAPHAEL_RECOVERY_SIZE, "Raphael requires a 64 MiB recovery partition");
    ensure!(mount::points_of(number)?.is_empty() && !mount::holders()?.contains_key(&number),
        "recovery is in use");
    image::flash(&mut Cursor::new(image), image.len() as u64, &[device], progress)
}

/// The slots whose recovery partition, among the links in `dir`, the newer
/// build goes into, slot A first: `next`, the slot that starts next, and
/// any other whose partition holds Skyward now, any build of it.
pub fn slots(dir: &Path, next: Slot) -> Result<Vec<Slot>> {
    let mut slots = Vec::new();
    for slot in [Slot::A, Slot::B] {
        let path = image::device(dir, PARTITION, slot);
        let mut file = File::open(&path).with_context(|| format!("open {}", path.display()))?;
        image::drop_cache(&file).with_context(|| format!("drop the cached pages of {}", path.display()))?;
        if slot == next || image::is_skyward(&mut file).with_context(|| format!("look into {}", path.display()))? {
            slots.push(slot);
        }
    }
    Ok(slots)
}

/// Write `image` into the recovery partitions of `slots`, among the links
/// in `dir`, and read each back; `progress` hears the bytes so far, of all.
pub fn write(dir: &Path, image: &[u8], slots: &[Slot], progress: &mut dyn FnMut(u64, u64)) -> Result<()> {
    let devices: Vec<PathBuf> = slots.iter().map(|&slot| image::device(dir, PARTITION, slot)).collect();
    image::flash(&mut Cursor::new(image), image.len() as u64, &devices, progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::samples::{recovery, skyward_for, skyward_with_config};
    use std::io::Write;

    /// A zip of `entries`, each a name and what it holds.
    fn zipped(entries: &[(&str, &[u8])]) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut zip = zip::ZipWriter::new(file.reopen().unwrap());
        for (name, data) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
        file
    }

    #[test]
    fn the_image_in_a_releases_zip_is_taken_whole() {
        let image = skyward_for("ishtar");
        let zip = zipped(&[("skyward-v0.1.4-ishtar-OS3.0.308.0.WMACNXM.img", &image)]);
        assert_eq!(unzip(zip.path()).unwrap(), image);
        let two = zipped(&[("a.img", &image), ("b.img", &image)]);
        assert!(unzip(two.path()).is_err(), "a zip with more than the image");
        let other = zipped(&[("notes.txt", b"not an image")]);
        assert!(unzip(other.path()).is_err());
        let unzipped = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(unzipped.path(), &image).unwrap();
        assert!(unzip(unzipped.path()).is_err(), "an image that is not zipped");
    }

    #[test]
    fn only_skyward_for_this_phone_goes_in() {
        assert!(check(&skyward_for("ishtar"), "ishtar").is_ok());
        let e = check(&skyward_for("nezha"), "ishtar").unwrap_err();
        assert_eq!(e.to_string(), "the image is Skyward for nezha, not for ishtar");
        assert_eq!(check(&recovery(false), "ishtar").unwrap_err().to_string(), "the image is not Skyward");
        assert!(check(&recovery(true), "ishtar").is_err(), "a device configuration that names no phone");
    }

    #[test]
    fn a_raphael_update_requires_the_matching_single_slot_profile() {
        let retrofit = include_str!("../../../devices/local/raphael-dynamic.toml");
        let stock = include_str!("../../../devices/local/raphael.toml");
        let dual = format!("raphael_dual_layout = true\n{retrofit}");
        let full = |profile: &str| {
            let mut image = skyward_with_config(profile);
            image.resize(RAPHAEL_RECOVERY_SIZE as usize, 0);
            image
        };
        assert!(check_raphael(&full(retrofit), Profile::RaphaelRetrofit).is_ok());
        assert!(check_raphael(&full(&dual), Profile::RaphaelDual).is_ok());
        assert!(check_raphael(&full(retrofit), Profile::RaphaelDual).is_err());
        assert!(check_raphael(&full(&dual), Profile::RaphaelRetrofit).is_err());
        assert!(check_raphael(&full(stock), Profile::RaphaelDual).is_err());
        assert!(check_raphael(&skyward_with_config(&dual), Profile::RaphaelDual).is_err());
        let slotted = retrofit.replace("ab = false", "ab = true");
        assert!(check_raphael(&full(&slotted), Profile::RaphaelRetrofit).is_err());
        assert!(check_raphael(&skyward_for("ishtar"), Profile::RaphaelRetrofit).is_err());

        let mut config = skyward_config::DeviceConfig::parse(&dual).unwrap();
        assert_eq!(Profile::for_device(&config), Profile::RaphaelDual);
        config.raphael_retrofit = false;
        config.standalone_vendor = true;
        assert_eq!(Profile::for_device(&config), Profile::RaphaelDual);
    }

    /// Recovery partitions of `size` bytes holding `a` and `b`.
    fn partitions(a: &[u8], b: &[u8], size: usize) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, image) in [("recovery_a", a), ("recovery_b", b)] {
            let mut bytes = image.to_vec();
            bytes.resize(size, 0);
            std::fs::write(dir.path().join(name), bytes).unwrap();
        }
        dir
    }

    #[test]
    fn the_build_goes_where_the_phone_starts_next_and_where_skyward_is() {
        let (skyward, stock) = (skyward_for("ishtar"), recovery(false));
        let size = skyward.len().max(stock.len()) + 4096;
        assert_eq!(slots(partitions(&skyward, &stock, size).path(), Slot::A).unwrap(), [Slot::A]);
        assert_eq!(slots(partitions(&skyward, &skyward, size).path(), Slot::A).unwrap(), [Slot::A, Slot::B], "an older build in the other slot");
        assert_eq!(slots(partitions(&stock, &skyward, size).path(), Slot::A).unwrap(), [Slot::A, Slot::B], "Skyward started without being flashed");
        assert_eq!(slots(partitions(&stock, &stock, size).path(), Slot::B).unwrap(), [Slot::B]);
    }

    #[test]
    fn the_build_is_written_and_read_back() {
        let (older, newer, stock) = (recovery(true), skyward_for("ishtar"), recovery(false));
        let size = older.len().max(newer.len()) + 4096;
        let dir = partitions(&older, &stock, size);
        let mut told = Vec::new();
        write(dir.path(), &newer, &[Slot::A], &mut |done, total| told.push((done, total))).unwrap();
        let total = 2 * newer.len() as u64;
        assert_eq!(told.last(), Some(&(total, total)), "written and read back");
        assert_eq!(&std::fs::read(dir.path().join("recovery_a")).unwrap()[..newer.len()], &newer[..]);
        assert_eq!(&std::fs::read(dir.path().join("recovery_b")).unwrap()[..stock.len()], &stock[..], "the other slot left alone");
    }
}
