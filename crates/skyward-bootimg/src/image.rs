use abootimg_oxide::{binrw::io::Cursor, Header, HeaderV0, HeaderV0Versioned, HeaderV3};
use anyhow::{anyhow, bail, ensure, Context, Result};
use sha1::{Digest, Sha1};
use std::fs;
use std::path::Path;

const PAGE: usize = 4096;

enum Layout {
    Modern(HeaderV3),
    Legacy { header: HeaderV0, second: Vec<u8>, dtbo: Vec<u8> },
}

/// An Android boot image split into its header, kernel and ramdisk. The
/// v1 recovery layout also carries a second stage and an embedded DTBO.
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

    pub fn update_recovery_cmdline(&mut self, update: impl FnOnce(&str) -> Result<Option<String>>) -> Result<()> {
        let Layout::Legacy { header, .. } = &mut self.layout else {
            bail!("editing the recovery cmdline requires a v1 boot header");
        };
        let end = header.cmdline.iter().position(|&byte| byte == 0).unwrap_or(header.cmdline.len());
        ensure!(header.cmdline[end..].iter().all(|&byte| byte == 0), "unsupported split recovery cmdline");
        let original = std::str::from_utf8(&header.cmdline[..end]).context("read recovery cmdline")?;
        if let Some(replacement) = update(original)? {
            ensure!(replacement.len() < header.cmdline.len() && !replacement.contains('\0'), "invalid recovery cmdline length or contents");
            header.cmdline.fill(0);
            header.cmdline[..replacement.len()].copy_from_slice(replacement.as_bytes());
        }
        Ok(())
    }

    /// Read the image format used by standalone recovery partitions as well
    /// as modern images. Dual-system boot handling uses `parse` instead.
    pub fn read_recovery(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        Self::parse_recovery(&bytes).with_context(|| format!("read {}", path.display()))
    }

    pub fn parse_recovery(bytes: &[u8]) -> Result<Self> {
        Self::parse_image(bytes, true)
    }

    pub fn read(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        BootImage::parse(&bytes).with_context(|| format!("read {}", path.display()))
    }

    /// The image `bytes` hold, as a partition holds it: the image, then
    /// whatever fills the partition after it.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        Self::parse_image(bytes, false)
    }

    fn parse_image(bytes: &[u8], recovery: bool) -> Result<Self> {
        match Header::parse(&mut Cursor::new(bytes)).context("header")? {
            Header::V3(header) => {
                let kernel = section(bytes, HeaderV3::kernel_position(), header.kernel_size, "kernel")?;
                let ramdisk = section(bytes, header.ramdisk_position(), header.ramdisk_size, "ramdisk")?;
                Ok(Self::new(header, kernel, ramdisk))
            }
            Header::V0(header) if recovery && header.header_version() == 1 => Self::parse_v1(bytes, header),
            Header::V0(header) => bail!("unsupported boot image header version {} for this operation", header.header_version()),
        }
    }

    fn parse_v1(bytes: &[u8], header: HeaderV0) -> Result<Self> {
        let page = header.page_size as usize;
        ensure!(page >= 2048 && page.is_power_of_two(), "invalid v1 page size {page}");
        let HeaderV0Versioned::V1 { recovery_dtbo_size, recovery_dtbo_addr } = header.versioned else { unreachable!() };
        let kernel_at = page;
        let ramdisk_at = after(kernel_at, header.kernel_size, page)?;
        let second_at = after(ramdisk_at, header.ramdisk_size, page)?;
        let dtbo_at = after(second_at, header.second_bootloader_size, page)?;
        let kernel = section(bytes, kernel_at, header.kernel_size, "kernel")?;
        let ramdisk = section(bytes, ramdisk_at, header.ramdisk_size, "ramdisk")?;
        let second = section(bytes, second_at, header.second_bootloader_size, "second bootloader")?;
        let dtbo = if recovery_dtbo_size == 0 {
            Vec::new()
        } else {
            ensure!(recovery_dtbo_addr == dtbo_at as u64, "v1 recovery DTBO offset does not match the image layout");
            section(bytes, dtbo_at, recovery_dtbo_size, "recovery DTBO")?
        };
        Ok(Self { layout: Layout::Legacy { header, second, dtbo }, kernel, ramdisk })
    }

    /// The image with sizes taken from its parts. A version 4 header keeps its
    /// version but carries no boot signature; unlocked bootloaders do not ask
    /// for one.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut header = match &self.layout {
            Layout::Modern(header) => header.clone(),
            Layout::Legacy { header, second, dtbo } => return self.to_v1(header.clone(), second, dtbo),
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

    fn to_v1(&self, mut header: HeaderV0, second: &[u8], dtbo: &[u8]) -> Result<Vec<u8>> {
        let page = header.page_size as usize;
        header.kernel_size = u32::try_from(self.kernel.len()).context("kernel size")?;
        header.ramdisk_size = u32::try_from(self.ramdisk.len()).context("ramdisk size")?;
        let ramdisk_at = after(page, header.kernel_size, page)?;
        let second_at = after(ramdisk_at, header.ramdisk_size, page)?;
        let dtbo_at = after(second_at, header.second_bootloader_size, page)?;
        header.versioned = HeaderV0Versioned::V1 {
            recovery_dtbo_size: u32::try_from(dtbo.len()).context("recovery DTBO size")?,
            recovery_dtbo_addr: if dtbo.is_empty() { 0 } else { dtbo_at as u64 },
        };
        let mut id = Sha1::new();
        for section in [self.kernel.as_slice(), self.ramdisk.as_slice(), second, dtbo] {
            id.update(section);
            id.update(u32::try_from(section.len())?.to_le_bytes());
        }
        header.hash_digest = [0; 32];
        header.hash_digest[..20].copy_from_slice(&id.finalize());
        let mut out = Vec::new();
        Header::V0(header).write(&mut out).context("write v1 header")?;
        out.resize(page, 0);
        for section in [self.kernel.as_slice(), self.ramdisk.as_slice(), second, dtbo] {
            out.extend_from_slice(section);
            out.resize(out.len().next_multiple_of(page), 0);
        }
        Ok(out)
    }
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
        assert!(BootImage::parse_image(&stock[..PAGE * 4 + 3], true).is_err(), "truncated DTBO");
        let mut image = BootImage::parse_image(&stock, true).unwrap();
        image.ramdisk = vec![b'R'; PAGE + 1];
        let bytes = image.to_bytes().unwrap();
        assert_eq!(u64::from_le_bytes(bytes[1636..1644].try_into().unwrap()), (PAGE * 5) as u64);
        assert_eq!(&bytes[PAGE * 4..PAGE * 4 + 6], b"second");
        assert_eq!(&bytes[PAGE * 5..PAGE * 5 + 4], b"dtbo");
        assert_eq!(&bytes[576..596], &[151, 33, 241, 101, 237, 58, 186, 27, 107, 100, 254, 135, 30, 218, 25, 45, 99, 203, 35, 219]);
        assert_eq!(BootImage::parse_image(&bytes, true).unwrap().ramdisk, image.ramdisk);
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
}
