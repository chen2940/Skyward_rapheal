//! Android 11's Keymaster 4.0 interface, used by vold on legacy ICE devices.

use crate::keystore::Decryptor;
use crate::token::Token;
use anyhow::{bail, ensure, Context, Result};
use skyward_binder::driver::{Binder, Handle};
use skyward_binder::hidl::{self, Answer, Message};

pub const DEVICE: &str = "android.hardware.keymaster@4.0::IKeymasterDevice";
const GET_HARDWARE_INFO: u32 = 1;
const GET_HMAC_PARAMETERS: u32 = 2;
const COMPUTE_SHARED_HMAC: u32 = 3;
const EXPORT_KEY: u32 = 10;
const UPGRADE_KEY: u32 = 12;
const BEGIN: u32 = 16;
const UPDATE: u32 = 17;
const FINISH: u32 = 18;
const ABORT: u32 = 19;
const RAW: u32 = 3;
const DECRYPT: u32 = 1;
const GCM: u32 = 32;
const NO_PADDING: u32 = 1;
const KEY_REQUIRES_UPGRADE: i32 = -62;

const BLOCK_MODE: u32 = (2 << 28) | 4;
const PADDING: u32 = (2 << 28) | 6;
const MAC_LENGTH: u32 = (3 << 28) | 1003;
const APPLICATION_ID: u32 = (9 << 28) | 601;
const NONCE: u32 = (9 << 28) | 1001;

const PARAM_BYTES: usize = 32;

enum Value<'a> {
    Integer(u32),
    Blob(&'a [u8]),
}

fn parameters(call: &mut Message, params: &[(u32, Value<'_>)]) {
    let mut raw = vec![0; params.len() * PARAM_BYTES];
    let mut fields = Vec::with_capacity(params.len());
    let (entries, _) = raw.as_chunks_mut::<PARAM_BYTES>();
    for (index, ((tag, value), entry)) in params.iter().zip(entries).enumerate() {
        entry[..4].copy_from_slice(&tag.to_le_bytes());
        let blob = match value {
            Value::Integer(n) => {
                entry[8..12].copy_from_slice(&n.to_le_bytes());
                &[][..]
            }
            Value::Blob(bytes) => *bytes,
        };
        entry[24..28].copy_from_slice(&(blob.len() as u32).to_le_bytes());
        // The HIDL struct always carries its vec<uint8_t>, even for an integer parameter.
        fields.push((index * PARAM_BYTES + 16, blob));
    }
    call.structures(raw, params.len(), &fields);
}

fn auth_token(call: &mut Message, token: Option<&Token>) {
    let mut raw = vec![0; 56];
    let mac = if let Some(token) = token {
        raw[..8].copy_from_slice(&token.challenge.to_le_bytes());
        raw[8..16].copy_from_slice(&token.user.to_le_bytes());
        raw[16..24].copy_from_slice(&token.authenticator.to_le_bytes());
        raw[24..28].copy_from_slice(&token.kind.to_le_bytes());
        raw[32..40].copy_from_slice(&token.when.to_le_bytes());
        raw[48..52].copy_from_slice(&(token.mac.len() as u32).to_le_bytes());
        token.mac.as_slice()
    } else {
        &[]
    };
    call.structure(raw, &[(40, mac)]);
}

fn verification_token(call: &mut Message) {
    call.structure(vec![0; 56], &[(16, &[]), (40, &[])]);
}

fn result(read: &mut Answer<'_>) -> Result<i32> {
    read.status()?;
    read.i32()
}

fn success(code: i32, method: &str) -> Result<()> {
    ensure!(code == 0, "Keymaster 4.0 {method} returned {code}");
    Ok(())
}

fn no_output_parameters(read: &mut Answer<'_>) -> Result<()> {
    ensure!(read.bytes()?.is_empty(), "Keymaster returned unexpected GCM decryption parameters");
    Ok(())
}

pub struct Keymaster<'a> {
    device: Handle<'a>,
}

impl<'a> Keymaster<'a> {
    pub fn open(binder: &'a Binder) -> Result<Self> {
        let device = hidl::find(binder, DEVICE, "default")?.context("the stock Keymaster 4.0 service is unavailable")?;
        let info = device.transact(GET_HARDWARE_INFO, &Message::call(DEVICE)).context("query Keymaster 4.0 hardware")?;
        let level = hidl::security_level(info.bytes())?;
        ensure!(level == 1, "the default Keymaster 4.0 must use the TEE, found security level {level}");
        Ok(Self { device })
    }

    /// Android 11 vold initializes the authentication HMAC before using Keymaster.
    pub fn initialize_hmac(&self, binder: &Binder) -> Result<()> {
        let registered = hidl::names(binder)?;
        let devices = registered.iter().filter(|name| {
            name.starts_with("android.hardware.keymaster@4.0::IKeymasterDevice/")
                || name.starts_with("android.hardware.keymaster@4.1::IKeymasterDevice/")
        });
        ensure!(devices.count() == 1, "the legacy probe expects a single Keymaster HMAC participant");
        let reply = self.device.transact(GET_HMAC_PARAMETERS, &Message::call(DEVICE)).context("get Keymaster 4.0 HMAC parameters")?;
        let mut read = Answer::from_reply(&reply);
        success(result(&mut read)?, "getHmacSharingParameters")?;
        let mut params = read.pointed()?.to_vec();
        let seed = read.pointed()?;
        ensure!(params.len() == 48, "invalid Keymaster HMAC parameter size");
        let seed_size = u32::from_le_bytes(params[8..12].try_into().expect("four bytes")) as usize;
        ensure!(seed.len() == seed_size && matches!(seed_size, 0 | 32), "invalid Keymaster HMAC seed size");
        params[12..16].fill(0);
        let mut call = Message::call(DEVICE);
        call.structures(params, 1, &[(0, seed)]);
        let reply = self.device.transact(COMPUTE_SHARED_HMAC, &call).context("initialize the Keymaster 4.0 shared HMAC")?;
        let mut read = Answer::from_reply(&reply);
        success(result(&mut read)?, "computeSharedHmac")?;
        ensure!(read.bytes()?.len() == 32, "invalid Keymaster HMAC check size");
        Ok(())
    }

    /// Convert a long-term storage blob to a boot-specific wrapped key for ICE.
    pub fn export_storage_key(&self, blob: &[u8]) -> Result<Vec<u8>> {
        let blob = legacy_hardware_blob(blob)?;
        match self.export(blob)? {
            Some(key) => Ok(key),
            None => self.export(&self.upgrade(blob, &[])?)?.context("the renewed ICE storage key still requires an upgrade"),
        }
    }

    fn export(&self, blob: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut call = Message::call(DEVICE);
        call.u32(RAW);
        call.bytes(blob);
        call.bytes(&[]); // clientId
        call.bytes(&[]); // appData
        let reply = self.device.transact(EXPORT_KEY, &call).context("export the temporary ICE storage key")?;
        let mut read = Answer::from_reply(&reply);
        let code = result(&mut read)?;
        if code == KEY_REQUIRES_UPGRADE {
            return Ok(None);
        }
        success(code, "exportKey")?;
        let key = read.bytes()?;
        ensure!(!key.is_empty(), "Keymaster exported an empty ICE storage key");
        Ok(Some(key.to_vec()))
    }

    fn upgrade(&self, blob: &[u8], app_id: &[u8]) -> Result<Vec<u8>> {
        let mut call = Message::call(DEVICE);
        call.bytes(blob);
        if app_id.is_empty() {
            parameters(&mut call, &[]);
        } else {
            parameters(&mut call, &[
                (BLOCK_MODE, Value::Integer(GCM)),
                (MAC_LENGTH, Value::Integer(128)),
                (PADDING, Value::Integer(NO_PADDING)),
                (APPLICATION_ID, Value::Blob(app_id)),
            ]);
        }
        let reply = self.device.transact(UPGRADE_KEY, &call).context("renew the Keymaster 4.0 key in memory")?;
        let mut read = Answer::from_reply(&reply);
        success(result(&mut read)?, "upgradeKey")?;
        let renewed = read.bytes()?;
        ensure!(!renewed.is_empty(), "Keymaster renewed the key to an empty blob");
        Ok(renewed.to_vec())
    }

    fn begin(&self, blob: &[u8], app_id: &[u8], nonce: &[u8], token: Option<&Token>) -> Result<Option<u64>> {
        let mut call = Message::call(DEVICE);
        call.u32(DECRYPT);
        call.bytes(blob);
        let mut params = vec![
            (BLOCK_MODE, Value::Integer(GCM)),
            (PADDING, Value::Integer(NO_PADDING)),
            (MAC_LENGTH, Value::Integer(128)),
            (NONCE, Value::Blob(nonce)),
        ];
        if !app_id.is_empty() {
            params.push((APPLICATION_ID, Value::Blob(app_id)));
        }
        parameters(&mut call, &params);
        auth_token(&mut call, token);
        let reply = self.device.transact(BEGIN, &call).context("begin Keymaster 4.0 GCM decryption")?;
        let mut read = Answer::from_reply(&reply);
        let code = result(&mut read)?;
        if code == KEY_REQUIRES_UPGRADE {
            return Ok(None);
        }
        success(code, "begin")?;
        no_output_parameters(&mut read)?;
        Ok(Some(read.u64()?))
    }

    fn update(&self, handle: u64, input: &[u8], token: Option<&Token>) -> Result<(usize, Vec<u8>)> {
        let mut call = Message::call(DEVICE);
        call.u64(handle);
        parameters(&mut call, &[]);
        call.bytes(input);
        auth_token(&mut call, token);
        verification_token(&mut call);
        let reply = self.device.transact(UPDATE, &call).context("feed the Keymaster 4.0 GCM decryption")?;
        let mut read = Answer::from_reply(&reply);
        success(result(&mut read)?, "update")?;
        let consumed = read.i32()? as u32 as usize;
        ensure!(consumed > 0 && consumed <= input.len(), "Keymaster reported an invalid input length");
        no_output_parameters(&mut read)?;
        Ok((consumed, read.bytes()?.to_vec()))
    }

    fn finish(&self, handle: u64, token: Option<&Token>) -> Result<Vec<u8>> {
        let mut call = Message::call(DEVICE);
        call.u64(handle);
        parameters(&mut call, &[]);
        call.bytes(&[]); // input
        call.bytes(&[]); // signature
        auth_token(&mut call, token);
        verification_token(&mut call);
        let reply = self.device.transact(FINISH, &call).context("authenticate the Keymaster 4.0 GCM decryption")?;
        let mut read = Answer::from_reply(&reply);
        success(result(&mut read)?, "finish")?;
        no_output_parameters(&mut read)?;
        Ok(read.bytes()?.to_vec())
    }

    fn abort(&self, handle: u64) {
        let mut call = Message::call(DEVICE);
        call.u64(handle);
        let _ = self.device.transact(ABORT, &call);
    }

    pub fn gcm_decrypt_authenticated(
        &self, key_blob: &[u8], app_id: &[u8], nonce: &[u8], body: &[u8], token: Option<&Token>,
    ) -> Result<Vec<u8>> {
        const TAG_BYTES: usize = 16;
        ensure!(nonce.len() == 12 && body.len() >= TAG_BYTES, "invalid vold GCM message length");
        let key_blob = legacy_hardware_blob(key_blob)?;
        let handle = match self.begin(key_blob, app_id, nonce, token)? {
            Some(handle) => handle,
            None => self.begin(&self.upgrade(key_blob, app_id)?, app_id, nonce, token)?.context("the renewed wrapping key still requires an upgrade")?,
        };
        let decrypted = (|| {
            let mut rest = body;
            let mut out = Vec::with_capacity(body.len() - TAG_BYTES);
            while !rest.is_empty() {
                let (consumed, chunk) = self.update(handle, rest, token)?;
                out.extend_from_slice(&chunk);
                rest = &rest[consumed..];
            }
            out.extend_from_slice(&self.finish(handle, token)?);
            if out.len() != body.len() - TAG_BYTES {
                bail!("Keymaster returned the wrong plaintext length");
            }
            Ok(out)
        })();
        if decrypted.is_err() {
            self.abort(handle);
        }
        decrypted
    }
}

impl Decryptor for Keymaster<'_> {
    fn gcm_decrypt(&self, key_blob: &[u8], app_id: &[u8], nonce: &[u8], body: &[u8]) -> Result<Vec<u8>> {
        self.gcm_decrypt_authenticated(key_blob, app_id, nonce, body, None)
    }
}

pub(crate) fn legacy_hardware_blob(blob: &[u8]) -> Result<&[u8]> {
    match blob.strip_prefix(b"pKMblob") {
        Some([0, inner @ ..]) if !inner.is_empty() => Ok(inner),
        Some([1, ..]) => bail!("a software-emulated keystore2 blob cannot be opened with hardware Keymaster"),
        Some(_) => bail!("invalid keystore2 compatibility header"),
        None => Ok(blob),
    }
}

#[cfg(test)]
mod tests {
    use super::legacy_hardware_blob;

    #[test]
    fn legacy_keymaster_accepts_raw_and_hardware_compat_blobs() {
        assert_eq!(legacy_hardware_blob(b"legacy").unwrap(), b"legacy");
        assert_eq!(legacy_hardware_blob(b"pKMblob\x00legacy").unwrap(), b"legacy");
        for invalid in [b"pKMblob".as_slice(), b"pKMblob\x00", b"pKMblob\x01key", b"pKMblob\x02key"] {
            assert!(legacy_hardware_blob(invalid).is_err());
        }
    }
}
