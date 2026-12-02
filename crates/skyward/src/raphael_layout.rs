use anyhow::{Context, Result, ensure};
use skyward_block::{devnum, erase, fstab, mount, probe, size_bytes, tools};
use skyward_lp::raphael::{BOOTSTRAP_BYTES, STANDARD_WAITING, bootstrap, is_empty_layout};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

pub fn standard_waiting(system: &File) -> Result<bool> {
    let mut marker = vec![0; STANDARD_WAITING.len()];
    system.read_exact_at(&mut marker, 0)?;
    if marker != STANDARD_WAITING {
        return Ok(false);
    }
    let mut tail = vec![0; BOOTSTRAP_BYTES - marker.len()];
    system.read_exact_at(&mut tail, marker.len() as u64)?;
    ensure!(tail.iter().all(|&byte| byte == 0), "Raphael standard layout preparation is incomplete");
    Ok(true)
}

fn filesystem(dynamic: bool) -> &'static str {
    if dynamic { "f2fs" } else { "ext4" }
}

pub fn use_waiting_fstab(dynamic: bool) -> Result<()> {
    let mut entries = fstab::entries(&format!(
        "/dev/block/by-name/userdata /data {} nosuid,nodev,noatime wait,formattable\n/dev/block/by-name/cache /cache ext4 nosuid,nodev wait,formattable\n",
        filesystem(dynamic),
    ));
    if crate::standalone::present("metadata")? {
        entries.extend(fstab::entries("/dev/block/by-name/metadata /metadata ext4 nosuid,nodev wait,formattable"));
    }
    fstab::set_raphael_waiting_fstab(entries)
}

fn claim(device: &Path) -> Result<File> {
    ensure!(mount::points_of(devnum(device)?)?.is_empty(), "{} is still mounted", device.display());
    OpenOptions::new().read(true).write(true).custom_flags(libc::O_EXCL).open(device)
        .with_context(|| format!("claim {} exclusively", device.display()))
}

fn verified_prefix(device: &File, bytes: &[u8]) -> Result<()> {
    device.write_all_at(bytes, 0)?;
    device.sync_all()?;
    let mut check = vec![0; bytes.len()];
    device.read_exact_at(&mut check, 0)?;
    ensure!(check == bytes, "written Raphael partition header did not read back");
    Ok(())
}

pub fn switch(current: &skyward_config::DeviceConfig, dynamic: bool) -> Result<()> {
    use crate::standalone::{device, present, select_raphael_layout};
    ensure!(current.raphael_dual_layout && current.raphael_retrofit != dynamic, "choose a different Raphael layout first");
    ensure!(skyward_info::battery_now()?.is_some_and(|battery| battery.level >= 40), "at least 40% battery is required to switch partition layout");
    let actual = select_raphael_layout(current.clone())?;
    ensure!(actual.raphael_retrofit == current.raphael_retrofit, "the Raphael layout changed since Recovery started");
    ensure!(crate::raphael_keys::old_userdata_targets()?.is_none(), "save the relocated original userdata before switching layouts");
    let system_path = device("system")?;
    let vendor_path = device("vendor")?;
    let data = device("userdata")?;
    let metadata = if present("metadata")? { Some(device("metadata")?) } else { None };
    let mut numbers = std::collections::BTreeSet::new();
    for path in [&system_path, &vendor_path, &data].into_iter().chain(metadata.iter()) {
        ensure!(numbers.insert(devnum(path)?), "Raphael partition names resolve to duplicate devices");
    }
    let capacities = [size_bytes(&system_path)?, size_bytes(&vendor_path)?];
    let mut next = if dynamic { bootstrap(capacities)? } else { vec![0; BOOTSTRAP_BYTES] };
    if !dynamic {
        next[..STANDARD_WAITING.len()].copy_from_slice(STANDARD_WAITING);
    }
    tools::find(if dynamic { "make_f2fs" } else { "mke2fs" })?;
    if metadata.is_some() {
        tools::find("mke2fs")?;
    }
    if current.raphael_retrofit {
        crate::retrofit::release_for_install(current.firmware.as_ref().map(|firmware| firmware.partition.as_str()))?;
    } else {
        crate::standalone::release_for_install()?;
    }
    crate::wipe::release_data()?;
    if let Some(metadata) = &metadata
        && let Some(visible) = mount::visible(Path::new("/metadata"))? {
        ensure!(visible.device == devnum(metadata)? && visible.root == Path::new("/"), "unexpected mount at /metadata");
        mount::umount(Path::new("/metadata"))?;
    }
    let system_device = claim(&system_path)?;
    let vendor_device = claim(&vendor_path)?;
    drop(claim(&data)?);
    if let Some(metadata) = &metadata {
        drop(claim(metadata)?);
    }

    let mut old_system = vec![0; BOOTSTRAP_BYTES];
    let mut old_vendor = vec![0; BOOTSTRAP_BYTES];
    system_device.read_exact_at(&mut old_system, 0)?;
    vendor_device.read_exact_at(&mut old_vendor, 0)?;
    erase::discard(&data).context("erase old Data")?;
    let data_bytes = size_bytes(&data)?;
    ensure!(data_bytes > 16_384, "userdata is too small to hold a filesystem and crypto footer");
    let raw_data = claim(&data)?;
    raw_data.write_all_at(&[0; 16_384], data_bytes - 16_384).context("clear old Data encryption footer")?;
    raw_data.sync_all()?;
    drop(raw_data);
    let extras = if dynamic { Vec::new() } else { vec!["length=-16384".to_string()] };
    erase::make(&data, filesystem(dynamic), &extras, false).context("format Data for the target layout")?;
    File::open(&data)?.sync_all().context("flush the new Data filesystem")?;
    ensure!(probe::filesystem(&data)?.as_deref() == Some(filesystem(dynamic)), "Data did not read back as the requested filesystem");
    if let Some(metadata) = &metadata {
        erase::discard(metadata).context("erase old metadata and encryption keys")?;
        erase::make(metadata, "ext4", &[], false).context("format metadata")?;
        File::open(metadata)?.sync_all().context("flush the new metadata filesystem")?;
        ensure!(probe::filesystem(metadata)?.as_deref() == Some("ext4"), "metadata did not read back as ext4");
    }
    let update = (|| -> Result<()> {
        verified_prefix(&vendor_device, &vec![0; BOOTSTRAP_BYTES])?;
        verified_prefix(&system_device, &next)?;
        if dynamic {
            for slot in 0..2 {
                ensure!(is_empty_layout(&skyward_lp::read_from(&system_device, slot)?, capacities), "new Raphael LP slot {slot} did not validate");
            }
        } else {
            ensure!(standard_waiting(&system_device)?, "new Raphael standard header did not validate");
        }
        Ok(())
    })();
    if let Err(error) = update {
        let system_result = verified_prefix(&system_device, &old_system);
        let vendor_result = verified_prefix(&vendor_device, &old_vendor);
        return Err(error).context(format!("layout write failed after Data was formatted; system rollback: {system_result:?}; vendor rollback: {vendor_result:?}"));
    }
    Ok(())
}
