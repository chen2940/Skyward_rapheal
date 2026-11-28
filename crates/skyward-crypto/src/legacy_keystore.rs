//! The Android 11 Keystore v3 file envelope around a Keymaster blob.

use anyhow::{ensure, Context, Result};
use std::io::Read;
use std::path::Path;

const VALUE_OFFSET: usize = 40;
const MAX_VALUE: usize = 32768;
const CRITICAL_TO_DEVICE_ENCRYPTION: u8 = 1 << 3;

pub fn protector_key(directory: &Path, alias: &str) -> Result<Vec<u8>> {
    let suffix = alias.strip_prefix("synthetic_password_").context("not a synthetic password alias")?;
    ensure!(!suffix.is_empty() && suffix.len() <= 16 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()), "invalid synthetic password alias");
    let secret_key = directory.join(format!("1000_USRSKEY_{alias}"));
    let private_key = directory.join(format!("1000_USRPKEY_{alias}"));
    let path = match (secret_key.try_exists()?, private_key.try_exists()?) {
        (true, false) => secret_key,
        (false, true) => private_key,
        (false, false) => anyhow::bail!("the legacy Keystore has no key for this protector"),
        (true, true) => anyhow::bail!("the legacy Keystore has conflicting keys for this protector"),
    };
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .with_context(|| format!("open {}", path.display()))?
        .take((VALUE_OFFSET + MAX_VALUE + 1) as u64)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {}", path.display()))?;
    Ok(blob(&bytes).with_context(|| format!("parse {}", path.display()))?.to_vec())
}

fn blob(file: &[u8]) -> Result<&[u8]> {
    let header = file.get(..VALUE_OFFSET).context("truncated Keystore blob header")?;
    ensure!(header[0] == 3 && header[1] == 4, "expected a Keystore v3 Keymaster blob");
    ensure!(header[2] == CRITICAL_TO_DEVICE_ENCRYPTION, "unsupported Keystore protector flags");
    let length = u32::from_be_bytes(header[36..40].try_into().expect("four bytes")) as usize;
    let info = usize::from(header[3]);
    ensure!((1..=MAX_VALUE).contains(&length) && length + info <= MAX_VALUE, "invalid Keystore blob size");
    ensure!(file.len() == VALUE_OFFSET + length + info, "Keystore blob length does not match the file");
    Ok(&file[VALUE_OFFSET..VALUE_OFFSET + length])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<u8> {
        let mut bytes = vec![0; VALUE_OFFSET];
        bytes[..4].copy_from_slice(&[3, 4, 8, 2]);
        bytes[36..40].copy_from_slice(&3u32.to_be_bytes());
        bytes.extend_from_slice(b"key!!");
        bytes
    }

    #[test]
    fn returns_the_opaque_keymaster_blob_without_its_envelope_or_info() {
        assert_eq!(blob(&fixture()).unwrap(), b"key");
    }

    #[test]
    fn rejects_another_security_level_or_a_truncated_file() {
        let mut bytes = fixture();
        assert!(blob(&bytes[..bytes.len() - 1]).is_err());
        for flag in [1, 2, 4, 16] {
            bytes[2] = 8 | flag;
            assert!(blob(&bytes).is_err());
        }
        assert!(protector_key(Path::new("."), "synthetic_password_../x").is_err());
    }
}
