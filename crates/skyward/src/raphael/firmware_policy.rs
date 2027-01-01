//! Which shared partitions a secondary system's installer may change.

use anyhow::{Context, Result};

/// How a shared partition is offered to a secondary system's installer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    /// Firmware the ROM may update: writes are captured.
    Capture,
    /// Read-only: device-unique data, the shared Recovery and partitions
    /// that hold user or boot state for every system.
    ReadOnly,
}

/// Partitions an installer must never change for one system only. They
/// hold calibration, keys or state for the whole device, or are the shared
/// Recovery itself.
const READ_ONLY: [&str; 22] = [
    "misc", "persist", "persistbak", "modemst1", "modemst2", "fsg", "fsc", "ssd", "frp", "devinfo", "keystore",
    "sec", "secdata", "splash", "ddr", "cdt", "limits", "toolsfv", "recovery", "cache", "ffu", "rawdump",
];

pub(crate) fn access(name: &str) -> Access {
    let base = name.strip_suffix("bak").filter(|base| !base.is_empty()).unwrap_or(name);
    if READ_ONLY.contains(&name) || READ_ONLY.contains(&base) || name.starts_with("userdata") || name.starts_with("metadata") {
        Access::ReadOnly
    } else {
        Access::Capture
    }
}

/// Partitions in the boot chain: writing a mismatched or corrupt image can
/// leave the phone unable to reach Fastboot or Recovery, which only EDL can
/// repair. The confirmation page names them.
pub(crate) fn boot_chain(name: &str) -> bool {
    let base = name.strip_suffix("bak").unwrap_or(name);
    matches!(base, "xbl" | "xbl_config" | "abl" | "tz" | "hyp" | "aop" | "devcfg" | "keymaster" | "storsec"
        | "uefisecapp" | "qupfw" | "imagefv" | "cmnlib" | "cmnlib64")
}

/// `allocated/total metadata` from a snapshot's status.
pub(crate) fn usage(text: &str) -> Result<(u64, u64)> {
    let mut words = text.split_whitespace();
    let (allocated, _) = words.next().and_then(|usage| usage.split_once('/')).context("no snapshot usage")?;
    let metadata = words.next().context("no snapshot metadata size")?;
    Ok((allocated.parse()?, metadata.parse()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_state_stays_read_only_and_firmware_is_captured() {
        for name in ["persist", "persistbak", "modemst1", "fsg", "misc", "recovery", "devinfo", "frp", "userdata", "metadata_b", "cache"] {
            assert_eq!(access(name), Access::ReadOnly, "{name}");
        }
        for name in ["xbl", "xblbak", "abl", "tz", "modem", "dsp", "bluetooth", "logo", "keymaster", "cmnlib64bak"] {
            assert_eq!(access(name), Access::Capture, "{name}");
        }
        assert!(boot_chain("xblbak") && boot_chain("abl") && boot_chain("keymaster"));
        assert!(!boot_chain("modem") && !boot_chain("logo") && !boot_chain("bluetooth"));
    }

    #[test]
    fn snapshot_usage_reads_allocated_and_metadata_sectors() -> Result<()> {
        assert_eq!(usage("16/262144 16")?, (16, 16));
        assert_eq!(usage("2048/262144 24")?, (2048, 24));
        assert!(usage("Invalid").is_err());
        Ok(())
    }
}
