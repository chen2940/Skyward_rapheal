//! Stock recovery overwrite protection and automatic AVB 2.0 (vbmeta)
//! patching, modeled after OrangeFox Recovery's anti-overwrite protections.
//!
//! Designed for broad compatibility across Android devices:
//! - Handles both A-only (unslotted) and A/B (slotted) partition layouts.
//! - Handles SAR (`/system_root/system/...`, `/system/system/...`, `/system/...`)
//!   and separate `/vendor` mount points.
//! - Neutralizes stock recovery restoration scripts (`install-recovery.sh`),
//!   patches (`recovery-from-boot.p`, `recovery-from-boot.bak`), and init
//!   services (`init.recovery.*.rc`) by renaming them to `*.bak` (or deleting
//!   when requested) without touching read-only/erofs filesystems unsafely.
//! - Disables AVB 2.0 verity and verification flags in `vbmeta` (plus
//!   `vbmeta_system` / `vbmeta_vendor`, or `boot` AVB footer fallback) when
//!   the bootloader is unlocked.

use anyhow::Result;
use skyward_install::commands::{
    VbmetaChecks, disable_vbmeta_checks_at, discover_vbmeta_targets, vbmeta_checks_at,
};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Relative paths under a mounted `system` root (both SAR `system/...` and
/// legacy `...` layouts) that stock ROMs use to overwrite custom recovery on
/// boot.
pub const SYSTEM_RECOVERY_PATHS: &[&str] = &[
    "system/recovery-from-boot.p",
    "system/bin/install-recovery.sh",
    "system/etc/install-recovery.sh",
    "system/etc/init/install-recovery.rc",
    "recovery-from-boot.p",
    "bin/install-recovery.sh",
    "etc/install-recovery.sh",
    "etc/init/install-recovery.rc",
];

/// Relative paths under a mounted `vendor` root that stock ROMs (including
/// MIUI / HyperOS / QCOM vendor trees) use to restore stock recovery on boot.
pub const VENDOR_RECOVERY_PATHS: &[&str] = &[
    "bin/install-recovery.sh",
    "etc/install-recovery.sh",
    "etc/init/install-recovery.rc",
    "recovery-from-boot.p",
];

/// Suffix appended when neutralizing stock recovery overwrite files so the
/// action is non-destructive and reversible.
pub const DISABLED_SUFFIX: &str = ".bak";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StockRecoveryScan {
    /// Active stock recovery restoration files still present on mounted ROM trees.
    pub active_files: Vec<PathBuf>,
    /// Files already neutralized (`*.bak`) on mounted ROM trees.
    pub neutralized_files: Vec<PathBuf>,
    /// Mount roots that were inspected (e.g. `/system_root`, `/vendor`).
    pub roots_checked: Vec<PathBuf>,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvbTargetStatus {
    pub name: String,
    pub path: PathBuf,
    pub offset: u64,
    pub checks: VbmetaChecks,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProtectionReport {
    pub recovery_patched: Vec<PathBuf>,
    pub recovery_skipped_ro: Vec<PathBuf>,
    pub avb_patched: Vec<String>,
    pub avb_already_disabled: Vec<String>,
    pub avb_locked: bool,
    pub errors: Vec<String>,
}

/// Inspect `system_roots` and `vendor_roots` for active or already-neutralized
/// stock recovery restoration files.
pub fn scan_stock_recovery_files(system_roots: &[&Path], vendor_roots: &[&Path]) -> StockRecoveryScan {
    let mut scan = StockRecoveryScan::default();
    let mut inspect = |root: &Path, rels: &[&str]| {
        if !root.is_dir() {
            return;
        }
        scan.roots_checked.push(root.to_path_buf());
        for rel in rels {
            let path = root.join(rel);
            if file_exists(&path) {
                scan.active_files.push(path);
            } else {
                let bak = backup_path(&path);
                if file_exists(&bak) {
                    scan.neutralized_files.push(bak);
                }
            }
        }
    };
    for root in system_roots {
        inspect(root, SYSTEM_RECOVERY_PATHS);
    }
    for root in vendor_roots {
        inspect(root, VENDOR_RECOVERY_PATHS);
    }
    scan
}

/// Rename active stock recovery restoration files to `*.bak`. Returns the
/// patched paths and any paths that failed with `EROFS` (read-only filesystem).
pub fn neutralize_stock_recovery_files(paths: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>, Vec<String>) {
    let mut patched = Vec::new();
    let mut skipped_ro = Vec::new();
    let mut errors = Vec::new();
    for path in paths {
        if !file_exists(path) {
            continue;
        }
        let dst = backup_path(path);
        match fs::rename(path, &dst) {
            Ok(()) => patched.push(path.clone()),
            Err(err) if is_read_only_fs(&err) => skipped_ro.push(path.clone()),
            Err(err) => errors.push(format!("{}: {err}", path.display())),
        }
    }
    (patched, skipped_ro, errors)
}

#[allow(dead_code)]
/// Inspect all AVB 2.0 vbmeta targets under `by_name` for `slot_suffix`.
pub fn scan_avb_targets(by_name: &Path, slot_suffix: Option<&str>) -> Result<Vec<AvbTargetStatus>> {
    let targets = discover_vbmeta_targets(by_name, slot_suffix)?;
    let mut out = Vec::with_capacity(targets.len());
    for (name, path, offset) in targets {
        match vbmeta_checks_at(&path, offset) {
            Ok(checks) => out.push(AvbTargetStatus { name, path, offset, checks }),
            Err(_) => {
                // Skip non-AVB or uninitialized secondary vbmeta partitions.
            }
        }
    }
    Ok(out)
}

/// Disable AVB 2.0 verity and verification on all discovered vbmeta targets.
pub fn disable_all_avb(by_name: &Path, slot_suffix: Option<&str>, unlocked: bool, report: &mut ProtectionReport) {
    if !unlocked {
        report.avb_locked = true;
        return;
    }
    let targets = match discover_vbmeta_targets(by_name, slot_suffix) {
        Ok(targets) => targets,
        Err(err) => {
            report.errors.push(format!("AVB discovery: {err}"));
            return;
        }
    };
    for (name, path, offset) in targets {
        match disable_vbmeta_checks_at(&path, offset, unlocked) {
            Ok(true) => report.avb_patched.push(name),
            Ok(false) => report.avb_already_disabled.push(name),
            Err(err) if err.kind() == ErrorKind::InvalidData => {
                // Secondary vbmeta partition without a valid AVB0 header; skip.
            }
            Err(err) => report.errors.push(format!("{name}: {err}")),
        }
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(DISABLED_SUFFIX);
    PathBuf::from(name)
}

fn file_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn is_read_only_fs(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(libc::EROFS) || err.kind() == ErrorKind::ReadOnlyFilesystem
}

#[cfg(target_os = "android")]
mod android {
    use super::*;
    use skyward_block::mount;
    use skyward_ui::app::ProtectionStatus;

    /// Known candidate mount points for `system` and `vendor` across A-only,
    /// A/B, SAR, and legacy Android recoveries.
    const SYSTEM_MOUNTS: &[&str] = &["/system_root", "/system"];
    const VENDOR_MOUNTS: &[&str] = &["/vendor"];

    /// Check bootloader unlock status via kernel boot params and ro.boot props.
    pub fn bootloader_unlocked() -> Option<bool> {
        let device = skyward_block::boot_param("androidboot.vbmeta.device_state")
            .ok()
            .flatten()
            .or_else(|| skyward_sys::prop("ro.boot.vbmeta.device_state"));
        let flash = skyward_block::boot_param("androidboot.flash.locked")
            .ok()
            .flatten()
            .or_else(|| skyward_sys::prop("ro.boot.flash.locked"));
        match (device.as_deref(), flash.as_deref()) {
            (Some("locked"), _) | (_, Some("1")) => Some(false),
            (Some("unlocked"), _) | (None, Some("0")) => Some(true),
            _ => None,
        }
    }

    fn by_name_dir() -> PathBuf {
        let primary = Path::new(skyward_block::BY_NAME);
        if primary.is_dir() {
            return primary.to_path_buf();
        }
        let legacy = Path::new("/dev/block/bootdevice/by-name");
        if legacy.is_dir() {
            return legacy.to_path_buf();
        }
        primary.to_path_buf()
    }

    fn active_slot_suffix() -> Option<String> {
        skyward_block::slot_suffix()
            .ok()
            .flatten()
            .or_else(|| skyward_sys::prop("ro.boot.slot_suffix"))
            .filter(|s| !s.is_empty())
    }

    fn mounted_roots(candidates: &[&str]) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for &point in candidates {
            let p = Path::new(point);
            if mount::is_mount_point(p).unwrap_or(false) {
                out.push(p.to_path_buf());
            }
        }
        out
    }

    /// Inspect current device protection status without modifying anything.
    pub fn inspect_status() -> Result<ProtectionStatus> {
        let sys_roots = mounted_roots(SYSTEM_MOUNTS);
        let ven_roots = mounted_roots(VENDOR_MOUNTS);
        let sys_refs: Vec<&Path> = sys_roots.iter().map(PathBuf::as_path).collect();
        let ven_refs: Vec<&Path> = ven_roots.iter().map(PathBuf::as_path).collect();
        let rec = scan_stock_recovery_files(&sys_refs, &ven_refs);

        let by_name = by_name_dir();
        let slot = active_slot_suffix();
        let avb_targets = scan_avb_targets(&by_name, slot.as_deref())?;
        let avb_enabled = avb_targets.iter().any(|t| t.checks.verity || t.checks.verification);

        Ok(ProtectionStatus {
            unlocked: bootloader_unlocked(),
            recovery_files_found: rec.active_files.len(),
            recovery_files_neutralized: rec.neutralized_files.len(),
            rom_mounted: !rec.roots_checked.is_empty(),
            avb_targets: avb_targets.len(),
            avb_enabled,
        })
    }

    /// Run enabled protections right now (used by both manual execution and
    /// automatic post-install / pre-reboot hooks).
    pub fn apply(prevent_stock_recovery: bool, auto_disable_avb: bool) -> ProtectionReport {
        let mut report = ProtectionReport::default();

        if prevent_stock_recovery {
            apply_stock_recovery(&mut report);
        }
        if auto_disable_avb {
            let by_name = by_name_dir();
            let slot = active_slot_suffix();
            let unlocked = bootloader_unlocked() == Some(true);
            disable_all_avb(&by_name, slot.as_deref(), unlocked, &mut report);
        }

        if !report.recovery_patched.is_empty()
            || !report.avb_patched.is_empty()
            || !report.errors.is_empty()
        {
            let _ = skyward_sys::kmsg(&format!(
                "recovery_protect: patched_files={} skipped_ro={} avb_patched={:?} avb_locked={} errors={:?}",
                report.recovery_patched.len(),
                report.recovery_skipped_ro.len(),
                report.avb_patched,
                report.avb_locked,
                report.errors,
            ));
        }
        report
    }

    fn apply_stock_recovery(report: &mut ProtectionReport) {
        let sys_roots = mounted_roots(SYSTEM_MOUNTS);
        let ven_roots = mounted_roots(VENDOR_MOUNTS);
        let sys_refs: Vec<&Path> = sys_roots.iter().map(PathBuf::as_path).collect();
        let ven_refs: Vec<&Path> = ven_roots.iter().map(PathBuf::as_path).collect();
        let scan = scan_stock_recovery_files(&sys_refs, &ven_refs);
        if scan.active_files.is_empty() {
            return;
        }

        // Group active files by mount point so each read-only mount is
        // temporarily remounted writable only when needed, then restored.
        let mut by_mount: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
        for file in scan.active_files {
            let root = sys_roots
                .iter()
                .chain(&ven_roots)
                .find(|root| file.starts_with(root))
                .cloned();
            if let Some(root) = root {
                if let Some((_, list)) = by_mount.iter_mut().find(|(r, _)| *r == root) {
                    list.push(file);
                } else {
                    by_mount.push((root, vec![file]));
                }
            }
        }

        for (root, files) in by_mount {
            let visible = mount::visible(&root).ok().flatten();
            let was_ro = visible.as_ref().is_some_and(|v| v.read_only);
            let is_erofs = visible.as_ref().is_some_and(|v| v.filesystem == "erofs");
            if is_erofs {
                // EROFS is inherently read-only; cannot rename files in place.
                report.recovery_skipped_ro.extend(files);
                continue;
            }
            let remounted = if was_ro {
                mount::remount_writable(&root, true).is_ok()
            } else {
                false
            };
            let (patched, skipped_ro, errors) = neutralize_stock_recovery_files(&files);
            report.recovery_patched.extend(patched);
            report.recovery_skipped_ro.extend(skipped_ro);
            report.errors.extend(errors);
            if remounted {
                if let Err(err) = mount::remount_writable(&root, false) {
                    let _ = skyward_sys::kmsg(&format!(
                        "recovery_protect: failed to remount {} read-only: {err:#}",
                        root.display()
                    ));
                }
            }
        }
    }
}

#[cfg(target_os = "android")]
pub use android::{apply, bootloader_unlocked, inspect_status};

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_vbmeta(flags: u32) -> Vec<u8> {
        let mut image = vec![0u8; 256 + 64];
        image[..4].copy_from_slice(b"AVB0");
        image[120..124].copy_from_slice(&flags.to_be_bytes());
        image[128..141].copy_from_slice(b"avbtool 1.3.0");
        image
    }

    #[test]
    fn scans_and_neutralizes_stock_recovery_files_across_sar_and_vendor() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("system_root");
        let ven = dir.path().join("vendor");
        fs::create_dir_all(sys.join("system/bin")).unwrap();
        fs::create_dir_all(ven.join("bin")).unwrap();
        fs::create_dir_all(ven.join("etc/init")).unwrap();

        let p1 = sys.join("system/recovery-from-boot.p");
        let p2 = sys.join("system/bin/install-recovery.sh");
        let p3 = ven.join("bin/install-recovery.sh");
        let p4 = ven.join("etc/init/install-recovery.rc");
        for p in [&p1, &p2, &p3, &p4] {
            fs::write(p, b"stock recovery payload").unwrap();
        }

        let scan = scan_stock_recovery_files(&[sys.as_path()], &[ven.as_path()]);
        assert_eq!(scan.active_files.len(), 4);
        assert!(scan.neutralized_files.is_empty());

        let (patched, skipped, errors) = neutralize_stock_recovery_files(&scan.active_files);
        assert_eq!(patched.len(), 4);
        assert!(skipped.is_empty());
        assert!(errors.is_empty());

        let rescan = scan_stock_recovery_files(&[sys.as_path()], &[ven.as_path()]);
        assert!(rescan.active_files.is_empty());
        assert_eq!(rescan.neutralized_files.len(), 4);
    }

    #[test]
    fn disables_avb_across_unslotted_and_ab_vbmeta_partitions() {
        let dir = tempfile::tempdir().unwrap();
        let vb = dir.path().join("vbmeta");
        let vb_sys = dir.path().join("vbmeta_system");
        fs::write(&vb, fake_vbmeta(0)).unwrap();
        fs::write(&vb_sys, fake_vbmeta(1)).unwrap();

        // Locked bootloader refuses write.
        let mut locked_report = ProtectionReport::default();
        disable_all_avb(dir.path(), None, false, &mut locked_report);
        assert!(locked_report.avb_locked);
        assert!(locked_report.avb_patched.is_empty());
        assert_eq!(vbmeta_checks_at(&vb, 0).unwrap(), VbmetaChecks { verity: true, verification: true });

        // Unlocked bootloader disables both partitions.
        let mut report = ProtectionReport::default();
        disable_all_avb(dir.path(), None, true, &mut report);
        assert!(!report.avb_locked);
        assert_eq!(report.avb_patched, vec!["vbmeta", "vbmeta_system"]);
        assert!(report.errors.is_empty());
        assert_eq!(vbmeta_checks_at(&vb, 0).unwrap(), VbmetaChecks { verity: false, verification: false });
        assert_eq!(vbmeta_checks_at(&vb_sys, 0).unwrap(), VbmetaChecks { verity: false, verification: false });

        // Second run reports already disabled.
        let mut second = ProtectionReport::default();
        disable_all_avb(dir.path(), None, true, &mut second);
        assert!(second.avb_patched.is_empty());
        assert_eq!(second.avb_already_disabled, vec!["vbmeta", "vbmeta_system"]);

        // A/B slot suffix support.
        let ab_dir = tempfile::tempdir().unwrap();
        fs::write(ab_dir.path().join("vbmeta_a"), fake_vbmeta(0)).unwrap();
        fs::write(ab_dir.path().join("vbmeta_b"), fake_vbmeta(0)).unwrap();
        let mut ab_report = ProtectionReport::default();
        disable_all_avb(ab_dir.path(), Some("_b"), true, &mut ab_report);
        assert_eq!(ab_report.avb_patched, vec!["vbmeta_b"]);
        assert_eq!(vbmeta_checks_at(&ab_dir.path().join("vbmeta_a"), 0).unwrap(), VbmetaChecks { verity: true, verification: true });
        assert_eq!(vbmeta_checks_at(&ab_dir.path().join("vbmeta_b"), 0).unwrap(), VbmetaChecks { verity: false, verification: false });
    }
}
