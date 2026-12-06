use anyhow::{Context, Result, ensure};
use skyward_bootimg::Ramdisk;
use std::{fs, path::Path};

const PROGRAMS: &[&str] = &[
    "qrtr-ns", "pd-mapper", "tftp_server", "rmt_storage", "pm-service", "pm-proxy", "cnss-daemon",
];
const IPA: &[&str] = &[
    "ipa_fws.mdt", "ipa_fws.b00", "ipa_fws.b01", "ipa_fws.b02", "ipa_fws.b03", "ipa_fws.b04",
    "ipa_uc.mdt", "ipa_uc.b00", "ipa_uc.b01", "ipa_uc.b02",
];

pub fn pack(ramdisk: &mut Ramdisk, source: &Path) -> Result<()> {
    let add = |ramdisk: &mut Ramdisk, relative: &str, target: &str, mode| {
        let path = source.join(relative);
        let data = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        ensure!(!data.is_empty(), "empty Raphael WLAN asset {relative}");
        ramdisk.add(target, mode, data)
    };
    for program in PROGRAMS {
        let relative = format!("bin/{program}");
        add(ramdisk, &relative, &format!("skyward/raphael-radio/{relative}"), 0o755)?;
    }
    let mut libraries = fs::read_dir(source.join("lib64"))?.collect::<std::io::Result<Vec<_>>>()?;
    libraries.sort_by_key(|entry| entry.file_name());
    ensure!(!libraries.is_empty(), "Raphael WLAN runtime has no libraries");
    for entry in libraries {
        let name = entry.file_name();
        let name = name.to_str().context("Raphael WLAN library name isn't UTF-8")?;
        ensure!(entry.file_type()?.is_file() && name.starts_with("lib") && name.ends_with(".so"),
            "unexpected Raphael WLAN library {name}");
        let relative = format!("lib64/{name}");
        add(ramdisk, &relative, &format!("skyward/raphael-radio/{relative}"), 0o644)?;
    }
    add(ramdisk, "WCNSS_qcom_cfg.ini", "skyward/raphael-radio/etc/wifi/WCNSS_qcom_cfg.ini", 0o644)?;
    add(ramdisk, "vndservice_contexts", "skyward/raphael-radio/etc/selinux/vndservice_contexts", 0o644)?;
    for name in IPA {
        add(ramdisk, &format!("firmware/{name}"), &format!("system/etc/firmware/{name}"), 0o644)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime() -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        for folder in ["bin", "lib64", "firmware"] {
            fs::create_dir(root.join(folder)).unwrap();
        }
        for program in PROGRAMS {
            fs::write(root.join("bin").join(program), b"program").unwrap();
        }
        for firmware in IPA {
            fs::write(root.join("firmware").join(firmware), b"firmware").unwrap();
        }
        fs::write(root.join("lib64/libqrtr.so"), b"library").unwrap();
        fs::write(root.join("WCNSS_qcom_cfg.ini"), b"configuration").unwrap();
        fs::write(root.join("vndservice_contexts"), b"contexts").unwrap();
        directory
    }

    #[test]
    fn standalone_radio_is_packed_outside_the_rom_vendor_mount() {
        let source = runtime();
        let mut ramdisk = Ramdisk { entries: Vec::new() };
        pack(&mut ramdisk, source.path()).unwrap();

        for (path, data, permissions) in [
            ("skyward/raphael-radio/bin/qrtr-ns", b"program".as_slice(), 0o755),
            ("skyward/raphael-radio/lib64/libqrtr.so", b"library".as_slice(), 0o644),
            ("skyward/raphael-radio/etc/wifi/WCNSS_qcom_cfg.ini", b"configuration".as_slice(), 0o644),
            ("skyward/raphael-radio/etc/selinux/vndservice_contexts", b"contexts".as_slice(), 0o644),
            ("system/etc/firmware/ipa_fws.mdt", b"firmware".as_slice(), 0o644),
        ] {
            let entry = ramdisk.find(path).unwrap();
            assert_eq!(entry.data, data, "{path}");
            assert_eq!(entry.mode & 0o777, permissions, "{path}");
        }
        assert!(!ramdisk.entries.iter().any(|entry| entry.name.starts_with("vendor/")));
    }

    #[test]
    fn standalone_radio_rejects_missing_service_contexts_and_firmware() {
        for name in ["vndservice_contexts", "firmware/ipa_fws.mdt"] {
            let source = runtime();
            fs::remove_file(source.path().join(name)).unwrap();
            let mut ramdisk = Ramdisk { entries: Vec::new() };
            let error = pack(&mut ramdisk, source.path()).unwrap_err();
            assert!(error.to_string().contains(name), "{error:#}");
        }
    }
}
