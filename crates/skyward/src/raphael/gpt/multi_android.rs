use super::{ENTRY_BYTES, Entry, Gpt, LINUX_FILESYSTEM_TYPE, MIB, MIN_DATA, word64};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;

const GIB: u64 = 1024 * MIB;
const ALIGNMENT: u64 = 3 * MIB;
const ROLES: [&str; 5] = ["userdata", "metadata", "system", "vendor", "cust"];
/// Firmware Android loads by partition name after boot: the modem, audio
/// DSP and Bluetooth images ROMs mount from `by-name`. Each group keeps its
/// own copy, switched with the rest of the group. Boot-chain firmware is
/// found by the boot ROM and bootloaders by type GUID, so it stays shared.
const FIRMWARE: [&str; 3] = ["modem", "dsp", "bluetooth"];
const BOOT: [&str; 3] = ["boot", "dtbo", "vbmeta"];
const OPTIONAL_BOOT: [&str; 4] = ["vbmeta_system", "vbmeta_vendor", "vendor_boot", "init_boot"];
const FASTBOOT_PARTITION_NAME_BYTES: usize = 32 - "partition-size:".len() - 1;
type Guid = [u8; 16];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub(in crate::raphael) struct Group(u8);

impl Group {
    pub const A: Self = Self(0);

    pub fn all() -> impl Iterator<Item = Self> {
        (0..26).map(Self)
    }

    pub fn letter(self) -> char {
        char::from(b'a' + self.0)
    }

    pub fn parked_name(self, role: &str) -> String {
        format!("{role}_{}", self.letter())
    }

    pub fn bank(self) -> String {
        self.parked_name("bootimg")
    }
}

impl TryFrom<u8> for Group {
    type Error = &'static str;

    fn try_from(slot: u8) -> std::result::Result<Self, Self::Error> {
        if slot < 26 { Ok(Self(slot)) } else { Err("invalid multi-Android group") }
    }
}

impl From<Group> for u8 {
    fn from(group: Group) -> Self { group.0 }
}

/// The roles every group of a deployment has: the fixed ones, then the
/// firmware the deployment switches. A deployment made before firmware was
/// switched has none, and keeps sharing it.
pub(in crate::raphael) fn group_roles(tables: &[Gpt; 2]) -> Result<Vec<&'static str>> {
    Ok(ROLES.into_iter().chain(group_firmware(tables)?).collect())
}

/// The firmware roles a deployment switches, from its parked names.
pub(in crate::raphael) fn group_firmware(tables: &[Gpt; 2]) -> Result<Vec<&'static str>> {
    let mut found = Vec::new();
    for role in FIRMWARE {
        let parked = Group::all().any(|group| tables.iter().any(|table| table.contains(&group.parked_name(role)).unwrap_or(false)));
        if parked {
            found.push(role);
        }
    }
    Ok(found)
}

fn group_labels(group: Group, roles: &[&'static str]) -> impl Iterator<Item = String> {
    std::iter::once(group.bank()).chain(roles.iter().map(move |role| group.parked_name(role)).collect::<Vec<_>>())
}

struct Partition {
    lun: usize,
    number: usize,
    disk_guid: Guid,
    entry: Entry,
}

impl Partition {
    fn new(lun: usize, number: usize, table: &Gpt, entry: Entry) -> Self {
        Self { lun, number, disk_guid: table.header[56..72].try_into().unwrap(), entry }
    }

    fn verify(&self, tables: &[Gpt; 2], name: &str) -> Result<()> {
        let table = &tables[self.lun];
        let current = table.need(self.number, name)?;
        ensure!(table.header[56..72] == self.disk_guid && current.0[..56] == self.entry.0[..56],
            "GPT identity changed for {name}");
        Ok(())
    }

    fn report(&self, table: &Gpt, active_name: &str, parked_name: &str) -> Value {
        let size = table.location(&self.entry);
        let (first_lba, last_lba) = self.entry.span();
        json!({
            "lun_index": self.lun,
            "partition_number": self.number,
            "disk_guid": format_guid(self.disk_guid),
            "partition_guid": format_guid(self.entry.0[16..32].try_into().unwrap()),
            "type_guid": format_guid(self.entry.0[..16].try_into().unwrap()),
            "attributes": format!("{:#018x}", word64(&self.entry.0, 48)),
            "first_lba": first_lba,
            "last_lba": last_lba,
            "bytes": size.1 - size.0,
            "active_name": active_name,
            "parked_name": parked_name,
        })
    }
}

pub(in crate::raphael) struct Plan {
    pub provisioned: [Gpt; 2],
    pub primary_data_bytes: u64,
    pub target: Group,
    pub transaction_bytes: u64,
    /// Firmware the target group gets its own copy of.
    pub firmware: Vec<&'static str>,
}

impl Plan {
    pub fn report(&self, before: &[Gpt; 2], after_switch: &[Gpt; 2], lun_paths: [&str; 2]) -> Result<Value> {
        let data_before = before[0].range("userdata")?;
        let mut roles = Vec::new();
        for role in ROLES.into_iter().chain(self.firmware.iter().copied()) {
            let parked_a = Group::A.parked_name(role);
            let parked_target = self.target.parked_name(role);
            let primary = find(&self.provisioned, role)?;
            let secondary = find(&self.provisioned, &parked_target)?;
            secondary.verify(after_switch, role)?;
            primary.verify(after_switch, &parked_a)?;
            roles.push(json!({
                "role": role,
                "a": primary.report(&self.provisioned[primary.lun], role, &parked_a),
                "b": secondary.report(&self.provisioned[secondary.lun], role, &parked_target),
            }));
        }
        let bank = self.target.bank();
        Ok(json!({
            "layout": "raphael-retrofit",
            "read_only": true,
            "target": self.target.letter(),
            "lun_paths": lun_paths,
            "logical_sector_bytes": before[0].sector,
            "primary_data_before_bytes": data_before.1 - data_before.0,
            "primary_data_after_bytes": self.primary_data_bytes,
            "boot_snapshot_bytes_added": self.transaction_bytes,
            "roles": roles,
            "boot_snapshot": find(&self.provisioned, &bank)?.report(&self.provisioned[0], &bank, &bank),
        }))
    }
}

pub(in crate::raphael) fn activate(primary: &[Gpt; 2], target: Group) -> Result<[Gpt; 2]> {
    let mut next = primary.clone();
    if target == Group::A {
        return Ok(next);
    }
    find(primary, &target.bank())?;
    for role in group_roles(primary)? {
        let original = find(primary, role)?;
        let target_part = find(primary, &target.parked_name(role))?;
        let parked = Group::A.parked_name(role);
        ensure!(!primary[0].contains(&parked)? && !primary[1].contains(&parked)?, "duplicate GPT name {parked}");
        next[original.lun].set(original.number, Some(original.entry.renamed(&parked)?));
        next[target_part.lun].set(target_part.number, Some(target_part.entry.renamed(role)?));
    }
    Ok(next)
}

#[cfg(any(target_os = "android", test))]
pub(in crate::raphael) fn active_group(
    primary: &[Gpt; 2], live: &[Gpt; 2], groups: impl IntoIterator<Item = Group>,
) -> Result<Group> {
    for group in groups {
        if activate(primary, group)?.iter().zip(live).all(|(expected, actual)| expected.same(actual)) {
            return Ok(group);
        }
    }
    anyhow::bail!("GPT no longer matches the multi-Android installation")
}

fn format_guid(mut guid: Guid) -> String {
    guid[..4].reverse();
    guid[4..6].reverse();
    guid[6..8].reverse();
    let hex = hex::encode(guid);
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

fn validate_names(tables: &[Gpt; 2], names: &BTreeSet<String>) -> Result<()> {
    let mut seen = BTreeSet::new();
    for table in tables {
        for number in 1..=table.entries {
            let Some(entry) = table.entry(number) else { continue };
            let name = entry.name()?;
            let folded = name.to_ascii_lowercase();
            if names.contains(&folded) {
                ensure!(name == folded && seen.insert(name.clone()), "ambiguous GPT name {name}");
            }
        }
    }
    Ok(())
}

fn find(tables: &[Gpt; 2], name: &str) -> Result<Partition> {
    for (lun, table) in tables.iter().enumerate() {
        if let Some((number, entry)) = table.named(name)? {
            return Ok(Partition::new(lun, number, table, entry));
        }
    }
    anyhow::bail!("missing physical partition {name}")
}

/// Checks two `vbmeta` headers that will take turns in the same physical
/// partition. A locked bootloader enforces signatures and rollback indexes,
/// so both must be signed, verify normally and share rollback state. An
/// unlocked bootloader boots either image whatever its flags, signature or
/// rollback index, and does not advance stored indexes, so those differences
/// are returned as notes instead of errors.
pub(in crate::raphael) fn vbmeta_pair(name: &str, secondary: &[u8], primary: &[u8], unlocked: bool) -> Result<Vec<String>> {
    const HEADER: usize = 256;
    ensure!(secondary.len() >= HEADER && primary.len() >= HEADER, "truncated {name} header");
    for (system, image) in [("secondary ROM", secondary), ("primary system", primary)] {
        ensure!(image.starts_with(b"AVB0"), "unrecognized {system} {name}");
    }
    let flags = |image: &[u8]| u32::from_be_bytes(image[120..124].try_into().unwrap());
    let signed = |image: &[u8]| image[28..32] != [0; 4];
    let rollback = |image: &[u8]| (u64::from_be_bytes(image[112..120].try_into().unwrap()), u32::from_be_bytes(image[124..128].try_into().unwrap()));
    let mut notes = Vec::new();
    for (system, image) in [("secondary ROM", secondary), ("primary system", primary)] {
        let flags = flags(image);
        if flags != 0 {
            ensure!(unlocked, "{system} {name} has AVB flags {flags:#x}, which a locked bootloader rejects");
            notes.push(format!("{system} {name} AVB flags {flags:#x} (verification relaxed by the ROM)"));
        }
        if !signed(image) {
            ensure!(unlocked, "{system} {name} is unsigned, which a locked bootloader rejects");
            notes.push(format!("{system} {name} is unsigned"));
        }
    }
    let (secondary_index, secondary_location) = rollback(secondary);
    let (primary_index, primary_location) = rollback(primary);
    if (secondary_index, secondary_location) != (primary_index, primary_location) {
        ensure!(unlocked, "{name} rollback index or location differs between ROMs");
        notes.push(format!(
            "{name} rollback index {secondary_index}@{secondary_location} differs from the primary {primary_index}@{primary_location}; an unlocked bootloader does not enforce it"
        ));
    }
    Ok(notes)
}

pub(in crate::raphael) fn live_roles() -> impl Iterator<Item = &'static str> {
    ROLES.into_iter().chain(BOOT)
}

pub(in crate::raphael) fn optional_boot() -> impl Iterator<Item = &'static str> {
    OPTIONAL_BOOT.into_iter()
}

pub(in crate::raphael) fn reserved_name(name: &str) -> bool {
    let Some((role, suffix)) = name.rsplit_once('_') else { return false; };
    suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_alphabetic()
        && ROLES.into_iter().chain(FIRMWARE).chain(["bootimg"]).any(|reserved| reserved.eq_ignore_ascii_case(role))
}

pub(in crate::raphael) fn groups(
    tables: &[Gpt; 2],
    active: Group,
    mut verify: impl FnMut(usize, &str) -> Result<()>,
) -> Result<Vec<skyward_ui::app::MultiAndroidGroup>> {
    use skyward_ui::app::MultiAndroidGroup;

    let roles = group_roles(tables)?;
    let mut present = BTreeSet::new();
    for table in tables {
        for entry in (1..=table.entries).filter_map(|number| table.entry(number)) {
            let name = entry.name()?;
            if reserved_name(&name) || roles.iter().any(|role| role.eq_ignore_ascii_case(&name)) {
                ensure!(name == name.to_ascii_lowercase() && present.insert(name.clone()), "ambiguous GPT name {name}");
            }
        }
    }
    if !present.iter().any(|name| reserved_name(name)) {
        return Ok(Vec::new());
    }
    ensure!(present.contains(&Group::A.bank()) && present.contains(&active.bank()), "missing multi-Android boot snapshot partition");

    let mut ids = BTreeSet::new();
    let mut result = Vec::new();
    for group in std::iter::once(active).chain(Group::all().filter(|group| *group != active)) {
        let bank = group.bank();
        if !present.remove(&bank) { continue; }
        let part = find(tables, &bank)?;
        ensure!(part.lun == 0 && part.entry.0[..16] == LINUX_FILESYSTEM_TYPE, "invalid boot snapshot partition {bank}");
        ensure!(ids.insert(<Guid>::try_from(&part.entry.0[16..32]).unwrap()), "duplicate GPT GUID for {bank}");
        verify(part.lun, &bank)?;
        for &role in &roles {
            let name = if group == active { role.to_owned() } else { group.parked_name(role) };
            ensure!(present.remove(&name), "missing GPT partition {name}");
            let part = find(tables, &name)?;
            let id = part.entry.0[16..32].try_into().unwrap();
            ensure!(ids.insert(id), "duplicate multi-Android partition GUID for {name}");
            verify(part.lun, &name)?;
            if role == "userdata" {
                let (start, end) = tables[part.lun].location(&part.entry);
                ensure!(part.lun == 0, "multi-Android {name} is on the wrong UFS LUN");
                result.push(MultiAndroidGroup {
                    id, slot: group.into(), label: String::new(), active: group == active, primary: group == Group::A,
                    ready: false, may_restore_recovery: false, data_bytes: end - start,
                });
            }
        }
    }
    ensure!(present.is_empty() && result.len() >= 2, "incomplete or mixed multi-Android partition groups");
    Ok(result)
}

/// System and Vendor sizes for a new group. `required` is what the ROM's
/// images need, when the package says. `chosen` is what the user picked;
/// without a choice the group takes the ROM's size, or the primary
/// system's when the package runs its own installer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::raphael) struct Backing {
    pub required: Option<[u64; 2]>,
    pub chosen: [Option<u64>; 2],
}

impl Backing {
    pub fn rom(required: Option<[u64; 2]>) -> Self {
        Self { required, chosen: [None; 2] }
    }

    fn bytes(&self, index: usize, primary: u64, sector: u64) -> Result<u64> {
        let required = self.required.map(|sizes| sizes[index]);
        let bytes = match (self.chosen[index], required) {
            (Some(chosen), Some(required)) => {
                ensure!(chosen >= required, "{} needs {required} bytes, more than the chosen {chosen}", ["system", "vendor"][index]);
                chosen
            }
            (Some(chosen), None) => chosen,
            (None, Some(required)) => required,
            (None, None) => primary,
        };
        bytes.checked_next_multiple_of(sector).context("backing size alignment overflow")
    }
}

pub(in crate::raphael) fn plan(before: &[Gpt; 2], secondary_gib: u64, backing: Backing) -> Result<Plan> {
    let installed = groups(before, Group::A, |_, _| Ok(()))?;
    let target = Group::all().skip(1).find(|group| !installed.iter().any(|entry| entry.slot == u8::from(*group)))
        .context("all GPT group suffixes are in use")?;
    let mut random = File::open("/dev/urandom")?;
    plan_with_ids(before, target, secondary_gib, backing, installed.is_empty(), || {
        let mut id = [0; 16];
        random.read_exact(&mut id)?;
        id[7] = (id[7] & 0x0f) | 0x40;
        id[8] = (id[8] & 0x3f) | 0x80;
        Ok(id)
    })
}

fn plan_with_ids(
    before: &[Gpt; 2],
    target: Group,
    secondary_gib: u64,
    backing: Backing,
    first: bool,
    mut next_id: impl FnMut() -> Result<Guid>,
) -> Result<Plan> {
    ensure!(before[0].sector == before[1].sector && before[0].header[56..72] != before[1].header[56..72],
        "unexpected Raphael UFS pair");
    // The first group decides which firmware the deployment switches.
    // Later groups follow it, so every group has the same roles.
    let firmware = if first {
        let mut found = Vec::new();
        for role in FIRMWARE {
            if before[0].contains(role)? || before[1].contains(role)? {
                found.push(role);
            }
        }
        found
    } else {
        group_firmware(before)?
    };
    let roles = ROLES.into_iter().chain(firmware.iter().copied()).collect::<Vec<_>>();
    let mut names = live_roles().chain(optional_boot()).chain(firmware.iter().copied()).map(str::to_owned).collect::<BTreeSet<_>>();
    for name in group_labels(Group::A, &roles).chain(group_labels(target, &roles)) {
        ensure!(name.is_ascii() && name.len() <= FASTBOOT_PARTITION_NAME_BYTES, "partition label {name} is too long for Raphael Fastboot");
        names.insert(name);
    }
    validate_names(before, &names)?;

    let mut ids = BTreeSet::new();
    for table in before {
        for entry in (1..=table.entries).filter_map(|number| table.entry(number)) {
            ids.insert(<Guid>::try_from(&entry.0[16..32]).unwrap());
        }
    }
    let primary_data = find(before, "userdata")?;
    ensure!(primary_data.lun == 0, "userdata is not on the Raphael Data LUN");
    let (data_start, data_end) = before[0].location(&primary_data.entry);
    let secondary_bytes = secondary_gib.checked_mul(GIB).context("secondary capacity overflow")?;
    ensure!(secondary_bytes >= MIN_DATA, "secondary userdata needs at least 8 GiB");
    let min_end = data_start.checked_add(MIN_DATA).context("primary capacity overflow")?;

    let mut provisioned = before.clone();
    provisioned[0].reserve_slots(roles.len() + 1 + usize::from(first))?;
    let mut cursor = data_end;
    let mut allocate = |entry: Entry, name: &str, bytes: u64| -> Result<()> {
        let start = cursor.checked_sub(bytes).context("insufficient space in userdata tail")?;
        let start = start - start % ALIGNMENT;
        ensure!(start >= min_end, "partition {name} would leave less than 8 GiB for primary userdata");
        let data = &mut provisioned[0];
        let number = data.free_slot(1).with_context(|| format!("no free GPT slot for {name}"))?;
        let mut new = data.place(&entry.renamed(name)?, start, start + bytes)?;
        let id = next_id()?;
        ensure!(id != [0; 16] && ids.insert(id), "invalid or duplicate new GPT partition GUID");
        new.0[16..32].copy_from_slice(&id);
        data.set(number, Some(new));
        cursor = start;
        Ok(())
    };

    for &role in &roles {
        let source = find(before, role)?;
        let (start, end) = before[source.lun].location(&source.entry);
        let bytes = match role {
            "userdata" => secondary_bytes,
            "system" => backing.bytes(0, end - start, before[0].sector)?,
            "vendor" => backing.bytes(1, end - start, before[0].sector)?,
            _ => end - start,
        };
        allocate(source.entry, &target.parked_name(role), bytes)?;
    }
    let mut boot_bytes = 0u64;
    for role in BOOT.into_iter().chain(optional_boot()) {
        if OPTIONAL_BOOT.contains(&role) && !before[0].contains(role)? && !before[1].contains(role)? {
            continue;
        }
        let source = find(before, role)?;
        let (start, end) = before[source.lun].location(&source.entry);
        boot_bytes = boot_bytes.checked_add(end - start).context("boot snapshot size overflow")?;
    }
    let bank_bytes = boot_bytes.checked_next_multiple_of(MIB).context("boot snapshot alignment overflow")?;
    let mut transaction = Entry([0; ENTRY_BYTES]);
    transaction.0[..16].copy_from_slice(&LINUX_FILESYSTEM_TYPE);
    if first {
        allocate(transaction.clone(), &Group::A.bank(), bank_bytes)?;
    }
    allocate(transaction, &target.bank(), bank_bytes)?;

    let data = &mut provisioned[0];
    let entry = data.place(&primary_data.entry, data_start, cursor)?;
    data.set(primary_data.number, Some(entry));
    data.validate()?;
    validate_names(&provisioned, &names)?;
    Ok(Plan {
        provisioned, primary_data_bytes: cursor - data_start, target,
        transaction_bytes: bank_bytes * if first { 2 } else { 1 }, firmware,
    })
}

#[cfg(any(target_os = "android", test))]
pub(in crate::raphael) fn delete_group(
    stock: &[Gpt; 2], primary: &[Gpt; 2], target: Group,
) -> Result<([Gpt; 2], Vec<(u64, u64)>)> {
    ensure!(target != Group::A, "cannot delete the primary system");
    let mut next = primary.clone();
    let (start, original_end) = stock[0].range("userdata")?;
    let (data_slot, data) = primary[0].named("userdata")?.context("missing primary userdata")?;
    let (_, current_end) = primary[0].location(&data);
    let last = groups(primary, Group::A, |_, _| Ok(()))?.len() == 2;
    let roles = group_roles(primary)?;
    let mut removed = Vec::new();
    for name in group_labels(target, &roles).chain(last.then(|| Group::A.bank())) {
        let (number, entry) = primary[0].named(&name)?.with_context(|| format!("missing GPT partition {name}"))?;
        let range = primary[0].location(&entry);
        ensure!(range.0 >= current_end && range.1 <= original_end, "partition {name} is outside the former userdata tail");
        removed.push(range);
        next[0].set(number, None);
    }
    let new_end = (1..=next[0].entries).filter_map(|number| next[0].entry(number))
        .map(|entry| next[0].location(&entry).0)
        .filter(|first| *first >= current_end).min().unwrap_or(original_end).min(original_end);
    let data = next[0].place(&data, start, new_end)?;
    next[0].set(data_slot, Some(data));
    if last && next[0].entries != stock[0].entries {
        next[0].resize_entries(stock[0].entries)?;
    }
    next[0].validate()?;
    Ok((next, removed))
}
