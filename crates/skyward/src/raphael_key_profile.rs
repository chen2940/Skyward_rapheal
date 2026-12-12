use skyward_block::fstab::Entry;
use skyward_crypto::encryption;

pub const KM40: &str = "/vendor/bin/hw/android.hardware.keymaster@4.0-service-qti";
pub const KM41: &str = "/vendor/bin/hw/android.hardware.keymaster@4.1-service-qti";

pub fn declared_hal(init: &str) -> impl Iterator<Item = &str> {
    init.lines().filter_map(|line| {
        let mut words = line.split_ascii_whitespace();
        if words.next()? != "service" { return None; }
        words.next()?;
        let path = words.next()?;
        matches!(path, KM40 | KM41).then_some(path)
    })
}

pub fn select_hal(has_40: bool, has_41: bool, declares_40: bool, declares_41: bool) -> Option<&'static str> {
    match (has_40, has_41) {
        (true, true) if declares_40 && !declares_41 => Some(KM40),
        (_, true) => Some(KM41),
        (true, false) => Some(KM40),
        _ => None,
    }
}

pub fn encrypted_data(entries: &[Entry]) -> bool {
    !encryption::legacy_qti_ice(entries)
        && (encryption::files(entries) || entries.iter().any(|entry| entry.extra("metadata_encryption").is_some()))
}

pub fn previous_wrapped_profile(has_qti_40: bool, entries: &[Entry]) -> bool {
    !has_qti_40 && entries.iter().any(|entry| {
        entry.extra("metadata_encryption") == Some("aes-256-xts:wrappedkey_v0")
            && entry.extra("fileencryption").is_some_and(|mode| mode.split('+').any(|flag| flag == "wrappedkey_v0"))
    })
}

pub fn android_sdk(properties: &str) -> Option<u32> {
    ["ro.system.build.version.sdk=", "ro.build.version.sdk="].into_iter()
        .find_map(|name| properties.lines().find_map(|line| line.strip_prefix(name)?.trim().parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(flags: &str) -> Vec<Entry> {
        skyward_block::fstab::entries(&format!("/dev/block/by-name/userdata /data f2fs rw {flags}"))
    }

    #[test]
    fn modern_fbe_does_not_require_both_wrapping_flags() {
        assert!(encrypted_data(&table("wait,fileencryption=aes-256-xts:aes-256-cts:v2")));
        assert!(encrypted_data(&table("metadata_encryption=aes-256-xts:wrappedkey_v0")));
        assert!(!encrypted_data(&table("fileencryption=ice,wrappedkey")));
        assert!(!encrypted_data(&table("wait,formattable")));
    }

    #[test]
    fn previously_supported_wrapped_fbe_keeps_its_profile() {
        let entries = table("fileencryption=aes-256-xts:aes-256-cts:v2+wrappedkey_v0,metadata_encryption=aes-256-xts:wrappedkey_v0");
        assert!(encrypted_data(&entries));
        assert!(previous_wrapped_profile(false, &entries));
        assert!(!previous_wrapped_profile(true, &entries));
    }

    #[test]
    fn uses_the_system_sdk_even_if_other_build_properties_disagree() {
        assert_eq!(android_sdk("ro.build.version.sdk=30\nro.system.build.version.sdk=34\r\n"), Some(34));
        assert_eq!(android_sdk("ro.build.version.sdk=34\n"), Some(34));
        assert_eq!(android_sdk("ro.vendor.build.version.sdk=34\n"), None);
    }

    #[test]
    fn installed_lineage_uses_the_declared_default_not_an_unused_executable() {
        let init = format!("# service bad {KM41}\nservice keymaster-4-0 {KM40}\n    class early_hal\nservice strongbox /vendor/bin/hw/android.hardware.keymaster@4.0-strongbox-service-qti\n");
        let declared: Vec<_> = declared_hal(&init).collect();
        assert_eq!(declared, [KM40]);
        assert_eq!(select_hal(true, true, declared.contains(&KM40), declared.contains(&KM41)), Some(KM40));
        assert_eq!(select_hal(true, true, false, true), Some(KM41));
        assert_eq!(select_hal(false, true, false, false), Some(KM41));
        assert_eq!(select_hal(true, false, false, false), Some(KM40));
    }
}
