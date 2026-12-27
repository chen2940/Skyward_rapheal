use abootimg_oxide::Header;
use anyhow::{Context, Result, ensure};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};

const MAX_KERNEL: u64 = 128 << 20;
const BANNER: &[u8] = b"Linux version ";
const MAX_RELEASE: usize = 64;
const SKIP_INITRAMFS: &[u8] = b"skip_initramfs";
const WANT_INITRAMFS: &[u8] = b"want_initramfs";
const DT_ANDROID_FSTAB: &[u8] = b"android,fstab\0";
const DT_SKYWARD_FSTAB: &[u8] = b"skyward,fstab\0";
const UNCOMPRESSED_COMPRESS_THRESHOLD: usize = 40 << 20;

/// Compress an oversized Qualcomm `UNCOMPRESSED_IMG`-wrapped ARM64 kernel
/// (`> 40 MiB`, such as Flyme 10's 46.1 MiB kernel + DTBs) into a standard
/// gzip-compressed `Image.gz` + appended DTBs. Qualcomm SM8150 ABL rejects
/// uncompressed kernels whose `KernelLoadAddr + KernelSizeActual` exceeds
/// `DeviceTreeLoadAddr` (`~46 MiB`) with `EFI_INVALID_PARAMETER` and drops
/// straight to fastboot when a ramdisk is attached.
pub fn compress_large_uncompressed_kernel(kernel: &mut Vec<u8>) -> Result<bool> {
    compress_uncompressed_kernel_over(kernel, UNCOMPRESSED_COMPRESS_THRESHOLD)
}

fn compress_uncompressed_kernel_over(kernel: &mut Vec<u8>, threshold: usize) -> Result<bool> {
    const RAW_WRAPPER: &[u8; 16] = b"UNCOMPRESSED_IMG";
    if kernel.len() <= threshold || kernel.len() < 20 || &kernel[..16] != RAW_WRAPPER {
        return Ok(false);
    }
    let size = u32::from_le_bytes(kernel[16..20].try_into().unwrap()) as usize;
    let end = 20usize.checked_add(size).context("UNCOMPRESSED_IMG size overflow")?;
    ensure!(size >= 64 && end <= kernel.len(), "invalid UNCOMPRESSED_IMG payload size {size}");
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&kernel[20..end]).context("gzip-compress UNCOMPRESSED_IMG kernel")?;
    let mut out = enc.finish().context("finish gzip-compressed kernel")?;
    out.extend_from_slice(&kernel[end..]);
    *kernel = out;
    Ok(true)
}

/// Disable any device-tree `compatible = "android,fstab"` node in appended DTBs
/// (or separate v2 `dtb` section) by renaming `"android,fstab\0"` to
/// `"skyward,fstab\0"` (same length, so FDT offsets stay valid). This prevents
/// Android's `first_stage_init` from mounting physical `/vendor` from DT over
/// Skyward's secondary `dm-linear` `/vendor`.
pub fn patch_dt_fstab(bytes: &mut [u8]) -> usize {
    replace_bytes(bytes, DT_ANDROID_FSTAB, DT_SKYWARD_FSTAB)
}

/// Patch `skip_initramfs` -> `want_initramfs` inside an Android boot kernel
/// payload (handling raw Image, `UNCOMPRESSED_IMG` + DTB wrapper, gzip + DTB,
/// and LZ4 frame + DTB). Needed on A-only SAR devices (like Raphael) where the
/// bootloader unconditionally appends `skip_initramfs` to the kernel cmdline,
/// causing the kernel to ignore our patched ramdisk and boot physical `system`.
///
/// Returns `Ok(true)` if at least one occurrence was patched.
pub fn patch_skip_initramfs(kernel: &mut Vec<u8>) -> Result<bool> {
    const RAW_WRAPPER: &[u8; 16] = b"UNCOMPRESSED_IMG";
    if kernel.len() >= 20 && &kernel[..16] == RAW_WRAPPER {
        let size = u32::from_le_bytes(kernel[16..20].try_into().unwrap()) as usize;
        let end = 20usize.saturating_add(size).min(kernel.len());
        return Ok(replace_bytes(&mut kernel[20..end], SKIP_INITRAMFS, WANT_INITRAMFS) > 0);
    }
    if kernel.starts_with(&[0x1f, 0x8b]) {
        // Gzip-compressed Image, optionally followed by appended DTB(s).
        // Use BufReader + flate2::bufread::GzDecoder so the underlying slice
        // advances only to the exact end of the gzip member, preserving any
        // appended DTB bytes verbatim.
        let mut reader = kernel.as_slice();
        let mut decoder = flate2::bufread::GzDecoder::new(&mut reader);
        let mut raw = Vec::new();
        decoder.read_to_end(&mut raw).context("decompress gzip kernel")?;
        let trailing = reader;
        if replace_bytes(&mut raw, SKIP_INITRAMFS, WANT_INITRAMFS) == 0 {
            return Ok(false);
        }
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(&raw).context("recompress gzip kernel")?;
        let mut out = enc.finish().context("finish gzip kernel")?;
        out.extend_from_slice(trailing);
        *kernel = out;
        return Ok(true);
    }
    if kernel.starts_with(&[0x04, 0x22, 0x4d, 0x18]) {
        let mut cursor = Cursor::new(kernel.as_slice());
        let mut decoder = lz4_flex::frame::FrameDecoder::new(&mut cursor);
        let mut raw = Vec::new();
        decoder.read_to_end(&mut raw).context("decompress lz4 kernel")?;
        let consumed = cursor.position() as usize;
        let trailing = &kernel[consumed..];
        if replace_bytes(&mut raw, SKIP_INITRAMFS, WANT_INITRAMFS) == 0 {
            return Ok(false);
        }
        let mut enc = lz4_flex::frame::FrameEncoder::new(Vec::new());
        enc.write_all(&raw).context("recompress lz4 kernel")?;
        let mut out = enc.finish().context("finish lz4 kernel")?;
        out.extend_from_slice(trailing);
        *kernel = out;
        return Ok(true);
    }
    Ok(replace_bytes(kernel.as_mut_slice(), SKIP_INITRAMFS, WANT_INITRAMFS) > 0)
}

fn replace_bytes(haystack: &mut [u8], needle: &[u8], replacement: &[u8]) -> usize {
    debug_assert_eq!(needle.len(), replacement.len());
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    let mut count = 0;
    let mut i = 0;
    while i + needle.len() <= haystack.len() {
        if &haystack[i..i + needle.len()] == needle {
            haystack[i..i + needle.len()].copy_from_slice(replacement);
            count += 1;
            i += needle.len();
        } else {
            i += 1;
        }
    }
    count
}

pub fn kernel_reader(
    image: &mut (impl Read + Seek),
    offset: u64,
    length: u64,
) -> Result<Box<dyn Read + '_>> {
    const RAW_WRAPPER: &[u8; 16] = b"UNCOMPRESSED_IMG";
    image.seek(SeekFrom::Start(offset))?;
    let mut prefix = [0; 16];
    let prefix_len = length.min(prefix.len() as u64) as usize;
    image.read_exact(&mut prefix[..prefix_len])?;
    if prefix_len == prefix.len() && &prefix == RAW_WRAPPER && length >= 20 {
        let mut size = [0; 4];
        let mut payload = image.take(length - prefix.len() as u64);
        payload.read_exact(&mut size)?;
        let size = u64::from(u32::from_le_bytes(size));
        ensure!((64..=payload.limit()).contains(&size), "invalid wrapped ARM64 kernel size");
        return Ok(Box::new(payload.take(size)));
    }

    image.seek(SeekFrom::Start(offset))?;
    let payload = image.take(length);
    match &prefix[..prefix_len] {
        [0x1f, 0x8b, ..] => Ok(Box::new(flate2::read::GzDecoder::new(payload))),
        [0x04, 0x22, 0x4d, 0x18, ..] | [0x02, 0x21, 0x4c, 0x18, ..] =>
            Ok(Box::new(lz4_flex::frame::FrameDecoder::new(payload))),
        _ => Ok(Box::new(payload)),
    }
}

pub fn kernel_release(mut image: impl Read + Seek) -> Result<Option<String>> {
    let header = Header::parse(&mut image).context("read Android boot header")?;
    let offset = header.kernel_position();
    let length = u64::from(header.kernel_size());
    ensure!((2048..=65536).contains(&offset) && offset.is_power_of_two(), "invalid boot page size");
    ensure!((1..=MAX_KERNEL).contains(&length), "invalid boot kernel size");
    let end = offset as u64 + length;
    ensure!(image.seek(SeekFrom::End(0))? >= end, "truncated boot kernel");
    let reader = kernel_reader(&mut image, offset as u64, length)?;
    scan_release(reader.take(MAX_KERNEL))
}

fn scan_release(mut kernel: impl Read) -> Result<Option<String>> {
    let overlap = BANNER.len() + MAX_RELEASE + 1;
    let mut buffer = vec![0; 64 * 1024 + overlap];
    let mut tail = 0;
    loop {
        let read = kernel.read(&mut buffer[tail..])?;
        if read == 0 {
            return Ok(None);
        }
        let end = tail + read;
        for (start, marker) in buffer[..end].windows(BANNER.len()).enumerate() {
            if marker != BANNER {
                continue;
            }
            let rest = &buffer[start + BANNER.len()..end];
            let Some(space) = rest.iter().take(MAX_RELEASE + 1).position(|&byte| byte == b' ') else { continue };
            if rest.get(space + 1) != Some(&b'(') {
                continue;
            }
            let release = &rest[..space];
            if release.first().is_some_and(u8::is_ascii_digit) && release.contains(&b'.')
                && release.iter().all(|&byte| byte.is_ascii_graphic())
            {
                return Ok(Some(std::str::from_utf8(release)?.into()));
            }
        }
        tail = overlap.min(end);
        buffer.copy_within(end - tail..end, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::{Cursor, Write};

    #[test]
    fn reads_installed_release_across_buffers_and_ignores_ramdisk() -> Result<()> {
        let mut kernel = vec![0; 64 * 1024 - 5];
        kernel.extend_from_slice(b"Linux version 5.4.302-Raphael (builder@host) #1 SMP\n\0");
        let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
        gzip.write_all(&kernel)?;
        let mut lz4 = lz4_flex::frame::FrameEncoder::new(Vec::new());
        lz4.write_all(&kernel)?;
        let mut wrapped = b"UNCOMPRESSED_IMG".to_vec();
        wrapped.extend_from_slice(&(kernel.len() as u32).to_le_bytes());
        wrapped.extend_from_slice(&kernel);
        for payload in [kernel, gzip.finish()?, lz4.finish()?, wrapped] {
            let mut boot = image(1, 4096, &payload);
            assert_eq!(kernel_release(Cursor::new(&boot))?.as_deref(), Some("5.4.302-Raphael"));
            boot.pop();
            assert!(kernel_release(Cursor::new(&boot)).is_err());
        }
        let mut boot = image(4, 4096, &[0; 64]);
        boot.extend_from_slice(b"Linux version 6.12.1 (ramdisk@example)");
        assert_eq!(kernel_release(Cursor::new(boot))?, None);
        let boot = image(0, 2048, b"Linux version 4.14.190 (builder@host)");
        assert_eq!(kernel_release(Cursor::new(boot))?.as_deref(), Some("4.14.190"));
        Ok(())
    }

    #[test]
    fn patches_skip_initramfs_in_raw_wrapped_gzip_and_lz4_kernels() -> Result<()> {
        let orig = b"prefix\0skip_initramfs\0suffix".to_vec();
        let expected = b"prefix\0want_initramfs\0suffix".to_vec();

        // Raw
        let mut raw = orig.clone();
        assert!(patch_skip_initramfs(&mut raw)?);
        assert_eq!(raw, expected);
        assert!(!patch_skip_initramfs(&mut raw)?);

        // UNCOMPRESSED_IMG wrapper + trailing DTB
        let mut wrapped = b"UNCOMPRESSED_IMG".to_vec();
        wrapped.extend_from_slice(&(orig.len() as u32).to_le_bytes());
        wrapped.extend_from_slice(&orig);
        wrapped.extend_from_slice(b"DTB_TAIL");
        assert!(patch_skip_initramfs(&mut wrapped)?);
        assert_eq!(&wrapped[20..20 + expected.len()], expected.as_slice());
        assert_eq!(&wrapped[20 + expected.len()..], b"DTB_TAIL");

        // Gzip + trailing DTB
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(&orig)?;
        let mut gz_buf = gz.finish()?;
        gz_buf.extend_from_slice(b"DTB_TAIL");
        assert!(patch_skip_initramfs(&mut gz_buf)?);
        let mut reader = gz_buf.as_slice();
        let mut dec = flate2::bufread::GzDecoder::new(&mut reader);
        let mut out = Vec::new();
        dec.read_to_end(&mut out)?;
        assert_eq!(out, expected);
        assert_eq!(reader, b"DTB_TAIL");

        // LZ4 frame + trailing DTB
        let mut lz4 = lz4_flex::frame::FrameEncoder::new(Vec::new());
        lz4.write_all(&orig)?;
        let mut lz4_buf = lz4.finish()?;
        lz4_buf.extend_from_slice(b"DTB_TAIL");
        assert!(patch_skip_initramfs(&mut lz4_buf)?);
        let mut cursor = Cursor::new(lz4_buf.as_slice());
        let mut dec = lz4_flex::frame::FrameDecoder::new(&mut cursor);
        let mut out = Vec::new();
        dec.read_to_end(&mut out)?;
        assert_eq!(out, expected);
        assert_eq!(&lz4_buf[cursor.position() as usize..], b"DTB_TAIL");
        Ok(())
    }

    #[test]
    fn compresses_oversized_uncompressed_img_preserving_appended_dtb() -> Result<()> {
        let raw_img = vec![0x42u8; 1024];
        let mut wrapped = b"UNCOMPRESSED_IMG".to_vec();
        wrapped.extend_from_slice(&(raw_img.len() as u32).to_le_bytes());
        wrapped.extend_from_slice(&raw_img);
        wrapped.extend_from_slice(b"DTB_TAIL");

        // Below threshold: left untouched.
        let mut small = wrapped.clone();
        assert!(!compress_uncompressed_kernel_over(&mut small, 4096)?);
        assert_eq!(small, wrapped);

        // Above threshold: converted to gzip Image.gz + verbatim trailing DTB.
        let mut big = wrapped.clone();
        assert!(compress_uncompressed_kernel_over(&mut big, 512)?);
        assert!(big.starts_with(&[0x1f, 0x8b]));
        let mut reader = big.as_slice();
        let mut dec = flate2::bufread::GzDecoder::new(&mut reader);
        let mut out = Vec::new();
        dec.read_to_end(&mut out)?;
        assert_eq!(out, raw_img);
        assert_eq!(reader, b"DTB_TAIL");
        Ok(())
    }

    fn image(version: u32, page: usize, kernel: &[u8]) -> Vec<u8> {
        let mut boot = vec![0; page];
        boot[..8].copy_from_slice(b"ANDROID!");
        boot[8..12].copy_from_slice(&(kernel.len() as u32).to_le_bytes());
        boot[40..44].copy_from_slice(&version.to_le_bytes());
        if version < 3 {
            boot[36..40].copy_from_slice(&(page as u32).to_le_bytes());
            boot[1644..1648].copy_from_slice(&1648u32.to_le_bytes());
        } else {
            boot[20..24].copy_from_slice(&1584u32.to_le_bytes());
        }
        boot.extend_from_slice(kernel);
        boot
    }
}
