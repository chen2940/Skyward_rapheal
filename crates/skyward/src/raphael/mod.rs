//! Redmi K20 Pro (`raphael`) platform adaptation modules:
//! dual-layout detection, GPT resizing, partition/mount release,
//! Keymaster/Gatekeeper & radio helpers, and boot target switching.

#[cfg(any(target_os = "android", test))]
pub(crate) mod boot;
#[cfg(any(target_os = "android", test))]
pub(crate) mod firmware_policy;
#[cfg(any(target_os = "android", test))]
pub(crate) mod file_groups;
#[cfg(any(target_os = "android", test))]
pub(crate) mod gpt;
#[cfg(any(test, target_os = "android"))]
pub(crate) mod key_profile;
#[cfg(target_os = "android")]
pub(crate) mod keys;
#[cfg(any(target_os = "android", test))]
pub(crate) mod layout;
#[cfg(any(target_os = "android", test))]
pub(crate) mod parts;
#[cfg(target_os = "android")]
pub(crate) mod radio;
#[cfg(target_os = "android")]
pub(crate) mod resize;
#[cfg(any(target_os = "android", all(test, unix)))]
pub(crate) mod torch;
#[cfg(any(target_os = "android", test))]
pub(crate) mod unmount;
