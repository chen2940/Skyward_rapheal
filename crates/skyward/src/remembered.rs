use anyhow::{Result, ensure};
use std::collections::BTreeMap;

const LEGACY: &[u8; 8] = b"SKYCRED1";
const FORMAT: &[u8; 8] = b"SKYCRED2";

#[derive(Clone, PartialEq, Eq)]
pub struct Credential {
    pub protector: [u8; 32],
    pub code: String,
}

pub type Credentials = BTreeMap<u32, Credential>;

pub fn take_stale(credentials: &mut Credentials, user: u32, protector: &[u8; 32]) -> bool {
    if credentials.get(&user).is_some_and(|saved| saved.protector != *protector) {
        credentials.remove(&user);
        true
    } else {
        false
    }
}

pub fn encode(credentials: &Credentials) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(FORMAT);
    bytes.extend_from_slice(&u32::try_from(credentials.len())?.to_le_bytes());
    for (user, credential) in credentials {
        ensure!(!credential.code.is_empty(), "empty remembered credential");
        bytes.extend_from_slice(&user.to_le_bytes());
        bytes.extend_from_slice(&credential.protector);
        bytes.extend_from_slice(&u32::try_from(credential.code.len())?.to_le_bytes());
        bytes.extend_from_slice(credential.code.as_bytes());
    }
    Ok(bytes)
}

pub fn decode(bytes: &[u8]) -> Result<(Credentials, bool)> {
    ensure!(bytes.len() >= 12, "remembered credentials are truncated");
    if bytes.starts_with(LEGACY) {
        return Ok((Credentials::new(), true));
    }
    ensure!(bytes.starts_with(FORMAT), "remembered credentials have an unknown format");
    let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let mut remaining = &bytes[12..];
    let mut credentials = Credentials::new();
    for _ in 0..count {
        let (record, rest) = remaining.split_at_checked(40).ok_or_else(|| anyhow::anyhow!("remembered credential is truncated"))?;
        let user = u32::from_le_bytes(record[..4].try_into().unwrap());
        let protector = record[4..36].try_into().unwrap();
        let len = u32::from_le_bytes(record[36..40].try_into().unwrap()) as usize;
        let (code, rest) = rest.split_at_checked(len).ok_or_else(|| anyhow::anyhow!("remembered credential is truncated"))?;
        let code = std::str::from_utf8(code)?;
        ensure!(!code.is_empty() && !credentials.contains_key(&user), "invalid remembered credential record");
        credentials.insert(user, Credential { protector, code: code.into() });
        remaining = rest;
    }
    ensure!(remaining.is_empty(), "remembered credentials have trailing data");
    Ok((credentials, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(protector: u8, code: &str) -> Credential {
        Credential { protector: [protector; 32], code: code.into() }
    }

    #[test]
    fn a_changed_protector_discards_the_old_code_but_keeps_other_users() -> Result<()> {
        let saved = Credentials::from([(0, entry(1, "1234")), (10, entry(2, "pattern"))]);
        let (mut decoded, legacy) = decode(&encode(&saved)?)?;
        assert!(!legacy && decoded == saved);
        assert!(!take_stale(&mut decoded, 0, &[1; 32]));
        assert!(take_stale(&mut decoded, 0, &[3; 32]));
        assert!(!decoded.contains_key(&0));
        assert!(decoded.get(&10) == saved.get(&10));
        decoded.insert(0, entry(3, "new password"));
        let (mut reopened, _) = decode(&encode(&decoded)?)?;
        assert!(!take_stale(&mut reopened, 0, &[3; 32]));
        assert_eq!(reopened[&0].code, "new password");
        Ok(())
    }

    #[test]
    fn unbound_credentials_are_not_reused() -> Result<()> {
        let (credentials, legacy) = decode(b"SKYCRED1\x01\0\0\0\0\0\0\0\x04\0\0\x001234")?;
        assert!(legacy && credentials.is_empty());
        Ok(())
    }

    #[test]
    fn records_require_a_complete_payload() -> Result<()> {
        let mut bytes = encode(&Credentials::from([(0, entry(1, "1234"))]))?;
        assert!(decode(&bytes[..bytes.len() - 1]).is_err());
        bytes.push(0);
        assert!(decode(&bytes).is_err());
        Ok(())
    }
}
