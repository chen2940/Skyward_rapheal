//! What Skyward's first program for a secondary system is told, and the
//! small rules about partition names the recovery and the program share.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use skyward_block::area::Area;
use std::collections::BTreeMap;

/// Where the program finds what it is told, in the ramdisk.
pub const CONFIG: &str = "skyward/group.toml";
/// Where the program makes the block devices a system's fstab names.
pub const NODES: &str = "/dev/block/skyward";
/// The prefix the program gives its device-mapper devices.
pub const DM_PREFIX: &str = "skyward-";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Init {
    Split,
    Legacy,
}

impl Init {
    pub fn select(split: bool, legacy_sar: bool, root_init: bool) -> Option<Self> {
        if split {
            Some(Self::Split)
        } else if legacy_sar && root_init {
            Some(Self::Legacy)
        } else {
            None
        }
    }

    pub fn command(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Split => ("/system/bin/init", Some("selinux_setup")),
            Self::Legacy => ("/init", None),
        }
    }
}

/// What the program lays out before the system's own init starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupConfig {
    /// The group's letter, for messages and device names.
    pub id: String,
    /// The system partition is the root itself (legacy system-as-root).
    pub legacy_sar: bool,
    /// The filesystem the system image holds, for a legacy root.
    #[serde(default)]
    pub system_filesystem: String,
    /// The ROM's first-stage fstab, as it shipped.
    pub fstab: String,
    /// The area holding each role's bytes, by role name.
    pub areas: BTreeMap<String, Area>,
}

impl GroupConfig {
    pub fn parse(text: &str) -> Result<GroupConfig> {
        toml::from_str(text).context("read the group's layout")
    }

    pub fn to_toml(&self) -> Result<String> {
        toml::to_string(self).context("write the group's layout")
    }

    /// The bytes a role's area holds past its header.
    pub fn capacity(&self, role: &str) -> Option<u64> {
        self.areas.get(role).map(|area| area.size - skyward_block::area::HEADER)
    }
}

/// The partition name at the end of a by-name path, such as `vendor` for
/// `/dev/block/bootdevice/by-name/vendor` or `/dev/block/by-name/vendor`.
pub fn by_name(path: &str) -> Option<&str> {
    let (_, rest) = path.split_once("/by-name/")?;
    (!rest.is_empty() && !rest.contains('/') && path.starts_with("/dev/block/")).then_some(rest)
}

/// Where the program's device for `name` is made.
pub fn node(name: &str) -> String {
    format!("{NODES}/{name}")
}

/// The device path a ROM's fstab entry reaches: a by-name path becomes the
/// program's node of the same partition name, anything else stays as it is.
pub fn rewrite_device(device: &str) -> String {
    match by_name(device) {
        Some(name) => node(name),
        None => device.to_string(),
    }
}

/// An fstab with every by-name device path pointed at the program's nodes;
/// lines that change nothing stay as they were, spacing and all.
pub fn rewrite_fstab(text: &str) -> String {
    rewrite_fstab_with(text, |path| by_name(path).map(node))
}

pub fn rewrite_fstab_with(text: &str, device: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let ending = &line[body.len()..];
        let trimmed = body.trim_start();
        if trimmed.starts_with('#') {
            out.push_str(line);
            continue;
        }
        let indent = &body[..body.len() - trimmed.len()];
        let Some(end_of_device) = trimmed.find(char::is_whitespace) else {
            out.push_str(line);
            continue;
        };
        let (first, rest) = trimmed.split_at(end_of_device);
        let Some(rewritten) = device(first) else {
            out.push_str(line);
            continue;
        };
        out.push_str(indent);
        out.push_str(&rewritten);
        out.push_str(rest);
        out.push_str(ending);
    }
    out
}

pub fn rewrite_init_rc(text: &str, device: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with('#') {
            out.push_str(line);
            continue;
        }
        for token in line.split_inclusive(char::is_whitespace) {
            let word = token.trim_end_matches(char::is_whitespace);
            let value = word.strip_prefix('"').and_then(|word| word.strip_suffix('"')).unwrap_or(word);
            if let Some(replacement) = device(value) {
                let quote = if value.len() == word.len() { "" } else { "\"" };
                out.push_str(quote);
                out.push_str(&replacement);
                out.push_str(quote);
                out.push_str(&token[word.len()..]);
            } else {
                out.push_str(token);
            }
        }
    }
    out
}

/// Check that the areas a group is made of are sane: unique ids, whole
/// sectors, inside the partition they lie in.
pub fn check_areas(areas: &BTreeMap<String, Area>) -> Result<()> {
    let mut ids = std::collections::BTreeSet::new();
    for (role, area) in areas {
        ensure!(role.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()), "invalid area role {role:?}");
        ensure!(ids.insert(area.id.clone()), "two areas share the id of {role}");
        ensure!(area.size > skyward_block::area::HEADER && area.size.is_multiple_of(512), "area {role} has an invalid size");
        ensure!(area.partition == "userdata", "area {role} lies in {}, not the data partition", area.partition);
        area.pieces(0, area.size)?;
        for &(offset, length) in &area.extents {
            ensure!(offset.is_multiple_of(512) && length.is_multiple_of(512), "area {role} lies outside whole sectors");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_the_init_from_the_mounted_system_layout() {
        assert_eq!(Init::select(false, true, true).unwrap().command(), ("/init", None));
        assert_eq!(Init::select(true, true, true).unwrap().command(), ("/system/bin/init", Some("selinux_setup")));
        assert_eq!(Init::select(true, false, false), Some(Init::Split));
        assert_eq!(Init::select(false, false, true), None);
        assert_eq!(Init::select(false, true, false), None);
    }

    #[test]
    fn legacy_fstab_and_rc_use_dm_nodes_for_group_areas() {
        let device = |path: &str| match by_name(path) {
            Some("userdata") => Some("/dev/block/dm-0".into()),
            Some("cust") => Some("/dev/block/dm-1".into()),
            _ => None,
        };
        let fstab = "/dev/block/by-name/userdata\t/data ext4 rw wait\r\n/dev/block/by-name/cache /cache ext4 rw wait\n";
        assert_eq!(rewrite_fstab_with(fstab, device), "/dev/block/dm-0\t/data ext4 rw wait\r\n/dev/block/by-name/cache /cache ext4 rw wait\n");
        let rc = "on fs\n  wait \"/dev/block/bootdevice/by-name/cust\"\n  mount ext4 /dev/block/by-name/cust /cust ro\n  # wait /dev/block/by-name/cust\n";
        assert_eq!(rewrite_init_rc(rc, device), "on fs\n  wait \"/dev/block/dm-1\"\n  mount ext4 /dev/block/dm-1 /cust ro\n  # wait /dev/block/by-name/cust\n");
    }

    #[test]
    fn by_name_paths_become_the_programs_nodes() {
        assert_eq!(by_name("/dev/block/bootdevice/by-name/vendor"), Some("vendor"));
        assert_eq!(by_name("/dev/block/by-name/metadata"), Some("metadata"));
        assert_eq!(by_name("/dev/block/platform/soc/8804000.sdhci/by-name/vendor"), Some("vendor"));
        assert_eq!(by_name("system"), None);
        assert_eq!(by_name("/devices/platform/soc/8804000.sdhci/mmc_host*"), None);
        assert_eq!(rewrite_device("/dev/block/by-name/userdata"), "/dev/block/skyward/userdata");
        assert_eq!(rewrite_device("system"), "system");
    }

    #[test]
    fn an_fstab_is_rewritten_line_by_line() {
        let text = "# comment /dev/block/by-name/system\n\
/dev/block/bootdevice/by-name/vendor  /vendor  ext4  ro,barrier=1  wait,avb\n\
system  /system  erofs  ro  logical,first_stage_mount\n\
/dev/block/by-name/misc /misc emmc defaults defaults\n";
        let out = rewrite_fstab(text);
        assert_eq!(out, "# comment /dev/block/by-name/system\n\
/dev/block/skyward/vendor  /vendor  ext4  ro,barrier=1  wait,avb\n\
system  /system  erofs  ro  logical,first_stage_mount\n\
/dev/block/skyward/misc /misc emmc defaults defaults\n");
    }

    #[test]
    fn a_config_round_trips_through_toml() {
        let area = Area {
            partition: "userdata".into(),
            file: "/data/skyward/systems/b/system.img".into(),
            id: "00112233445566778899aabbccddeeff".into(),
            size: 8192,
            extents: vec![(1 << 20, 8192)],
        };
        let config = GroupConfig {
            id: "b".into(),
            legacy_sar: false,
            system_filesystem: "erofs".into(),
            fstab: "vendor /vendor erofs ro wait,avb\n".into(),
            areas: BTreeMap::from([("vendor".to_string(), area)]),
        };
        check_areas(&config.areas).unwrap();
        assert_eq!(config.capacity("vendor"), Some(4096));
        let text = config.to_toml().unwrap();
        assert_eq!(GroupConfig::parse(&text).unwrap(), config);
    }

    #[test]
    fn areas_of_the_wrong_shape_are_refused() {
        let area = Area {
            partition: "userdata".into(),
            file: "/data/x".into(),
            id: "00112233445566778899aabbccddeeff".into(),
            size: 8192,
            extents: vec![(1 << 20, 8192)],
        };
        check_areas(&BTreeMap::from([("system".to_string(), area.clone())])).unwrap();
        let mut bad = BTreeMap::from([("system".to_string(), area.clone())]);
        bad.insert("vendor".to_string(), area.clone());
        assert!(check_areas(&bad).is_err(), "the same id twice");
        let mut other = area.clone();
        other.partition = "cache".into();
        assert!(check_areas(&BTreeMap::from([("system".to_string(), other)])).is_err());
        let mut short = area;
        short.size = 2048;
        assert!(check_areas(&BTreeMap::from([("system".to_string(), short)])).is_err());
    }
}
