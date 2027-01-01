use abootimg_oxide::{binrw::io::Cursor, Header, HeaderV0, HeaderV0Versioned, HeaderV3, OsVersionPatch};
use anyhow::{anyhow, bail, ensure, Context, Result};
use sha1::{Digest, Sha1};
use std::fs;
use std::path::Path;

const PAGE: usize = 4096;

/// Future OS version and patch month (`99.87.36`, `2099-12`) for universal
/// recovery images so Keymaster TA treats any installed ROM's key blob as an
/// in-memory upgrade rather than rejecting a downgrade.
pub const UNIVERSAL_RECOVERY_OS_VERSION_PATCH: u32 = 0xc75d263c;

enum Layout {
    Modern(HeaderV3),
    Legacy { header: HeaderV0, second: Vec<u8>, dtbo: Vec<u8>, dtb: Vec<u8> },
}

/// An Android boot image split into its header, kernel and ramdisk. Legacy
/// v0/v1/v2 layouts also carry a second stage, optional recovery DTBO (v1+),
/// and optional DTB (v2).
pub struct BootImage {
    layout: Layout,
    pub kernel: Vec<u8>,
    pub ramdisk: Vec<u8>,
}

fn section(bytes: &[u8], at: usize, len: u32, what: &str) -> Result<Vec<u8>> {
    let end = at.checked_add(len as usize).with_context(|| format!("{what} offset overflow"))?;
    bytes.get(at..end).map(<[u8]>::to_vec).ok_or_else(|| anyhow!("{what} runs past the end of the image"))
}

impl BootImage {
    pub fn new(header: HeaderV3, kernel: Vec<u8>, ramdisk: Vec<u8>) -> Self {
        Self { layout: Layout::Modern(header), kernel, ramdisk }
    }

    pub fn header_version(&self) -> u32 {
        match &self.layout {
            Layout::Modern(h) => h.header_version(),
            Layout::Legacy { header, .. } => header.header_version(),
        }
    }

    pub fn replace_v1_recovery_payload(&mut self, kernel: Vec<u8>, table: Vec<u8>) -> Result<()> {
        let Layout::Legacy { second, dtbo, .. } = &mut self.layout else {
            bail!("replacement requires a v1 recovery image");
        };
        ensure!(second.is_empty(), "unexpected v1 second-stage image");
        ensure!(!kernel.is_empty() && !table.is_empty(), "empty recovery payload");
        self.kernel = kernel;
        *dtbo = table;
        Ok(())
    }

    pub fn os_version_patch(&self) -> impl std::fmt::Debug + '_ {
        match &self.layout {
            Layout::Modern(h) => &h.osversionpatch,
            Layout::Legacy { header, .. } => &header.osversionpatch,
        }
    }

    pub fn copy_recovery_version_from(&mut self, reference: &Self) -> Result<()> {
        ensure!(self.header_version() == 1 && reference.header_version() == 1,
            "copying the recovery version requires two v1 boot headers");
        let (Layout::Legacy { header, .. }, Layout::Legacy { header: source, .. }) =
            (&mut self.layout, &reference.layout) else { unreachable!() };
        header.osversionpatch = source.osversionpatch;
        Ok(())
    }

    /// Set a v1 recovery header's OS version and patch month to the universal
    /// future declaration (`99.87.36`, `2099-12`) so TrustZone allows in-memory
    /// Keymaster key upgrades for any installed ROM without modifying keys on disk.
    pub fn set_universal_recovery_version(&mut self) -> Result<()> {
        ensure!(self.header_version() == 1, "expected a v1 recovery image");
        let Layout::Legacy { header, .. } = &mut self.layout else { unreachable!() };
        header.osversionpatch = OsVersionPatch(UNIVERSAL_RECOVERY_OS_VERSION_PATCH);
        Ok(())
    }

    /// Match a v1 recovery to an installed ROM's legacy boot header without
    /// importing any of that image's payload or boot arguments.
    pub fn copy_recovery_version_from_rom_boot(&mut self, mut boot: impl std::io::Read + std::io::Seek) -> Result<()> {
        ensure!(self.header_version() == 1, "expected a v1 recovery image");
        let Header::V0(source) = Header::parse(&mut boot).context("read the ROM boot header")? else {
            bail!("expected a legacy ROM boot header");
        };
        ensure!(source.osversionpatch.0 >> 11 != 0 && (1..=12).contains(&(source.osversionpatch.0 & 15)),
            "ROM boot does not declare an OS version and patch month");
        let Layout::Legacy { header, .. } = &mut self.layout else { unreachable!() };
        header.osversionpatch = source.osversionpatch;
        Ok(())
    }

    pub fn cmdline(&self) -> Result<String> {
        match &self.layout {
            Layout::Modern(header) => {
                let bytes = header.cmdline.as_slice();
                let end = bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len());
                Ok(std::str::from_utf8(&bytes[..end]).context("read boot cmdline")?.to_string())
            }
            Layout::Legacy { header, .. } => {
                let bytes = header.cmdline.as_slice();
                let (part1, part2) = bytes.split_at(512);
                let end1 = part1.iter().position(|&b| b == 0).unwrap_or(part1.len());
                let end2 = part2.iter().position(|&b| b == 0).unwrap_or(part2.len());
                let s1 = std::str::from_utf8(&part1[..end1]).context("read boot cmdline")?;
                let s2 = std::str::from_utf8(&part2[..end2]).context("read boot extra_cmdline")?;
                if s2.is_empty() {
                    Ok(s1.to_string())
                } else if end1 == part1.len() || s1.is_empty() || s1.ends_with(' ') || s2.starts_with(' ') {
                    Ok(format!("{s1}{s2}"))
                } else {
                    Ok(format!("{s1} {s2}"))
                }
            }
        }
    }

    pub fn update_cmdline(&mut self, update: impl FnOnce(&str) -> Result<Option<String>>) -> Result<()> {
        let original = self.cmdline()?;
        if let Some(replacement) = update(&original)? {
            ensure!(!replacement.contains('\0'), "invalid boot cmdline contents");
            match &mut self.layout {
                Layout::Modern(header) => {
                    let target = header.cmdline.as_mut_slice();
                    ensure!(replacement.len() < target.len(), "boot cmdline exceeds {} bytes", target.len() - 1);
                    target.fill(0);
                    target[..replacement.len()].copy_from_slice(replacement.as_bytes());
                }
                Layout::Legacy { header, .. } => {
                    let target = header.cmdline.as_mut_slice();
                    target.fill(0);
                    let raw = replacement.as_bytes();
                    if raw.len() < 512 {
                        target[..raw.len()].copy_from_slice(raw);
                    } else {
                        // Split across `cmdline` (512 B) and `extra_cmdline` (1024 B)
                        // at a whitespace boundary <= 511 so every bootloader sees
                        // two clean NUL-terminated C strings.
                        let split = raw[..512]
                            .iter()
                            .rposition(|&b| b == b' ')
                            .filter(|&pos| pos > 0)
                            .unwrap_or(511);
                        let part1 = &raw[..split];
                        let part2 = raw[split..].strip_prefix(b" ").unwrap_or(&raw[split..]);
                        ensure!(part1.len() < 512 && part2.len() < 1024, "legacy boot cmdline exceeds 1534 bytes");
                        target[..part1.len()].copy_from_slice(part1);
                        target[512..512 + part2.len()].copy_from_slice(part2);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn update_recovery_cmdline(&mut self, update: impl FnOnce(&str) -> Result<Option<String>>) -> Result<()> {
        ensure!(matches!(&self.layout, Layout::Legacy { header, .. } if header.header_version() == 1),
            "editing the recovery cmdline requires a v1 boot header");
        self.update_cmdline(update)
    }

    /// Patch device-tree fstab markers in the kernel payload and in a legacy
    /// v2 boot image's separate DTB section.
    pub fn patch_dt_fstab(&mut self) -> usize {
        let mut count = crate::kernel::patch_dt_fstab(&mut self.kernel);
        if let Layout::Legacy { dtb, .. } = &mut self.layout {
            count += crate::kernel::patch_dt_fstab(dtb);
        }
        count
    }

    /// Read any standard Android boot image (header versions 0, 1, 2, 3, or 4).
    pub fn read_any(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        Self::parse_any(&bytes).with_context(|| format!("read {}", path.display()))
    }

    /// Parse any standard Android boot image (header versions 0, 1, 2, 3, or 4).
    pub fn parse_any(bytes: &[u8]) -> Result<Self> {
        Self::parse_image(bytes, ParseMode::Any)
    }

    /// Read the image format used by standalone recovery partitions as well
    /// as modern images. Dual-system boot handling uses `parse` instead.
    pub fn read_recovery(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        Self::parse_recovery(&bytes).with_context(|| format!("read {}", path.display()))
    }

    pub fn parse_recovery(bytes: &[u8]) -> Result<Self> {
        Self::parse_image(bytes, ParseMode::Recovery)
    }

    pub fn read(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        BootImage::parse(&bytes).with_context(|| format!("read {}", path.display()))
    }

    /// The image `bytes` hold, as a partition holds it: the image, then
    /// whatever fills the partition after it.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        Self::parse_image(bytes, ParseMode::ModernOnly)
    }

    fn parse_image(bytes: &[u8], mode: ParseMode) -> Result<Self> {
        match Header::parse(&mut Cursor::new(bytes)).context("header")? {
            Header::V3(header) => {
                let kernel = section(bytes, HeaderV3::kernel_position(), header.kernel_size, "kernel")?;
                let ramdisk = section(bytes, header.ramdisk_position(), header.ramdisk_size, "ramdisk")?;
                Ok(Self::new(header, kernel, ramdisk))
            }
            Header::V0(header) if mode == ParseMode::Any => Self::parse_legacy(bytes, header),
            Header::V0(header) if mode == ParseMode::Recovery && header.header_version() == 1 => Self::parse_legacy(bytes, header),
            Header::V0(header) => bail!("unsupported boot image header version {} for this operation", header.header_version()),
        }
    }

    fn parse_legacy(bytes: &[u8], header: HeaderV0) -> Result<Self> {
        let page = header.page_size as usize;
        ensure!(page >= 2048 && page.is_power_of_two(), "invalid legacy page size {page}");
        let (recovery_dtbo_size, recovery_dtbo_addr, dtb_size) = match header.versioned {
            HeaderV0Versioned::V0 => (0, 0, 0),
            HeaderV0Versioned::V1 { recovery_dtbo_size, recovery_dtbo_addr } => (recovery_dtbo_size, recovery_dtbo_addr, 0),
            HeaderV0Versioned::V2 { recovery_dtbo_size, recovery_dtbo_addr, dtb_size, .. } => (recovery_dtbo_size, recovery_dtbo_addr, dtb_size),
        };
        let kernel_at = page;
        let ramdisk_at = after(kernel_at, header.kernel_size, page)?;
        let second_at = after(ramdisk_at, header.ramdisk_size, page)?;
        let dtbo_at = after(second_at, header.second_bootloader_size, page)?;
        let dtb_at = after(dtbo_at, recovery_dtbo_size, page)?;
        let kernel = section(bytes, kernel_at, header.kernel_size, "kernel")?;
        let ramdisk = section(bytes, ramdisk_at, header.ramdisk_size, "ramdisk")?;
        let second = section(bytes, second_at, header.second_bootloader_size, "second bootloader")?;
        let dtbo = if recovery_dtbo_size == 0 {
            Vec::new()
        } else {
            ensure!(recovery_dtbo_addr == dtbo_at as u64, "recovery DTBO offset does not match the image layout");
            section(bytes, dtbo_at, recovery_dtbo_size, "recovery DTBO")?
        };
        let dtb = if dtb_size == 0 {
            Vec::new()
        } else {
            section(bytes, dtb_at, dtb_size, "DTB")?
        };
        Ok(Self { layout: Layout::Legacy { header, second, dtbo, dtb }, kernel, ramdisk })
    }

    /// The image with sizes taken from its parts. A version 4 header keeps its
    /// version but carries no boot signature; unlocked bootloaders do not ask
    /// for one.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut header = match &self.layout {
            Layout::Modern(header) => header.clone(),
            Layout::Legacy { header, second, dtbo, dtb } => return self.to_legacy(header.clone(), second, dtbo, dtb),
        };
        header.kernel_size = u32::try_from(self.kernel.len()).context("kernel size")?;
        header.ramdisk_size = u32::try_from(self.ramdisk.len()).context("ramdisk size")?;
        header.v4_signature_size = header.v4_signature_size.map(|_| 0);
        let mut out = Vec::new();
        Header::V3(header).write(&mut out).context("write header")?;
        pad(&mut out);
        out.extend_from_slice(&self.kernel);
        pad(&mut out);
        out.extend_from_slice(&self.ramdisk);
        pad(&mut out);
        Ok(out)
    }

    fn to_legacy(&self, mut header: HeaderV0, second: &[u8], dtbo: &[u8], dtb: &[u8]) -> Result<Vec<u8>> {
        let page = header.page_size as usize;
        header.kernel_size = u32::try_from(self.kernel.len()).context("kernel size")?;
        header.ramdisk_size = u32::try_from(self.ramdisk.len()).context("ramdisk size")?;
        if header.ramdisk_size > 0 && header.ramdisk_addr == 0 {
            // Custom/AOSP SAR boot images with an empty ramdisk often pack
            // `ramdisk_addr = 0`. Qualcomm ABL rejects a non-empty ramdisk at
            // address 0 and drops straight to fastboot; restore the standard
            // AOSP/MIUI offset (`base + 0x0100_0000`, where `base = kernel_addr - 0x8000`).
            let base = header.kernel_addr.saturating_sub(0x0000_8000);
            header.ramdisk_addr = base.wrapping_add(0x0100_0000);
        }
        if header.ramdisk_size > 0 && header.second_bootloader_addr == 0 && header.header_version() <= 2 {
            let base = header.kernel_addr.saturating_sub(0x0000_8000);
            header.second_bootloader_addr = base.wrapping_add(0x00f0_0000);
        }
        header.second_bootloader_size = u32::try_from(second.len()).context("second bootloader size")?;
        let ramdisk_at = after(page, header.kernel_size, page)?;
        let second_at = after(ramdisk_at, header.ramdisk_size, page)?;
        let dtbo_at = after(second_at, header.second_bootloader_size, page)?;
        let mut sections: Vec<&[u8]> = vec![self.kernel.as_slice(), self.ramdisk.as_slice(), second];
        match header.versioned {
            HeaderV0Versioned::V0 => {}
            HeaderV0Versioned::V1 { .. } => {
                header.versioned = HeaderV0Versioned::V1 {
                    recovery_dtbo_size: u32::try_from(dtbo.len()).context("recovery DTBO size")?,
                    recovery_dtbo_addr: if dtbo.is_empty() { 0 } else { dtbo_at as u64 },
                };
                sections.push(dtbo);
            }
            HeaderV0Versioned::V2 { dtb_addr, .. } => {
                header.versioned = HeaderV0Versioned::V2 {
                    recovery_dtbo_size: u32::try_from(dtbo.len()).context("recovery DTBO size")?,
                    recovery_dtbo_addr: if dtbo.is_empty() { 0 } else { dtbo_at as u64 },
                    dtb_size: u32::try_from(dtb.len()).context("DTB size")?,
                    dtb_addr,
                };
                sections.push(dtbo);
                sections.push(dtb);
            }
        }
        let mut id = Sha1::new();
        for section in &sections {
            id.update(section);
            id.update(u32::try_from(section.len())?.to_le_bytes());
        }
        header.hash_digest = [0; 32];
        header.hash_digest[..20].copy_from_slice(&id.finalize());
        let mut out = Vec::new();
        Header::V0(header).write(&mut out).context("write legacy header")?;
        out.resize(page, 0);
        for section in sections {
            out.extend_from_slice(section);
            out.resize(out.len().next_multiple_of(page), 0);
        }
        Ok(out)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParseMode {
    ModernOnly,
    Recovery,
    Any,
}

fn after(at: usize, size: u32, page: usize) -> Result<usize> {
    (size as usize).checked_next_multiple_of(page).and_then(|size| at.checked_add(size)).context("v1 section offset overflow")
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().div_ceil(PAGE) * PAGE, 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_boot_with_zero_ramdisk_addr_gets_default_offset_when_ramdisk_added() {
        let mut stock = vec![0; PAGE * 2];
        stock[..8].copy_from_slice(b"ANDROID!");
        for (at, value) in [
            (8, 4u32),           // kernel_size
            (12, 0x0000_8000),   // kernel_addr
            (16, 0),             // ramdisk_size
            (20, 0),             // ramdisk_addr (zero, as in Flyme10/crDroid SAR boots)
            (36, PAGE as u32),   // page_size
            (40, 1),             // header_version
            (1644, 1648),        // header_size
        ] {
            stock[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        stock[PAGE..PAGE + 4].copy_from_slice(b"KERN");
        let mut img = BootImage::parse_any(&stock).unwrap();
        img.ramdisk = b"ramdisk-bytes".to_vec();
        let out = img.to_bytes().unwrap();
        let ramdisk_addr = u32::from_le_bytes(out[20..24].try_into().unwrap());
        assert_eq!(ramdisk_addr, 0x0100_0000);
    }

    #[test]
    fn v1_recovery_moves_the_dtbo_and_updates_the_id_when_the_ramdisk_grows() {
        let mut stock = vec![0; PAGE * 5];
        stock[..8].copy_from_slice(b"ANDROID!");
        for (at, value) in [(8, 3u32), (16, 3), (24, 6), (36, PAGE as u32), (40, 1), (1632, 4), (1644, 1648)] {
            stock[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        stock[1636..1644].copy_from_slice(&((PAGE * 4) as u64).to_le_bytes());
        stock[PAGE..PAGE + 3].copy_from_slice(b"elf");
        stock[PAGE * 2..PAGE * 2 + 3].copy_from_slice(b"old");
        stock[PAGE * 3..PAGE * 3 + 6].copy_from_slice(b"second");
        stock[PAGE * 4..PAGE * 4 + 4].copy_from_slice(b"dtbo");
        assert!(BootImage::parse(&stock).is_err(), "dual-system code must still refuse v1");
        assert!(BootImage::parse_image(&stock[..PAGE * 4 + 3], ParseMode::Recovery).is_err(), "truncated DTBO");
        let mut image = BootImage::parse_image(&stock, ParseMode::Recovery).unwrap();
        image.ramdisk = vec![b'R'; PAGE + 1];
        let bytes = image.to_bytes().unwrap();
        assert_eq!(u64::from_le_bytes(bytes[1636..1644].try_into().unwrap()), (PAGE * 5) as u64);
        assert_eq!(&bytes[PAGE * 4..PAGE * 4 + 6], b"second");
        assert_eq!(&bytes[PAGE * 5..PAGE * 5 + 4], b"dtbo");
        assert_eq!(&bytes[576..596], &[151, 33, 241, 101, 237, 58, 186, 27, 107, 100, 254, 135, 30, 218, 25, 45, 99, 203, 35, 219]);
        assert_eq!(BootImage::parse_image(&bytes, ParseMode::Recovery).unwrap().ramdisk, image.ramdisk);
    }

    #[test]
    fn v2_boot_preserves_dtb_and_updates_ramdisk_and_cmdline() -> Result<()> {
        let mut stock = vec![0; PAGE * 5];
        stock[..8].copy_from_slice(b"ANDROID!");
        // kernel_size=4, ramdisk_size=3, second=0, page_size=4096, version=2, dtbo_size=0, header_size=1660, dtb_size=5
        for (at, value) in [(8, 4u32), (16, 3), (36, PAGE as u32), (40, 2), (1644, 1660), (1648, 5)] {
            stock[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        let dtb_addr = 0x01f0_0000u64;
        stock[1652..1660].copy_from_slice(&dtb_addr.to_le_bytes());
        let cmdline = b"console=ttyMSM0 skip_initramfs rootwait";
        stock[64..64 + cmdline.len()].copy_from_slice(cmdline);
        stock[PAGE..PAGE + 4].copy_from_slice(b"kern");
        stock[PAGE * 2..PAGE * 2 + 3].copy_from_slice(b"old");
        stock[PAGE * 3..PAGE * 3 + 5].copy_from_slice(b"dtb!!");

        let mut image = BootImage::parse_any(&stock)?;
        assert_eq!(image.header_version(), 2);
        assert_eq!(image.cmdline()?, "console=ttyMSM0 skip_initramfs rootwait");
        image.ramdisk = vec![b'N'; PAGE + 16];
        image.update_cmdline(|s| Ok(Some(s.replace("skip_initramfs ", ""))))?;
        let out = image.to_bytes()?;

        let reparsed = BootImage::parse_any(&out)?;
        assert_eq!(reparsed.header_version(), 2);
        assert_eq!(reparsed.kernel, b"kern");
        assert_eq!(reparsed.ramdisk, vec![b'N'; PAGE + 16]);
        assert_eq!(reparsed.cmdline()?, "console=ttyMSM0 rootwait");
        // DTB shifted by one page because ramdisk grew to 2 pages, and dtb_addr preserved.
        assert_eq!(&out[PAGE * 4..PAGE * 4 + 5], b"dtb!!");
        assert_eq!(u64::from_le_bytes(out[1652..1660].try_into().unwrap()), dtb_addr);
        Ok(())
    }

    #[test]
    fn patches_fstab_marker_in_legacy_v2_dtb_section() -> Result<()> {
        let marker = b"android,fstab\0";
        let page = PAGE;
        let mut stock = vec![0; page * 5];
        stock[..8].copy_from_slice(b"ANDROID!");
        for (at, value) in [
            (8, marker.len() as u32),
            (16, 0u32),
            (36, page as u32),
            (40, 2u32),
            (1644, 1660u32),
            (1648, marker.len() as u32),
        ] {
            stock[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        stock[page..page + marker.len()].copy_from_slice(marker);
        stock[page * 2..page * 2 + marker.len()].copy_from_slice(marker);

        let mut image = BootImage::parse_any(&stock)?;
        assert_eq!(image.patch_dt_fstab(), 2);
        let output = image.to_bytes()?;
        assert!(output.windows(b"skyward,fstab\0".len()).any(|part| part == b"skyward,fstab\0"));
        assert!(!output.windows(b"android,fstab\0".len()).any(|part| part == b"android,fstab\0"));
        Ok(())
    }

    #[test]
    fn copying_the_stock_recovery_version_preserves_the_base_payload() {
        let mut base = vec![0; PAGE * 3];
        base[..8].copy_from_slice(b"ANDROID!");
        for (offset, value) in [(8, 3u32), (16, 3), (36, PAGE as u32), (40, 1), (44, 0xc75d263c), (1644, 1648)] {
            base[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        base[PAGE..PAGE + 3].copy_from_slice(b"elf");
        base[PAGE * 2..PAGE * 2 + 3].copy_from_slice(b"old");
        let mut raw_reference = base.clone();
        raw_reference[44..48].copy_from_slice(&0x1600015au32.to_le_bytes());
        raw_reference[PAGE..PAGE + 3].copy_from_slice(b"new");
        let reference = BootImage::parse_recovery(&raw_reference).unwrap();
        let mut destination = BootImage::parse_recovery(&base).unwrap();
        destination.copy_recovery_version_from(&reference).unwrap();
        let output = destination.to_bytes().unwrap();
        assert_eq!(&output[44..48], &raw_reference[44..48]);
        assert_eq!(&output[PAGE..PAGE + 3], b"elf");
        assert_eq!(&output[PAGE * 2..PAGE * 2 + 3], b"old");
    }

    #[test]
    fn v1_recovery_can_take_its_version_from_a_v2_rom_boot() -> Result<()> {
        let mut raw = vec![0; PAGE * 3];
        raw[..8].copy_from_slice(b"ANDROID!");
        for (offset, value) in [(8, 3u32), (16, 3), (36, PAGE as u32), (40, 1), (44, 0x1600015a), (1644, 1648)] {
            raw[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let mut recovery = BootImage::parse_recovery(&raw)?;
        let base = recovery.to_bytes()?;
        let mut boot = raw[..PAGE].to_vec();
        boot[40..44].copy_from_slice(&2u32.to_le_bytes());
        boot[44..48].copy_from_slice(&0x220001aau32.to_le_bytes());
        boot[1644..1648].copy_from_slice(&1660u32.to_le_bytes());
        recovery.copy_recovery_version_from_rom_boot(Cursor::new(&boot))?;
        let mut expected = base;
        expected[44..48].copy_from_slice(&boot[44..48]);
        assert_eq!(recovery.to_bytes()?, expected);

        boot[44..48].fill(0);
        assert!(recovery.copy_recovery_version_from_rom_boot(Cursor::new(&boot)).is_err());
        recovery.set_universal_recovery_version()?;
        let updated = recovery.to_bytes()?;
        assert_eq!(&updated[44..48], &UNIVERSAL_RECOVERY_OS_VERSION_PATCH.to_le_bytes());
        Ok(())
    }

    #[test]
    fn repacking_a_v1_cmdline_clears_the_old_bytes_and_keeps_the_payload() -> Result<()> {
        let mut raw = vec![0; PAGE * 3];
        raw[..8].copy_from_slice(b"ANDROID!");
        for (offset, value) in [(8, 3u32), (16, 3), (36, PAGE as u32), (40, 1), (1644, 1648)] {
            raw[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let inherited = b"quiet androidboot.super_partition=system buildvariant=eng";
        raw[64..64 + inherited.len()].copy_from_slice(inherited);
        raw[PAGE..PAGE + 3].copy_from_slice(b"elf");
        raw[PAGE * 2..PAGE * 2 + 3].copy_from_slice(b"rd!");
        let mut image = BootImage::parse_recovery(&raw)?;
        image.update_recovery_cmdline(|original| {
            assert_eq!(original.as_bytes(), inherited);
            Ok(Some("quiet buildvariant=eng".into()))
        })?;
        let output = image.to_bytes()?;
        let mut reparsed = BootImage::parse_recovery(&output)?;
        reparsed.update_recovery_cmdline(|published| {
            assert_eq!(published, "quiet buildvariant=eng");
            Ok(None)
        })?;
        assert_eq!(reparsed.kernel, b"elf");
        assert_eq!(reparsed.ramdisk, b"rd!");
        Ok(())
    }

    #[test]
    fn legacy_boot_supports_split_cmdline_and_extra_cmdline() -> Result<()> {
        let mut raw = vec![0; PAGE * 3];
        raw[..8].copy_from_slice(b"ANDROID!");
        for (offset, value) in [(8, 4u32), (16, 0), (36, PAGE as u32), (40, 2), (1644, 1660)] {
            raw[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let first = b"console=ttyMSM0 quiet";
        let extra = b"androidboot.hardware=qcom";
        raw[64..64 + first.len()].copy_from_slice(first);
        // HeaderV0 extra_cmdline starts at offset 608 (64 + 512 + 32).
        raw[608..608 + extra.len()].copy_from_slice(extra);
        raw[PAGE..PAGE + 4].copy_from_slice(b"kern");

        let mut img = BootImage::parse_any(&raw)?;
        assert_eq!(img.cmdline()?, "console=ttyMSM0 quiet androidboot.hardware=qcom");

        let long_cmd = format!(
            "{} androidboot.android_dt_dir=/skyward_dt/",
            vec!["androidboot.flag=value1234567890"; 20].join(" ")
        );
        assert!(long_cmd.len() > 512);
        img.update_cmdline(|_| Ok(Some(long_cmd.clone())))?;
        let out = img.to_bytes()?;
        let reparsed = BootImage::parse_any(&out)?;
        assert_eq!(reparsed.cmdline()?, long_cmd);
        Ok(())
    }
}
