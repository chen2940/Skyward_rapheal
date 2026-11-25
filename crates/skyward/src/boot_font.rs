use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use skyward_config::BootFont;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

/// Read the exact range advertised by the recovery image and verify it before use.
fn read_font(boot: &Path, spec: &BootFont) -> Result<Vec<u8>> {
    let boot = File::open(boot).with_context(|| format!("open {}", boot.display()))?;
    let mut font = vec![0; spec.size];
    boot.read_exact_at(&mut font, spec.offset).context("read font from boot partition")?;
    let actual = hex::encode(Sha256::digest(&font));
    ensure!(actual.eq_ignore_ascii_case(&spec.sha256), "boot font SHA-256 mismatch");
    Ok(font)
}

#[cfg(target_os = "android")]
pub fn load(spec: &BootFont, run: &Path) -> Result<std::path::PathBuf> {
    let boot = Path::new(skyward_block::BY_NAME).join("boot");
    // Older recovery init exposes the same partition under bootdevice.
    let boot = if boot.exists() { boot } else { "/dev/block/bootdevice/by-name/boot".into() };
    let font = read_font(&boot, spec)?;
    let path = run.join("MiSansVF.ttf");
    std::fs::write(&path, font).with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
#[test]
fn accepts_the_paired_bytes_and_rejects_a_replaced_or_short_boot() {
    let boot = tempfile::NamedTempFile::new().unwrap();
    let font = b"test font";
    let spec = BootFont { offset: 4096, size: font.len(), sha256: hex::encode(Sha256::digest(font)) };
    assert!(read_font(boot.path(), &spec).is_err());
    boot.as_file().write_all_at(b"wrongfont", spec.offset).unwrap();
    assert!(read_font(boot.path(), &spec).is_err());
    boot.as_file().write_all_at(font, spec.offset).unwrap();
    assert_eq!(read_font(boot.path(), &spec).unwrap(), font);
}
