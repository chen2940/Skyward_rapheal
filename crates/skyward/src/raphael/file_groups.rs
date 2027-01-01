//! What a secondary system is made of on the primary Data partition: its
//! record in the manifest, the areas its partitions live in, and the boot
//! images it starts from. Nothing here touches a device, so the rules can
//! be checked on a computer.

use crate::raphael_gpt::multi_android::Group;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use skyward_block::area::{Area, HEADER};
use skyward_system_init::{GroupConfig, check_areas};
use std::collections::BTreeMap;

/// The manifest's format version.
pub const VERSION: u32 = 3;
/// The physical boot partitions a group has, in the order hashes follow.
pub const BOOT_ROLES: [&str; 3] = ["boot", "dtbo", "vbmeta"];
/// The system's own physical backings, written from ROM images.
pub const ROM_ROLES: [&str; 3] = ["system", "vendor", "cust"];
/// Firmware Android loads by partition name after boot: each group keeps
/// its own copy. Boot-chain firmware stays shared.
pub const FIRMWARE_ROLES: [&str; 3] = ["modem", "dsp", "bluetooth"];
pub const GIB: u64 = 1 << 30;
pub const MIN_DATA: u64 = 8 * GIB;
/// Room on primary Data that stays free after an install.
pub const DATA_RESERVE: u64 = 512 << 20;
const SECTOR: u64 = 512;

pub type Hash = [u8; 32];

#[derive(Clone, Copy)]
pub enum MainAccess {
    Boot,
    ResetData,
    ReplaceMetadata,
    ReplaceCache,
    ChangeLayout,
}

impl MainAccess {
    pub fn partition(name: &str) -> Option<Self> {
        match name {
            _ if BOOT_ROLES.contains(&name) => Some(Self::Boot),
            "userdata" => Some(Self::ResetData),
            "metadata" => Some(Self::ReplaceMetadata),
            "cache" => Some(Self::ReplaceCache),
            _ => None,
        }
    }

    pub fn check(self, active: Option<Group>) -> Result<()> {
        let Some(active) = active else { return Ok(()) };
        match self {
            Self::Boot => ensure!(active == Group::A, "Switch to the primary system first. The secondary system's boot images are active."),
            Self::ResetData => anyhow::bail!("Remove the secondary systems before formatting Data. Their files are on primary Data."),
            Self::ReplaceMetadata => anyhow::bail!("Remove the secondary systems before replacing Metadata. It holds their system records."),
            Self::ReplaceCache => ensure!(active == Group::A, "Switch to the primary system before replacing Cache. It holds the primary boot backup."),
            Self::ChangeLayout => anyhow::bail!("Remove the secondary systems before changing the partition layout. This operation can destroy their files on Data."),
        }
        Ok(())
    }
}

pub fn check_live_boot(group: Group, expected: Option<&[Hash]>, live: &[Hash]) -> Result<()> {
    ensure!(group == Group::A || expected == Some(live),
        "the active secondary system's boot partitions changed outside multi-Android; restore its original boot images before switching");
    Ok(())
}

/// A boot image kept in a group's folder: gzip-compressed on disk, with
/// the hash of both the compressed file and the raw image it holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootImage {
    pub raw_sha: Hash,
    pub gz_sha: Hash,
    pub raw_len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootFiles {
    pub boot: BootImage,
    pub dtbo: BootImage,
    pub vbmeta: BootImage,
}

impl BootFiles {
    pub fn get(&self, role: &str) -> Option<&BootImage> {
        match role {
            "boot" => Some(&self.boot),
            "dtbo" => Some(&self.dtbo),
            "vbmeta" => Some(&self.vbmeta),
            _ => None,
        }
    }
}

/// One group of the manifest. The primary group has only a label and its
/// saved boot images; a secondary group also has its areas and the ROM's
/// first-stage fstab for the program that starts it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct System {
    pub id: [u8; 16],
    pub label: String,
    #[serde(default)]
    pub areas: BTreeMap<String, Area>,
    #[serde(default)]
    pub boot: Option<BootFiles>,
    #[serde(default)]
    pub legacy_sar: bool,
    #[serde(default)]
    pub system_filesystem: String,
    #[serde(default)]
    pub fstab: String,
    #[serde(default)]
    pub ready: bool,
}

impl System {
    pub fn new(id: [u8; 16], label: String) -> Self {
        Self { id, label, areas: BTreeMap::new(), boot: None, legacy_sar: false, system_filesystem: String::new(), fstab: String::new(), ready: false }
    }

    pub fn is_primary(&self) -> bool {
        self.areas.is_empty() && self.fstab.is_empty()
    }

    /// What the first program is told to lay out for this group.
    pub fn config(&self, group: Group) -> Result<GroupConfig> {
        check_areas(&self.areas)?;
        Ok(GroupConfig {
            id: group.letter().to_string(),
            legacy_sar: self.legacy_sar,
            system_filesystem: self.system_filesystem.clone(),
            fstab: self.fstab.clone(),
            areas: self.areas.clone(),
        })
    }
}

/// The manifest kept on /metadata, with a copy in /cache.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deployment {
    pub version: u32,
    /// The group the boot partitions start.
    pub active: Group,
    pub systems: BTreeMap<Group, System>,
    /// Firmware roles each group has its own area for.
    #[serde(default)]
    pub firmware: Vec<String>,
    /// The hash of each boot partition's whole content as multi-Android
    /// last wrote it; none until the first switch.
    #[serde(default)]
    pub boot_hashes: Option<Vec<Hash>>,
}

impl Deployment {
    pub fn new(primary_id: [u8; 16]) -> Self {
        let mut primary = System::new(primary_id, "Primary".into());
        // The primary system is the phone's own layout and is always usable.
        primary.ready = true;
        Self {
            version: VERSION,
            active: Group::A,
            systems: BTreeMap::from([(Group::A, primary)]),
            firmware: Vec::new(),
            boot_hashes: None,
        }
    }

    /// The next free group letter after the primary.
    pub fn next_group(&self) -> Option<Group> {
        Group::all().skip(1).find(|group| !self.systems.contains_key(group))
    }

    pub fn secondary_count(&self) -> usize {
        self.systems.keys().filter(|group| **group != Group::A).count()
    }

    pub fn group_of(&self, id: [u8; 16]) -> Option<Group> {
        self.systems.iter().find(|(_, system)| system.id == id).map(|(group, _)| *group)
    }
}

/// What a new group may take: the ROM's required System and Vendor sizes
/// (none for a ZIP that runs its own installer), and the user's choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Backing {
    pub required: Option<[u64; 2]>,
    pub chosen: [Option<u64>; 2],
}

impl Backing {
    /// Retrofit images must fill their backings exactly, so a choice does
    /// not apply to them.
    pub fn rom(sizes: [u64; 2], retrofit: bool, chosen: [Option<u64>; 2]) -> Self {
        if retrofit {
            Self { required: Some(sizes), chosen: [None, None] }
        } else {
            Self { required: Some(sizes), chosen }
        }
    }
}

/// The sizes a new group's areas take.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub target: Group,
    /// Role -> payload bytes, past the area header.
    pub capacities: BTreeMap<String, u64>,
    /// Bytes the areas take on primary Data, headers and all.
    pub total_bytes: u64,
    pub firmware: Vec<String>,
}

fn aligned(bytes: u64, name: &str) -> Result<u64> {
    ensure!(bytes > 0 && bytes.is_multiple_of(SECTOR), "{name} size {bytes} is not in whole sectors");
    Ok(bytes.next_multiple_of(4096))
}

/// The layout of the group `target`: `rom` is the System and Vendor sizes
/// a ROM's images need and whether they are retrofit, or none for an
/// installer ZIP; `primary` is the size of each role's primary partition
/// (cust, metadata, the switched firmware and, for an installer, system
/// and vendor).
pub fn plan_layout(
    target: Group,
    firmware: Vec<String>,
    rom: Option<([u64; 2], bool)>,
    chosen: [Option<u64>; 2],
    secondary_gib: u64,
    primary: &BTreeMap<String, u64>,
) -> Result<Layout> {
    ensure!(secondary_gib >= MIN_DATA / GIB, "secondary Data needs at least {} GiB", MIN_DATA / GIB);
    let mut capacities = BTreeMap::new();
    let data = secondary_gib.checked_mul(GIB).context("secondary Data size overflow")?;
    capacities.insert("userdata".to_string(), data);
    let pick = |index: usize, name: &str| -> Result<u64> {
        let base = match rom {
            Some((sizes, _)) => Some(sizes[index]),
            None => primary.get(name).copied(),
        };
        let bytes = match (rom, chosen[index], base) {
            // A retrofit image must fill its backing exactly.
            (Some((sizes, true)), _, _) => sizes[index],
            (_, Some(chosen), Some(base)) => {
                if rom.is_some() {
                    ensure!(chosen >= base, "{name} needs {base} bytes, more than the chosen {chosen}");
                }
                chosen
            }
            (_, Some(chosen), None) => chosen,
            (_, None, Some(base)) => base,
            (_, None, None) => anyhow::bail!("the ROM gives no {name} size"),
        };
        aligned(bytes, name)
    };
    capacities.insert("system".to_string(), pick(0, "system")?);
    capacities.insert("vendor".to_string(), pick(1, "vendor")?);
    for role in ["cust", "metadata"].into_iter().chain(firmware.iter().map(String::as_str)) {
        if let Some(&bytes) = primary.get(role) {
            capacities.insert(role.to_string(), aligned(bytes, role)?);
        }
    }
    let total_bytes = capacities
        .values()
        .try_fold(0u64, |total, &bytes| total.checked_add(HEADER + bytes))
        .context("multi-Android layout size overflow")?;
    Ok(Layout { target, capacities, total_bytes, firmware })
}

/// The hash of a partition's whole content: `raw` followed by zeros to
/// `capacity`.
pub fn partition_hash(raw: &[u8], capacity: u64) -> Result<Hash> {
    ensure!(raw.len() as u64 <= capacity, "image of {} bytes exceeds its {capacity}-byte partition", raw.len());
    let mut hash = Sha256::new();
    hash.update(raw);
    let zeros = vec![0u8; 1 << 20];
    let mut left = capacity - raw.len() as u64;
    while left > 0 {
        let count = left.min(zeros.len() as u64) as usize;
        hash.update(&zeros[..count]);
        left -= count as u64;
    }
    Ok(hash.finalize().into())
}

/// The boot images a secondary group starts from: its ROM's own `boot`,
/// `dtbo` and `vbmeta` made to start the group's files through `shim`.
pub fn prepare_boot(original: [&[u8]; 3], shim: &[u8], config: &GroupConfig) -> Result<[Vec<u8>; 3]> {
    let text = config.to_toml()?;
    let boot = skyward_bootimg::secondary_boot(original[0], shim, text.as_bytes()).context("prepare the group's boot image")?;
    let vbmeta = skyward_bootimg::secondary_vbmeta(original[2]).context("prepare the group's vbmeta image")?;
    Ok([boot, original[1].to_vec(), vbmeta])
}

/// What the first program needs to know about a ROM's boot image: its
/// first-stage fstab, whether its system partition is the root itself,
/// and the filesystem its system image holds (probed from the first
/// blocks of `system_prefix` when the system is static).
pub fn boot_layout(boot: &[u8], system_prefix: &[u8]) -> Result<(String, bool, String)> {
    let (fstab, legacy) = skyward_bootimg::first_stage_fstab(boot)?;
    let filesystem = if legacy {
        probe_filesystem(system_prefix).unwrap_or_default()
    } else {
        String::new()
    };
    Ok((fstab, legacy, filesystem))
}

fn probe_filesystem(prefix: &[u8]) -> Option<String> {
    if prefix.len() < 4096 + 64 {
        return None;
    }
    skyward_block::probe::android_filesystem(prefix[1024..4096].try_into().ok()?).ok().flatten().map(|(name, _)| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_groups_protect_only_storage_and_the_active_secondary_boot() {
        let secondary = Group::try_from(1).unwrap();
        for role in BOOT_ROLES {
            let access = MainAccess::partition(role).unwrap();
            assert!(access.check(None).is_ok());
            assert!(access.check(Some(Group::A)).is_ok());
            assert!(access.check(Some(secondary)).is_err());
        }
        for role in ["system", "vendor", "cust", "recovery"] {
            assert!(MainAccess::partition(role).is_none());
        }
        for access in [MainAccess::ResetData, MainAccess::ReplaceMetadata, MainAccess::ChangeLayout] {
            assert!(access.check(None).is_ok());
            assert!(access.check(Some(Group::A)).is_err());
            assert!(access.check(Some(secondary)).is_err());
        }
        assert!(MainAccess::ReplaceCache.check(Some(Group::A)).is_ok());
        assert!(MainAccess::ReplaceCache.check(Some(secondary)).is_err());
    }

    #[test]
    fn switching_accepts_a_new_primary_boot_and_checks_the_secondary_boot() {
        let secondary = Group::try_from(1).unwrap();
        let saved = [[1; 32], [2; 32], [3; 32]];
        let changed = [[4; 32], [2; 32], [3; 32]];
        assert!(check_live_boot(Group::A, Some(&saved), &changed).is_ok());
        assert!(check_live_boot(secondary, Some(&saved), &saved).is_ok());
        assert!(check_live_boot(secondary, Some(&saved), &changed).is_err());
    }

    fn primary() -> BTreeMap<String, u64> {
        BTreeMap::from([
            ("system".to_string(), 3 * GIB),
            ("vendor".to_string(), 2 * GIB),
            ("cust".to_string(), GIB),
            ("metadata".to_string(), 16 << 20),
            ("modem".to_string(), 320 << 20),
            ("dsp".to_string(), 64 << 20),
            ("bluetooth".to_string(), 1 << 20),
        ])
    }

    fn area(role: &str, id: &str, size: u64) -> Area {
        Area {
            partition: "userdata".into(),
            file: format!("/data/skyward/systems/b/{role}.img").into(),
            id: id.into(),
            size,
            extents: vec![(1 << 20, size)],
        }
    }

    #[test]
    fn an_image_rom_takes_the_sizes_its_images_need_or_the_chosen_ones() {
        let layout = plan_layout(Group::try_from(1).unwrap(), vec!["modem".into(), "dsp".into()], Some(([5 * GIB, 7 * GIB], false)), [None, None], 16, &primary()).unwrap();
        assert_eq!(layout.capacities["system"], 5 * GIB);
        assert_eq!(layout.capacities["vendor"], 7 * GIB);
        assert_eq!(layout.capacities["userdata"], 16 * GIB);
        assert_eq!(layout.capacities["cust"], GIB);
        assert_eq!(layout.capacities["metadata"], 16 << 20);
        assert_eq!(layout.capacities["modem"], 320 << 20);
        let expected: u64 = layout.capacities.values().map(|bytes| HEADER + bytes).sum();
        assert_eq!(layout.total_bytes, expected);
        let bigger = plan_layout(Group::try_from(1).unwrap(), vec![], Some(([5 * GIB, 7 * GIB], false)), [Some(8 * GIB), Some(7 * GIB)], 16, &primary()).unwrap();
        assert_eq!((bigger.capacities["system"], bigger.capacities["vendor"]), (8 * GIB, 7 * GIB));
        assert!(plan_layout(Group::try_from(1).unwrap(), vec![], Some(([5 * GIB, 7 * GIB], false)), [Some(4 * GIB), None], 16, &primary()).is_err(), "smaller than the ROM needs");
        assert!(plan_layout(Group::try_from(1).unwrap(), vec![], Some(([5 * GIB, 7 * GIB], false)), [None, None], 4, &primary()).is_err(), "less than 8 GiB");
    }

    #[test]
    fn a_retrofit_rom_keeps_its_own_sizes_and_an_installer_follows_the_primary() {
        let retrofit = plan_layout(Group::try_from(1).unwrap(), vec![], Some(([5 * GIB, 7 * GIB], true)), [Some(8 * GIB), None], 16, &primary()).unwrap();
        assert_eq!((retrofit.capacities["system"], retrofit.capacities["vendor"]), (5 * GIB, 7 * GIB));
        let script = plan_layout(Group::try_from(1).unwrap(), vec![], None, [None, None], 16, &primary()).unwrap();
        assert_eq!((script.capacities["system"], script.capacities["vendor"]), (3 * GIB, 2 * GIB));
        let smaller = plan_layout(Group::try_from(1).unwrap(), vec![], None, [Some(1 * GIB), None], 16, &primary()).unwrap();
        assert_eq!(smaller.capacities["system"], GIB, "an installer may take less than the primary");
    }

    #[test]
    fn the_manifest_round_trips_through_json() {
        let mut deployment = Deployment::new([7; 16]);
        deployment.firmware = vec!["modem".into(), "dsp".into()];
        let target = Group::try_from(1).unwrap();
        let mut system = System::new([9; 16], "Second".into());
        system.areas.insert("system".into(), area("system", "00112233445566778899aabbccddeeff", 8192));
        system.areas.insert("vendor".into(), area("vendor", "ffeeddccbbaa99887766554433221100", 8192));
        system.fstab = "vendor /vendor ext4 ro wait,avb\n".into();
        system.ready = true;
        system.boot = Some(BootFiles {
            boot: BootImage { raw_sha: [1; 32], gz_sha: [2; 32], raw_len: 4096 },
            dtbo: BootImage { raw_sha: [3; 32], gz_sha: [4; 32], raw_len: 4096 },
            vbmeta: BootImage { raw_sha: [5; 32], gz_sha: [6; 32], raw_len: 4096 },
        });
        deployment.systems.insert(target, system.clone());
        deployment.boot_hashes = Some(vec![[1; 32], [2; 32], [3; 32]]);
        let text = serde_json::to_string(&deployment).unwrap();
        let back: Deployment = serde_json::from_str(&text).unwrap();
        assert_eq!(back, deployment);
        assert_eq!(back.systems[&target].config(target).unwrap().fstab, system.fstab);
        assert_eq!(back.next_group(), Group::try_from(2).ok());
        assert_eq!(back.secondary_count(), 1);
        assert_eq!(back.group_of([9; 16]), Some(target));
    }

    #[test]
    fn a_partition_hash_covers_the_zeros_after_the_image() {
        let raw = b"image";
        let full = partition_hash(raw, 16).unwrap();
        let mut bytes = raw.to_vec();
        bytes.resize(16, 0);
        assert_eq!(full, <[u8; 32]>::from(Sha256::digest(&bytes)));
        assert!(partition_hash(&[0; 32], 16).is_err());
    }

    #[test]
    fn a_secondary_boot_set_gets_the_program_and_relaxed_vbmeta() {
        let mut stock = vec![0; 4096 * 2];
        stock[..8].copy_from_slice(b"ANDROID!");
        for (at, value) in [(8, 18u32), (16, 0), (36, 4096), (40, 1), (1644, 1648)] {
            stock[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        stock[4096..4114].copy_from_slice(b"kernskip_initramfs");
        let dtbo = vec![1u8; 512];
        let mut vbmeta = vec![0u8; 4096];
        vbmeta[..4].copy_from_slice(b"AVB0");
        let mut system = System::new([1; 16], "Test".into());
        system.areas.insert("system".into(), area("system", "00112233445566778899aabbccddeeff", 8192));
        let config = system.config(Group::try_from(1).unwrap()).unwrap();
        let [boot, dtbo_out, vbmeta_out] = prepare_boot([&stock, &dtbo, &vbmeta], b"\x7fELFshim", &config).unwrap();
        assert_eq!(dtbo_out, dtbo);
        assert_eq_vbmeta_flags(&vbmeta_out);
        let image = skyward_bootimg::BootImage::parse_any(&boot).unwrap();
        let ramdisk = skyward_bootimg::Ramdisk::decode(&image.ramdisk).unwrap();
        assert!(ramdisk.find("init").unwrap().data.starts_with(b"\x7fELF"));
        let written = skyward_system_init::GroupConfig::parse(std::str::from_utf8(&ramdisk.find("skyward/group.toml").unwrap().data).unwrap()).unwrap();
        assert_eq!(written, config);
    }

    fn assert_eq_vbmeta_flags(vbmeta: &[u8]) {
        assert_eq!(u32::from_be_bytes(vbmeta[120..124].try_into().unwrap()), 3);
    }
}
