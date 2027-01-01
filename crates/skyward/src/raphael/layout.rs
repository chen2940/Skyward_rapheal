use anyhow::{Context, Result, ensure};
#[cfg(target_os = "android")]
use skyward_block::{devnum, erase, fstab, mount, probe, size_bytes, tools};
use skyward_lp::raphael::{BOOTSTRAP_BYTES, STANDARD_WAITING, bootstrap};
use std::fs::File;
use std::os::unix::fs::FileExt;
#[cfg(target_os = "android")]
use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};
#[cfg(target_os = "android")]
use std::path::Path;

pub fn standard_waiting(system: &File) -> Result<bool> {
    let mut marker = vec![0; STANDARD_WAITING.len()];
    system.read_exact_at(&mut marker, 0)?;
    if marker != STANDARD_WAITING {
        return Ok(false);
    }
    let mut tail = vec![0; BOOTSTRAP_BYTES - marker.len()];
    system.read_exact_at(&mut tail, marker.len() as u64)?;
    ensure!(tail.iter().all(|&byte| byte == 0), "Raphael static layout preparation is incomplete");
    Ok(true)
}

#[cfg(any(target_os = "android", all(test, target_os = "linux")))]
fn mount_cmdline_view(view: &str) -> Result<()> {
    use std::ffi::CString;
    use std::io::{self, Write};
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    use std::ptr::null;

    let mut file = tempfile::Builder::new().prefix(".skyward-cmdline-").tempfile_in("/dev")
        .context("create the Raphael command-line view")?;
    file.write_all(view.as_bytes()).context("write the Raphael command-line view")?;
    file.as_file().set_permissions(std::fs::Permissions::from_mode(0o444))?;
    let source = CString::new(file.path().as_os_str().as_bytes())?;
    let target = c"/proc/cmdline".as_ptr();
    if unsafe { libc::mount(source.as_ptr(), target, null(), libc::MS_BIND, null()) } != 0 {
        return Err(io::Error::last_os_error()).context("publish the Raphael command-line view");
    }
    let setup = (|| {
        let flags = libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
        if unsafe { libc::mount(null(), target, null(), flags, null()) } != 0 {
            return Err(io::Error::last_os_error()).context("make the Raphael command-line view read-only");
        }
        file.close().context("unlink the Raphael command-line source")?;
        ensure!(std::fs::read_to_string("/proc/cmdline")? == view, "Raphael command-line view did not read back");
        Ok(())
    })();
    if setup.is_err() {
        unsafe { libc::umount2(target, libc::MNT_DETACH) };
    }
    setup
}

#[cfg(target_os = "android")]
pub fn publish_cmdline(dynamic: bool) -> Result<()> {
    let original = std::fs::read_to_string("/proc/cmdline").context("read Raphael command line")?;
    if let Some(view) = skyward_config::raphael_layout_cmdline(&original, dynamic)? {
        mount_cmdline_view(&view)?;
    }
    if dynamic && skyward_sys::prop("ro.boot.super_partition").is_none()
        && let Err(error) = skyward_sys::set_prop("ro.boot.super_partition", "system") {
        let _ = skyward_sys::kmsg(&format!("Raphael: could not publish the legacy super partition property: {error:#}"));
    }
    Ok(())
}

pub fn verify_pending_vendor(vendor: &File) -> Result<()> {
    let mut prefix = vec![0; BOOTSTRAP_BYTES];
    vendor.read_exact_at(&mut prefix, 0)?;
    ensure!(prefix.iter().all(|&byte| byte == 0), "Raphael pending layout has an incomplete vendor header");
    Ok(())
}

pub fn verify_pending_dynamic(system: &File, capacities: [u64; 2]) -> Result<()> {
    let expected = bootstrap(capacities)?;
    let mut prefix = vec![0; expected.len()];
    system.read_exact_at(&mut prefix, 0)?;
    ensure!(prefix == expected, "Raphael pending dynamic header has incomplete or inconsistent LP copies");
    Ok(())
}

#[cfg(target_os = "android")]
fn filesystem(dynamic: bool) -> &'static str {
    if dynamic { "f2fs" } else { "ext4" }
}

#[cfg(target_os = "android")]
pub fn use_waiting_fstab(dynamic: bool) -> Result<()> {
    let mut entries = fstab::entries(&format!(
        "/dev/block/by-name/userdata /data {} nosuid,nodev,noatime wait,formattable\n/dev/block/by-name/cache /cache ext4 nosuid,nodev wait,formattable\n",
        filesystem(dynamic),
    ));
    if !dynamic {
        let f2fs = fstab::entries("/dev/block/by-name/userdata /data f2fs nosuid,nodev,noatime wait,formattable").remove(0);
        if crate::standalone::present("userdata")?
            && skyward_block::probe::filesystem(&crate::standalone::device("userdata")?)?.as_deref() == Some("f2fs")
        {
            entries.insert(0, f2fs);
        } else {
            entries.push(f2fs);
        }
    }
    if crate::standalone::present("metadata")? {
        entries.extend(fstab::entries("/dev/block/by-name/metadata /metadata ext4 nosuid,nodev wait,formattable"));
    }
    fstab::set_raphael_waiting_fstab(entries)
}

#[cfg(target_os = "android")]
pub(crate) fn claim(device: &Path) -> Result<File> {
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

struct LayoutHeaders<'a> {
    system: &'a File,
    vendor: &'a File,
    old_system: Vec<u8>,
    old_vendor: Vec<u8>,
}

impl<'a> LayoutHeaders<'a> {
    fn read(system: &'a File, vendor: &'a File) -> Result<Self> {
        let mut old_system = vec![0; BOOTSTRAP_BYTES];
        let mut old_vendor = vec![0; BOOTSTRAP_BYTES];
        system.read_exact_at(&mut old_system, 0)?;
        vendor.read_exact_at(&mut old_vendor, 0)?;
        Ok(Self { system, vendor, old_system, old_vendor })
    }

    fn write(&self, next: &[u8], verify: impl FnOnce() -> Result<()>) -> Result<()> {
        let update = (|| {
            verified_prefix(self.vendor, &vec![0; BOOTSTRAP_BYTES])?;
            verified_prefix(self.system, next)?;
            verify()
        })();
        if let Err(error) = update {
            let system_result = verified_prefix(self.system, &self.old_system);
            let vendor_result = verified_prefix(self.vendor, &self.old_vendor);
            return Err(error).context(format!("layout write failed after Data was formatted; system rollback: {system_result:?}; vendor rollback: {vendor_result:?}"));
        }
        Ok(())
    }
}

pub(crate) fn target_header(dynamic: bool, capacities: [u64; 2]) -> Result<Vec<u8>> {
    if dynamic {
        bootstrap(capacities)
    } else {
        let mut next = vec![0; BOOTSTRAP_BYTES];
        next[..STANDARD_WAITING.len()].copy_from_slice(STANDARD_WAITING);
        Ok(next)
    }
}

fn verify_layout(system: &File, vendor: &File, dynamic: bool, capacities: [u64; 2]) -> Result<()> {
    verify_pending_vendor(vendor)?;
    if dynamic {
        verify_pending_dynamic(system, capacities)?;
    } else {
        ensure!(standard_waiting(system)?, "new Raphael standard header did not validate");
    }
    Ok(())
}

#[cfg(target_os = "android")]
pub(crate) fn battery_ready() -> Result<bool> {
    Ok(skyward_info::battery_now()?.is_some_and(|battery| battery.level >= 40))
}

#[cfg(target_os = "android")]
pub fn switch(current: &skyward_config::DeviceConfig, dynamic: bool, mut stage: impl FnMut(usize)) -> Result<()> {
    ensure!(current.raphael_retrofit != dynamic, "choose a different Raphael layout first");
    stage(0);
    if !dynamic {
        return crate::raphael_resize::switch_to_static(current, stage);
    }
    let reset_cust = release(current)?;
    initialize(dynamic, reset_cust, &mut stage)
}

#[cfg(target_os = "android")]
pub(crate) fn release(current: &skyward_config::DeviceConfig) -> Result<bool> {
    use crate::standalone::select_raphael_layout;
    ensure!(current.raphael_dual_layout, "Raphael dual layout required");
    use crate::raphael_resize::multi_system::{MainAccess, check_main};
    check_main(MainAccess::ChangeLayout)?;
    ensure!(battery_ready()?, "at least 40% battery is required to switch partition layout");
    let actual = select_raphael_layout(current.clone())?;
    ensure!(actual.raphael_retrofit == current.raphael_retrofit, "the Raphael layout changed since Recovery started");
    let reset_cust = actual.raphael_retrofit && !crate::retrofit::independent_cust()?;
    ensure!(crate::raphael_keys::old_userdata_targets()?.is_none(), "save the relocated original userdata before switching layouts");
    if current.raphael_retrofit {
        crate::retrofit::release_for_install()?;
    } else {
        crate::standalone::release_for_install()?;
    }
    // Layout preflight must not kill unknown programs holding the source.
    crate::raphael_unmount::release_data()?;
    Ok(reset_cust)
}

#[cfg(target_os = "android")]
pub(crate) fn initialize(dynamic: bool, reset_cust: bool, mut stage: impl FnMut(usize)) -> Result<()> {
    use crate::standalone::{device, present};
    let system_path = device("system")?;
    let vendor_path = device("vendor")?;
    let data = device("userdata")?;
    let metadata = if present("metadata")? { Some(device("metadata")?) } else { None };
    let mut numbers = std::collections::BTreeSet::new();
    for path in [&system_path, &vendor_path, &data].into_iter().chain(metadata.iter()) {
        ensure!(numbers.insert(devnum(path)?), "Raphael partition names resolve to duplicate devices");
    }
    let capacities = [size_bytes(&system_path)?, size_bytes(&vendor_path)?];
    let next = target_header(dynamic, capacities)?;
    let data_bytes = size_bytes(&data)?;
    ensure!(data_bytes > 16_384, "userdata is too small to hold a filesystem and crypto footer");
    tools::find(if dynamic { "make_f2fs" } else { "mke2fs" })?;
    if metadata.is_some() {
        tools::find("mke2fs")?;
    }
    if let Some(metadata) = &metadata {
        crate::raphael_unmount::release_physical("metadata", devnum(metadata)?, None)?;
    }
    let system_device = claim(&system_path)?;
    let vendor_device = claim(&vendor_path)?;
    drop(claim(&data)?);
    if let Some(metadata) = &metadata {
        drop(claim(metadata)?);
    }
    let cust_device = if reset_cust {
        let cust = device("cust")?;
        ensure!(numbers.insert(devnum(&cust)?), "cust aliases another Raphael partition");
        crate::raphael_unmount::release_physical("cust", devnum(&cust)?, None)?;
        Some(claim(&cust)?)
    } else { None };

    let headers = LayoutHeaders::read(&system_device, &vendor_device)?;
    stage(1);
    if let Some(cust) = cust_device {
        verified_prefix(&cust, &vec![0; BOOTSTRAP_BYTES]).context("clear the old cust filesystem header")?;
    }
    erase::discard(&data).context("erase old Data")?;
    let raw_data = claim(&data)?;
    raw_data.write_all_at(&[0; 16_384], data_bytes - 16_384).context("clear old Data encryption footer")?;
    raw_data.sync_all()?;
    drop(raw_data);
    let extras = if dynamic { Vec::new() } else { vec!["length=-16384".to_string()] };
    erase::make(&data, filesystem(dynamic), &extras, false).context("format Data for the target layout")?;
    File::open(&data)?.sync_all().context("flush the new Data filesystem")?;
    ensure!(probe::filesystem(&data)?.as_deref() == Some(filesystem(dynamic)), "Data did not read back as the requested filesystem");
    stage(2);
    if let Some(metadata) = &metadata {
        erase::discard(metadata).context("erase old metadata and encryption keys")?;
        erase::make(metadata, "ext4", &[], false).context("format metadata")?;
        File::open(metadata)?.sync_all().context("flush the new metadata filesystem")?;
        ensure!(probe::filesystem(metadata)?.as_deref() == Some("ext4"), "metadata did not read back as ext4");
    }
    stage(3);
    headers.write(&next, || {
        stage(4);
        verify_layout(&system_device, &vendor_device, dynamic, capacities)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use skyward_lp::raphael::LEGACY_CAPACITIES;

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires CAP_SYS_ADMIN in a private mount namespace"]
    fn proc_cmdline_reports_the_layout_after_each_switch() -> Result<()> {
        use std::io;
        use std::ptr::null;
        ensure!(unsafe { libc::unshare(libc::CLONE_NEWNS) } == 0, "{}", io::Error::last_os_error());
        ensure!(unsafe { libc::mount(null(), c"/".as_ptr(), null(), libc::MS_REC | libc::MS_PRIVATE, null()) } == 0,
            "{}", io::Error::last_os_error());
        let original = std::fs::read_to_string("/proc/cmdline")?;
        for dynamic in [true, false, true, false] {
            let view = skyward_config::raphael_layout_cmdline(&original, dynamic)?;
            if let Some(view) = &view {
                mount_cmdline_view(view)?;
                assert_eq!(std::fs::OpenOptions::new().write(true).open("/proc/cmdline").unwrap_err().raw_os_error(), Some(libc::EROFS));
            }
            assert_eq!(std::fs::read_to_string("/proc/cmdline")?.contains(skyward_config::RAPHAEL_SUPER_ARG), dynamic);
            if view.is_some() {
                ensure!(unsafe { libc::umount(c"/proc/cmdline".as_ptr()) } == 0, "{}", io::Error::last_os_error());
            }
            assert_eq!(std::fs::read_to_string("/proc/cmdline")?, original);
        }
        Ok(())
    }

    #[test]
    fn pending_dynamic_requires_valid_backup_copies_even_when_primary_reads() -> Result<()> {
        let system = tempfile::tempfile()?;
        let header = bootstrap(LEGACY_CAPACITIES)?;
        system.write_all_at(&header, 0)?;
        let geometry = skyward_lp::read_from(&system, 0)?.geometry;
        let backup_slot_zero = 12_288 + u64::from(geometry.metadata_slot_count) * u64::from(geometry.metadata_max_size);
        for offset in [8192, backup_slot_zero, backup_slot_zero + u64::from(geometry.metadata_max_size)] {
            let original = header[offset as usize];
            system.write_all_at(&[original ^ 0xff], offset)?;
            assert!(skyward_lp::read_from(&system, 0)?.damaged.is_empty());
            assert!(skyward_lp::read_from(&system, 1)?.damaged.is_empty());
            assert!(verify_pending_dynamic(&system, LEGACY_CAPACITIES).is_err());
            system.write_all_at(&[original], offset)?;
        }
        verify_pending_dynamic(&system, LEGACY_CAPACITIES)
    }

    #[test]
    fn layout_headers_verify_both_targets_and_restore_both_prefixes_after_a_failed_check() -> Result<()> {
        let system = tempfile::tempfile()?;
        let vendor = tempfile::tempfile()?;
        let mut system_before = vec![0x3a; BOOTSTRAP_BYTES + 4096];
        let mut vendor_before = vec![0x6d; BOOTSTRAP_BYTES + 4096];
        system.write_all_at(&system_before, 0)?;
        vendor.write_all_at(&vendor_before, 0)?;
        let read_back = |file: &File| -> Result<Vec<u8>> {
            let mut bytes = vec![0; BOOTSTRAP_BYTES + 4096];
            file.read_exact_at(&mut bytes, 0)?;
            Ok(bytes)
        };
        for dynamic in [true, false, true] {
            let headers = LayoutHeaders::read(&system, &vendor)?;
            let next = target_header(dynamic, LEGACY_CAPACITIES)?;
            let mut invalid = next.clone();
            invalid.fill(0xff);
            let failed = headers.write(&invalid, || verify_layout(&system, &vendor, dynamic, LEGACY_CAPACITIES));
            assert!(failed.is_err());
            assert_eq!(read_back(&system)?, system_before);
            assert_eq!(read_back(&vendor)?, vendor_before);

            headers.write(&next, || verify_layout(&system, &vendor, dynamic, LEGACY_CAPACITIES))?;
            system_before[..BOOTSTRAP_BYTES].copy_from_slice(&next);
            vendor_before[..BOOTSTRAP_BYTES].fill(0);
            assert_eq!(read_back(&system)?, system_before);
            assert_eq!(read_back(&vendor)?, vendor_before);
            vendor.write_all_at(&[0x01], 8)?;
            assert!(verify_layout(&system, &vendor, dynamic, LEGACY_CAPACITIES).is_err());
            vendor.write_all_at(&[0x00], 8)?;
        }
        Ok(())
    }
}
