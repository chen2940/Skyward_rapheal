//! The footer a recovery image ends in for the bootloader to verify it by:
//! an unsigned vbmeta image holding the image's digest, laid out over the
//! whole partition as avbtool's `add_hash_footer --algorithm NONE` lays it.
//! An unlocked bootloader boots such an image whatever its digest; it gives
//! up on the whole slot when the footer at the partition's end points at
//! anything but a vbmeta image, as a stock footer left behind an image
//! written over the start of the partition does.

use anyhow::{ensure, Context, Result};
use std::io::{Read, Seek, SeekFrom};
use sha2::{Digest, Sha256};

/// The unit avbtool lays an image and its vbmeta image out in.
const BLOCK: usize = 4096;
const FOOTER_LEN: usize = 64;
const HEADER_LEN: usize = 256;
const TAG_HASH: u64 = 2;
const TAG_PROPERTY: u64 = 0;
const MAX_VBMETA_LEN: usize = 64 * 1024;
const BOOT_VERSION: &[u8] = b"com.android.build.boot.os_version";
const BOOT_PATCH: &[u8] = b"com.android.build.boot.security_patch";
const UNIVERSAL_BOOT_VERSION: &[u8] = b"99.87.36";
const UNIVERSAL_BOOT_PATCH: &[u8] = b"2099-12-31";
const RELEASE: &[u8] = b"skyward-pack";

/// `image` grown to fill a `partition_size`-byte partition named
/// `partition`: the image, its vbmeta image from the next block on, and the
/// footer locating that in the partition's last bytes, zeros between.
pub fn footed(image: &[u8], partition: &str, partition_size: usize, salt: &[u8], build_properties: &[u8], rollback_index: u64) -> Result<Vec<u8>> {
    let digest = Sha256::new().chain_update(salt).chain_update(image).finalize();
    let mut descriptors = hash_descriptor(image.len() as u64, partition, salt, &digest);
    descriptors.extend_from_slice(build_properties);
    let vbmeta = vbmeta(&descriptors, rollback_index);
    let offset = image.len().next_multiple_of(BLOCK);
    let end = offset + vbmeta.len().next_multiple_of(BLOCK);
    ensure!(
        end + BLOCK <= partition_size,
        "a {}-byte image and its vbmeta image do not fit a {partition_size}-byte {partition} partition beside its footer",
        image.len()
    );
    let mut out = Vec::with_capacity(partition_size);
    out.extend_from_slice(image);
    out.resize(offset, 0);
    out.extend_from_slice(&vbmeta);
    out.resize(partition_size - FOOTER_LEN, 0);
    out.extend_from_slice(b"AVBf");
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    for n in [image.len(), offset, vbmeta.len()] {
        out.extend_from_slice(&(n as u64).to_be_bytes());
    }
    out.resize(partition_size, 0);
    Ok(out)
}

fn stock_vbmeta(mut stock: impl Read + Seek, partition_size: usize) -> Result<Vec<u8>> {
    let footer_at = partition_size.checked_sub(FOOTER_LEN).context("truncated AVB footer")?;
    stock.seek(SeekFrom::Start(footer_at as u64))?;
    let mut footer = [0; FOOTER_LEN];
    stock.read_exact(&mut footer)?;
    ensure!(&footer[..12] == b"AVBf\0\0\0\x01\0\0\0\0", "unsupported stock AVB footer");
    let image_end = number(&footer, 12)?;
    let offset = number(&footer, 20)?;
    let size = number(&footer, 28)?;
    ensure!(
        image_end <= offset && (HEADER_LEN..=MAX_VBMETA_LEN).contains(&size)
            && offset.checked_add(size).is_some_and(|end| end <= footer_at),
        "stock AVB footer points outside its partition"
    );
    stock.seek(SeekFrom::Start(offset as u64))?;
    let mut raw = vec![0; size];
    stock.read_exact(&mut raw)?;
    ensure!(&raw[..4] == b"AVB0", "missing stock vbmeta header");
    Ok(raw)
}

pub fn stock_rollback_index(stock: impl Read + Seek, partition_size: usize) -> Result<u64> {
    let raw = stock_vbmeta(stock, partition_size)?;
    Ok(u64::from_be_bytes(raw[112..120].try_into().expect("checked vbmeta header size")))
}

/// Copy the stock boot version and full patch date into the new recovery's
/// own vbmeta. The other descriptors and authentication data describe stock.
pub fn stock_boot_properties(stock: impl Read + Seek, partition_size: usize) -> Result<Vec<u8>> {
    boot_properties(stock, partition_size, true)
}

/// Some ROMs publish the boot patch month only in the boot header. Keep
/// the AVB descriptor absent in that case, just as in the ROM's boot image.
pub fn rom_boot_properties(stock: impl Read + Seek, partition_size: usize) -> Result<Vec<u8>> {
    boot_properties(stock, partition_size, false)
}

/// Universal future boot version and security patch descriptors (`99.87.36` /
/// `2099-12-31`) matching `UNIVERSAL_RECOVERY_OS_VERSION_PATCH`.
pub fn universal_recovery_boot_properties() -> Vec<u8> {
    [
        property_descriptor(BOOT_VERSION, UNIVERSAL_BOOT_VERSION),
        property_descriptor(BOOT_PATCH, UNIVERSAL_BOOT_PATCH),
    ]
    .concat()
}

fn property_descriptor(key: &[u8], value: &[u8]) -> Vec<u8> {
    let length = (16 + key.len() + value.len() + 2).next_multiple_of(8);
    let mut bytes = Vec::with_capacity(16 + length);
    for field in [TAG_PROPERTY, length as u64, key.len() as u64, value.len() as u64] {
        bytes.extend_from_slice(&field.to_be_bytes());
    }
    bytes.extend_from_slice(key);
    bytes.push(0);
    bytes.extend_from_slice(value);
    bytes.resize(16 + length, 0);
    bytes
}

fn boot_properties(stock: impl Read + Seek, partition_size: usize, require_patch: bool) -> Result<Vec<u8>> {
    let raw = stock_vbmeta(stock, partition_size)?;
    let aux_at = HEADER_LEN.checked_add(number(&raw, 12)?).context("oversized AVB authentication block")?;
    let aux = region(&raw, aux_at, number(&raw, 20)?)?;
    let mut descriptors = region(aux, number(&raw, 96)?, number(&raw, 104)?)?;
    let mut version = None;
    let mut patch = None;
    let mut out = Vec::new();
    while !descriptors.is_empty() {
        let tag = number(descriptors, 0)?;
        let body_len = number(descriptors, 8)?;
        ensure!(body_len.is_multiple_of(8), "unaligned stock AVB descriptor");
        let body = region(descriptors, 16, body_len)?;
        let following = &descriptors[16 + body_len..];
        if tag == TAG_PROPERTY as usize {
            let key_len = number(body, 0)?;
            let value_len = number(body, 8)?;
            let key = region(body, 16, key_len)?;
            let tail = &body[16 + key_len..];
            let value = region(tail, 1, value_len)?;
            ensure!(tail[0] == 0 && tail.get(1 + value_len) == Some(&0), "unterminated stock AVB property");
            let entry = match key {
                BOOT_VERSION => Some(&mut version),
                BOOT_PATCH => Some(&mut patch),
                _ => None,
            };
            if let Some(entry) = entry {
                ensure!(!value.is_empty() && value.is_ascii(), "invalid stock boot build property");
                if let Some(previous) = *entry {
                    ensure!(previous == value, "conflicting stock boot build properties");
                } else {
                    *entry = Some(value);
                    out.extend_from_slice(&descriptors[..16 + body_len]);
                }
            }
        }
        descriptors = following;
    }
    ensure!(version.is_some(), "stock image has no AVB boot version");
    ensure!(!require_patch || patch.is_some(), "stock recovery has no AVB boot patch date");
    Ok(out)
}

fn number(data: &[u8], offset: usize) -> Result<usize> {
    Ok(u64::from_be_bytes(region(data, offset, 8)?.try_into().expect("eight bytes")).try_into()?)
}

fn region(data: &[u8], offset: usize, size: usize) -> Result<&[u8]> {
    let end = offset.checked_add(size).context("oversized AVB field")?;
    data.get(offset..end).context("truncated AVB field")
}

/// A descriptor saying the first `image_size` bytes of `partition`, salted
/// with `salt`, hash to `digest` under SHA-256.
fn hash_descriptor(image_size: u64, partition: &str, salt: &[u8], digest: &[u8]) -> Vec<u8> {
    let mut algorithm = [0u8; 32];
    algorithm[..6].copy_from_slice(b"sha256");
    let mut d = Vec::new();
    d.extend_from_slice(&TAG_HASH.to_be_bytes());
    // How many bytes follow these first sixteen, once they are known.
    d.extend_from_slice(&0u64.to_be_bytes());
    d.extend_from_slice(&image_size.to_be_bytes());
    d.extend_from_slice(&algorithm);
    // The lengths of the name, salt and digest, then the flags.
    for n in [partition.len(), salt.len(), digest.len(), 0] {
        d.extend_from_slice(&(n as u32).to_be_bytes());
    }
    d.extend_from_slice(&[0; 60]);
    d.extend_from_slice(partition.as_bytes());
    d.extend_from_slice(salt);
    d.extend_from_slice(digest);
    d.resize(d.len().next_multiple_of(8), 0);
    let following = (d.len() - 16) as u64;
    d[8..16].copy_from_slice(&following.to_be_bytes());
    d
}

/// An unsigned vbmeta image holding `descriptors`: its header, an empty
/// authentication block and the descriptors as its auxiliary block.
fn vbmeta(descriptors: &[u8], rollback_index: u64) -> Vec<u8> {
    let aux = descriptors.len().next_multiple_of(64);
    let mut v = Vec::with_capacity(HEADER_LEN + aux);
    v.extend_from_slice(b"AVB0");
    // The libavb version it needs, 1.0.
    v.extend_from_slice(&1u32.to_be_bytes());
    v.extend_from_slice(&0u32.to_be_bytes());
    v.extend_from_slice(&0u64.to_be_bytes());
    v.extend_from_slice(&(aux as u64).to_be_bytes());
    // No signing algorithm.
    v.extend_from_slice(&0u32.to_be_bytes());
    // The offsets and sizes of the hash, the signature, the public key, its
    // metadata and the descriptors, then the rollback index.
    let len = descriptors.len() as u64;
    for field in [0, 0, 0, 0, len, 0, len, 0, 0, len, rollback_index] {
        v.extend_from_slice(&field.to_be_bytes());
    }
    // The flags and the rollback index location.
    v.extend_from_slice(&0u32.to_be_bytes());
    v.extend_from_slice(&0u32.to_be_bytes());
    v.extend_from_slice(RELEASE);
    v.resize(HEADER_LEN, 0);
    v.extend_from_slice(descriptors);
    v.resize(HEADER_LEN + aux, 0);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const SALT: [u8; 32] = [0x5a; 32];

    /// What avbtool 1.4.0 makes of `len` bytes of `S`, given by
    /// `add_hash_footer --partition_size 81920 --partition_name recovery
    /// --algorithm NONE --salt 5a…5a --internal_release_string skyward-pack`.
    fn avbtool(len: usize) -> &'static [u8] {
        match len {
            4096 => include_bytes!("../tests/avb-footer-4096.bin"),
            1000 => include_bytes!("../tests/avb-footer-1000.bin"),
            _ => unreachable!(),
        }
    }

    #[test]
    fn the_footer_is_avbtools_byte_for_byte() {
        for len in [4096, 1000] {
            let got = footed(&vec![b'S'; len], "recovery", 81920, &SALT, &[], 0).unwrap();
            assert!(got == avbtool(len), "a {len}-byte image");
        }
    }

    // A stock image can contain the same build property twice. Preserve one
    // copy of each boot property and drop unrelated stock descriptors.
    #[test]
    fn the_legacy_repack_keeps_the_complete_stock_boot_patch_date() {
        let expected = [property_descriptor(BOOT_VERSION, b"11"), property_descriptor(BOOT_PATCH, b"2021-10-01")].concat();
        let original = [expected.clone(), property_descriptor(b"com.android.build.recovery.fingerprint", b"stock"), property_descriptor(BOOT_PATCH, b"2021-10-01")].concat();
        let size = 16384;
        let stock = footed(b"stock", "recovery", size, &SALT, &original, 7).unwrap();
        assert_eq!(stock_rollback_index(std::io::Cursor::new(&stock), size).unwrap(), 7);
        assert_eq!(stock_boot_properties(std::io::Cursor::new(&stock), size).unwrap(), expected);
        assert!(stock_boot_properties(std::io::Cursor::new(&stock[..size - 1]), size).is_err());
        let universal = universal_recovery_boot_properties();
        let universal_img = footed(b"universal", "recovery", size, &SALT, &universal, 0).unwrap();
        assert_eq!(stock_boot_properties(std::io::Cursor::new(&universal_img), size).unwrap(), universal);
        let version_only = property_descriptor(BOOT_VERSION, b"17");
        let rom = footed(b"boot", "boot", size, &SALT, &version_only, 0).unwrap();
        assert_eq!(rom_boot_properties(std::io::Cursor::new(&rom), size).unwrap(), version_only);
        assert!(stock_boot_properties(std::io::Cursor::new(&rom), size).is_err());
        let conflicting = [expected, property_descriptor(BOOT_PATCH, b"2021-10-02")].concat();
        let stock = footed(b"stock", "recovery", size, &SALT, &conflicting, 0).unwrap();
        assert!(stock_boot_properties(std::io::Cursor::new(stock), size).is_err());
    }

    #[test]
    fn an_image_that_leaves_no_room_for_its_vbmeta_and_footer_is_refused() {
        let image = vec![b'S'; 8192];
        assert!(footed(&image, "recovery", 16384, &SALT, &[], 0).is_ok(), "a block each for the vbmeta image and the footer");
        assert!(footed(&image, "recovery", 12288, &SALT, &[], 0).is_err());
    }

    #[test]
    fn rollback_index_comes_from_the_stock_footer_and_rejects_invalid_offsets() {
        let mut stock = avbtool(4096).to_vec();
        let size = stock.len();
        let footer = size - FOOTER_LEN;
        let vbmeta_offset = number(&stock, footer + 20).unwrap();
        let index = u64::from(u32::MAX) + 1;
        stock[vbmeta_offset + 112..vbmeta_offset + 120].copy_from_slice(&index.to_be_bytes());
        let index = stock_rollback_index(std::io::Cursor::new(&stock), size).unwrap();
        let output = footed(b"recovery", "recovery", size, &SALT, &[], index).unwrap();
        assert_eq!(stock_rollback_index(std::io::Cursor::new(output), size).unwrap(), u64::from(u32::MAX) + 1);
        stock[footer + 20..footer + 28].copy_from_slice(&u64::MAX.to_be_bytes());
        assert!(stock_rollback_index(std::io::Cursor::new(stock), size).is_err());
    }
}
