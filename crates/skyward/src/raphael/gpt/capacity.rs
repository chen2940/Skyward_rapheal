use super::*;

pub(crate) type Capacities = [u64; 3];
pub(crate) const NAMES: [&str; 3] = ["system", "vendor", "cust"];

fn partition(tables: &[Gpt; 2], name: &str) -> Result<(usize, usize, Entry)> {
    match (tables[0].named(name)?, tables[1].named(name)?) {
        (Some((slot, entry)), None) => Ok((0, slot, entry)),
        (None, Some((slot, entry))) => Ok((1, slot, entry)),
        _ => anyhow::bail!("missing or duplicate GPT partition {name}"),
    }
}

pub(crate) fn measured_capacities(tables: &[Gpt; 2]) -> Result<Capacities> {
    let size = |name| -> Result<u64> {
        let (lun, _, entry) = partition(tables, name)?;
        let (start, end) = tables[lun].location(&entry);
        Ok(end - start)
    };
    Ok([size("system")?, size("vendor")?, size("cust")?])
}

pub(crate) struct CapacityLayout<'a> {
    original: &'a [Gpt; 2],
    base: [Gpt; 2],
    android: [(usize, usize, Entry); 2],
    cust: (usize, Entry),
    data: (usize, Entry),
    data_floor: u64,
    os_area: (u64, u64),
    current: Capacities,
    profile: Option<Profile>,
}

impl<'a> CapacityLayout<'a> {
    pub(crate) fn read(original: &'a [Gpt; 2]) -> Result<Self> {
        let [data, os] = original;
        ensure!(data.header[56..72] != os.header[56..72] && data.sector == os.sector,
            "unexpected Raphael UFS pair");
        let [system, vendor, cust, userdata] = ["system", "vendor", "cust", "userdata"]
            .map(|name| partition(original, name));
        let android = [system?, vendor?];
        let (cust_lun, cust_slot, cust) = cust?;
        let (data_lun, data_slot, userdata) = userdata?;
        let (cust_start, cust_end) = data.location(&cust);
        let (data_start, _) = data.location(&userdata);
        ensure!(cust_lun == 0 && data_lun == 0 && data.range("cache")?.1 <= cust_start
            && cust_end <= data_start, "unexpected Raphael cust or userdata placement");

        let mut old_data_end = cust_end;
        let mut os_end = STOCK_OS_END;
        for (lun, _, entry) in &android {
            let (start, end) = original[*lun].location(entry);
            if *lun == 0 {
                ensure!(start >= cust_end && end <= data_start, "Android partition lies outside the Raphael Data area");
                old_data_end = old_data_end.max(end);
            } else {
                ensure!(start >= VENDOR_BEGIN, "Android partition lies outside the Raphael OS area");
                os_end = os_end.max(end);
            }
        }
        let mut data_floor = if data_start - old_data_end >= MIB { data_start } else { 0 };
        let os_area = (VENDOR_BEGIN, os_end.min((os.usable().1 + 1) * os.sector));
        let mut base = original.clone();
        for (lun, slot, _) in &android {
            base[*lun].set(*slot, None);
        }
        base[0].set(data_slot, None);
        for entry in (1..=base[0].entries).filter_map(|slot| base[0].entry(slot)) {
            let (start, end) = base[0].location(&entry);
            if start >= cust_end && end <= data_start {
                data_floor = data_floor.max(end);
            }
        }
        Ok(Self {
            original, base, android, cust: (cust_slot, cust), data: (data_slot, userdata),
            data_floor, os_area, current: measured_capacities(original)?, profile: inspect(data, os).ok(),
        })
    }

    pub(crate) fn current(&self) -> Capacities { self.current }

    pub(crate) fn choices(&self) -> Vec<Capacities> {
        let presets: [&[u64]; 3] = [
            &[3584, 4096, 5120, 6144, 8192, 10240, 12288],
            &[1536, 2048, 3072, 4096, 5120, 6144, 7168, 8192],
            &[1024, 2048, 4096, 6144, 8192, 12288],
        ];
        let [systems, vendors, custs] = std::array::from_fn(|index| {
            let mut sizes: Vec<_> = presets[index].iter().map(|size| size * MIB).collect();
            sizes.push(self.current[index]);
            sizes.sort_unstable();
            sizes.dedup();
            sizes
        });
        let mut choices = Vec::new();
        for system in systems {
            for &vendor in &vendors {
                for &cust in &custs {
                    let target = [system, vendor, cust];
                    if target == self.current || self.plan(target).is_ok() {
                        choices.push(target);
                    }
                }
            }
        }
        choices
    }

    pub(crate) fn plan(&self, target: Capacities) -> Result<[Gpt; 2]> {
        if target == self.current {
            return Ok(self.original.clone());
        }
        for (index, (size, minimum)) in target.into_iter().zip([STOCK_SYSTEM, STOCK_VENDOR, STOCK_CUST]).enumerate() {
            ensure!(size > MIB && size.is_multiple_of(4096)
                && (size == self.current[index] || (size >= minimum && size.is_multiple_of(MIB))),
                "invalid Raphael {} capacity", NAMES[index]);
        }
        let [system, vendor, cust] = target;
        let legacy_system = match (system, vendor) {
            (STOCK_SYSTEM, STOCK_VENDOR) => Some(false),
            (LARGE_SYSTEM, size) if size == STOCK_VENDOR + STOCK_SYSTEM => Some(true),
            _ => None,
        };
        let legacy_cust = match cust {
            STOCK_CUST => Some(false),
            LARGE_CUST => Some(true),
            _ => None,
        };
        if let (Some(_), Some(system), Some(cust)) = (self.profile, legacy_system, legacy_cust) {
            return plan(&self.original[0], &self.original[1], Profile { system, cust });
        }

        let (cust_slot, old_cust) = &self.cust;
        let (_, old_data) = &self.data;
        let (cust_start, _) = self.base[0].location(old_cust);
        let cust_end = cust_start.checked_add(cust).context("cust capacity overflow")?;
        let (_, data_end) = self.base[0].location(old_data);
        let data_limit = data_end.checked_sub(MIN_DATA).context("userdata is too small")?;
        ensure!(cust_end <= data_limit && self.data_floor <= data_limit, "less than 8 GiB would remain for Data");
        let mut base = self.base.clone();
        base[0].set(*cust_slot, Some(base[0].place(old_cust, cust_start, cust_end)?));
        base[0].validate().context("cust overlaps another GPT partition")?;
        let current_luns = self.android.each_ref().map(|(lun, _, _)| *lun);
        let mut placements = [[0, 0], [0, 1], [1, 0], [1, 1]];
        placements.sort_by_key(|luns| luns.iter().zip(current_luns).filter(|&(&lun, old)| lun != old).count());
        let old_starts = self.android.each_ref().map(|(lun, _, entry)| self.original[*lun].location(entry).0);
        let mut order = [0, 1];
        order.sort_by_key(|&index| old_starts[index]);
        for luns in placements {
            if let Ok(next) = self.place_android(&base, target, luns, order, (cust_end, data_limit), data_end) {
                return Ok(next);
            }
        }
        anyhow::bail!("the requested capacities do not fit the Raphael GPT");
    }

    fn place_android(&self, base: &[Gpt; 2], target: Capacities, luns: [usize; 2],
                     order: [usize; 2], data_area: (u64, u64), data_end: u64) -> Result<[Gpt; 2]> {
        let (data_slot, old_data) = &self.data;
        for (order, preserve_starts) in [(order, true), (order, false), ([order[1], order[0]], false)] {
            let mut next = base.clone();
            let mut cursor = [data_area.0, self.os_area.0];
            let limits = [data_area.1, self.os_area.1];
            let result = (|| -> Result<()> {
                let mut places = [(0, 0); 2];
                for index in order {
                    let lun = luns[index];
                    let (old_lun, _, entry) = &self.android[index];
                    let preferred = (preserve_starts && *old_lun == lun)
                        .then(|| self.original[lun].location(entry).0);
                    let start = next[lun].free_start(cursor[lun], limits[lun], target[index], preferred)?;
                    cursor[lun] = start + target[index];
                    places[index] = (start, cursor[lun]);
                }
                let data_start = cursor[0].max(self.data_floor);
                next[0].set(*data_slot, Some(next[0].place(old_data, data_start, data_end)?));
                for index in [0, 1] {
                    let lun = luns[index];
                    let (old_lun, slot, entry) = &self.android[index];
                    if lun == *old_lun {
                        let (start, end) = places[index];
                        next[lun].set(*slot, Some(next[lun].place(entry, start, end)?));
                    }
                }
                for index in [0, 1] {
                    let lun = luns[index];
                    let (old_lun, _, entry) = &self.android[index];
                    if lun != *old_lun {
                        next[lun].reserve_slots(1)?;
                        let slot = next[lun].free_slot(1)?;
                        let (start, end) = places[index];
                        next[lun].set(slot, Some(next[lun].place(entry, start, end)?));
                    }
                }
                next[0].validate()?;
                next[1].validate()?;
                ensure!(measured_capacities(&next)? == target, "GPT capacity plan failed readback validation");
                Ok(())
            })();
            if result.is_ok() {
                return Ok(next);
            }
        }
        anyhow::bail!("Android partitions do not fit on the selected LUNs")
    }
}

impl Gpt {
    fn free_start(&self, start: u64, limit: u64, size: u64, preferred: Option<u64>) -> Result<u64> {
        let mut occupied: Vec<_> = (1..=self.entries).filter_map(|slot| self.entry(slot))
            .map(|entry| self.location(&entry)).collect();
        occupied.sort_unstable();
        let fits = |start: u64, limit| start.checked_add(size).is_some_and(|end| end <= limit);
        if let Some(preferred) = preferred && preferred >= start && fits(preferred, limit)
            && occupied.iter().all(|&(first, end)| preferred >= end || preferred + size <= first)
        {
            return Ok(preferred);
        }
        let mut cursor = start.next_multiple_of(MIB);
        for (first, end) in occupied {
            if fits(cursor, first.min(limit)) {
                return Ok(cursor);
            }
            cursor = cursor.max(end.next_multiple_of(MIB));
        }
        ensure!(fits(cursor, limit), "no free GPT extent of the requested capacity");
        Ok(cursor)
    }
}
