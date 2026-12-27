//! avbctl as install scripts run it before they write a system that
//! verified boot would turn away: to tell, and to turn on or off,
//! dm-verity, which checks each block of a partition as it is read, and
//! verification, the bootloader's checking of the partitions at all. Each
//! is a flag in the header of the top-level vbmeta image of the slot the
//! phone runs from, which an unlocked bootloader honours. What it prints
//! and how it ends are what those scripts read.

use super::Io;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// How avbctl ends, numbered as sysexits.h numbers them.
const DONE: i32 = 0;
const MISUSED: i32 = 64;
const FAILED: i32 = 70;
const REFUSED: i32 = 77;

/// A vbmeta image's header: 256 bytes starting with its magic, its flags a
/// big-endian 32-bit word 120 bytes in.
const HEADER_LEN: usize = 256;
const MAGIC: &[u8] = b"AVB0";
const FLAGS_AT: usize = 120;

/// The footer ending a partition whose image carries its vbmeta image
/// along: 64 bytes starting with its magic, where the vbmeta image starts
/// in the partition a big-endian 64-bit word 20 bytes in.
const FOOTER_LEN: usize = 64;
const FOOTER_MAGIC: &[u8] = b"AVBf";
const VBMETA_AT: usize = 20;

const USAGE: &str = "\
avbctl - command-line tool for AVB.

Usage:
  avbctl [--force] COMMAND

Commands:
  avbctl get-verity           - Prints whether verity is enabled in current slot.
  avbctl disable-verity       - Disable verity in current slot.
  avbctl enable-verity        - Enable verity in current slot.
  avbctl get-verification     - Prints whether verification is enabled in current slot.
  avbctl disable-verification - Disable verification in current slot.
  avbctl enable-verification  - Enable verification in current slot.
";

const LOCKED: &str = "\
avbctl: the bootloader is locked, and a locked bootloader does not boot a slot
whose vbmeta image has been changed. Run with --force to change it all the same.
";

/// What avbctl turns on and off.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Check {
    Verity,
    Verification,
}

impl Check {
    fn name(self) -> &'static str {
        match self {
            Check::Verity => "verity",
            Check::Verification => "verification",
        }
    }

    /// The flag in the header that turns it off.
    fn off(self) -> u32 {
        match self {
            Check::Verity => 1 << 0,
            Check::Verification => 1 << 1,
        }
    }
}

/// What avbctl is asked: whether a check is on, or to turn it on or off.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Command {
    Get(Check),
    Set(Check, bool),
}

/// The partition directory and bootloader lock state.
struct Phone<'a> {
    by_name: &'a Path,
    locked: bool,
}

pub(super) fn run(args: &[OsString], io: &mut Io) -> i32 {
    let by_name = Path::new(skyward_block::BY_NAME);
    let unslotted = matches!(skyward_block::slot_suffix(), Ok(None))
        && skyward_sys::prop("ro.boot.slot_suffix").is_none_or(|suffix| suffix.is_empty())
        && ["vbmeta_a", "vbmeta_b", "boot_a", "boot_b"].iter().all(|name| matches!(by_name.join(name).try_exists(), Ok(false)));
    if !unslotted {
        let _ = writeln!(io.errors, "avbctl: Raphael requires unslotted partitions");
        return REFUSED;
    }
    let locked = skyward_sys::prop("ro.boot.vbmeta.device_state").as_deref() == Some("locked");
    avbctl(args, io, &Phone { by_name, locked })
}

fn avbctl(args: &[OsString], io: &mut Io, phone: &Phone) -> i32 {
    let (mut force, mut command) = (false, None);
    // Of the commands given the last counts, and anything else is passed
    // over.
    for arg in args {
        match arg.to_str() {
            Some("--force") => force = true,
            Some("get-verity") => command = Some(Command::Get(Check::Verity)),
            Some("disable-verity") => command = Some(Command::Set(Check::Verity, false)),
            Some("enable-verity") => command = Some(Command::Set(Check::Verity, true)),
            Some("get-verification") => command = Some(Command::Get(Check::Verification)),
            Some("disable-verification") => command = Some(Command::Set(Check::Verification, false)),
            Some("enable-verification") => command = Some(Command::Set(Check::Verification, true)),
            _ => {}
        }
    }
    let Some(command) = command else {
        let _ = io.errors.write_all(USAGE.as_bytes());
        return MISUSED;
    };
    let (Command::Get(check) | Command::Set(check, _)) = command;
    let on = match is_on(phone, check) {
        Ok(on) => on,
        Err(e) => {
            let _ = writeln!(io.errors, "avbctl: {e}");
            let _ = writeln!(io.errors, "Error getting whether {} is enabled.", check.name());
            return FAILED;
        }
    };
    let state = |on: bool| if on { "enabled" } else { "disabled" };
    match command {
        Command::Get(_) => say(io, &format!("{} is {}.\n", check.name(), state(on))),
        Command::Set(_, want) if want == on => say(io, &format!("{} is already {}.\n", check.name(), state(on))),
        Command::Set(_, want) => {
            if phone.locked && !force {
                let _ = io.errors.write_all(LOCKED.as_bytes());
                return REFUSED;
            }
            if let Err(e) = set(phone, check, want) {
                let _ = writeln!(io.errors, "avbctl: {e}");
                let _ = writeln!(io.errors, "Error setting {}.", check.name());
                return FAILED;
            }
            say(io, &format!("Successfully {} {}. Reboot the device for changes to take effect.\n", state(want), check.name()))
        }
    }
}

fn say(io: &mut Io, text: &str) -> i32 {
    match io.output.write_all(text.as_bytes()).and_then(|()| io.output.flush()) {
        Ok(()) => DONE,
        Err(_) => FAILED,
    }
}

/// Whether `check` is on in the top-level vbmeta image.
fn is_on(phone: &Phone, check: Check) -> io::Result<bool> {
    let (path, at) = top_level(phone)?;
    let mut file = File::open(&path).map_err(|e| about(&path, e))?;
    let header = header(&mut file, &path, at)?;
    Ok(flags(&header) & check.off() == 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VbmetaChecks {
    pub verity: bool,
    pub verification: bool,
}

impl VbmetaChecks {
    fn from_flags(flags: u32) -> Self {
        Self { verity: flags & Check::Verity.off() == 0, verification: flags & Check::Verification.off() == 0 }
    }
}

/// Read the checks configured on a dedicated top-level vbmeta partition.
pub fn vbmeta_checks(path: &Path) -> io::Result<VbmetaChecks> {
    let mut file = File::open(path).map_err(|e| about(path, e))?;
    Ok(VbmetaChecks::from_flags(flags(&header(&mut file, path, 0)?)))
}

/// Disable both checks with one write to the dedicated vbmeta partition.
pub fn disable_vbmeta_checks(path: &Path, unlocked: bool) -> io::Result<()> {
    if !unlocked {
        return Err(io::Error::new(ErrorKind::PermissionDenied, "the bootloader must be unlocked"));
    }
    change_flags(path, 0, |flags| flags | Check::Verity.off() | Check::Verification.off())
}

/// Read the checks configured at `at` bytes into `path` (0 for a dedicated
/// vbmeta partition, or the AVB footer offset in `boot`).
pub fn vbmeta_checks_at(path: &Path, at: u64) -> io::Result<VbmetaChecks> {
    let mut file = File::open(path).map_err(|e| about(path, e))?;
    Ok(VbmetaChecks::from_flags(flags(&header(&mut file, path, at)?)))
}

/// Disable both verity and verification at `at` bytes into `path`. Returns
/// `Ok(true)` if the flags were modified, or `Ok(false)` if both checks were
/// already disabled.
pub fn disable_vbmeta_checks_at(path: &Path, at: u64, unlocked: bool) -> io::Result<bool> {
    if !unlocked {
        return Err(io::Error::new(ErrorKind::PermissionDenied, "the bootloader must be unlocked"));
    }
    let before = vbmeta_checks_at(path, at)?;
    if !before.verity && !before.verification {
        return Ok(false);
    }
    change_flags(path, at, |flags| flags | Check::Verity.off() | Check::Verification.off())?;
    Ok(true)
}

/// Locate all AVB2.0 vbmeta headers for the active slot (or unslotted device)
/// under `by_name`: dedicated `vbmeta` (plus `vbmeta_system` / `vbmeta_vendor`
/// when present), or the `boot` partition's AVB footer when no dedicated
/// `vbmeta` partition exists.
pub fn discover_vbmeta_targets(by_name: &Path, slot_suffix: Option<&str>) -> io::Result<Vec<(String, PathBuf, u64)>> {
    let suffix = slot_suffix.unwrap_or("");
    let mut targets = Vec::new();
    for base in ["vbmeta", "vbmeta_system", "vbmeta_vendor"] {
        let name = if suffix.is_empty() { base.to_string() } else { format!("{base}{suffix}") };
        let path = by_name.join(&name);
        if path.exists() {
            targets.push((name, path, 0));
        }
    }
    if !targets.is_empty() {
        return Ok(targets);
    }
    let boot_name = if suffix.is_empty() { "boot".to_string() } else { format!("boot{suffix}") };
    let boot = by_name.join(&boot_name);
    if !boot.exists() {
        return Ok(Vec::new());
    }
    let mut file = File::open(&boot).map_err(|e| about(&boot, e))?;
    let mut footer = [0; FOOTER_LEN];
    if file.seek(SeekFrom::End(-(FOOTER_LEN as i64))).and_then(|_| file.read_exact(&mut footer)).is_ok()
        && footer.starts_with(FOOTER_MAGIC)
    {
        let at = u64::from_be_bytes(footer[VBMETA_AT..VBMETA_AT + 8].try_into().expect("eight bytes"));
        targets.push((boot_name, boot, at));
    }
    Ok(targets)
}

/// Turn `check` on or off in the slot's top-level vbmeta image, leaving the
/// rest of it as it was.
fn set(phone: &Phone, check: Check, on: bool) -> io::Result<()> {
    let (path, at) = top_level(phone)?;
    change_flags(&path, at, |flags| if on { flags & !check.off() } else { flags | check.off() })
}

fn change_flags(path: &Path, at: u64, change: impl FnOnce(u32) -> u32) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path).map_err(|e| about(path, e))?;
    file.lock().map_err(|e| about(path, e))?;
    let mut image = header(&mut file, path, at)?;
    let old = flags(&image);
    let new = change(old);
    if new == old {
        return Ok(());
    }
    image[FLAGS_AT..FLAGS_AT + 4].copy_from_slice(&new.to_be_bytes());
    file.seek(SeekFrom::Start(at)).and_then(|_| file.write_all(&image)).and_then(|()| file.sync_all()).map_err(|e| about(path, e))?;
    if header(&mut file, path, at)? != image {
        return Err(about(path, io::Error::new(ErrorKind::InvalidData, "vbmeta did not read back as written")));
    }
    Ok(())
}

/// Where the slot's top-level vbmeta image starts: at the start of its
/// vbmeta partition, or, on a phone without one, in its boot partition
/// where the footer ending it says.
fn top_level(phone: &Phone) -> io::Result<(PathBuf, u64)> {
    let vbmeta = phone.by_name.join("vbmeta");
    if vbmeta.exists() {
        return Ok((vbmeta, 0));
    }
    let boot = phone.by_name.join("boot");
    let mut file = File::open(&boot).map_err(|e| about(&boot, e))?;
    let mut footer = [0; FOOTER_LEN];
    file.seek(SeekFrom::End(-(FOOTER_LEN as i64))).and_then(|_| file.read_exact(&mut footer)).map_err(|e| about(&boot, e))?;
    if !footer.starts_with(FOOTER_MAGIC) {
        let why = format!("there is no {}, and {} does not end in a vbmeta footer", vbmeta.display(), boot.display());
        return Err(io::Error::new(ErrorKind::InvalidData, why));
    }
    let at = u64::from_be_bytes(footer[VBMETA_AT..VBMETA_AT + 8].try_into().expect("eight bytes"));
    Ok((boot, at))
}

/// The vbmeta header `at` bytes into `file`, the partition at `path`.
fn header(file: &mut File, path: &Path, at: u64) -> io::Result<[u8; HEADER_LEN]> {
    let mut header = [0; HEADER_LEN];
    file.seek(SeekFrom::Start(at)).and_then(|_| file.read_exact(&mut header)).map_err(|e| about(path, e))?;
    if !header.starts_with(MAGIC) {
        return Err(io::Error::new(ErrorKind::InvalidData, format!("{} holds no vbmeta header {at} bytes in", path.display())));
    }
    Ok(header)
}

fn flags(header: &[u8; HEADER_LEN]) -> u32 {
    u32::from_be_bytes(header[FLAGS_AT..FLAGS_AT + 4].try_into().expect("four bytes"))
}

/// `e`, saying which partition it came from.
fn about(path: &Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A vbmeta image whose flags are `flags`: its header, and the
    /// authentication block after it, which avbctl leaves as it is.
    fn vbmeta(flags: u32) -> Vec<u8> {
        let mut image = vec![0u8; 256 + 64];
        image[..4].copy_from_slice(b"AVB0");
        image[120..124].copy_from_slice(&flags.to_be_bytes());
        image[128..141].copy_from_slice(b"avbtool 1.3.0");
        for (i, b) in image[256..].iter_mut().enumerate() {
            *b = i as u8 + 1;
        }
        image
    }

    fn ran(args: &[&str], phone: &Phone) -> (i32, String, String) {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let (mut output, mut errors) = (Vec::new(), Vec::new());
        let code = avbctl(&args, &mut Io { input: &mut io::empty(), output: &mut output, errors: &mut errors }, phone);
        (code, String::from_utf8(output).unwrap(), String::from_utf8(errors).unwrap())
    }

    #[test]
    fn a_phone_with_one_slot_names_none() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("vbmeta"), vbmeta(2)).unwrap();
        let phone = Phone { by_name: dir.path(), locked: false };
        assert_eq!(ran(&["get-verification"], &phone).1, "verification is disabled.\n");
        assert_eq!(ran(&["enable-verification"], &phone).1, "Successfully enabled verification. Reboot the device for changes to take effect.\n");
        assert_eq!(fs::read(dir.path().join("vbmeta")).unwrap(), vbmeta(0));
    }

    #[test]
    fn dedicated_vbmeta_changes_both_checks_and_preserves_other_bits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vbmeta");
        fs::write(&path, vbmeta(5)).unwrap();
        assert_eq!(vbmeta_checks(&path).unwrap(), VbmetaChecks { verity: false, verification: true });
        assert_eq!(disable_vbmeta_checks(&path, false).unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&path).unwrap(), vbmeta(5));
        disable_vbmeta_checks(&path, true).unwrap();
        disable_vbmeta_checks(&path, true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), vbmeta(7));
    }

    #[test]
    fn a_locked_bootloader_s_flags_change_only_when_forced() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("vbmeta");
        fs::write(&a, vbmeta(2)).unwrap();
        let phone = Phone { by_name: dir.path(), locked: true };
        assert_eq!(ran(&["disable-verity"], &phone), (77, String::new(), LOCKED.into()));
        assert_eq!(fs::read(&a).unwrap(), vbmeta(2), "nothing written");
        assert_eq!(ran(&["get-verity"], &phone).0, 0, "telling needs no force");
        assert_eq!(ran(&["disable-verification"], &phone).1, "verification is already disabled.\n");
        assert_eq!(ran(&["--force", "disable-verity"], &phone).0, 0);
        assert_eq!(fs::read(&a).unwrap(), vbmeta(3));
    }

    #[test]
    fn without_a_vbmeta_partition_the_image_is_where_the_boot_partition_s_footer_says() {
        let dir = tempfile::tempdir().unwrap();
        let boot = dir.path().join("boot");
        let partition = |flags: u32| {
            let (kernel, image) = (vec![0x11u8; 4096], vbmeta(flags));
            let mut boot = kernel.clone();
            boot.extend_from_slice(&image);
            boot.resize(4096 * 3, 0);
            let mut footer = b"AVBf".to_vec();
            footer.extend_from_slice(&1u32.to_be_bytes());
            footer.extend_from_slice(&0u32.to_be_bytes());
            footer.extend_from_slice(&(kernel.len() as u64).to_be_bytes());
            footer.extend_from_slice(&4096u64.to_be_bytes());
            footer.extend_from_slice(&(image.len() as u64).to_be_bytes());
            footer.resize(64, 0);
            let end = boot.len() - 64;
            boot[end..].copy_from_slice(&footer);
            boot
        };
        fs::write(&boot, partition(0)).unwrap();
        let phone = Phone { by_name: dir.path(), locked: false };
        assert_eq!(ran(&["get-verity"], &phone).1, "verity is enabled.\n");
        assert_eq!(ran(&["disable-verity"], &phone).0, 0);
        assert_eq!(fs::read(&boot).unwrap(), partition(1));
    }

    #[test]
    fn what_holds_no_vbmeta_image_fails_and_stays_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let phone = Phone { by_name: dir.path(), locked: false };
        let (code, output, errors) = ran(&["get-verity"], &phone);
        assert_eq!((code, output.as_str()), (70, ""), "no partition to look in");
        assert!(errors.ends_with("Error getting whether verity is enabled.\n"), "{errors}");
        fs::write(dir.path().join("boot"), vec![0u8; 8192]).unwrap();
        assert_eq!(ran(&["disable-verity"], &phone).0, 70, "a boot partition without a footer");
        let a = dir.path().join("vbmeta");
        let other = b"ANDROID!".repeat(64);
        fs::write(&a, &other).unwrap();
        let (code, _, errors) = ran(&["disable-verification"], &phone);
        assert_eq!(code, 70);
        assert!(errors.contains("holds no vbmeta header"), "{errors}");
        assert_eq!(fs::read(&a).unwrap(), other, "nothing written");
    }

    #[test]
    fn without_a_command_it_tells_how_it_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let phone = Phone { by_name: dir.path(), locked: false };
        for args in [&[][..], &["--force"], &["disable-dm-verity"]] {
            assert_eq!(ran(args, &phone), (64, String::new(), USAGE.into()), "{args:?}");
        }
    }
}
