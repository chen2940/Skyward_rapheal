use anyhow::{Context, Result, ensure};
use skyward_bootimg::Ramdisk;
use std::{fs, path::Path};

const MAX_BYTES: usize = 16 * 1024 * 1024;

pub fn pack(ramdisk: &mut Ramdisk, source: &Path) -> Result<()> {
    let names = ["tfa98xx.cnt".to_owned(), "adsp.mdt".to_owned()]
        .into_iter().chain((0..14).map(|index| format!("adsp.b{index:02}")));
    let mut total = 0;
    for name in names {
        let path = source.join(&name);
        let info = fs::symlink_metadata(&path).with_context(|| format!("read {}", path.display()))?;
        ensure!(info.is_file() && info.len() != 0 && info.len() <= (MAX_BYTES - total) as u64,
            "invalid Raphael media firmware: {name}");
        let data = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        ensure!(!data.is_empty() && data.len() <= MAX_BYTES - total, "invalid Raphael media firmware: {name}");
        ensure!(name != "adsp.mdt" || data.starts_with(b"\x7fELF"), "invalid Raphael ADSP header");
        ensure!(name != "tfa98xx.cnt" || (data.starts_with(b"PM") && data.windows(7).any(|bytes| bytes == b"TFA9874")),
            "invalid Raphael TFA9874 container");
        total += data.len();
        ramdisk.add(&format!("system/etc/firmware/{name}"), 0o644, data)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_only_the_expected_firmware_and_rejects_incomplete_sets() -> Result<()> {
        let staged = tempfile::tempdir()?;
        let source = staged.path();
        fs::write(source.join("adsp.mdt"), b"\x7fELF")?;
        fs::write(source.join("tfa98xx.cnt"), b"PM\0TFA9874")?;
        for index in 0..14 { fs::write(source.join(format!("adsp.b{index:02}")), b"segment")?; }
        fs::write(source.join("unrelated.bin"), b"unrelated")?;
        let mut ramdisk = Ramdisk { entries: Vec::new() };
        pack(&mut ramdisk, source)?;
        assert_eq!(ramdisk.entries.iter().filter(|entry| entry.name.starts_with("system/etc/firmware/")).count(), 16);
        assert_eq!(ramdisk.find("system/etc/firmware/tfa98xx.cnt").unwrap().data, b"PM\0TFA9874");
        fs::remove_file(source.join("adsp.b13"))?;
        assert!(pack(&mut Ramdisk { entries: Vec::new() }, source).is_err());
        Ok(())
    }
}
