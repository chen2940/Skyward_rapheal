fn static_wipe(name: &str) -> bool {
    matches!(name, "system" | "cust") || extra_filesystem(name)
}

pub(crate) fn extra_filesystem(name: &str) -> bool {
    matches!(name, "product" | "system_ext")
}

pub(crate) fn formats(dynamic: bool) -> &'static [&'static str] {
    if dynamic { &["ext4"] } else { &["ext4", "f2fs"] }
}

pub(crate) fn logical_wipe(name: &str) -> bool {
    name == "system" || extra_filesystem(name)
}

#[cfg(target_os = "android")]
mod android {
    use super::*;
    use anyhow::{Context, Result, ensure};
    use skyward_block::{devnum, erase, mount, probe, size_bytes};
    use skyward_ui::app::{FsRow, MountRow};
    use std::fs::{self, File, OpenOptions};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};

    pub(crate) fn device(name: &str) -> Result<PathBuf> {
        let path = crate::standalone::device(name)?;
        let (major, minor) = devnum(&path)?;
        let uevent = fs::read_to_string(format!("/sys/dev/block/{major}:{minor}/uevent"))?;
        ensure!(uevent.lines().any(|line| line.strip_prefix("PARTNAME=") == Some(name)),
            "{name} does not resolve to its physical GPT partition");
        Ok(path)
    }

    fn aux(dynamic: bool) -> Result<Vec<(&'static str, &'static str)>> {
        let mut parts = Vec::new();
        if crate::standalone::present("persist")? { parts.push(("persist", "/persist")); }
        if crate::standalone::present("modem")? { parts.push(("firmware", "/firmware")); }
        if !dynamic {
            for (name, point) in [("odm", "/odm"), ("product", "/product"), ("system_ext", "/system_ext")] {
                if crate::standalone::present(name)? { parts.push((name, point)); }
            }
        }
        if dynamic && crate::retrofit::independent_cust()? { parts.push(("cust", "/cust")); }
        Ok(parts)
    }

    pub(crate) fn aux_name(name: &str) -> bool {
        matches!(name, "persist" | "odm" | "cust" | "firmware") || extra_filesystem(name)
    }

    fn mount_device(name: &str) -> Result<PathBuf> {
        device(if name == "firmware" { "modem" } else { name })
    }

    fn safe_view(shown: &mount::Visible, number: (u32, u32)) -> bool {
        shown.device == number && shown.root == Path::new("/") && shown.read_only
    }

    pub(crate) fn mount_rows(dynamic: bool) -> Result<Vec<MountRow>> {
        let holders = mount::holders()?;
        aux(dynamic)?.into_iter().map(|(name, point)| {
            let number = devnum(mount_device(name)?)?;
            let points = mount::points_of(number)?;
            let managed = points.len() == 1 && points[0] == Path::new(point)
                && mount::visible(Path::new(point))?.is_some_and(|shown| safe_view(&shown, number));
            let mut using = holders.get(&number).cloned().unwrap_or_default();
            if !managed && (!points.is_empty() || mount::visible(Path::new(point))?.is_some()) {
                using.insert("recovery".into());
            }
            Ok(MountRow { base: name.into(), point: points.first().map_or_else(|| point.into(), |at| at.display().to_string()),
                mounted: !points.is_empty() || !using.is_empty(), holders: using.into_iter().collect() })
        }).collect()
    }

    pub(crate) fn change_mount(dynamic: bool, name: &str, mounting: bool) -> Result<bool> {
        let Some((_, point)) = aux(dynamic)?.into_iter().find(|(known, _)| *known == name) else { return Ok(false) };
        let path = mount_device(name)?;
        let number = devnum(&path)?;
        let at = Path::new(point);
        let points = mount::points_of(number)?;
        let visible = mount::visible(at)?;
        if mounting {
            ensure!(points.is_empty() && visible.is_none(), "{name} or {point} is in use");
            fs::create_dir_all(at)?;
            ensure!(fs::canonicalize(at)? == at, "{point} is not a direct directory");
            let (filesystem, options): (_, &[&str]) = if name == "firmware" {
                ("vfat", &["ro", "nodev", "nosuid"])
            } else {
                crate::standalone::physical_mount(true, name, File::open(&path)?, size_bytes(&path)?)?
            };
            let mut options: Vec<_> = options.iter().map(|option| (*option).into()).collect();
            options.push("noexec".into());
            mount::mount(&path, at, filesystem, &options)?;
        } else {
            ensure!(points == [at] && visible.is_some_and(|shown| safe_view(&shown, number)), "{point} is not a managed read-only mount");
            mount::umount(at)?;
        }
        Ok(true)
    }

    pub(crate) fn filesystem_rows(dynamic: bool) -> Result<Vec<FsRow>> {
        aux(dynamic)?.into_iter().map(|(name, point)| {
            let path = mount_device(name)?;
            let wipe = if dynamic { name == "cust" } else { extra_filesystem(name) && format_allowed(false, name)? };
            Ok(FsRow { name: name.into(), mount_point: point.into(), filesystem: probe::filesystem(&path)?,
                size: size_bytes(&path)?, others: if wipe { formats(dynamic).iter().map(|&fs| fs.into()).collect() } else { Vec::new() }, inspect_only: !wipe })
        }).collect()
    }

    pub(crate) fn format_allowed(dynamic: bool, name: &str) -> Result<bool> {
        if dynamic {
            Ok(logical_wipe(name) || (name == "cust" && crate::retrofit::independent_cust()?))
        } else {
            Ok(static_wipe(name) && crate::standalone::present(name)?)
        }
    }

    pub(crate) fn format(dynamic: bool, name: &str, filesystem: &str) -> Result<()> {
        ensure!(formats(dynamic).contains(&filesystem) && format_allowed(dynamic, name)?, "{name} cannot be formatted as {filesystem} here");
        if dynamic && logical_wipe(name) {
            return crate::retrofit::with_logical(name, true, |path| erase::make(path, filesystem, &[], false));
        }
        with_unmounted_physical(dynamic, name, |path| erase::make(path, filesystem, &[], false))
    }

    pub(crate) fn with_unmounted_physical<T>(dynamic: bool, name: &str, work: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
        if !dynamic { crate::standalone::check_raphael_static_install()?; }
        let path = device(name)?;
        ensure!(mount::points_of(devnum(&path)?)?.is_empty(), "unmount {name} before formatting it");
        drop(OpenOptions::new().read(true).custom_flags(libc::O_EXCL).open(&path)
            .with_context(|| format!("{name} is still in use"))?);
        work(&path)
    }

    pub(crate) fn backup_choices(dynamic: bool, waiting: bool) -> Result<Vec<(String, u64, bool)>> {
        let mut names = vec!["boot", "recovery", "dtbo", "vbmeta", "persist", "logo", "cache", "metadata"];
        if !waiting {
            if dynamic {
                if crate::retrofit::independent_cust()? { names.push("cust"); }
            } else {
                names.push("cust");
                if crate::raphael_keys::old_userdata_targets()?.is_none() {
                    names.extend(["system", "vendor", "odm", "product", "system_ext"]);
                }
            }
        }
        let mut parts = Vec::new();
        for name in names {
            if crate::standalone::present(name)? {
                parts.push((name.to_string(), size_bytes(device(name)?)?, false));
            }
        }
        if dynamic && !waiting {
            parts.extend(crate::retrofit::logical_images()?.into_iter().map(|(name, size)| (name.into(), size, true)));
        }
        Ok(parts)
    }

    #[cfg(test)]
    #[test]
    #[ignore = "read-only on a Raphael device with the installed ROM available"]
    fn live_partition_choices() -> Result<()> {
        let (dynamic, waiting) = crate::standalone::probe_raphael_layout()?;
        ensure!(!waiting, "install a matching ROM first");
        let mounts = mount_rows(dynamic)?;
        assert!(mounts.iter().any(|row| row.base == "persist"));
        assert!(!mounts.iter().any(|row| row.base == "modem"));
        let images = backup_choices(dynamic, waiting)?;
        assert!(images.iter().any(|(name, size, logical)| name == "system" && *size > 0 && *logical == dynamic));
        assert!(!images.iter().any(|(name, _, _)| matches!(name.as_str(), "modem" | "modemst1" | "super")));
        if dynamic && !crate::retrofit::independent_cust()? {
            assert!(!mounts.iter().any(|row| row.base == "cust"));
            assert!(!images.iter().any(|(name, _, _)| name == "cust"));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn isolate_test_mounts() -> Result<()> {
        ensure!(fs::read_link("/proc/self/ns/mnt")? != fs::read_link("/proc/1/ns/mnt")?, "run in a private mount namespace");
        let flags = libc::MS_REC | libc::MS_PRIVATE;
        if unsafe { libc::mount(std::ptr::null(), c"/".as_ptr(), std::ptr::null(), flags, std::ptr::null()) } != 0 {
            return Err(std::io::Error::last_os_error()).context("stop propagating test mounts");
        }
        Ok(())
    }

    #[cfg(test)]
    #[test]
    #[ignore = "run in an isolated mount namespace on standard Raphael"]
    fn live_standard_persist_mount() -> Result<()> {
        isolate_test_mounts()?;
        let (dynamic, _) = crate::standalone::probe_raphael_layout()?;
        ensure!(!dynamic, "run on standard Raphael");
        let point = Path::new("/persist");
        let number = devnum(device("persist")?)?;
        assert!(change_mount(false, "persist", true)?);
        let visible = mount::visible(point)?.context("persist did not mount")?;
        assert!(safe_view(&visible, number));
        assert!(change_mount(false, "persist", false)?);
        assert!(!mount::is_mount_point(point)?);
        Ok(())
    }
}

#[cfg(target_os = "android")]
pub(crate) use android::*;

#[cfg(test)]
#[test]
fn wipe_rules_keep_shared_and_sensitive_devices_out() {
    for name in ["vendor", "odm", "persist", "modem", "modemst1", "fsg", "metadata", "boot", "super"] {
        assert!(!static_wipe(name) && !logical_wipe(name));
    }
    assert!(static_wipe("cust") && !logical_wipe("cust"));
    for name in ["product", "system_ext"] {
        assert!(logical_wipe(name) && static_wipe(name));
    }
    assert_eq!(formats(false), ["ext4", "f2fs"]);
    assert_eq!(formats(true), ["ext4"]);
}
