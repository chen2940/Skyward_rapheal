use anyhow::{Context, Result, ensure};
use std::collections::BTreeSet;
use std::fs::File;
use std::os::unix::fs::FileExt;

pub(super) mod multi_android;
mod capacity;
#[cfg(target_os = "android")]
pub(crate) use capacity::Capacities;
pub(crate) use capacity::{CapacityLayout, measured_capacities};

const MIB: u64 = 1 << 20;
const ENTRY_BYTES: usize = 128;
const ENTRIES: usize = 128;
const HEADER_BYTES: usize = 92;
const CUST_SLOT: usize = 30;
const DATA_SLOT: usize = 31;
const MOVED_DATA_SLOT: usize = 32;
const VENDOR_SLOT: usize = 53;
const SYSTEM_SLOT: usize = 54;
const CUST_BEGIN: u64 = 960 * MIB;
const VENDOR_BEGIN: u64 = 960 * MIB;
const STOCK_CUST: u64 = 1024 * MIB;
const LARGE_CUST: u64 = 8192 * MIB;
const STOCK_VENDOR: u64 = 1536 * MIB;
const STOCK_SYSTEM: u64 = 3584 * MIB;
const LARGE_SYSTEM: u64 = 6144 * MIB;
const MIN_DATA: u64 = 8192 * MIB;

// GPT on-disk byte order.
const RAPHAEL_DATA_TYPE: [u8; 16] = [0xe6, 0xe7, 0x81, 0x1b, 0x0d, 0xf5, 0x9b, 0x41, 0xa7, 0x39, 0x2a, 0xee, 0xf8, 0xda, 0x33, 0x35];
const LINUX_FILESYSTEM_TYPE: [u8; 16] = [0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Profile {
    pub system: bool,
    pub cust: bool,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Resize {
    System,
    Cust,
}

impl Profile {
    #[cfg(test)]
    pub fn expanded(self, which: Resize) -> bool {
        match which {
            Resize::System => self.system,
            Resize::Cust => self.cust,
        }
    }

    #[cfg(test)]
    pub fn change(self, which: Resize) -> Self {
        match which {
            Resize::System => Self { system: !self.system, ..self },
            Resize::Cust => Self { cust: !self.cust, ..self },
        }
    }

    #[cfg(test)]
    pub fn resize(self, changes: [Option<bool>; 2]) -> Result<Self> {
        let mut target = self;
        for (which, expected) in [Resize::System, Resize::Cust].into_iter().zip(changes) {
            if let Some(expected) = expected {
                ensure!(self.expanded(which) == expected, "Raphael capacity changed after confirmation: {which:?}");
                target = target.change(which);
            }
        }
        ensure!(target != self, "no Raphael capacity change selected");
        Ok(target)
    }

    #[cfg(test)]
    pub fn write_order(self) -> [usize; 2] {
        if self.system { [1, 0] } else { [0, 1] }
    }

    #[cfg(test)]
    pub fn backings(self, tables: &[Gpt; 2]) -> Result<[u64; 2]> {
        let (system_start, system_end) = tables[usize::from(!self.system)].range("system")?;
        let (vendor_start, vendor_end) = tables[1].range("vendor")?;
        Ok([system_end - system_start, vendor_end - vendor_start])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry([u8; ENTRY_BYTES]);

impl Entry {
    fn name(&self) -> Result<String> {
        let name = self.0[56..128].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]]));
        Ok(String::from_utf16(&name.take_while(|&ch| ch != 0).collect::<Vec<_>>())?)
    }

    fn span(&self) -> (u64, u64) {
        (word64(&self.0, 32), word64(&self.0, 40))
    }

    fn placed(&self, first: u64, last: u64) -> Entry {
        let mut entry = self.clone();
        put64(&mut entry.0, 32, first);
        put64(&mut entry.0, 40, last);
        entry
    }

    fn renamed(&self, name: &str) -> Result<Self> {
        let name: Vec<_> = name.encode_utf16().collect();
        ensure!(!name.is_empty() && name.len() <= 36 && !name.contains(&0), "invalid GPT partition name");
        let mut entry = self.clone();
        entry.0[56..].fill(0);
        for (word, character) in entry.0[56..].chunks_exact_mut(2).zip(name) {
            word.copy_from_slice(&character.to_le_bytes());
        }
        Ok(entry)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Gpt {
    sector: u64,
    end: u64,
    header: Vec<u8>,
    table: Vec<u8>,
    entries: usize,
}

fn word32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn word64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn put32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

impl Gpt {
    fn read_copy(file: &File, sector: u64, end: u64, backup: bool) -> Result<Self> {
        let mut header = vec![0; sector as usize];
        let header_lba = if backup { end } else { 1 };
        file.read_exact_at(&mut header, header_lba * sector)?;
        ensure!(&header[..8] == b"EFI PART" && word32(&header, 8) == 0x0001_0000
            && word32(&header, 12) == HEADER_BYTES as u32 && word32(&header, 20) == 0,
            "unsupported GPT header at LBA {header_lba}");
        let crc = word32(&header, 16);
        put32(&mut header, 16, 0);
        ensure!(crc32fast::hash(&header[..HEADER_BYTES]) == crc, "bad GPT header checksum at LBA {header_lba}");
        ensure!(word64(&header, 24) == header_lba, "GPT current LBA mismatch: got {}, expected {header_lba}", word64(&header, 24));
        ensure!(word64(&header, 32) == if backup { 1 } else { end }, "GPT backup LBA mismatch: got {}, expected {}", word64(&header, 32), if backup { 1 } else { end });
        let entries = usize::try_from(word32(&header, 80)).context("GPT entry count overflow")?;
        let entry_bytes = usize::try_from(word32(&header, 84)).context("GPT entry size overflow")?;
        ensure!((1..=ENTRIES).contains(&entries) && entry_bytes == ENTRY_BYTES, "unsupported GPT entry table: count={entries}, size={entry_bytes}");
        let table_bytes = entries * entry_bytes;
        ensure!(table_bytes.is_multiple_of(sector as usize), "GPT entry table is not sector-aligned");
        let table_lba = if backup { word64(&header, 48).checked_add(1).context("bad GPT usable end")? } else { 2 };
        ensure!(word64(&header, 72) == table_lba, "GPT entry LBA mismatch: got {}, expected {table_lba}", word64(&header, 72));
        ensure!(table_lba < end && table_lba + table_bytes as u64 / sector <= end, "GPT entry array does not fit");
        let mut table = vec![0; table_bytes];
        file.read_exact_at(&mut table, table_lba * sector)?;
        ensure!(word32(&header, 88) == crc32fast::hash(&table), "bad GPT entry checksum at LBA {table_lba}");
        put64(&mut header, 24, 1);
        put64(&mut header, 32, end);
        put64(&mut header, 72, 2);
        header[HEADER_BYTES..].fill(0);
        let gpt = Self { sector, end, header, table, entries };
        gpt.validate()?;
        Ok(gpt)
    }

    pub fn copies(file: &File, sector: u64, bytes: u64) -> Result<[Result<Self>; 2]> {
        ensure!(matches!(sector, 512 | 4096) && bytes.is_multiple_of(sector) && bytes >= 64 * MIB, "unexpected UFS geometry");
        let mut mbr = [0; 512];
        file.read_exact_at(&mut mbr, 0)?;
        ensure!(mbr[510..] == [0x55, 0xaa] && mbr[450] == 0xee && word32(&mbr, 454) == 1
            && mbr[462..510].iter().all(|&byte| byte == 0), "not a protective GPT MBR");
        let end = bytes / sector - 1;
        Ok([Self::read_copy(file, sector, end, false), Self::read_copy(file, sector, end, true)])
    }

    pub fn read(file: &File, sector: u64, bytes: u64) -> Result<Self> {
        let [primary, backup] = Self::copies(file, sector, bytes)?;
        let primary = primary.context("read primary GPT")?;
        ensure!(primary == backup.context("read backup GPT")?, "primary and backup GPT disagree");
        Ok(primary)
    }

    fn entry(&self, number: usize) -> Option<Entry> {
        let offset = (number - 1) * ENTRY_BYTES;
        if number > self.entries { return None; }
        let entry = &self.table[offset..offset + ENTRY_BYTES];
        (entry[..16] != [0; 16]).then(|| Entry(entry.try_into().unwrap()))
    }

    fn need(&self, number: usize, name: &str) -> Result<Entry> {
        let entry = self.entry(number).with_context(|| format!("missing GPT entry {number} ({name})"))?;
        ensure!(entry.name()? == name, "unexpected partition in GPT entry {number} (expected {name})");
        Ok(entry)
    }

    fn set(&mut self, number: usize, entry: Option<Entry>) {
        if number > self.entries && entry.is_none() { return; }
        let offset = (number - 1) * ENTRY_BYTES;
        self.table[offset..offset + ENTRY_BYTES].copy_from_slice(&entry.map_or([0; ENTRY_BYTES], |entry| entry.0));
    }

    fn validate(&self) -> Result<()> {
        let (first, last) = self.usable();
        let table_sectors = self.table.len() as u64 / self.sector;
        ensure!(first >= 2 + table_sectors && last < self.end - table_sectors && first <= last
            && self.header[56..72] != [0; 16], "bad GPT usable range or disk GUID");
        let mut names = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut spans = Vec::new();
        for number in 1..=ENTRIES {
            if let Some(entry) = self.entry(number) {
                let (start, end) = entry.span();
                let name = entry.name()?;
                let mapped = matches!(name.as_str(), "system" | "vendor" | "cust" | "userdata" | "cache" | "recovery" | "misc" | "metadata");
                ensure!(first <= start && start <= end && end <= last && !name.is_empty()
                    && (!mapped || names.insert(name)) && entry.0[16..32] != [0; 16]
                    && ids.insert(<[u8; 16]>::try_from(&entry.0[16..32]).unwrap()), "invalid or duplicate GPT entry {number}");
                spans.push((start, end));
            }
        }
        spans.sort_unstable();
        ensure!(spans.windows(2).all(|pair| pair[0].1 < pair[1].0), "overlapping GPT partitions");
        Ok(())
    }

    fn usable(&self) -> (u64, u64) { (word64(&self.header, 40), word64(&self.header, 48)) }

    fn location(&self, entry: &Entry) -> (u64, u64) {
        let (first, last) = entry.span();
        (first * self.sector, (last + 1) * self.sector)
    }

    fn place(&self, entry: &Entry, start: u64, end: u64) -> Result<Entry> {
        ensure!(start < end && start.is_multiple_of(self.sector) && end.is_multiple_of(self.sector), "unaligned partition extent");
        Ok(entry.placed(start / self.sector, end / self.sector - 1))
    }

    pub fn copy_bytes(&self, backup: bool) -> Vec<u8> {
        let mut header = self.header.clone();
        if backup {
            put64(&mut header, 24, self.end);
            put64(&mut header, 32, 1);
            put64(&mut header, 72, self.usable().1 + 1);
        }
        put32(&mut header, 88, crc32fast::hash(&self.table));
        put32(&mut header, 16, 0);
        let crc = crc32fast::hash(&header[..HEADER_BYTES]);
        put32(&mut header, 16, crc);
        [header, self.table.clone()].concat()
    }

    fn write_copy(&self, file: &File, backup: bool) -> Result<()> {
        let image = self.copy_bytes(backup);
        let (header, table) = image.split_at(self.sector as usize);
        file.write_all_at(table, word64(header, 72) * self.sector)?;
        file.write_all_at(header, word64(header, 24) * self.sector)?;
        file.sync_all()?;
        ensure!(Self::read_copy(file, self.sector, self.end, backup)?.same(self), "GPT copy readback differs from the requested table");
        Ok(())
    }

    fn rewrite_order(copies: &[Result<Self>; 2]) -> Result<[usize; 2]> {
        match (copies[0].is_ok(), copies[1].is_ok()) {
            (true, _) => Ok([1, 0]),
            (false, true) => Ok([0, 1]),
            (false, false) => anyhow::bail!("neither GPT copy can be verified"),
        }
    }

    pub fn write(&self, file: &File) -> Result<()> {
        self.write_from(file, self)
    }

    pub fn write_from(&self, file: &File, previous: &Self) -> Result<()> {
        let bytes = (self.end + 1) * self.sector;
        let copies = Self::copies(file, self.sector, bytes)?;
        for actual in copies.iter().filter_map(|copy| copy.as_ref().ok()) {
            ensure!(actual.header[56..72] == self.header[56..72]
                && ((actual.usable() == self.usable() && actual.entries == self.entries) || actual.same(previous)),
                "GPT disk identity or table geometry changed");
        }
        self.write_checked(file, &copies)
    }

    pub(super) fn write_transaction(&self, file: &File, previous: &Self) -> Result<()> {
        let copies = Self::copies(file, self.sector, (self.end + 1) * self.sector)?;
        check_transaction_copies(&copies, previous, self)?;
        self.write_checked(file, &copies)
    }

    fn write_checked(&self, file: &File, copies: &[Result<Self>; 2]) -> Result<()> {
        self.validate()?;
        for index in Self::rewrite_order(copies)? {
            if !copies[index].as_ref().is_ok_and(|actual| actual.same(self)) {
                self.write_copy(file, index == 1)?;
            }
        }
        ensure!(Self::read(file, self.sector, (self.end + 1) * self.sector)?.same(self), "GPT readback differs from the requested table");
        Ok(())
    }

    pub fn from_backup(bytes: &[u8], sector: u64, disk_bytes: u64) -> Result<Self> {
        ensure!(matches!(sector, 512 | 4096) && bytes.len() >= sector as usize
            && disk_bytes.is_multiple_of(sector) && disk_bytes >= 64 * MIB, "invalid saved GPT size");
        let (header, table) = bytes.split_at(sector as usize);
        let entries = word32(header, 80) as usize;
        ensure!((1..=ENTRIES).contains(&entries) && word32(header, 84) == ENTRY_BYTES as u32
            && table.len() == entries * ENTRY_BYTES && table.len().is_multiple_of(sector as usize), "invalid saved GPT entry array");
        let mut normalized = header.to_vec();
        put32(&mut normalized, 16, 0);
        ensure!(crc32fast::hash(&normalized[..HEADER_BYTES]) == word32(header, 16)
            && crc32fast::hash(table) == word32(header, 88), "damaged saved GPT");
        let end = disk_bytes / sector - 1;
        let gpt = Self { sector, end, header: normalized, table: table.to_vec(), entries };
        gpt.validate()?;
        ensure!(gpt.copy_bytes(false) == bytes && &header[..8] == b"EFI PART" && word32(header, 8) == 0x0001_0000
            && word32(header, 12) == HEADER_BYTES as u32 && word32(header, 20) == 0 && word64(header, 24) == 1
            && word64(header, 32) == end && word64(header, 72) == 2, "bad saved GPT format");
        Ok(gpt)
    }

    pub fn same(&self, other: &Self) -> bool { self.copy_bytes(false) == other.copy_bytes(false) }

    fn named(&self, name: &str) -> Result<Option<(usize, Entry)>> {
        for number in 1..=self.entries {
            if let Some(entry) = self.entry(number) && entry.name()? == name {
                return Ok(Some((number, entry)));
            }
        }
        Ok(None)
    }

    pub fn contains(&self, name: &str) -> Result<bool> {
        Ok(self.named(name)?.is_some())
    }

    pub fn range(&self, name: &str) -> Result<(u64, u64)> {
        let (_, entry) = self.named(name)?.with_context(|| format!("GPT partition {name} is missing"))?;
        Ok(self.location(&entry))
    }

    fn free_slot(&self, first: usize) -> Result<usize> {
        (first..=self.entries).find(|&slot| self.entry(slot).is_none()).context("no free GPT slot")
    }

    fn resize_entries(&mut self, entries: usize) -> Result<()> {
        let (first, last) = self.usable();
        let reserved = (first - 2).min(self.end - last - 1);
        let bytes = entries * ENTRY_BYTES;
        ensure!((1..=ENTRIES).contains(&entries) && bytes.is_multiple_of(self.sector as usize)
            && bytes as u64 / self.sector <= reserved, "not enough reserved GPT entry space");
        ensure!((entries + 1..=self.entries).all(|number| self.entry(number).is_none()),
            "cannot remove occupied GPT entries");
        self.table.resize(bytes, 0);
        self.entries = entries;
        put32(&mut self.header, 80, entries as u32);
        self.validate()
    }

    fn reserve_slots(&mut self, needed: usize) -> Result<()> {
        let free = (1..=self.entries).filter(|&number| self.entry(number).is_none()).count();
        if free < needed {
            let per_sector = self.sector as usize / ENTRY_BYTES;
            let entries = (self.entries + needed - free).next_multiple_of(per_sector);
            self.resize_entries(entries).context("cannot reserve GPT entries for another Android group")?;
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TransactionState {
    Target,
    Original,
    Interrupted,
}

fn check_transaction_copies(copies: &[Result<Gpt>; 2], original: &Gpt, next: &Gpt) -> Result<()> {
    ensure!(copies.iter().any(Result::is_ok) && copies.iter().filter_map(|copy| copy.as_ref().ok())
        .all(|copy| copy.same(original) || copy.same(next)), "on-disk GPT is not a known state of this transaction");
    Ok(())
}

pub(crate) fn transaction_state(files: [&File; 2], original: &[Gpt; 2], next: &[Gpt; 2]) -> Result<TransactionState> {
    let mut target = true;
    let mut unchanged = true;
    for index in 0..2 {
        let saved = &original[index];
        let copies = Gpt::copies(files[index], saved.sector, (saved.end + 1) * saved.sector)?;
        check_transaction_copies(&copies, saved, &next[index])?;
        target &= copies.iter().all(|copy| copy.as_ref().is_ok_and(|copy| copy.same(&next[index])));
        unchanged &= copies.iter().all(|copy| copy.as_ref().is_ok_and(|copy| copy.same(saved)));
    }
    Ok(if target { TransactionState::Target } else if unchanged { TransactionState::Original } else { TransactionState::Interrupted })
}

pub(crate) fn inspect(data: &Gpt, os: &Gpt) -> Result<Profile> {
    ensure!(data.header[56..72] != os.header[56..72] && data.sector == os.sector, "unexpected Raphael UFS pair");
    let (cust_start, cust_end) = data.location(&data.need(CUST_SLOT, "cust")?);
    ensure!(cust_start == CUST_BEGIN, "unknown Raphael cust start");
    let cust = match cust_end - cust_start {
        STOCK_CUST => false,
        LARGE_CUST => true,
        _ => anyhow::bail!("unsupported Raphael cust capacity"),
    };
    let (vendor_start, vendor_end) = os.location(&os.need(VENDOR_SLOT, "vendor")?);
    ensure!(vendor_start == VENDOR_BEGIN, "unknown Raphael vendor start");
    let system = match vendor_end - vendor_start {
        STOCK_VENDOR => {
            ensure!(os.range("system")? == (vendor_end, vendor_end + STOCK_SYSTEM)
                && !data.contains("system")?, "unknown Raphael original system geometry");
            false
        }
        size if size == STOCK_VENDOR + STOCK_SYSTEM => {
            ensure!(data.range("system")? == (cust_end, cust_end + LARGE_SYSTEM)
                && !os.contains("system")?, "unknown Raphael expanded system geometry");
            true
        }
        _ => anyhow::bail!("unsupported Raphael vendor capacity"),
    };
    let (data_start, _) = data.range("userdata")?;
    ensure!(data_start >= cust_end + if system { LARGE_SYSTEM } else { 0 }
        && !os.contains("userdata")?, "unknown Raphael userdata geometry");
    Ok(Profile { system, cust })
}

pub(crate) fn plan(data: &Gpt, os: &Gpt, target: Profile) -> Result<[Gpt; 2]> {
    let original = inspect(data, os)?;
    let mut next_data = data.clone();
    let mut next_os = os.clone();
    let old_cust = data.need(CUST_SLOT, "cust")?;
    let (data_slot, old_data) = data.named("userdata")?.context("missing Raphael userdata")?;
    let old_vendor = os.need(VENDOR_SLOT, "vendor")?;
    let (system_slot, old_system) = if original.system { data } else { os }.named("system")?.context("missing Raphael system")?;
    let cust_end = CUST_BEGIN + if target.cust { LARGE_CUST } else { STOCK_CUST };
    let android_end = cust_end + if target.system { LARGE_SYSTEM } else { 0 };
    let (old_start, data_end) = data.location(&old_data);
    let old_android_end = data.location(&old_cust).1 + if original.system { LARGE_SYSTEM } else { 0 };
    let data_start = if old_start > old_android_end { android_end.max(old_start) } else { android_end };
    let vendor_end = VENDOR_BEGIN + STOCK_VENDOR;
    ensure!(data_end >= data_start + MIN_DATA, "GPT expansion would leave less than 8 GiB for Data");
    next_data.set(CUST_SLOT, Some(data.place(&old_cust, CUST_BEGIN, cust_end)?));
    let new_data = data.place(&old_data, data_start, data_end)?;
    match (original.system, target.system) {
        (false, true) => {
            let new_data_slot = if data_slot == DATA_SLOT && data.entries >= MOVED_DATA_SLOT && data.entry(MOVED_DATA_SLOT).is_none() {
                next_data.set(data_slot, None);
                MOVED_DATA_SLOT
            } else {
                data_slot
            };
            next_data.set(new_data_slot, Some(new_data));
            next_data.set(next_data.free_slot(DATA_SLOT)?, Some(data.place(&old_system, cust_end, android_end)?));
            next_os.set(VENDOR_SLOT, Some(os.place(&old_vendor, VENDOR_BEGIN, vendor_end + STOCK_SYSTEM)?));
            next_os.set(system_slot, None);
        }
        (true, false) => {
            next_data.set(system_slot, None);
            let new_data_slot = if system_slot == DATA_SLOT && data_slot == MOVED_DATA_SLOT {
                next_data.set(data_slot, None);
                DATA_SLOT
            } else {
                data_slot
            };
            next_data.set(new_data_slot, Some(new_data));
            next_os.set(VENDOR_SLOT, Some(os.place(&old_vendor, VENDOR_BEGIN, vendor_end)?));
            next_os.set(next_os.free_slot(SYSTEM_SLOT)?, Some(os.place(&old_system, vendor_end, vendor_end + STOCK_SYSTEM)?));
        }
        (system, _) => {
            next_data.set(data_slot, Some(new_data));
            if system {
                next_data.set(system_slot, Some(data.place(&old_system, cust_end, android_end)?));
            }
        }
    }
    next_data.validate().context("requested Raphael capacity conflicts with the Data GPT")?;
    next_os.validate().context("requested Raphael capacity conflicts with the OS GPT")?;
    ensure!(inspect(&next_data, &next_os)? == target, "GPT plan failed readback validation");
    Ok([next_data, next_os])
}

/// Switch to static without a capacity change. No slot number or extent is assumed.
pub(crate) fn plan_static_switch(original: &[Gpt; 2]) -> Result<Option<[Gpt; 2]>> {
    let [data, os] = original;
    ensure!(data.header[56..72] != os.header[56..72] && data.sector == os.sector
        && !os.contains("userdata")?, "unexpected Raphael UFS pair");
    let (slot, mut userdata) = data.named("userdata")?.context("userdata is missing from the Raphael Data GPT")?;
    if userdata.0[..16] == RAPHAEL_DATA_TYPE {
        return Ok(None);
    }
    ensure!(userdata.0[..16] == LINUX_FILESYSTEM_TYPE, "unknown Raphael userdata GPT type; refusing to replace it");
    userdata.0[..16].copy_from_slice(&RAPHAEL_DATA_TYPE);
    let mut next = original.clone();
    next[0].set(slot, Some(userdata));
    next[0].validate()?;
    Ok(Some(next))
}

pub(crate) fn stock_capacity(bytes: u64) -> Option<u16> {
    [64, 128, 256, 512]
        .into_iter()
        .find(|&capacity| stock_capacity_matches(bytes, capacity))
}

pub(crate) fn stock_capacity_matches(bytes: u64, capacity: u16) -> bool {
    match capacity {
        64 | 128 | 256 | 512 => {
            let nominal = u64::from(capacity) * 1_000_000_000;
            (nominal * 83 / 100..=nominal).contains(&bytes)
        }
        _ => false,
    }
}

pub(crate) const STOCK_AREA_START: u64 = CUST_BEGIN;
pub(crate) const STOCK_OS_END: u64 = VENDOR_BEGIN + STOCK_VENDOR + STOCK_SYSTEM;

pub(crate) fn stock_restore_plan(original: &[Gpt; 2]) -> Result<Option<[Gpt; 2]>> {
    let stock = plan_stock(original)?;
    Ok(stock.iter().zip(original).any(|(next, live)| !next.same(live)).then_some(stock))
}

pub(crate) fn plan_stock(original: &[Gpt; 2]) -> Result<[Gpt; 2]> {
    let [data, os] = original;
    ensure!(data.header[56..72] != os.header[56..72] && data.sector == os.sector, "unexpected Raphael UFS pair");
    for (table, slot, name, start, end) in [
        (data, 11, "misc", 4 * MIB, 8 * MIB), (data, 19, "metadata", 80 * MIB, 96 * MIB),
        (data, 28, "recovery", 640 * MIB, 704 * MIB), (data, 29, "cache", 704 * MIB, CUST_BEGIN),
        (os, 10, "vbmeta", MIB, MIB + 128 * 1024), (os, 49, "boot", 320 * MIB, 448 * MIB),
        (os, 52, "modem", 640 * MIB, VENDOR_BEGIN),
    ] {
        ensure!(table.location(&table.need(slot, name)?) == (start, end), "unexpected original {name} extent");
    }
    let mut restored = original.clone();
    let [next_data, next_os] = &mut restored;
    let os_end = STOCK_OS_END;
    for (current, next, first_slot, end) in [(data, &mut *next_data, CUST_SLOT, (data.end + 1) * data.sector), (os, &mut *next_os, VENDOR_SLOT, os_end)] {
        ensure!(current.entries >= first_slot + 1, "GPT entry array is too short for stock layout");
        for slot in 1..=current.entries {
            if let Some(entry) = current.entry(slot) {
                let (start, stop) = current.location(&entry);
                if start < end && stop > STOCK_AREA_START {
                    ensure!(slot >= first_slot && start >= STOCK_AREA_START && stop <= end,
                        "partition {} crosses the stock restoration area", entry.name()?);
                    next.set(slot, None);
                }
            }
        }
        ensure!(next.entry(first_slot).is_none() && next.entry(first_slot + 1).is_none(), "stock GPT slots hold unrelated partitions");
    }

    let reserved = (16 * 1024 / data.sector).max(data.table.len() as u64 / data.sector);
    let last = data.end.checked_sub(reserved + 1).context("Data LUN has no room for the backup GPT")?;
    put64(&mut next_data.header, 48, last);
    let data_end = (last + 1) * data.sector;
    ensure!(data_end >= CUST_BEGIN + STOCK_CUST + MIN_DATA, "stock userdata would be too small");

    let cust_type = [0x46, 0x82, 0x00, 0xc3, 0x2a, 0x51, 0xeb, 0x4f, 0x8a, 0x51, 0x06, 0x8f, 0xa4, 0xad, 0x5f, 0x6d];
    let os_type = [0x11, 0xb0, 0xd7, 0x97, 0xda, 0x54, 0x35, 0x48, 0xb3, 0xc4, 0x91, 0x7a, 0xd6, 0xe7, 0x3d, 0x74];
    for (index, slot, name, kind, attrs, start, end) in [
        (0, CUST_SLOT, "cust", cust_type, 0, CUST_BEGIN, CUST_BEGIN + STOCK_CUST),
        (0, DATA_SLOT, "userdata", RAPHAEL_DATA_TYPE, 0, CUST_BEGIN + STOCK_CUST, data_end),
        (1, VENDOR_SLOT, "vendor", os_type, 1 << 60, VENDOR_BEGIN, VENDOR_BEGIN + STOCK_VENDOR),
        (1, SYSTEM_SLOT, "system", os_type, 1 << 60, VENDOR_BEGIN + STOCK_VENDOR, os_end),
    ] {
        let next = if index == 0 { &mut *next_data } else { &mut *next_os };
        use sha2::{Digest, Sha256};
        let mut entry = Entry([0; ENTRY_BYTES]);
        entry.0[..16].copy_from_slice(&kind);
        let mut previous_id = None;
        for current in original {
            if let Some((_, previous)) = current.named(name)? {
                ensure!(current.location(&previous).0 >= CUST_BEGIN && previous_id.is_none(), "unexpected existing {name} partition");
                previous_id = Some(<[u8; 16]>::try_from(&previous.0[16..32]).unwrap());
            }
        }
        let id = previous_id.unwrap_or_else(|| {
            let mut hash = Sha256::new();
            hash.update(&next.header[56..72]);
            hash.update(name);
            let mut id: [u8; 16] = hash.finalize()[..16].try_into().unwrap();
            id[7] = (id[7] & 0x0f) | 0x40;
            id[8] = (id[8] & 0x3f) | 0x80;
            id
        });
        entry.0[16..32].copy_from_slice(&id);
        put64(&mut entry.0, 48, attrs);
        for (index, ch) in name.encode_utf16().enumerate() {
            entry.0[56 + index * 2..58 + index * 2].copy_from_slice(&ch.to_le_bytes());
        }
        next.set(slot, Some(next.place(&entry, start, end)?));
    }
    next_data.validate()?;
    next_os.validate()?;
    ensure!(inspect(next_data, next_os)? == (Profile { system: false, cust: false }), "restored GPT does not match stock layout");
    Ok(restored)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(bytes: u64, sector: u64, id: u8, entries: usize) -> (File, Gpt) {
        let file = tempfile::tempfile().unwrap();
        file.set_len(bytes).unwrap();
        let mut mbr = [0; 512];
        mbr[450] = 0xee;
        put32(&mut mbr, 454, 1);
        mbr[510..].copy_from_slice(&[0x55, 0xaa]);
        file.write_all_at(&mbr, 0).unwrap();
        let end = bytes / sector - 1;
        let mut header = vec![0; sector as usize];
        header[..8].copy_from_slice(b"EFI PART");
        put32(&mut header, 8, 0x0001_0000);
        put32(&mut header, 12, HEADER_BYTES as u32);
        put64(&mut header, 24, 1);
        put64(&mut header, 32, end);
        let reserved = (ENTRIES * ENTRY_BYTES) as u64 / sector;
        put64(&mut header, 40, 2 + reserved);
        put64(&mut header, 48, end - reserved - 1);
        header[56] = id;
        put64(&mut header, 72, 2);
        put32(&mut header, 80, entries as u32);
        put32(&mut header, 84, ENTRY_BYTES as u32);
        (file, Gpt { sector, end, header, table: vec![0; entries * ENTRY_BYTES], entries })
    }

    fn add(gpt: &mut Gpt, number: usize, name: &str, start: u64, end: u64) {
        let mut entry = Entry([0; ENTRY_BYTES]);
        entry.0[0] = 1;
        entry.0[16] = number as u8;
        for (index, character) in name.encode_utf16().enumerate() {
            entry.0[56 + index * 2..58 + index * 2].copy_from_slice(&character.to_le_bytes());
        }
        gpt.set(number, Some(gpt.place(&entry, start, end).unwrap()));
    }

    fn fixture(sector: u64, data_bytes: u64) -> ([File; 2], [Gpt; 2]) {
        fixture_with_data_entries(sector, data_bytes, 32)
    }

    #[test]
    fn multi_android_transaction_only_rewrites_known_gpt_copies() -> Result<()> {
        for sector in [512, 4096] {
            let ([file, other], original) = multi_android_fixture(sector, 32);
            let plan = multi_android::plan(&original, 8, multi_android::Backing::default())?;
            let next = &plan.provisioned;
            let mut unknown = original[0].clone();
            let (slot, entry) = unknown.named("cache")?.unwrap();
            unknown.set(slot, Some(entry.renamed("other_cache")?));
            unknown.write_copy(&file, true)?;
            assert!(transaction_state([&file, &other], &original, next).is_err());
            assert!(next[0].write_transaction(&file, &original[0]).is_err());
            let copies = Gpt::copies(&file, sector, 64 << 30)?;
            assert!(copies[0].as_ref().unwrap().same(&original[0]));
            assert!(copies[1].as_ref().unwrap().same(&unknown));

            next[0].write_copy(&file, true)?;
            assert_eq!(transaction_state([&file, &other], &original, next)?, TransactionState::Interrupted);
            original[0].write_transaction(&file, &next[0])?;
            assert_eq!(transaction_state([&file, &other], &original, next)?, TransactionState::Original);
        }
        Ok(())
    }

    #[test]
    fn capacities_plan_from_stock_and_from_both_backings_on_data() -> Result<()> {
        const GIB: u64 = 1 << 30;
        for sector in [512, 4096] {
            let (files, stock) = fixture(sector, 64 * GIB);
            let layout = CapacityLayout::read(&stock)?;
            let split = layout.plan([5 * GIB, 7 * GIB, GIB])?;
            assert!(split[1].contains("system")? && split[0].contains("vendor")?);
            let split_layout = CapacityLayout::read(&split)?;
            let expanded = split_layout.plan([5 * GIB, 8 * GIB, 4 * GIB])?;
            assert_eq!(measured_capacities(&expanded)?, [5 * GIB, 8 * GIB, 4 * GIB]);
            assert_eq!(expanded[1].range("system")?, split[1].range("system")?);
            let custom_sizes = [5 * GIB, 7 * GIB, 2 * GIB];
            assert!(layout.choices().contains(&custom_sizes));
            let relocated = layout.plan([6 * GIB, 7 * GIB, 2 * GIB])?;
            let custom = CapacityLayout::read(&relocated)?.plan(custom_sizes)?;
            assert_eq!(measured_capacities(&custom)?, custom_sizes);
            assert!(custom[0].contains("system")? && custom[0].contains("vendor")?);
            assert_eq!(custom[0].range("cache")?, stock[0].range("cache")?);
            assert_eq!(custom[1].entry(55), stock[1].entry(55));
            assert_eq!(custom[0].range("userdata")?.1, stock[0].range("userdata")?.1);

            let layout = CapacityLayout::read(&custom)?;
            assert_eq!(layout.current(), custom_sizes);
            let target = [8 * GIB, 7 * GIB, 4 * GIB];
            let next = layout.plan(target)?;
            assert_eq!(measured_capacities(&next)?, target);
            assert_eq!(next[0].range("userdata")?.0, next[0].range("vendor")?.1.max(next[0].range("system")?.1));
            assert!(layout.plan([60 * GIB, 7 * GIB, 4 * GIB]).is_err());
            assert!(layout.plan([8 * GIB, 7 * GIB, 4 * GIB + 1]).is_err());

            let refs = [&files[0], &files[1]];
            assert_eq!(transaction_state(refs, &stock, &custom)?, TransactionState::Original);
            custom[0].write_from(refs[0], &stock[0])?;
            assert_eq!(transaction_state(refs, &stock, &custom)?, TransactionState::Interrupted);
            stock[0].write_from(refs[0], &custom[0])?;
            assert_eq!(transaction_state(refs, &stock, &custom)?, TransactionState::Original);
            for (index, file) in refs.into_iter().enumerate() {
                custom[index].write_from(file, &stock[index])?;
            }
            assert_eq!(transaction_state(refs, &stock, &custom)?, TransactionState::Target);
        }
        Ok(())
    }

    fn fixture_with_data_entries(sector: u64, data_bytes: u64, data_entries: usize) -> ([File; 2], [Gpt; 2]) {
        let (data_file, mut data) = disk(data_bytes, sector, 1, data_entries);
        let (os_file, mut os) = disk(6144 * MIB, sector, 2, 64);
        let data_end = (data.usable().1 + 1) * sector;
        add(&mut data, 29, "cache", 704 * MIB, CUST_BEGIN);
        add(&mut data, CUST_SLOT, "cust", CUST_BEGIN, CUST_BEGIN + STOCK_CUST);
        add(&mut data, DATA_SLOT, "userdata", CUST_BEGIN + STOCK_CUST, data_end);
        add(&mut os, VENDOR_SLOT, "vendor", VENDOR_BEGIN, VENDOR_BEGIN + STOCK_VENDOR);
        add(&mut os, SYSTEM_SLOT, "system", VENDOR_BEGIN + STOCK_VENDOR, VENDOR_BEGIN + STOCK_VENDOR + STOCK_SYSTEM);
        add(&mut os, 55, "untouched", 6080 * MIB, 6112 * MIB);
        add(&mut os, 56, "untouched", 6112 * MIB, 6120 * MIB);
        for (file, table) in [(&data_file, &data), (&os_file, &os)] {
            table.write_copy(file, true).unwrap();
            table.write_copy(file, false).unwrap();
        }
        ([data_file, os_file], [data, os])
    }

    fn multi_android_fixture(sector: u64, entries: usize) -> ([File; 2], [Gpt; 2]) {
        let (files, mut tables) = fixture_with_data_entries(sector, 64 * 1024 * MIB, entries);
        let [data, os] = &mut tables;
        add(data, 19, "metadata", 512 * MIB, 528 * MIB);
        add(os, 10, "vbmeta", 32 * MIB, 32 * MIB + 128 * 1024);
        add(os, 45, "dtbo", 128 * MIB, 160 * MIB);
        add(os, 49, "boot", 160 * MIB, 288 * MIB);
        for (file, table) in files.iter().zip(&tables) {
            table.write(file).unwrap();
        }
        (files, tables)
    }

    #[test]
    fn multi_android_plans_a_data_tail_and_switches_only_names() -> Result<()> {
        use multi_android::{Group, activate, active_group, plan};

        for sector in [512, 4096] {
            let (files, before) = multi_android_fixture(sector, 64);
            let plan = plan(&before, 16, multi_android::Backing::default())?;
            let provisioned = &plan.provisioned;
            let old_data = before[0].range("userdata")?;
            let new_data = provisioned[0].range("userdata")?;
            assert_eq!(old_data.0, new_data.0);
            assert_eq!(plan.primary_data_bytes, new_data.1 - new_data.0);
            assert_eq!(provisioned[0].entry(DATA_SLOT).unwrap().0[..32], before[0].entry(DATA_SLOT).unwrap().0[..32]);
            assert!(before[1].same(&provisioned[1]));
            for (second_name, bytes) in [
                ("userdata_b", 16 * 1024 * MIB), ("metadata_b", 16 * MIB),
                ("system_b", STOCK_SYSTEM), ("vendor_b", STOCK_VENDOR),
                ("cust_b", STOCK_CUST), ("bootimg_a", 161 * MIB), ("bootimg_b", 161 * MIB),
            ] {
                let (start, end) = provisioned[0].range(second_name)?;
                assert!(start >= new_data.1 && end <= old_data.1);
                assert_eq!(start % (3 * MIB), 0);
                assert_eq!(end - start, bytes);
            }
            let switched = activate(provisioned, plan.target)?;
            assert_eq!(switched[0].range("userdata")?, provisioned[0].range("userdata_b")?);
            assert_eq!(switched[1].range("vendor_a")?, before[1].range("vendor")?);
            for (prior, next) in provisioned.iter().zip(&switched) {
                for number in 1..=prior.entries {
                    assert_eq!(prior.entry(number).map(|entry| entry.0[..56].to_vec()), next.entry(number).map(|entry| entry.0[..56].to_vec()));
                }
            }
            assert_eq!(active_group(provisioned, &switched, [Group::A, plan.target])?, plan.target);
            assert_eq!(plan.report(&before, &switched, ["sda", "sde"])?["roles"].as_array().unwrap().len(), 5);

            let refs = [&files[0], &files[1]];
            assert_eq!(transaction_state(refs, &before, provisioned)?, TransactionState::Original);
            provisioned[0].write_copy(refs[0], true)?;
            assert_eq!(transaction_state(refs, &before, provisioned)?, TransactionState::Interrupted);
            provisioned[0].write_from(refs[0], &before[0])?;
            assert_eq!(transaction_state(refs, &before, provisioned)?, TransactionState::Target);
            switched[0].write_from(refs[0], &provisioned[0])?;
            assert_eq!(transaction_state(refs, provisioned, &switched)?, TransactionState::Interrupted);
            switched[1].write_from(refs[1], &provisioned[1])?;
            assert_eq!(transaction_state(refs, provisioned, &switched)?, TransactionState::Target);
        }
        Ok(())
    }

    #[test]
    fn multi_android_expands_stock_gpt_and_recovers_mixed_entry_counts() -> Result<()> {
        use multi_android::{delete_group, plan};

        let (files, mut stock) = multi_android_fixture(4096, 32);
        for number in 1..=31 {
            if stock[0].entry(number).is_none() {
                let start = (16 + number as u64) * MIB;
                add(&mut stock[0], number, &format!("extra_{number}"), start, start + MIB);
            }
        }
        stock[0].write(&files[0])?;
        let plan = plan(&stock, 16, multi_android::Backing::default())?;
        let grown = &plan.provisioned;
        assert_eq!(grown[0].entries, 64);
        assert_eq!(grown[0].usable(), stock[0].usable());
        assert_eq!(grown[0].range("userdata_b")?.1 - grown[0].range("userdata_b")?.0, 16 * 1024 * MIB);
        for number in 1..DATA_SLOT {
            assert_eq!(grown[0].entry(number), stock[0].entry(number));
        }
        let [data, os] = &files;
        grown[0].write_copy(data, true)?;
        assert_eq!(transaction_state([data, os], &stock, grown)?, TransactionState::Interrupted);
        stock[0].write_from(data, &grown[0])?;
        assert_eq!(transaction_state([data, os], &stock, grown)?, TransactionState::Original);
        grown[0].write_from(data, &stock[0])?;
        assert_eq!(transaction_state([data, os], &stock, grown)?, TransactionState::Target);

        let (deleted, _) = delete_group(&stock, grown, plan.target)?;
        assert!(deleted[0].same(&stock[0]));
        deleted[0].write_from(data, &grown[0])?;
        assert_eq!(transaction_state([data, os], &stock, grown)?, TransactionState::Original);
        Ok(())
    }

    #[test]
    fn multi_android_rejects_ambiguous_layouts_and_changed_partition_identity() -> Result<()> {
        use multi_android::{Group, active_group, plan};

        let (_, mut before) = multi_android_fixture(4096, 64);
        assert!(plan(&before, 7, multi_android::Backing::default()).is_err());
        assert!(plan(&before, 60, multi_android::Backing::default()).is_err());
        assert!(plan(&before, u64::MAX, multi_android::Backing::default()).is_err());
        let (_, mut full) = multi_android_fixture(4096, 32);
        put64(&mut full[0].header, 40, 3);
        for number in 1..=32 {
            if full[0].entry(number).is_none() {
                let start = (64 + number as u64) * MIB;
                add(&mut full[0], number, &format!("extra_{number}"), start, start + MIB);
            }
        }
        assert!(plan(&full, 16, multi_android::Backing::default()).is_err());
        let planned = plan(&before, 16, multi_android::Backing::default())?;
        assert!(plan(&planned.provisioned, 60, multi_android::Backing::default()).is_err());
        let mut changed = planned.provisioned.clone();
        let (number, mut entry) = changed[0].named("userdata_b")?.unwrap();
        entry.0[25] ^= 1;
        changed[0].set(number, Some(entry));
        assert!(active_group(&planned.provisioned, &changed, [Group::A, planned.target]).is_err());
        add(&mut before[1], 57, "METADATA", 512 * MIB, 528 * MIB);
        assert!(plan(&before, 16, multi_android::Backing::default()).is_err());
        Ok(())
    }

    #[test]
    fn multi_android_groups_follow_userdata_guids_across_renames() -> Result<()> {
        use multi_android::{Group, activate, active_group, delete_group, groups, plan};

        let (_, before) = multi_android_fixture(4096, 64);
        assert!(groups(&before, Group::A, |_, _| Ok(()))?.is_empty());
        let first = plan(&before, 16, multi_android::Backing::default())?;
        let second = plan(&first.provisioned, 8, multi_android::Backing::default())?;
        let third = plan(&second.provisioned, 8, multi_android::Backing::default())?;
        let primary = third.provisioned;
        let provisioned = groups(&primary, Group::A, |_, _| Ok(()))?;
        assert_eq!(provisioned.iter().map(|group| group.slot).collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert!(provisioned[0].active && !provisioned[1].active);
        assert!(provisioned[0].primary && !provisioned[1].primary);
        assert_eq!(provisioned[1].data_bytes, 16 * 1024 * MIB);
        for target in [first.target, third.target, second.target, Group::A] {
            let switched = activate(&primary, target)?;
            assert_eq!(active_group(&primary, &switched, Group::all().take(4))?, target);
            let discovered = groups(&switched, target, |_, _| Ok(()))?;
            assert_eq!(discovered[0].id, provisioned[usize::from(u8::from(target))].id);
            assert_eq!(discovered.len(), provisioned.len());
        }
        let switched = activate(&primary, second.target)?;
        let mixed = [switched[0].clone(), primary[1].clone()];
        assert!(groups(&mixed, second.target, |_, _| Ok(())).is_err());
        assert!(groups(&switched, second.target, |_, role| {
            ensure!(role != "userdata", "kernel still exposes the old userdata");
            Ok(())
        }).is_err());
        let (after_first, removed) = delete_group(&before, &primary, first.target)?;
        assert_eq!(removed.len(), 6);
        assert_eq!(after_first[0].range("userdata")?, primary[0].range("userdata")?);
        assert_eq!(after_first[0].range("userdata_c")?, primary[0].range("userdata_c")?);
        let (after_third, _) = delete_group(&before, &after_first, third.target)?;
        assert!(after_third[0].range("userdata")?.1 > after_first[0].range("userdata")?.1);
        let (stock, _) = delete_group(&before, &after_third, second.target)?;
        assert!(before.iter().zip(&stock).all(|(expected, actual)| expected.same(actual)));
        Ok(())
    }

    #[test]
    fn multi_android_allocates_expanded_static_rom_on_the_data_lun() -> Result<()> {
        use multi_android::{Group, activate, active_group, plan};

        let (_, before) = multi_android_fixture(4096, 64);
        let baseline = plan(&before, 16, multi_android::Backing::default())?;
        let sizes = [5120 * MIB, 2048 * MIB];
        let expanded = plan(&before, 16, multi_android::Backing::rom(Some(sizes)))?;
        assert!(before[1].same(&expanded.provisioned[1]));
        assert!(baseline.primary_data_bytes - expanded.primary_data_bytes >= sizes.iter().sum::<u64>() - STOCK_SYSTEM - STOCK_VENDOR);
        assert!(plan(&before, 49, multi_android::Backing::rom(Some(sizes))).is_err());
        let active = activate(&expanded.provisioned, expanded.target)?;
        for (name, bytes) in ["system", "vendor"].into_iter().zip(sizes) {
            let (start, end) = active[0].range(name)?;
            assert_eq!(end - start, bytes);
            assert_eq!(active[1].range(&Group::A.parked_name(name))?, before[1].range(name)?);
            assert!(start >= expanded.provisioned[0].range("userdata")?.1);
        }
        assert_eq!(active_group(&expanded.provisioned, &active, [Group::A, expanded.target])?, expanded.target);
        Ok(())
    }

    #[test]
    fn multi_android_chosen_backings_cover_the_rom_and_default_to_the_primary() -> Result<()> {
        use multi_android::{Backing, plan};
        const GIB: u64 = 1024 * MIB;
        let (_, before) = multi_android_fixture(4096, 64);
        let size = |planned: &multi_android::Plan, name: &str| -> Result<u64> {
            let (start, end) = planned.provisioned[0].range(name)?;
            Ok(end - start)
        };
        // An installer ZIP gives no sizes: the group copies the primary's.
        let copied = plan(&before, 8, Backing::default())?;
        assert_eq!(size(&copied, "system_b")?, STOCK_SYSTEM);
        assert_eq!(size(&copied, "vendor_b")?, STOCK_VENDOR);
        let chosen = plan(&before, 8, Backing { required: None, chosen: [Some(5 * GIB), Some(7 * GIB)] })?;
        assert_eq!((size(&chosen, "system_b")?, size(&chosen, "vendor_b")?), (5 * GIB, 7 * GIB));
        // Primary Data gives up the extra space, rounded to the 3 MiB alignment.
        let given = copied.primary_data_bytes - chosen.primary_data_bytes;
        let extra = (5 * GIB - STOCK_SYSTEM) + (7 * GIB - STOCK_VENDOR);
        assert!(given >= extra && given < extra + 3 * MIB, "{given} for {extra}");
        let rom = [4 * GIB, GIB];
        assert_eq!(size(&plan(&before, 8, Backing::rom(Some(rom)))?, "system_b")?, 4 * GIB);
        assert_eq!(size(&plan(&before, 8, Backing { required: Some(rom), chosen: [Some(6 * GIB), None] })?, "system_b")?, 6 * GIB);
        assert!(plan(&before, 8, Backing { required: Some(rom), chosen: [Some(3 * GIB), None] }).is_err(), "too small for the ROM");
        Ok(())
    }

    #[test]
    fn multi_android_groups_get_their_own_firmware_and_switch_it() -> Result<()> {
        use multi_android::{Backing, Group, activate, active_group, delete_group, group_firmware, groups, plan};
        let (_, mut before) = multi_android_fixture(4096, 64);
        add(&mut before[1], 52, "modem", 640 * MIB, 960 * MIB);
        add(&mut before[1], 53 + 4, "dsp", 6000 * MIB, 6064 * MIB);
        let first = plan(&before, 8, Backing::default())?;
        assert_eq!(first.firmware, ["modem", "dsp"], "only firmware the device has");
        for (name, bytes) in [("modem_b", 320 * MIB), ("dsp_b", 64 * MIB)] {
            let (start, end) = first.provisioned[0].range(name)?;
            assert_eq!(end - start, bytes);
            assert!(start >= first.provisioned[0].range("userdata")?.1, "carved from the Data tail");
        }
        assert!(!first.provisioned[0].contains("bluetooth_b")?);
        let switched = activate(&first.provisioned, first.target)?;
        assert_eq!(switched[0].range("modem")?, first.provisioned[0].range("modem_b")?);
        assert_eq!(switched[1].range("modem_a")?, before[1].range("modem")?);
        assert_eq!(switched[0].range("dsp")?, first.provisioned[0].range("dsp_b")?);
        assert_eq!(active_group(&first.provisioned, &switched, [Group::A, first.target])?, first.target);
        assert_eq!(groups(&switched, first.target, |_, _| Ok(()))?.len(), 2);

        // Later groups follow the deployment, and deletion frees their copies.
        let second = plan(&first.provisioned, 8, Backing::default())?;
        assert_eq!(second.firmware, ["modem", "dsp"]);
        assert!(second.provisioned[0].contains("modem_c")? && second.provisioned[0].contains("dsp_c")?);
        let (after, removed) = delete_group(&before, &second.provisioned, second.target)?;
        assert!(!after[0].contains("modem_c")? && removed.len() == 8);
        assert_eq!(group_firmware(&after)?, ["modem", "dsp"]);

        // A deployment made before firmware was switched keeps sharing it.
        let (_, legacy) = multi_android_fixture(4096, 64);
        let old = plan(&legacy, 8, Backing::default())?;
        let mut upgraded = old.provisioned.clone();
        add(&mut upgraded[1], 52, "modem", 640 * MIB, 960 * MIB);
        let next = plan(&upgraded, 8, Backing::default())?;
        assert!(next.firmware.is_empty() && !next.provisioned[0].contains("modem_c")?);
        Ok(())
    }

    #[test]
    fn vbmeta_pairs_are_strict_when_locked_and_noted_when_unlocked() -> Result<()> {
        let header = |flags: u32, signed: bool, rollback: u64| {
            let mut bytes = vec![0; 256];
            bytes[..4].copy_from_slice(b"AVB0");
            if signed {
                bytes[28..32].copy_from_slice(&256u32.to_be_bytes());
            }
            bytes[112..120].copy_from_slice(&rollback.to_be_bytes());
            bytes[120..124].copy_from_slice(&flags.to_be_bytes());
            bytes
        };
        let clean = header(0, true, 0);
        assert!(multi_android::vbmeta_pair("vbmeta", &clean, &clean, false)?.is_empty());
        // MIUI 12.5 as the primary system: flags 0x3. Flyme/HyperOS: 0x2.
        let miui = header(3, true, 0);
        let flyme = header(2, true, 0);
        assert!(multi_android::vbmeta_pair("vbmeta", &flyme, &miui, false).is_err());
        let notes = multi_android::vbmeta_pair("vbmeta", &flyme, &miui, true)?;
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(multi_android::vbmeta_pair("vbmeta", &header(0, false, 0), &clean, false).is_err());
        assert_eq!(multi_android::vbmeta_pair("vbmeta", &header(0, false, 0), &clean, true)?.len(), 1);
        assert!(multi_android::vbmeta_pair("vbmeta", &header(0, true, 7), &clean, false).is_err());
        assert_eq!(multi_android::vbmeta_pair("vbmeta", &header(0, true, 7), &clean, true)?.len(), 1);
        let mut garbage = clean.clone();
        garbage[0] = b'X';
        assert!(multi_android::vbmeta_pair("vbmeta", &garbage, &clean, true).is_err(), "unlocking does not accept a non-vbmeta image");
        assert!(multi_android::vbmeta_pair("vbmeta", &clean[..100], &clean, true).is_err());
        Ok(())
    }

    #[test]
    fn multi_android_keeps_fastboot_names_short_in_both_groups() -> Result<()> {
        use multi_android::{Group, activate, plan};

        let (_, before) = multi_android_fixture(4096, 64);
        let planned = plan(&before, 8, multi_android::Backing::default())?;
        let switched = activate(&planned.provisioned, planned.target)?;
        for (group, tables) in [(planned.target, &planned.provisioned), (Group::A, &switched)] {
            for role in ["userdata", "metadata", "system", "vendor", "cust"] {
                let name = group.parked_name(role);
                assert!(tables[0].contains(&name)? || tables[1].contains(&name)?, "{name}");
            }
            for (old, new) in before.iter().zip(tables) {
                for number in 1..=new.entries {
                    let Some(entry) = new.entry(number) else { continue };
                    let name = entry.name()?;
                    if old.entry(number).map(|entry| entry.name()).transpose()?.as_deref() != Some(name.as_str()) {
                        assert!(format!("partition-size:{name}\0").len() <= 32, "{name}");
                        assert!(format!("partition-type:{name}\0").len() <= 32, "{name}");
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn stock_capacity_detection_matches_manual_validation_at_capacity_boundaries() {
        let capacities = [64, 128, 256, 512];
        for capacity in capacities {
            let nominal = u64::from(capacity) * 1_000_000_000;
            let minimum = nominal * 83 / 100;
            for (bytes, expected) in [
                (minimum - 1, None),
                (minimum, Some(capacity)),
                (nominal, Some(capacity)),
                (nominal + 1, None),
            ] {
                assert_eq!(stock_capacity(bytes), expected, "{bytes} bytes");
                for choice in capacities {
                    assert_eq!(stock_capacity_matches(bytes, choice), expected == Some(choice));
                }
            }
        }
        assert_eq!(stock_capacity(450_000_000_000), Some(512));
    }

    #[test]
    fn stock_restore_uses_full_ufs_with_custom_partitions_and_rolls_back_a_torn_commit() {
        for (capacity, bytes) in [(64, 57_412_812_800), (128, 121_425_100_800), (256, 249_980_518_400), (512, 505_304_580_096)] {
            assert_eq!(stock_capacity(bytes), Some(capacity));
            for other in [64, 128, 256, 512] {
                assert_eq!(stock_capacity_matches(bytes, other), capacity == other);
            }
            let (files, mut original) = fixture(4096, bytes);
            let [data, os] = &mut original;
            add(data, 11, "misc", 4 * MIB, 8 * MIB);
            add(data, 19, "metadata", 80 * MIB, 96 * MIB);
            add(data, 28, "recovery", 640 * MIB, 704 * MIB);
            add(os, 10, "vbmeta", MIB, MIB + 128 * 1024);
            add(os, 49, "boot", 320 * MIB, 448 * MIB);
            add(os, 52, "modem", 640 * MIB, 960 * MIB);
            data.set(CUST_SLOT, None);
            data.set(DATA_SLOT, None);
            add(data, CUST_SLOT, "userdata", 2_048 * MIB, 8_192 * MIB);
            add(data, DATA_SLOT, "Windows", 8_192 * MIB, 16_384 * MIB);
            os.set(SYSTEM_SLOT, None);
            add(os, SYSTEM_SLOT, "Haiku", 2_496 * MIB, 6_080 * MIB);
            let trimmed_lba = data.end - 2_048;
            put64(&mut data.header, 48, trimmed_lba);
            for (file, table) in files.iter().zip(&original) {
                table.write_copy(file, true).unwrap();
                table.write_copy(file, false).unwrap();
            }

            let restored = stock_restore_plan(&original).unwrap().unwrap();
            assert_eq!(restored[0].range("userdata").unwrap(), (1984 * MIB, bytes - 5 * 4096));
            assert_eq!(restored[0].entry(29), original[0].entry(29));
            assert_eq!(restored[1].entry(55), original[1].entry(55));
            assert!(!restored[0].contains("Windows").unwrap() && !restored[1].contains("Haiku").unwrap());
            assert!(stock_restore_plan(&restored).unwrap().is_none());
            let refs = [&files[0], &files[1]];
            restored[0].write_copy(&files[0], true).unwrap();
            assert_eq!(transaction_state(refs, &original, &restored).unwrap(), TransactionState::Interrupted);
            original[0].write_from(&files[0], &restored[0]).unwrap();
            assert_eq!(transaction_state(refs, &original, &restored).unwrap(), TransactionState::Original);
            for index in [1, 0] {
                restored[index].write_from(&files[index], &original[index]).unwrap();
            }
            assert_eq!(transaction_state(refs, &original, &restored).unwrap(), TransactionState::Target);
        }
    }

    #[test]
    fn static_resize_normalizes_only_known_userdata_type_and_can_replay_old_plans() {
        let (files, mut stock) = fixture(4096, 505_304_580_096);
        let mut entry = stock[0].entry(DATA_SLOT).unwrap();
        entry.0[..16].copy_from_slice(&LINUX_FILESYSTEM_TYPE);
        stock[0].set(DATA_SLOT, Some(entry));
        let target = Profile { system: true, cust: false };
        let legacy = plan(&stock[0], &stock[1], target).unwrap();
        let prior_entry = legacy[0].need(MOVED_DATA_SLOT, "userdata").unwrap();
        assert_eq!(prior_entry.0[..16], LINUX_FILESYSTEM_TYPE);
        let next = plan_static_switch(&legacy).unwrap().unwrap();
        let new_entry = next[0].need(MOVED_DATA_SLOT, "userdata").unwrap();
        assert_eq!(new_entry.0[..16], RAPHAEL_DATA_TYPE);
        assert_eq!(new_entry.0[16..], prior_entry.0[16..]);
        assert_eq!(&next[0].table[..(MOVED_DATA_SLOT - 1) * ENTRY_BYTES], &legacy[0].table[..(MOVED_DATA_SLOT - 1) * ENTRY_BYTES]);
        assert!(next[1].same(&legacy[1]));
        assert!(plan_static_switch(&next).unwrap().is_none());

        let refs = [&files[0], &files[1]];
        for (file, table) in refs.into_iter().zip(&legacy) { table.write(file).unwrap(); }
        assert_eq!(transaction_state(refs, &stock, &legacy).unwrap(), TransactionState::Target);
        for (file, table) in refs.into_iter().zip(&next) { table.write(file).unwrap(); }
        assert_eq!(transaction_state(refs, &stock, &next).unwrap(), TransactionState::Target);

        let mut unknown = legacy.clone();
        let mut entry = prior_entry;
        entry.0[0] ^= 1;
        unknown[0].set(MOVED_DATA_SLOT, Some(entry));
        let snapshot = unknown.clone();
        assert!(plan_static_switch(&unknown).is_err());
        assert_eq!(unknown, snapshot);
    }

    #[test]
    fn static_switch_without_resize_preserves_custom_geometry_and_recovers_a_torn_write() {
        let (files, mut original) = fixture(4096, 64 * 1024 * MIB);
        let data = &mut original[0];
        let mut userdata = data.need(DATA_SLOT, "userdata").unwrap();
        userdata.0[..16].copy_from_slice(&LINUX_FILESYSTEM_TYPE);
        let start = CUST_BEGIN + STOCK_CUST + 256 * MIB;
        let end = data.location(&userdata).1 - 512 * MIB;
        // Use a nonstandard Data slot and reserve a partition after it.
        data.set(DATA_SLOT, None);
        add(data, DATA_SLOT, "extra", end, end + 256 * MIB);
        let mut extra = data.need(DATA_SLOT, "extra").unwrap();
        extra.0[16] = MOVED_DATA_SLOT as u8;
        data.set(DATA_SLOT, Some(extra));
        data.set(MOVED_DATA_SLOT, Some(data.place(&userdata, start, end).unwrap()));
        data.write(&files[0]).unwrap();
        assert_eq!(inspect(&original[0], &original[1]).unwrap(), Profile { system: false, cust: false });

        let next = plan_static_switch(&original).unwrap().unwrap();
        let before = original[0].need(MOVED_DATA_SLOT, "userdata").unwrap();
        let after = next[0].need(MOVED_DATA_SLOT, "userdata").unwrap();
        assert_eq!(after.0[..16], RAPHAEL_DATA_TYPE);
        assert_eq!(after.0[16..], before.0[16..]);
        assert_eq!(next[0].entry(DATA_SLOT), original[0].entry(DATA_SLOT));
        assert_eq!(next[0].range("userdata").unwrap(), (start, end));
        assert!(next[1].same(&original[1]));

        let refs = [&files[0], &files[1]];
        assert_eq!(transaction_state(refs, &original, &next).unwrap(), TransactionState::Original);
        next[0].write_copy(&files[0], true).unwrap();
        assert_eq!(transaction_state(refs, &original, &next).unwrap(), TransactionState::Interrupted);
        original[0].write(&files[0]).unwrap();
        assert_eq!(transaction_state(refs, &original, &next).unwrap(), TransactionState::Original);
        next[0].write(&files[0]).unwrap();
        assert_eq!(transaction_state(refs, &original, &next).unwrap(), TransactionState::Target);
    }

    #[test]
    fn capacity_profiles_roundtrip_on_sparse_disks() {
        for sector in [512, 4096] {
            let (files, stock) = fixture(sector, 32 * 1024 * MIB);
            let original = inspect(&stock[0], &stock[1]).unwrap();
            assert_eq!(original, Profile { system: false, cust: false });
            let mut tables = stock.clone();
            let mut profile = original;
            for which in [Resize::System, Resize::Cust, Resize::System, Resize::Cust, Resize::Cust, Resize::System, Resize::Cust, Resize::System] {
                profile = profile.change(which);
                tables = plan(&tables[0], &tables[1], profile).unwrap();
                for (file, table) in files.iter().zip(&tables) {
                    table.write(file).unwrap();
                    let saved = Gpt::from_backup(&table.copy_bytes(false), sector, file.metadata().unwrap().len()).unwrap();
                    assert!(saved.same(table));
                    assert!(Gpt::read(file, sector, file.metadata().unwrap().len()).unwrap().same(table));
                }
                assert_eq!(inspect(&tables[0], &tables[1]).unwrap(), profile);
                assert_eq!(tables[0].entry(29), stock[0].entry(29));
                assert_eq!(tables[1].entry(55), stock[1].entry(55));
                let cust_end = CUST_BEGIN + if profile.cust { LARGE_CUST } else { STOCK_CUST };
                assert_eq!(tables[0].range("cust").unwrap(), (CUST_BEGIN, cust_end));
                assert_eq!(tables[0].range("userdata").unwrap().0, cust_end + if profile.system { LARGE_SYSTEM } else { 0 });
            }
            assert!(tables.iter().zip(&stock).all(|(restored, original)| restored.same(original)));
        }
    }

    #[test]
    fn restores_cust_without_changing_the_standard_system_capacity() {
        let (_, stock) = fixture(4096, 64 * 1024 * MIB);
        for system in [false, true] {
            let expanded = Profile { system, cust: true };
            let before = plan(&stock[0], &stock[1], expanded).unwrap();
            let target = expanded.change(Resize::Cust);
            let after = plan(&before[0], &before[1], target).unwrap();
            assert!(expanded.expanded(Resize::Cust));
            assert_eq!(expanded.resize([None, Some(true)]).unwrap(), target);
            assert!(expanded.resize([None, None]).is_err());
            assert!(expanded.resize([Some(!system), Some(true)]).is_err());
            assert!(before[1].same(&after[1]));
            assert_eq!(target.backings(&after).unwrap(), expanded.backings(&before).unwrap());
            assert_eq!(after[0].range("cust").unwrap(), (CUST_BEGIN, CUST_BEGIN + STOCK_CUST));
            assert_eq!(after[0].range("userdata").unwrap().1, before[0].range("userdata").unwrap().1);
            let header = crate::raphael_layout::target_header(false, target.backings(&after).unwrap()).unwrap();
            assert!(header.starts_with(skyward_lp::raphael::STANDARD_WAITING));
        }
    }

    #[test]
    fn switched_dynamic_super_uses_the_gpt_backings_not_cust_or_old_sizes() {
        use skyward_lp::raphael::{EXPANDED_CAPACITIES, LEGACY_CAPACITIES};

        let (_, stock) = fixture(4096, 64 * 1024 * MIB);
        for cust in [false, true] {
            let base = Profile { system: false, cust };
            let expanded = base.change(Resize::System);
            let next = plan(&stock[0], &stock[1], expanded).unwrap();
            let restored = plan(&next[0], &next[1], base).unwrap();
            assert_eq!(base.resize([Some(false), None]).unwrap(), expanded);
            assert_eq!(next[0].range("system").unwrap().0, next[0].range("cust").unwrap().1);
            assert_eq!(next[0].range("system").unwrap().1, next[0].range("userdata").unwrap().0);
            for (profile, tables, expected) in [(expanded, next, EXPANDED_CAPACITIES), (base, restored, LEGACY_CAPACITIES)] {
                let capacities = profile.backings(&tables).unwrap();
                assert_eq!(capacities, expected);
                let header = crate::raphael_layout::target_header(true, capacities).unwrap();
                for slot in [0, 1] {
                    let metadata = skyward_lp::read_with(|offset, len| {
                        let start = offset as usize;
                        Ok(header[start..start + len].to_vec())
                    }, slot).unwrap();
                    let backings = metadata.block_devices.iter().map(|device| (device.partition_name.as_str(), device.size)).collect::<Vec<_>>();
                    assert_eq!(backings, [("system", expected[0]), ("vendor", expected[1])]);
                    assert!(metadata.partitions.is_empty());
                }
            }
        }
    }

    #[test]
    fn resize_preserves_userdata_end_across_capacity_variants() {
        for (disk_bytes, end_lba) in [
            (64 * 1024 * MIB, 14_016_752),
            (121_425_100_800, 29_644_794),
            (249_384_927_232, 60_791_015),
            (505_304_580_096, 123_365_370),
        ] {
            let (_, mut original) = fixture(4096, disk_bytes);
            let stock_data = original[0].need(DATA_SLOT, "userdata").unwrap();
            let stock_data = original[0].place(&stock_data, CUST_BEGIN + STOCK_CUST, (end_lba + 1) * 4096).unwrap();
            original[0].set(DATA_SLOT, Some(stock_data));
            original[0].validate().unwrap();
            let expanded = plan(&original[0], &original[1], Profile { system: true, cust: false }).unwrap();
            let restored = plan(&expanded[0], &expanded[1], Profile { system: false, cust: false }).unwrap();
            assert_eq!(expanded[0].range("userdata").unwrap().1, (end_lba + 1) * 4096);
            assert!(restored.iter().zip(&original).all(|(restored, original)| restored.same(original)));
        }
    }

    #[test]
    fn resize_preserves_dual_boot_slots_and_userdata_boundaries() {
        for (userdata_slot, reserved_slot, expanded_system_slot) in [(31, 32, 33), (34, 31, 32)] {
            let (files, mut original) = fixture_with_data_entries(4096, 64 * 1024 * MIB, 64);
            let [data, os] = &mut original;
            let userdata = data.need(DATA_SLOT, "userdata").unwrap();
            let (data_start, data_end) = (16 * 1024 * MIB + data.sector, 48 * 1024 * MIB);
            data.set(DATA_SLOT, None);
            data.set(userdata_slot, Some(data.place(&userdata, data_start, data_end).unwrap()));
            add(data, reserved_slot, "Windows", data_end, 62 * 1024 * MIB);
            let mut windows = data.need(reserved_slot, "Windows").unwrap();
            windows.0[16] = 100;
            data.set(reserved_slot, Some(windows));
            add(data, 35, "HackiOS", 15 * 1024 * MIB, 16 * 1024 * MIB);
            let system = os.need(SYSTEM_SLOT, "system").unwrap();
            os.set(SYSTEM_SLOT, None);
            os.set(57, Some(system));
            add(os, SYSTEM_SLOT, "EFI", 6120 * MIB, 6136 * MIB);
            let mut efi = os.need(SYSTEM_SLOT, "EFI").unwrap();
            efi.0[16] = 100;
            os.set(SYSTEM_SLOT, Some(efi));
            for (file, table) in files.iter().zip(&original) { table.write(file).unwrap(); }

            let small = inspect(&original[0], &original[1]).unwrap();
            let large = small.resize([Some(false); 2]).unwrap();
            let expanded = plan(&original[0], &original[1], large).unwrap();
            assert_eq!(expanded[0].named("system").unwrap().unwrap().0, expanded_system_slot);
            let refs = [&files[0], &files[1]];
            expanded[1].write(refs[1]).unwrap();
            assert_eq!(transaction_state(refs, &original, &expanded).unwrap(), TransactionState::Interrupted);
            expanded[0].write(refs[0]).unwrap();
            assert_eq!(transaction_state(refs, &original, &expanded).unwrap(), TransactionState::Target);

            let cust_only = plan(&original[0], &original[1], small.change(Resize::Cust)).unwrap();
            assert_eq!(cust_only[1], original[1]);
            let restored = plan(&expanded[0], &expanded[1], small).unwrap();
            assert_eq!(restored[1].named("system").unwrap().unwrap().0, 57);
            assert!(restored.iter().zip(&original).all(|(table, original)| table.same(original)));
            for tables in [cust_only, expanded, restored] {
                assert_eq!(tables[0].range("userdata").unwrap(), (data_start, data_end));
                assert_eq!(tables[0].entry(userdata_slot), original[0].entry(userdata_slot));
                assert_eq!(tables[0].entry(reserved_slot), original[0].entry(reserved_slot));
                assert_eq!(tables[0].entry(35), original[0].entry(35));
                assert_eq!(tables[1].entry(SYSTEM_SLOT), original[1].entry(SYSTEM_SLOT));
            }
        }
    }

    #[test]
    fn resize_refuses_to_overlap_other_partitions_or_overwrite_a_full_entry_table() {
        let (_, mut original) = fixture(4096, 64 * 1024 * MIB);
        let [data, os] = &mut original;
        let userdata = data.need(DATA_SLOT, "userdata").unwrap();
        let end = data.location(&userdata).1;
        data.set(DATA_SLOT, Some(data.place(&userdata, 4 * 1024 * MIB, end).unwrap()));
        add(data, MOVED_DATA_SLOT, "HackiOS", 2 * 1024 * MIB, 4 * 1024 * MIB);
        let small = inspect(data, os).unwrap();
        let error = plan(data, os, small.change(Resize::Cust)).unwrap_err();
        assert!(format!("{error:#}").contains("overlapping GPT partitions"));

        let error = plan(data, os, small.change(Resize::System)).unwrap_err();
        assert!(error.to_string().contains("no free GPT slot"));
        assert_eq!(data.range("HackiOS").unwrap(), (2 * 1024 * MIB, 4 * 1024 * MIB));
    }

    #[test]
    fn combined_resize_preserves_boundaries_and_recovers_interrupted_writes() {
        for (sector, disk_bytes, end_lba) in [
            (512, 64 * 1024 * MIB, 14_016_752 * 8 + 7),
            (4096, 64 * 1024 * MIB, 14_016_752),
            (4096, 121_425_100_800, 29_644_794),
            (4096, 249_384_927_232, 60_791_015),
            (4096, 505_304_580_096, 123_365_370),
        ] {
            let (files, mut stock) = fixture(sector, disk_bytes);
            let refs = [&files[0], &files[1]];
            let data_end = (end_lba + 1) * sector;
            let data = stock[0].need(DATA_SLOT, "userdata").unwrap();
            let data = stock[0].place(&data, CUST_BEGIN + STOCK_CUST, data_end).unwrap();
            stock[0].set(DATA_SLOT, Some(data));
            stock[0].write(refs[0]).unwrap();
            let small = inspect(&stock[0], &stock[1]).unwrap();
            let large = small.resize([Some(false); 2]).unwrap();
            let expanded = plan(&stock[0], &stock[1], large).unwrap();
            let cust_end = expanded[0].range("cust").unwrap().1;
            let system_end = expanded[0].range("system").unwrap().1;
            assert_eq!(expanded[0].range("cust").unwrap(), (CUST_BEGIN, CUST_BEGIN + LARGE_CUST));
            assert_eq!(expanded[0].range("system").unwrap(), (cust_end, cust_end + LARGE_SYSTEM));
            assert_eq!(expanded[0].range("userdata").unwrap(), (system_end, data_end));
            assert_eq!(expanded[0].entry(29), stock[0].entry(29));
            assert_eq!(expanded[1].entry(55), stock[1].entry(55));
            assert_eq!(large.backings(&expanded).unwrap(), skyward_lp::raphael::EXPANDED_CAPACITIES);
            assert!(expanded[1].range("system").is_err());
            let restored = plan(&expanded[0], &expanded[1], large.resize([Some(true); 2]).unwrap()).unwrap();
            assert!(restored.iter().zip(&stock).all(|(restored, original)| restored.same(original)));

            for (target, original, next) in [(large, &stock, &expanded), (small, &expanded, &restored)] {
                let [first, second] = target.write_order();
                assert_eq!(transaction_state(refs, original, next).unwrap(), TransactionState::Original);
                next[first].write_copy(refs[first], true).unwrap();
                assert_eq!(transaction_state(refs, original, next).unwrap(), TransactionState::Interrupted);
                next[first].write(refs[first]).unwrap();
                assert!(next[first].range("system").is_err() && original[second].range("system").is_err());
                assert_eq!(transaction_state(refs, original, next).unwrap(), TransactionState::Interrupted);
                next[second].write_copy(refs[second], true).unwrap();
                refs[second].write_all_at(b"oops", sector).unwrap();
                let disk = &next[second];
                let copies = Gpt::copies(refs[second], sector, (disk.end + 1) * sector).unwrap();
                assert!(copies[0].is_err() && copies[1].as_ref().unwrap().same(disk));
                assert_eq!(Gpt::rewrite_order(&copies).unwrap(), [0, 1]);
                assert_eq!(transaction_state(refs, original, next).unwrap(), TransactionState::Interrupted);
                let prior_profile = inspect(&original[0], &original[1]).unwrap();
                for index in prior_profile.write_order() {
                    original[index].write(refs[index]).unwrap();
                }
                assert_eq!(transaction_state(refs, original, next).unwrap(), TransactionState::Original);
                for index in target.write_order() {
                    next[index].write(refs[index]).unwrap();
                }
                assert_eq!(transaction_state(refs, original, next).unwrap(), TransactionState::Target);
            }
        }
    }

    #[test]
    fn refuses_out_of_range_changes_and_detects_a_torn_gpt_copy() {
        let (files, original) = fixture(4096, 20 * 1024 * MIB);
        let profile = inspect(&original[0], &original[1]).unwrap();
        assert!(plan(&original[0], &original[1], profile.change(Resize::System)).is_ok());
        assert!(plan(&original[0], &original[1], profile.change(Resize::Cust)).is_ok());
        assert!(plan(&original[0], &original[1], profile.resize([Some(false); 2]).unwrap()).is_err());
        let file = &files[0];
        let table = &original[0];
        table.write(file).unwrap();
        file.write_all_at(b"oops", 2 * table.sector).unwrap();
        let bytes = file.metadata().unwrap().len();
        assert!(Gpt::read(file, table.sector, bytes).is_err());
        let [primary, backup] = Gpt::copies(file, table.sector, bytes).unwrap();
        assert!(primary.is_err() && backup.unwrap().same(table));
        table.write(file).unwrap();
        assert!(Gpt::read(file, table.sector, bytes).unwrap().same(table));
    }
}
