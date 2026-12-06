use anyhow::{Context, Result, ensure};
use std::collections::BTreeSet;
use std::fs::File;
use std::os::unix::fs::FileExt;

const MIB: u64 = 1 << 20;
const ALIGNMENT: u64 = MIB;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Profile {
    pub system: bool,
    pub cust: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Resize {
    System,
    Cust,
}

impl Profile {
    pub fn expanded(self, which: Resize) -> bool {
        match which {
            Resize::System => self.system,
            Resize::Cust => self.cust,
        }
    }

    pub fn change(self, which: Resize) -> Self {
        match which {
            Resize::System => Self { system: !self.system, ..self },
            Resize::Cust => Self { cust: !self.cust, ..self },
        }
    }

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

    pub fn write_order(self) -> [usize; 2] {
        if self.system { [1, 0] } else { [0, 1] }
    }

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
        self.validate()?;
        let bytes = (self.end + 1) * self.sector;
        let copies = Self::copies(file, self.sector, bytes)?;
        for actual in copies.iter().filter_map(|copy| copy.as_ref().ok()) {
            ensure!(actual.header[56..72] == self.header[56..72] && actual.usable() == self.usable()
                && actual.entries == self.entries, "GPT disk identity or table geometry changed");
        }
        for index in Self::rewrite_order(&copies)? {
            if !copies[index].as_ref().is_ok_and(|actual| actual.same(self)) {
                self.write_copy(file, index == 1)?;
            }
        }
        ensure!(Self::read(file, self.sector, bytes)?.same(self), "GPT readback differs from the requested table");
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

    pub fn range(&self, name: &str) -> Result<(u64, u64)> {
        for number in 1..=ENTRIES {
            if let Some(entry) = self.entry(number) && entry.name()? == name {
                return Ok(self.location(&entry));
            }
        }
        anyhow::bail!("GPT partition {name} is missing");
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TransactionState {
    Target,
    Original,
    Interrupted,
}

pub(crate) fn transaction_state(files: [&File; 2], original: &[Gpt; 2], next: &[Gpt; 2]) -> Result<TransactionState> {
    let mut target = true;
    let mut unchanged = true;
    for index in 0..2 {
        let saved = &original[index];
        let copies = Gpt::copies(files[index], saved.sector, (saved.end + 1) * saved.sector)?;
        let valid = copies.iter().filter_map(|copy| copy.as_ref().ok()).collect::<Vec<_>>();
        ensure!(!valid.is_empty() && valid.iter().all(|copy| copy.same(&next[index]) || copy.same(saved)),
            "on-disk GPT is not a known state of this transaction");
        target &= valid.len() == 2 && valid.iter().all(|copy| copy.same(&next[index]));
        unchanged &= valid.len() == 2 && valid.iter().all(|copy| copy.same(saved));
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
            ensure!(os.location(&os.need(SYSTEM_SLOT, "system")?) == (vendor_end, vendor_end + STOCK_SYSTEM)
                && data.entry(MOVED_DATA_SLOT).is_none(), "unknown Raphael original system geometry");
            false
        }
        size if size == STOCK_VENDOR + STOCK_SYSTEM => {
            ensure!(data.location(&data.need(DATA_SLOT, "system")?) == (cust_end, cust_end + LARGE_SYSTEM)
                && os.entry(SYSTEM_SLOT).is_none(), "unknown Raphael expanded system geometry");
            true
        }
        _ => anyhow::bail!("unsupported Raphael vendor capacity"),
    };
    let (data_start, data_end) = data.location(&data.need(if system { MOVED_DATA_SLOT } else { DATA_SLOT }, "userdata")?);
    ensure!(data_start == cust_end + if system { LARGE_SYSTEM } else { 0 }
        && data_end <= (data.usable().1 + 1) * data.sector, "unknown Raphael userdata geometry");
    Ok(Profile { system, cust })
}

pub(crate) fn plan(data: &Gpt, os: &Gpt, target: Profile) -> Result<[Gpt; 2]> {
    let original = inspect(data, os)?;
    ensure!(data.entries >= if target.system { MOVED_DATA_SLOT } else { DATA_SLOT }
        && os.entries >= SYSTEM_SLOT, "GPT has too few entries for the requested layout");
    let mut next_data = data.clone();
    let mut next_os = os.clone();
    let old_cust = data.need(CUST_SLOT, "cust")?;
    let old_data = data.need(if original.system { MOVED_DATA_SLOT } else { DATA_SLOT }, "userdata")?;
    let old_vendor = os.need(VENDOR_SLOT, "vendor")?;
    let old_system = if original.system { data.need(DATA_SLOT, "system")? } else { os.need(SYSTEM_SLOT, "system")? };
    let cust_end = CUST_BEGIN + if target.cust { LARGE_CUST } else { STOCK_CUST };
    let data_start = cust_end + if target.system { LARGE_SYSTEM } else { 0 };
    let data_end = data.location(&old_data).1;
    let vendor_end = VENDOR_BEGIN + STOCK_VENDOR;
    ensure!(data_start.is_multiple_of(ALIGNMENT) && data_end >= data_start + MIN_DATA, "GPT expansion would leave less than 8 GiB for Data");
    next_data.set(CUST_SLOT, Some(data.place(&old_cust, CUST_BEGIN, cust_end)?));
    let new_data = data.place(&old_data, data_start, data_end)?;
    if target.system {
        next_data.set(DATA_SLOT, Some(data.place(&old_system, cust_end, data_start)?));
        next_data.set(MOVED_DATA_SLOT, Some(new_data));
        next_os.set(VENDOR_SLOT, Some(os.place(&old_vendor, VENDOR_BEGIN, vendor_end + STOCK_SYSTEM)?));
        next_os.set(SYSTEM_SLOT, None);
    } else {
        next_data.set(DATA_SLOT, Some(new_data));
        next_data.set(MOVED_DATA_SLOT, None);
        next_os.set(VENDOR_SLOT, Some(os.place(&old_vendor, VENDOR_BEGIN, vendor_end)?));
        next_os.set(SYSTEM_SLOT, Some(os.place(&old_system, vendor_end, vendor_end + STOCK_SYSTEM)?));
    }
    next_data.validate()?;
    next_os.validate()?;
    ensure!(inspect(&next_data, &next_os)? == target, "GPT plan failed readback validation");
    Ok([next_data, next_os])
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
        let (data_file, mut data) = disk(data_bytes, sector, 1, 32);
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
