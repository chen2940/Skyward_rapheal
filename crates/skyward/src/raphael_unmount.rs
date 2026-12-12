use anyhow::{Result, ensure};
use skyward_block::mount::Visible;
use std::path::{Path, PathBuf};

const FIRMWARE_CHILD: &str = "/vendor/firmware_mnt";
const FIRMWARE_ALIAS: &str = "/firmware";

fn check_mount_tree(points: &[&Path], mounts: &[(i32, PathBuf)]) -> Result<()> {
    for &point in points {
        ensure!(mounts.iter().filter(|(_, path)| path == point).count() <= 1,
            "stacked mount at {}", point.display());
        for (_, child) in mounts.iter().filter(|(_, path)| path != point && path.starts_with(point)) {
            ensure!(point == Path::new("/vendor") && child == Path::new(FIRMWARE_CHILD),
                "unexpected child mount at {}", child.display());
        }
    }
    Ok(())
}

fn check_auxiliary_mount(
    name: &str, device: (u32, u32), point: &Path, visible: &Visible, mounts: &[(i32, PathBuf)],
) -> Result<()> {
    let known: &[&str] = match name {
        "persist" => &["/persist", "/mnt/vendor/persist"],
        "odm" => &["/odm"],
        "product" => &["/product"],
        "system_ext" => &["/system_ext"],
        "cust" => &["/cust"],
        _ => &[],
    };
    ensure!(known.iter().any(|path| point == Path::new(path)) && visible.device == device
        && visible.root == Path::new("/") && visible.read_only,
        "{name} has an unexpected or writable mount at {}", point.display());
    ensure!(mounts.iter().filter(|(_, path)| path == point).count() == 1,
        "expected exactly one mount at {}", point.display());
    check_mount_tree(&[point], mounts)
}

#[cfg(target_os = "android")]
pub(crate) fn auxiliary_mounts(name: &str, device: (u32, u32)) -> Result<Vec<PathBuf>> {
    use anyhow::Context;
    use skyward_block::mount;

    let points = mount::points_of(device)?;
    if !points.is_empty() {
        let mounts = mount::mount_ids()?;
        for point in &points {
            let visible = mount::visible(point)?.with_context(|| format!("mount changed at {}", point.display()))?;
            check_auxiliary_mount(name, device, point, &visible, &mounts)?;
        }
    }
    Ok(points)
}

fn firmware_unmount_order(
    device: (u32, u32), child: &Visible, alias: Option<&Visible>, mounts: &[(i32, PathBuf)],
) -> Result<Vec<&'static Path>> {
    let check = |path: &'static str, visible: &Visible| -> Result<&'static Path> {
        let path = Path::new(path);
        ensure!(visible.device == device && visible.root == Path::new("/") && visible.filesystem == "vfat" && visible.read_only,
            "unexpected mount at {}", path.display());
        ensure!(mounts.iter().filter(|(_, mounted)| mounted == path).count() == 1,
            "expected exactly one mount at {}", path.display());
        Ok(path)
    };
    let child = check(FIRMWARE_CHILD, child)?;
    let mut order = Vec::new();
    if let Some(alias) = alias {
        order.push(check(FIRMWARE_ALIAS, alias)?);
    }
    order.push(child);
    Ok(order)
}

#[cfg(target_os = "android")]
pub(crate) fn prepare_data() -> Result<()> {
    use anyhow::Context;
    crate::raphael_keys::Services::stop().context("release private Raphael decryption mounts")
}

#[cfg(target_os = "android")]
pub(crate) fn prepare_rom(points: &[&Path]) -> Result<Option<PathBuf>> {
    use skyward_block::{devnum, mount};

    let mounts = mount::mount_ids()?;
    check_mount_tree(points, &mounts)?;
    let mut modem = None;
    let mut order = Vec::new();
    if points.contains(&Path::new("/vendor")) && let Some(child) = mount::visible(Path::new(FIRMWARE_CHILD))? {
        let device = crate::standalone::device("modem")?;
        let alias = mount::visible(Path::new(FIRMWARE_ALIAS))?;
        order = firmware_unmount_order(devnum(&device)?, &child, alias.as_ref(), &mounts)?;
        modem = Some(device);
    }

    prepare_data()?;
    crate::raphael_keys::release_vendor_holders()?;
    for point in order {
        unmount(point)?;
    }
    Ok(modem)
}

#[cfg(target_os = "android")]
pub(crate) fn unmount(point: &Path) -> Result<()> {
    use anyhow::Context;
    use skyward_block::mount;

    mount::umount(point).with_context(|| {
        let holders = mount::visible(point).ok().flatten()
            .and_then(|visible| mount::holding(visible.device).ok()).unwrap_or_default();
        let names = holders.iter().map(|(pid, name)| format!("{name} ({pid})")).collect::<Vec<_>>().join(", ");
        if names.is_empty() {
            format!("release Raphael mount {}", point.display())
        } else {
            format!("release Raphael mount {} (held by {names})", point.display())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mounts(paths: &[&str]) -> Vec<(i32, PathBuf)> {
        paths.iter().enumerate().map(|(index, path)| (index as i32, PathBuf::from(path))).collect()
    }

    fn modem() -> Visible {
        Visible { device: (259, 53), filesystem: "vfat".into(), read_only: true, root: "/".into() }
    }

    #[test]
    fn auxiliary_restore_releases_only_known_read_only_mounts() {
        let mut visible = Visible { device: (259, 40), filesystem: "ext4".into(), read_only: true, root: "/".into() };
        for (name, path) in [("persist", "/persist"), ("persist", "/mnt/vendor/persist"), ("cust", "/cust"), ("odm", "/odm")] {
            assert!(check_auxiliary_mount(name, visible.device, Path::new(path), &visible, &mounts(&[path])).is_ok());
        }
        let verify = |visible: &Visible, table: &[&str]| {
            check_auxiliary_mount("persist", (259, 40), Path::new("/persist"), visible, &mounts(table))
        };
        assert!(verify(&visible, &["/persist", "/persist"]).is_err());
        assert!(verify(&visible, &["/persist", "/persist/submount"]).is_err());
        assert!(check_auxiliary_mount("persist", visible.device, Path::new("/elsewhere"), &visible, &mounts(&["/elsewhere"])).is_err());
        visible.read_only = false;
        assert!(verify(&visible, &["/persist"]).is_err());
        visible.read_only = true;
        visible.root = "/subdir".into();
        assert!(verify(&visible, &["/persist"]).is_err());
        visible.root = "/".into();
        visible.device = (259, 41);
        assert!(verify(&visible, &["/persist"]).is_err());
    }

    #[test]
    fn admits_only_the_known_vendor_child() {
        let rom = [Path::new("/system_root"), Path::new("/vendor")];
        assert!(check_mount_tree(&rom, &mounts(&["/vendor", FIRMWARE_CHILD, FIRMWARE_ALIAS])).is_ok());
        for extra in ["/vendor/odm", "/system_root/vendor", "/vendor/firmware_mnt/extra", "/vendor"] {
            assert!(check_mount_tree(&rom, &mounts(&["/vendor", FIRMWARE_CHILD, extra])).is_err(), "{extra}");
        }
    }

    #[test]
    fn releases_only_validated_modem_mounts_in_alias_first_order() {
        let child = modem();
        let both = mounts(&[FIRMWARE_CHILD, FIRMWARE_ALIAS]);
        assert_eq!(firmware_unmount_order(child.device, &child, Some(&child), &both).unwrap(),
            [Path::new(FIRMWARE_ALIAS), Path::new(FIRMWARE_CHILD)]);
        assert_eq!(firmware_unmount_order(child.device, &child, None, &mounts(&[FIRMWARE_CHILD])).unwrap(),
            [Path::new(FIRMWARE_CHILD)]);
        let foreign = Visible { device: (1, 2), ..modem() };
        let partial = Visible { root: "/subdir".into(), ..modem() };
        assert!(firmware_unmount_order(child.device, &foreign, None, &both).is_err());
        assert!(firmware_unmount_order(child.device, &child, Some(&foreign), &both).is_err());
        assert!(firmware_unmount_order(child.device, &child, Some(&partial), &both).is_err());
        assert!(firmware_unmount_order(child.device, &child, Some(&child),
            &mounts(&[FIRMWARE_CHILD, FIRMWARE_ALIAS, FIRMWARE_ALIAS])).is_err());
    }
}
