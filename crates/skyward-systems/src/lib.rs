//! A second system beside the one installed: its root in a fixed area of
//! the data partition, and the boot sets of both, the kernel and ramdisk
//! the bootloader starts, kept in a store area of their own. Switching
//! writes one or the other into the boot and init_boot partitions of the
//! slot that starts next; nothing else of the phone changes.

use std::collections::HashMap;

#[cfg(feature = "runtime")]
pub mod boot;
#[cfg(feature = "runtime")]
pub mod install;
#[cfg(feature = "runtime")]
pub mod package;
#[cfg(feature = "runtime")]
pub mod state;
#[cfg(feature = "runtime")]
pub mod store;
#[cfg(feature = "runtime")]
pub mod switch;

#[cfg(feature = "runtime")]
pub use state::State;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "runtime", derive(serde::Serialize, serde::Deserialize), serde(rename_all = "lowercase"))]
pub enum Who {
    /// The system in the phone's own partitions.
    Installed,
    /// The system in the data partition's area.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// What the state says.
    Recorded,
    /// The other system's boot set by the state, and something another
    /// hand wrote since in fact: the installed system's saved boot set is
    /// not written over that unasked.
    Rewritten,
    /// The installed system's boot set by the state, and in fact an
    /// init_boot image that starts a system from the data partition: the
    /// state that said so is gone, and the installed system's saved boot
    /// set with it where the data partition was erased as well.
    Unrecorded,
}

/// What the pages show of the systems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overview {
    /// The system installed in the phone's own partitions, as it names
    /// itself.
    pub installed: Named,
    pub other: Option<Other>,
    /// The other system's boot set is in the boot partitions, so it is the
    /// one that starts.
    pub other_starts: bool,
    /// The installed system's kernel side has changed since the other
    /// system was installed: its vendor_boot or its dtbo, which the other
    /// system starts with too.
    pub changed: bool,
    /// What the boot partitions hold, set against what is kept of them.
    pub held: Held,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    pub name: String,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Other {
    pub id: String,
    pub name: String,
    pub version: String,
    /// The bytes its root takes in the data partition.
    pub size: u64,
}

/// What the installed system calls itself, by its properties: HyperOS by
/// the major version Xiaomi gives it, any other by its Android version;
/// with the build it is, where it says.
pub fn installed_name(props: &HashMap<String, String>, version_prop: &str) -> Named {
    let name = match (props.get("ro.mi.os.version.code"), props.get("ro.build.version.release")) {
        (Some(code), _) => format!("HyperOS {code}"),
        (None, Some(release)) => format!("Android {release}"),
        (None, None) => "Android".into(),
    };
    let version = props.get(version_prop).or_else(|| props.get("ro.build.display.id")).cloned();
    Named { name, version }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn the_installed_system_is_named_as_it_names_itself() {
        let hyper = props(&[("ro.mi.os.version.code", "3"), ("ro.build.version.release", "16"), ("ro.mi.os.version.incremental", "OS3.0.308.0.WMACNXM")]);
        assert_eq!(installed_name(&hyper, "ro.mi.os.version.incremental"), Named { name: "HyperOS 3".into(), version: Some("OS3.0.308.0.WMACNXM".into()) });
        let custom = props(&[("ro.build.version.release", "16"), ("ro.build.display.id", "lineage_ishtar-userdebug 16 BP2A")]);
        assert_eq!(
            installed_name(&custom, "ro.mi.os.version.incremental"),
            Named { name: "Android 16".into(), version: Some("lineage_ishtar-userdebug 16 BP2A".into()) }
        );
    }
}
