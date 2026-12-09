//! Letting a key into a filesystem, so the files it was used on can be
//! read. The kernel keeps the key for the filesystem, not for any one
//! file, and names it by a hash it works out itself.

use anyhow::{bail, Context, Result};
use std::path::Path;

/// How long the name the kernel gives a key is.
pub const NAME_BYTES: usize = 16;
pub const DESCRIPTOR_BYTES: usize = 8;

/// Android 11 vold hashes the boot-stable half of the wrapped ICE key twice.
pub fn ice_descriptor(raw: &[u8]) -> Result<[u8; DESCRIPTOR_BYTES]> {
    use sha2::{Digest, Sha512};
    anyhow::ensure!(raw.len() >= 2 && raw.len().is_multiple_of(2), "invalid wrapped ICE key length");
    let stable = &raw[..raw.len() / 2];
    let hash = Sha512::digest(Sha512::digest(stable));
    Ok(hash[..DESCRIPTOR_BYTES].try_into().expect("eight bytes"))
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn legacy_mode_needs_policy_check(mode: &str) -> Result<bool> {
    match mode.trim() {
        "ice:aes-256-cts:v1+wrappedkey_v0" | "ice:aes-256-cts:aes-256-heh" => Ok(false),
        "aes-256-xts:aes-256-cts:v2+inlinecrypt_optimized+wrappedkey_v0" => Ok(true),
        other => bail!("unsupported legacy vold encryption mode {other:?}"),
    }
}

#[cfg(any(target_os = "android", test))]
fn matches_ice_policy(policy: &[u8], descriptor: &[u8; DESCRIPTOR_BYTES]) -> bool {
    const V1_ON_DISK: u8 = 0;
    const QCOM_PRIVATE: u8 = 127;
    const AES_256_CTS: u8 = 4;
    matches!(policy, [V1_ON_DISK, QCOM_PRIVATE, AES_256_CTS, _, name @ ..] if name == descriptor)
}

#[cfg(target_os = "android")]
pub(crate) fn has_ice_policy(dir: &Path, descriptor: &[u8; DESCRIPTOR_BYTES]) -> Result<bool> {
    let folder = std::fs::File::open(dir).with_context(|| format!("open {}", dir.display()))?;
    let Some(policy) = read_policy(dir, &folder)? else { return Ok(false) };
    let size = u64::from_ne_bytes(policy[..8].try_into().expect("eight bytes"));
    Ok(size == 12 && matches_ice_policy(&policy[8..20], descriptor))
}

#[cfg(target_os = "android")]
pub fn add_ice_key(mount: &Path, raw: &[u8], descriptor: &[u8; DESCRIPTOR_BYTES]) -> Result<()> {
    install_ice_key(raw, || std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default(),
        |wrapped| install_key(mount, raw, wrapped, 1, descriptor).map(|_| ()))
}

/// Helium's legacy v1 ICE path accepts the 64-byte blob without the v2
/// wrapped-key flag. Pass the original blob unchanged; the kernel handles
/// the legacy filename derivation and storage key setup separately.
#[cfg(any(target_os = "android", test))]
fn install_ice_key(raw: &[u8], kernel_release: impl FnOnce() -> String,
                   mut install: impl FnMut(bool) -> Result<()>) -> Result<()> {
    match install(true) {
        Err(error) if raw.len() == 64
            && error.downcast_ref::<std::io::Error>().and_then(std::io::Error::raw_os_error) == Some(libc::EINVAL)
            && kernel_release().trim() == "5.4.302-Zundamon-NEXT-v1.0-alpha5" => {
            install(false).context("install the descriptor using the Helium legacy ICE interface")
        }
        result => result,
    }
}

/// Let `raw` into the filesystem mounted at `mount`, and give the name the
/// kernel knows it by. Every file whose directory names that key can be
/// read from then on.
#[cfg(target_os = "android")]
pub fn add_key(mount: &Path, raw: &[u8], wrapped: bool) -> Result<[u8; NAME_BYTES]> {
    install_key(mount, raw, wrapped, 2, &[])
}

#[cfg(target_os = "android")]
fn install_key(mount: &Path, raw: &[u8], wrapped: bool, specifier: u32, name: &[u8]) -> Result<[u8; NAME_BYTES]> {
    use std::os::fd::AsRawFd;
    /// The request's fixed part, before the key itself.
    const HEADER_BYTES: usize = 80;
    /// The key is one only the storage hardware can unwrap.
    const HARDWARE_WRAPPED: u32 = 1;
    const ADD_KEY: u32 = 0xc050_6617;

    let mut arg = vec![0u8; HEADER_BYTES + raw.len()];
    arg[0..4].copy_from_slice(&specifier.to_ne_bytes());
    arg[8..8 + name.len()].copy_from_slice(name);
    arg[40..44].copy_from_slice(&(raw.len() as u32).to_ne_bytes());
    if wrapped {
        arg[76..80].copy_from_slice(&HARDWARE_WRAPPED.to_ne_bytes());
    }
    arg[HEADER_BYTES..].copy_from_slice(raw);
    let dir = std::fs::File::open(mount).with_context(|| format!("open {}", mount.display()))?;
    if unsafe { libc::ioctl(dir.as_raw_fd(), ADD_KEY as libc::Ioctl, arg.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("let a key into {}", mount.display()));
    }
    let mut name = [0u8; NAME_BYTES];
    name.copy_from_slice(&arg[8..8 + NAME_BYTES]);
    Ok(name)
}

#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Unencrypted,
    Locked,
    Unlocked,
}

#[cfg(any(target_os = "android", test))]
impl Access {
    pub(crate) fn readable(self) -> bool {
        !matches!(self, Self::Locked)
    }

    pub(crate) fn encrypted_open(self, dir: &Path) -> Result<bool> {
        match self {
            Self::Unencrypted => bail!("{} has no file-encryption policy; start the installed ROM and verify that it initializes encrypted storage", dir.display()),
            Self::Locked => Ok(false),
            Self::Unlocked => Ok(true),
        }
    }
}

#[cfg(target_os = "android")]
fn read_policy(dir: &Path, folder: &std::fs::File) -> Result<Option<[u8; 32]>> {
    use std::os::fd::AsRawFd;
    const GET_POLICY: u32 = 0xc009_6616;
    /// The second kind of policy is the largest: its version, three bytes
    /// of how it encrypts, four reserved, and the key's name.
    const POLICY_BYTES: usize = 24;

    let mut policy = [0u8; 8 + POLICY_BYTES];
    policy[..8].copy_from_slice(&(POLICY_BYTES as u64).to_ne_bytes());
    if unsafe { libc::ioctl(folder.as_raw_fd(), GET_POLICY as libc::Ioctl, policy.as_mut_ptr()) } != 0 {
        let e = std::io::Error::last_os_error();
        // The folder is not encrypted, or its filesystem was made without
        // the means to encrypt any, as one that holds a partition the
        // phone keeps plain may be.
        if matches!(e.raw_os_error(), Some(libc::ENODATA | libc::EOPNOTSUPP)) {
            return Ok(None);
        }
        return Err(e).with_context(|| format!("read how {} is encrypted", dir.display()));
    }
    Ok(Some(policy))
}

#[cfg(target_os = "android")]
pub(crate) fn has_policy(dir: &Path) -> Result<bool> {
    use std::os::unix::fs::OpenOptionsExt;
    let folder = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir).with_context(|| format!("open {}", dir.display()))?;
    Ok(read_policy(dir, &folder)?.is_some())
}

/// Whether `dir` is readable, including directories that were never encrypted.
#[cfg(target_os = "android")]
pub fn unlocked(dir: &Path) -> Result<bool> {
    Ok(access(dir)?.readable())
}

#[cfg(target_os = "android")]
pub(crate) fn access(dir: &Path) -> Result<Access> {
    use std::os::fd::AsRawFd;
    const GET_KEY_STATUS: u32 = 0xc080_661a;
    const BY_DESCRIPTOR: u32 = 1;
    const BY_IDENTIFIER: u32 = 2;
    const PRESENT: u32 = 2;

    let folder = std::fs::File::open(dir).with_context(|| format!("open {}", dir.display()))?;
    let Some(policy) = read_policy(dir, &folder)? else { return Ok(Access::Unencrypted) };
    let mut status = [0u8; 128];
    match policy[8] {
        0 => {
            status[..4].copy_from_slice(&BY_DESCRIPTOR.to_ne_bytes());
            status[8..16].copy_from_slice(&policy[12..20]);
        }
        2 => {
            status[..4].copy_from_slice(&BY_IDENTIFIER.to_ne_bytes());
            status[8..8 + NAME_BYTES].copy_from_slice(&policy[16..16 + NAME_BYTES]);
        }
        other => bail!("{} is encrypted under a policy of version {other}, which is not known here", dir.display()),
    }
    if unsafe { libc::ioctl(folder.as_raw_fd(), GET_KEY_STATUS as libc::Ioctl, status.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("ask whether the key for {} is in", dir.display()));
    }
    Ok(if u32::from_ne_bytes(status[64..68].try_into().expect("four bytes")) == PRESENT {
        Access::Unlocked
    } else {
        Access::Locked
    })
}

#[cfg(test)]
mod access_tests {
    use super::*;

    #[test]
    fn plaintext_is_not_an_unlocked_encrypted_directory() {
        let dir = Path::new("/data/media/0");
        assert!(Access::Unencrypted.encrypted_open(dir).unwrap_err().to_string().contains("no file-encryption policy"));
        assert!(!Access::Locked.encrypted_open(dir).unwrap());
        assert!(Access::Unlocked.encrypted_open(dir).unwrap());
    }

    #[test]
    fn plaintext_and_unlocked_directories_are_readable_but_locked_ones_are_not() {
        assert!(Access::Unencrypted.readable());
        assert!(Access::Unlocked.readable());
        assert!(!Access::Locked.readable());
    }
}

/// Whether what a phone says about how it encrypts its files means the
/// keys are ones only the storage hardware can unwrap.
pub fn hardware_wrapped(mode: &str) -> bool {
    mode.split(['+', ':']).any(|part| part == "wrappedkey_v0")
}

/// Read the name the phone recorded for a key it let in, to check against
/// the name the kernel works out now.
pub fn recorded_name(path: &Path) -> Result<[u8; NAME_BYTES]> {
    let raw = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    match <[u8; NAME_BYTES]>::try_from(&raw[..]) {
        Ok(name) => Ok(name),
        Err(_) => bail!("{} holds {} bytes, and a key's name is {NAME_BYTES}", path.display(), raw.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_observed_recovery_mode_can_try_the_ice_policy_fallback() {
        assert!(!legacy_mode_needs_policy_check("ice:aes-256-cts:v1+wrappedkey_v0").unwrap());
        assert!(!legacy_mode_needs_policy_check("ice:aes-256-cts:aes-256-heh\n").unwrap());
        assert!(legacy_mode_needs_policy_check("aes-256-xts:aes-256-cts:v2+inlinecrypt_optimized+wrappedkey_v0").unwrap());
        assert!(legacy_mode_needs_policy_check("ice:aes-256-cts:v2+wrappedkey_v0").is_err());
        assert!(legacy_mode_needs_policy_check("aes-256-xts:aes-256-cts:aes-256-heh").is_err());
        assert!(legacy_mode_needs_policy_check("aes-256-xts:aes-256-cts:v2+inlinecrypt_optimized").is_err());
    }

    #[test]
    fn ice_fallback_requires_the_v1_cipher_pair_and_same_descriptor() {
        let descriptor = [0x42; DESCRIPTOR_BYTES];
        let mut policy = [0, 127, 4, 0, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42];
        assert!(matches_ice_policy(&policy, &descriptor));
        assert!(!matches_ice_policy(&policy, &[0x24; DESCRIPTOR_BYTES]));
        assert!(!matches_ice_policy(&[], &descriptor));
        assert!(!matches_ice_policy(&policy[..11], &descriptor));
        policy[0] = 2;
        assert!(!matches_ice_policy(&policy, &descriptor));
        policy[0] = 0;
        policy[1] = 1;
        assert!(!matches_ice_policy(&policy, &descriptor));
        policy[1] = 127;
        policy[2] = 5;
        assert!(!matches_ice_policy(&policy, &descriptor));
    }

    #[test]
    fn ice_descriptor_uses_only_the_boot_stable_half() {
        let mut wrapped: Vec<u8> = (0..64).collect();
        let expected: [u8; DESCRIPTOR_BYTES] = hex::decode("572b248e70045051").unwrap().try_into().unwrap();
        assert_eq!(ice_descriptor(&wrapped).unwrap(), expected);
        wrapped[32..].fill(0xff);
        assert_eq!(ice_descriptor(&wrapped).unwrap(), expected);
        wrapped[0] ^= 1;
        assert_ne!(ice_descriptor(&wrapped).unwrap(), expected);
        assert!(ice_descriptor(&wrapped[..63]).is_err());
    }

    #[test]
    fn helium_retries_the_legacy_ice_descriptor_without_the_wrapped_flag() {
        let mut flags = Vec::new();
        install_ice_key(&[0x42; 64], || "5.4.302-Zundamon-NEXT-v1.0-alpha5\n".into(), |wrapped| {
            flags.push(wrapped);
            if wrapped {
                return Err(std::io::Error::from_raw_os_error(libc::EINVAL)).context("let a key into /data");
            }
            Ok(())
        }).unwrap();
        assert_eq!(flags, [true, false]);
    }

    #[test]
    fn other_ice_outcomes_do_not_retry_as_an_untagged_key() {
        let helium = "5.4.302-Zundamon-NEXT-v1.0-alpha5";
        for (size, release, errno) in [
            (64, helium, None),
            (64, "4.14.180-perf", Some(libc::EINVAL)),
            (64, helium, Some(libc::EIO)),
            (65, helium, Some(libc::EINVAL)),
        ] {
            let mut calls = 0;
            let result = install_ice_key(&vec![0x42; size], || release.into(), |wrapped| {
                assert!(wrapped);
                calls += 1;
                errno.map_or(Ok(()), |errno| Err(std::io::Error::from_raw_os_error(errno).into()))
            });
            assert_eq!(calls, 1);
            assert_eq!(result.err().and_then(|error| error.downcast::<std::io::Error>().ok())
                .and_then(|error| error.raw_os_error()), errno);
        }
    }

    #[test]
    fn a_phone_says_whether_the_hardware_holds_the_keys() {
        assert!(hardware_wrapped("aes-256-xts:aes-256-cts:v2+inlinecrypt_optimized+wrappedkey_v0"));
        assert!(!hardware_wrapped("aes-256-xts:aes-256-cts:v2"));
        assert!(!hardware_wrapped("aes-256-xts:aes-256-cts:v2+wrappedkey_v1"));
    }

    #[test]
    fn a_name_is_read_back_only_at_its_own_length() {
        let dir = std::env::temp_dir().join(format!("skyward-fscrypt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("ref");
        std::fs::write(&good, [7u8; NAME_BYTES]).unwrap();
        assert_eq!(recorded_name(&good).unwrap(), [7u8; NAME_BYTES]);
        let short = dir.join("short");
        std::fs::write(&short, [7u8; 8]).unwrap();
        assert!(recorded_name(&short).is_err());
    }
}
