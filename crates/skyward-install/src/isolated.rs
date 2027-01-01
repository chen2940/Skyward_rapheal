//! Runs a ZIP's own installer against a private view of the block devices.
//!
//! Multi-Android installs a ROM into partitions that do not yet carry the
//! names the ROM's script writes to. The script runs in a mount namespace of
//! its own, where a fresh tmpfs replaces `/dev/block`. It holds only the
//! device nodes the caller hands over, each linked from `by-name/` and from
//! the boot device's `by-name/`, so the script reaches the target group
//! through the names it expects. Nodes the caller maps read-only reject
//! writes in the kernel. Raw UFS LUNs and every other partition stay out of
//! reach.

use crate::run::{extract_script, lines, pipe, shell_at_sbin, BINARY, SCRIPT_PATH, SHELL, SBIN_SHELL, WIDE_SHELL, API_VERSION};
use crate::script::{self, Request};
use crate::script_stage::RecoveryShell;
use crate::isolated_mounts::block_mounts;
use anyhow::{ensure, Context, Result};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::ptr::null;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// One partition name in the installer's view and the device behind it.
pub struct Node {
    pub name: String,
    pub device: PathBuf,
}

/// What the installer view is made of, prepared before the fork.
struct View {
    directories: Vec<CString>,
    nodes: Vec<(CString, libc::dev_t)>,
    links: Vec<(CString, CString)>,
    /// The package, bound onto `package` before mounts are detached.
    zip: (CString, CString),
    /// Block-backed mounts the installer must not reach, deepest first.
    detach: Vec<CString>,
}

fn c(path: impl AsRef<Path>) -> Result<CString> {
    Ok(CString::new(path.as_ref().as_os_str().as_encoded_bytes())?)
}

fn kernel_name(device: &Path) -> Result<(String, libc::dev_t)> {
    let resolved = fs::canonicalize(device).with_context(|| format!("resolve {}", device.display()))?;
    let meta = fs::metadata(&resolved)?;
    ensure!(meta.file_type().is_block_device(), "{} is not a block device", resolved.display());
    let name = resolved.file_name().and_then(|name| name.to_str()).context("block device without a name")?.to_owned();
    ensure!(name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'), "unexpected device name {name}");
    use std::os::unix::fs::MetadataExt;
    Ok((name, meta.rdev() as libc::dev_t))
}

fn view(nodes: &[Node], zip: &Path, package: &Path) -> Result<View> {
    const BLOCK: &str = "/dev/block";
    // Keep the boot device path a script may spell out in full, such as
    // /dev/block/platform/soc/1d84000.ufshc/by-name/system.
    let boot_directory = match fs::read_link(Path::new(BLOCK).join("bootdevice")) {
        Ok(target) => {
            let target = if target.is_absolute() { target } else { Path::new(BLOCK).join(target) };
            target.strip_prefix(BLOCK).ok().filter(|path| {
                !path.as_os_str().is_empty() && path.components().all(|part| matches!(part, std::path::Component::Normal(_)))
            }).map(Path::to_path_buf)
        }
        Err(_) => None,
    };
    let mut directories = vec![c(Path::new(BLOCK).join("by-name"))?];
    let mut by_name = vec![Path::new(BLOCK).join("by-name")];
    let mut links = Vec::new();
    match &boot_directory {
        Some(relative) => {
            let mut at = PathBuf::from(BLOCK);
            for part in relative.components() {
                at.push(part);
                directories.push(c(&at)?);
            }
            directories.push(c(at.join("by-name"))?);
            by_name.push(at.join("by-name"));
            links.push((c(&at)?, c(Path::new(BLOCK).join("bootdevice"))?));
        }
        None => {
            directories.push(c(Path::new(BLOCK).join("bootdevice"))?);
            directories.push(c(Path::new(BLOCK).join("bootdevice/by-name"))?);
            by_name.push(Path::new(BLOCK).join("bootdevice/by-name"));
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut made = Vec::new();
    for node in nodes {
        ensure!(!node.name.is_empty() && node.name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'),
            "invalid partition name {:?}", node.name);
        ensure!(seen.insert(node.name.clone()), "partition {} is listed twice", node.name);
        let (kernel, number) = kernel_name(&node.device)?;
        let path = Path::new(BLOCK).join(&kernel);
        if !made.iter().any(|(existing, _): &(CString, libc::dev_t)| existing.as_bytes() == path.as_os_str().as_encoded_bytes()) {
            made.push((c(&path)?, number));
        }
        for directory in &by_name {
            links.push((c(&path)?, c(directory.join(&node.name))?));
        }
    }
    // Scripts that mount images through loop devices keep those.
    if let Ok(entries) = fs::read_dir(BLOCK) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(text) = name.to_str() else { continue };
            if text.strip_prefix("loop").is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
                && let Ok((_, number)) = kernel_name(&entry.path())
            {
                made.push((c(entry.path())?, number));
            }
        }
    }
    let detach = block_mounts(&fs::read_to_string("/proc/self/mountinfo")?).into_iter().map(c).collect::<Result<_>>()?;
    Ok(View { directories, nodes: made, links, zip: (c(zip)?, c(package)?), detach })
}

/// Enter the view. Runs between fork and exec: system calls only.
fn enter(view: &View) -> io::Result<()> {
    let check = |result: libc::c_int| if result == -1 { Err(io::Error::last_os_error()) } else { Ok(()) };
    unsafe {
        check(libc::unshare(libc::CLONE_NEWNS))?;
        check(libc::mount(null(), c"/".as_ptr(), null(), libc::MS_REC | libc::MS_PRIVATE, null()))?;
        // Keep the package readable after the storage it came from goes.
        check(libc::mount(view.zip.0.as_ptr(), view.zip.1.as_ptr(), null(), libc::MS_BIND, null()))?;
        for point in &view.detach {
            // A point an earlier detach already took away is gone with it.
            if libc::umount2(point.as_ptr(), libc::MNT_DETACH) == -1 {
                let error = io::Error::last_os_error();
                if !matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOENT)) {
                    return Err(error);
                }
            }
        }
        check(libc::mount(c"tmpfs".as_ptr(), c"/dev/block".as_ptr(), c"tmpfs".as_ptr(),
            libc::MS_NOSUID | libc::MS_NOEXEC, c"mode=0755,size=1m".as_ptr().cast()))?;
        for directory in &view.directories {
            check(libc::mkdir(directory.as_ptr(), 0o755))?;
        }
        for (path, number) in &view.nodes {
            check(libc::mknod(path.as_ptr(), libc::S_IFBLK | 0o600, *number))?;
        }
        for (target, link) in &view.links {
            check(libc::symlink(target.as_ptr(), link.as_ptr()))?;
        }
    }
    Ok(())
}

/// What the script said, line by line.
enum Said {
    Request(Request),
    Output(String),
}

/// Run the update-binary of the ZIP at `zip_path` against `nodes`. Every
/// line it prints is handed to `report`. Returns the script's exit code.
pub fn run(zip_path: &Path, nodes: &[Node], report: &mut dyn FnMut(String)) -> Result<i32> {
    let mut zip = crate::package::open_zip(File::open(zip_path).with_context(|| format!("open {}", zip_path.display()))?)?;
    extract_script(&mut zip, false)?;
    drop(zip);
    shell_at_sbin()?;
    // The installer opens the package at a path of its own: a ZIP on
    // primary Data or USB storage would vanish with those mounts.
    let package = tempfile::Builder::new().prefix("multi-android-package-").tempfile_in("/tmp")?.into_temp_path();
    let view = view(nodes, zip_path, &package)?;
    let zip_path: &Path = &package;
    let shell = if Path::new(WIDE_SHELL).exists() {
        Some(RecoveryShell::prepare(Path::new(WIDE_SHELL), Path::new(SHELL), Path::new(SBIN_SHELL))?)
    } else {
        None
    };
    let (requests_read, requests_write) = pipe()?;
    let (output_read, output_write) = pipe()?;
    let (error_read, error_write) = pipe()?;
    let fd = requests_write.as_raw_fd();
    let fd_text = fd.to_string();
    let mut command = std::process::Command::new(BINARY);
    command.args([API_VERSION, &fd_text]).arg(zip_path)
        .current_dir("/")
        .env("PATH", SCRIPT_PATH)
        .env("TMPDIR", "/tmp")
        .env("HOME", "/tmp")
        .env("ANDROID_ROOT", "/system")
        .env("ANDROID_DATA", "/data")
        .env("RECOVERY_API_VERSION", API_VERSION)
        .env("OUTFD", &fd_text)
        .env("ZIPFILE", zip_path)
        .env("BOOTMODE", "false")
        .env("IS_RECOVERY", "true")
        .env("SKYWARD_MULTI_ANDROID", "1")
        .env(skyward_config::ramdisk::INSTALLER_MOUNT_NAMESPACE, "private")
        .stdin(Stdio::null())
        .stdout(Stdio::from(output_write))
        .stderr(Stdio::from(error_write));
    if shell.is_some() {
        command.env("SHELL", SHELL).env_remove("BASH_ENV").env_remove("ENV");
    }
    unsafe {
        command.pre_exec(move || {
            libc::umask(0o022);
            if libc::setpgid(0, 0) == -1 || libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            enter(&view)?;
            if let Some(shell) = &shell {
                shell.enter()?;
            }
            Ok(())
        });
    }
    let mut child = command.spawn().with_context(|| format!("start {BINARY}"))?;
    let group = child.id() as libc::pid_t;
    drop(command);
    drop(requests_write);
    let (tx, rx) = mpsc::channel();
    for read in [output_read, error_read] {
        let tx = tx.clone();
        thread::spawn(move || lines(File::from(read), |line| {
            let _ = tx.send(Said::Output(line.to_owned()));
            Ok(())
        }));
    }
    thread::spawn(move || lines(File::from(requests_read), |line| {
        let said = script::parse(line).map_or_else(|| Said::Output(line.to_owned()), Said::Request);
        let _ = tx.send(said);
        Ok(())
    }));
    let mut ended = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Said::Request(Request::Print(text) | Request::Log(text))) if !text.trim().is_empty() => report(text),
            Ok(Said::Output(line)) if !line.trim().is_empty() => report(line),
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if ended.is_none() {
            ended = child.try_wait()?.map(|status| (status, Instant::now()));
        }
        if let Some((_, at)) = ended {
            if at.elapsed() >= Duration::from_secs(1) {
                unsafe { libc::kill(-group, libc::SIGKILL) };
            }
            if at.elapsed() >= Duration::from_secs(2) {
                break;
            }
        }
    }
    let status = match ended {
        Some((status, _)) => status,
        None => child.wait()?,
    };
    unsafe { libc::kill(-group, libc::SIGKILL) };
    report(format!("[installer ended: {status}]"));
    Ok(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0)))
}

/// Whether the ZIP has an installer this runner can start: a regular,
/// non-empty update-binary.
pub fn has_installer<R: Read + Seek>(file: R) -> Result<bool> {
    let mut zip = crate::package::open_zip(file)?;
    let Ok(entry) = zip.by_name(crate::package::UPDATE_BINARY) else { return Ok(false) };
    Ok(entry.is_file() && !entry.is_symlink() && entry.size() > 0)
}
