//! The first program of a system Skyward installed in files on the data
//! partition. The kernel starts it as the ramdisk's init; it lays the
//! system's partition files out as block devices, mounts what the ROM's
//! first stage would mount, gives the ROM's init the mount table with the
//! devices pointed at those block devices, and hands over to the ROM's own
//! init. Whatever stops it leaves a request for the recovery in misc and
//! restarts into it.

#![cfg_attr(all(target_os = "android", not(test)), no_main)]
#![cfg_attr(not(target_os = "android"), allow(dead_code, unused_imports))]

/// What the C library calls, with none of Rust's own start before it: that
/// asks the C library where the main thread's stack is, which bionic reads
/// from /proc, and nothing has mounted /proc yet.
#[cfg(all(target_os = "android", not(test)))]
#[unsafe(no_mangle)]
unsafe extern "C" fn main(_argc: libc::c_int, _argv: *const *const libc::c_char) -> libc::c_int {
    sys::run()
}

#[cfg(not(all(target_os = "android", not(test))))]
fn main() {
    eprintln!("system-init runs only on the phone, as a secondary system's first program");
    std::process::exit(1);
}

#[cfg(target_os = "android")]
mod sys {
    use anyhow::{Context, Result, bail, ensure};
    use skyward_block::area::HEADER;
    use skyward_block::fstab::Entry;
    use skyward_block::{BY_NAME, dm};
    use skyward_lp::Extent;
    use skyward_system_init::{CONFIG, DM_PREFIX, GroupConfig, Init, NODES, by_name, node as node_path, rewrite_device, rewrite_fstab, rewrite_fstab_with, rewrite_init_rc};
    use std::collections::BTreeMap;
    use std::ffi::CString;
    use std::fs::{self, File, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::FileExt;
    use std::os::unix::io::{AsRawFd, IntoRawFd};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    const SYS_BLOCK: &str = "/sys/class/block";
    const DEVICE_MAPPER: &str = "/dev/device-mapper";
    const PARTITION_WAIT: Duration = Duration::from_secs(20);
    const NEW_ROOT: &str = "/skyward/system-root";
    const REASON_MAX: usize = 600;

    fn c(path: &str) -> CString {
        CString::new(path).expect("no NUL in a path written here")
    }

    /// The lines this run has logged, kept so a failure can leave them
    /// where Recovery can read them after the restart.
    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
    const LOG_LIMIT: usize = 400;

    fn log(line: &str) {
        if let Ok(mut lines) = LOG.lock() {
            if lines.len() < LOG_LIMIT {
                lines.push(line.to_string());
            }
        }
        if let Ok(mut file) = OpenOptions::new().write(true).open("/dev/kmsg") {
            let _ = file.write_all(format!("<6>skyward-system-init: {line}\n").as_bytes());
        }
    }

    static RECORDING: AtomicBool = AtomicBool::new(false);

    /// Mount the cache partition at the first of `points` that can hold a
    /// mount point; returns the point and the folder inside it.
    fn mount_cache(points: &[&str]) -> Option<String> {
        let cache = node_path("cache");
        if !node_exists(&cache) {
            return None;
        }
        for point in points {
            if mkdir(point).is_err() {
                continue;
            }
            if mount(&cache, point, Some("ext4"), 0, None).is_ok() {
                let folder = format!("{point}/skyward");
                if mkdir(&folder).is_ok() {
                    return Some(folder);
                }
                unsafe { libc::umount(c(point).as_ptr()) };
            }
        }
        None
    }

    /// How many lines of LOG the file already holds. Once the kernel log
    /// recorder runs the file is only ever appended to, so lines written
    /// later go after the kernel's, not over them.
    static PERSISTED: AtomicUsize = AtomicUsize::new(0);

    /// Write the log so far to /cache/skyward/system-init.log on the cache
    /// partition, which Recovery mounts at /cache and the user can read.
    /// After a root switch the old paths are hidden, so /mnt serves too.
    fn persist_log() {
        let Some(folder) = mount_cache(&["/skyward/cache", "/mnt/skyward-cache"]) else { return };
        let lines: Vec<String> = LOG.lock().map(|lines| lines.clone()).unwrap_or_default();
        let recording = RECORDING.load(Ordering::SeqCst);
        let from = if recording { PERSISTED.load(Ordering::SeqCst).min(lines.len()) } else { 0 };
        let mut text = lines[from..].join("\n");
        if text.is_empty() {
            let point = folder.strip_suffix("/skyward").unwrap_or(&folder);
            unsafe { libc::umount(c(point).as_ptr()) };
            return;
        }
        text.push('\n');
        let file = format!("{folder}/system-init.log");
        let opened = if recording {
            OpenOptions::new().append(true).create(true).open(&file)
        } else {
            OpenOptions::new().write(true).create(true).truncate(true).open(&file)
        };
        if let Ok(mut out) = opened {
            let _ = out.write_all(text.as_bytes());
            let _ = out.sync_all();
            PERSISTED.store(lines.len(), Ordering::SeqCst);
        }
        let point = folder.strip_suffix("/skyward").unwrap_or(&folder);
        unsafe { libc::umount(c(point).as_ptr()) };
    }

    /// Keep a copy of the kernel log in the same file while the system's
    /// own init starts, from a child process that survives the root switch
    /// and the exec: a start that fails leaves what init said behind. The
    /// child writes whole batches and syncs once a batch, so it keeps up
    /// with the kernel and what it wrote outlives a panic and restart.
    fn start_kernel_log() {
        const POINT: &str = "/mnt/skyward-cache";
        let Some(folder) = mount_cache(&[POINT]) else { return };
        let file = format!("{folder}/system-init.log");
        let opened = OpenOptions::new().write(true).create(true).truncate(true).open(&file);
        unsafe { libc::umount2(c(POINT).as_ptr(), libc::MNT_DETACH) };
        let Ok(mut out) = opened else { return };
        let lines: Vec<String> = LOG.lock().map(|lines| lines.clone()).unwrap_or_default();
        let _ = out.write_all(lines.join("\n").as_bytes());
        let _ = out.write_all(b"\n--- kernel ---\n");
        let _ = out.sync_all();
        PERSISTED.store(lines.len(), Ordering::SeqCst);
        let fd = out.as_raw_fd();
        if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_APPEND) } < 0 {
            return;
        }
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            record_kernel_log(fd);
            unsafe { libc::_exit(0) };
        }
        RECORDING.store(pid > 0, Ordering::SeqCst);
    }

    /// The recorder child: copy what the kernel logs to `fd`, raw calls
    /// only, until the system has had time to start or the file can no
    /// longer be written.
    fn record_kernel_log(fd: libc::c_int) {
        let kfd = unsafe { libc::open(c("/dev/kmsg").as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK) };
        if kfd < 0 {
            return;
        }
        let mut batch = vec![0u8; 64 * 1024];
        let mut used = 0usize;
        let mut idle = 0u32;
        let mut beats = 0u32;
        let start = Instant::now();
        loop {
            if start.elapsed() > Duration::from_secs(120) {
                break;
            }
            if batch.len() - used < 1024 {
                if !write_batch(fd, &batch[..used]) {
                    return;
                }
                used = 0;
            }
            let n = unsafe { libc::read(kfd, batch[used..].as_mut_ptr() as *mut libc::c_void, batch.len() - used) };
            if n > 0 {
                used += n as usize;
                idle = 0;
                continue;
            }
            if used > 0 {
                if !write_batch(fd, &batch[..used]) {
                    return;
                }
                used = 0;
            }
            idle += 1;
            if idle % 100 == 0 && beats < 15 {
                // A sign of life now and then, so a recorder that was stopped
                // shows as clearly as one that kept going.
                beats += 1;
                let mark = b"\n# recorder alive\n";
                let _ = unsafe { libc::write(fd, mark.as_ptr() as *const libc::c_void, mark.len()) };
                let _ = unsafe { libc::fsync(fd) };
            }
            unsafe { libc::usleep(10_000) };
        }
    }

    fn write_batch(fd: libc::c_int, bytes: &[u8]) -> bool {
        let mut done = 0;
        while done < bytes.len() {
            let n = unsafe { libc::write(fd, bytes[done..].as_ptr() as *const libc::c_void, bytes.len() - done) };
            if n <= 0 {
                return false;
            }
            done += n as usize;
        }
        let _ = unsafe { libc::fsync(fd) };
        true
    }

    fn reason(why: &str) -> String {
        let line: String = why.chars().map(|c| if c == '\n' { ' ' } else { c }).collect();
        let mut end = line.len().min(REASON_MAX);
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line[..end].to_string()
    }

    fn errno() -> std::io::Error {
        std::io::Error::last_os_error()
    }

    fn set_init_started_at() -> Result<()> {
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) } != 0 {
            return Err(errno()).context("read boot time for Android init");
        }
        let nanos = (time.tv_sec as u128) * 1_000_000_000 + time.tv_nsec as u128;
        if unsafe { libc::setenv(c("INIT_STARTED_AT").as_ptr(), c(&nanos.to_string()).as_ptr(), 1) } != 0 {
            return Err(errno()).context("pass the first-stage start time to Android init");
        }
        Ok(())
    }

    fn mount(source: &str, target: &str, kind: Option<&str>, flags: libc::c_ulong, data: Option<&str>) -> Result<()> {
        let kind = kind.map(c);
        let data = data.map(c);
        let rc = unsafe {
            libc::mount(
                c(source).as_ptr(),
                c(target).as_ptr(),
                kind.as_ref().map_or(std::ptr::null(), |k| k.as_ptr()),
                flags,
                data.as_ref().map_or(std::ptr::null(), |d| d.as_ptr() as *const libc::c_void),
            )
        };
        if rc != 0 {
            return Err(errno()).with_context(|| format!("mount {source} on {target}"));
        }
        Ok(())
    }

    fn bind_mount(source: &str, target: &str) -> Result<()> {
        if unsafe { libc::mount(c(source).as_ptr(), c(target).as_ptr(), std::ptr::null(), libc::MS_BIND, std::ptr::null()) } != 0 {
            return Err(errno()).with_context(|| format!("bind {source} over {target}"));
        }
        Ok(())
    }

    fn move_mount(from: &str, to: &str) -> Result<()> {
        if unsafe { libc::mount(c(from).as_ptr(), c(to).as_ptr(), std::ptr::null(), libc::MS_MOVE, std::ptr::null()) } != 0 {
            return Err(errno()).with_context(|| format!("move the mount on {from} to {to}"));
        }
        Ok(())
    }

    fn mkdir(path: &str) -> Result<()> {
        fs::create_dir_all(path).with_context(|| format!("make {path}"))
    }

    fn node_exists(path: &str) -> bool {
        Path::new(path).symlink_metadata().is_ok()
    }

    /// Make a block or character node at `path`, replacing whatever is
    /// there but a directory.
    fn make_node(path: &str, kind: libc::mode_t, mode: libc::mode_t, dev: (u32, u32)) -> Result<()> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_dir() => bail!("{path} is a directory, not a device node"),
            Ok(_) => fs::remove_file(path).with_context(|| format!("remove {path}"))?,
            Err(_) => {}
        }
        if unsafe { libc::mknod(c(path).as_ptr(), kind | mode, libc::makedev(dev.0, dev.1)) } != 0 {
            return Err(errno()).with_context(|| format!("make {path}"));
        }
        Ok(())
    }

    fn set_stdout() -> Result<()> {
        let null = OpenOptions::new().read(true).write(true).open("/dev/null")?;
        let kmsg = OpenOptions::new().write(true).open("/dev/kmsg")?;
        for (source, target) in [(&null, 0), (&kmsg, 1), (&kmsg, 2)] {
            if unsafe { libc::dup2(source.as_raw_fd(), target) } < 0 {
                return Err(errno()).context("set the standard descriptors for init");
            }
        }
        for source in [null, kmsg] {
            if source.as_raw_fd() <= 2 {
                let _ = source.into_raw_fd();
            }
        }
        Ok(())
    }

    /// The kernel's filesystems and the nodes the rest needs, in a /dev of
    /// our own, as the first stage of the system's own init would set them up.
    fn basics() -> Result<()> {
        for dir in ["/proc", "/sys", "/dev", "/mnt", "/apex", "/debug_ramdisk", "/second_stage_resources", "/skyward"] {
            mkdir(dir)?;
        }
        mount("proc", "/proc", Some("proc"), 0, Some("hidepid=2"))?;
        mount("sysfs", "/sys", Some("sysfs"), 0, None)?;
        // devtmpfs is one filesystem behind every mount of it: when the
        // ROM's init mounts it over /dev again, the nodes made here stay.
        if let Err(error) = mount("devtmpfs", "/dev", Some("devtmpfs"), libc::MS_NOSUID, Some("mode=0755")) {
            log(&format!("devtmpfs on /dev failed ({error:#}); using tmpfs"));
            mount("tmpfs", "/dev", Some("tmpfs"), libc::MS_NOSUID, Some("mode=0755"))?;
        }
        for dir in ["/dev/pts", "/dev/socket", "/dev/dm-user", "/dev/block", NODES] {
            mkdir(dir)?;
        }
        mount("devpts", "/dev/pts", Some("devpts"), 0, None)?;
        make_node("/dev/kmsg", libc::S_IFCHR, 0o600, (1, 11))?;
        make_node("/dev/null", libc::S_IFCHR, 0o666, (1, 3))?;
        make_node("/dev/random", libc::S_IFCHR, 0o666, (1, 8))?;
        make_node("/dev/urandom", libc::S_IFCHR, 0o666, (1, 9))?;
        make_node("/dev/zero", libc::S_IFCHR, 0o666, (1, 5))?;
        make_node("/dev/full", libc::S_IFCHR, 0o666, (1, 7))?;
        make_node("/dev/tty", libc::S_IFCHR, 0o666, (5, 0))?;
        make_node("/dev/ptmx", libc::S_IFCHR, 0o666, (5, 2))?;
        make_node("/dev/console", libc::S_IFCHR, 0o600, (5, 1))?;
        mkdir("/sys/fs/selinux")?;
        mount("selinuxfs", "/sys/fs/selinux", Some("selinuxfs"), 0, None).context("mount selinuxfs")?;
        mount("tmpfs", "/mnt", Some("tmpfs"), libc::MS_NOEXEC | libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755,uid=0,gid=1000"))?;
        mkdir("/mnt/vendor")?;
        mkdir("/mnt/product")?;
        mount("tmpfs", "/apex", Some("tmpfs"), libc::MS_NOEXEC | libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755,uid=0,gid=0"))?;
        mount("tmpfs", "/debug_ramdisk", Some("tmpfs"), libc::MS_NOEXEC | libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755,uid=0,gid=0"))?;
        mount("tmpfs", "/second_stage_resources", Some("tmpfs"), libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755,uid=0,gid=0"))?;
        set_stdout()?;
        Ok(())
    }

    fn device_mapper() -> Result<()> {
        let text = fs::read_to_string("/sys/class/misc/device-mapper/dev").context("read the device-mapper's numbers")?;
        let (major, minor) = text.trim().split_once(':').context("the device-mapper's numbers")?;
        make_node(DEVICE_MAPPER, libc::S_IFCHR, 0o600, (major.parse()?, minor.parse()?))
    }

    struct Partition {
        name: String,
        dev: (u32, u32),
    }

    fn partitions() -> Result<Vec<Partition>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(SYS_BLOCK).context("read /sys/class/block")? {
            let entry = entry?;
            let path = entry.path();
            if !path.join("partition").is_file() {
                continue;
            }
            let Ok(text) = fs::read_to_string(path.join("uevent")) else { continue };
            let field = |key: &str| text.lines().find_map(|line| line.strip_prefix(key));
            let (Some(name), Some(major), Some(minor)) = (field("PARTNAME="), field("MAJOR="), field("MINOR=")) else { continue };
            let name = name.to_ascii_lowercase();
            if !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-') {
                continue;
            }
            let Ok(dev) = (|| -> Result<(u32, u32)> { Ok((major.parse()?, minor.parse()?)) })() else { continue };
            out.push(Partition { name, dev });
        }
        Ok(out)
    }

    /// Make a node for every real partition under the program's own folder,
    /// so the fstab entries of shared partitions reach them.
    fn real_nodes() -> Result<()> {
        for part in partitions()? {
            let path = node_path(&part.name);
            if !node_exists(&path) {
                make_node(&path, libc::S_IFBLK, 0o600, part.dev).with_context(|| format!("make a node for {}", part.name))?;
            }
        }
        Ok(())
    }

    fn wait_partition(name: &str) -> Result<(u32, u32)> {
        let start = Instant::now();
        loop {
            if let Some(part) = partitions()?.into_iter().find(|part| part.name == name) {
                return Ok(part.dev);
            }
            if start.elapsed() > PARTITION_WAIT {
                bail!("no partition {name} showed within {PARTITION_WAIT:?}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Lay each area of the group out as a block device, after checking
    /// that the place in the data partition still starts with the area's
    /// own header.
    fn map_areas(config: &GroupConfig) -> Result<()> {
        let raw_dev = wait_partition("userdata")?;
        let raw_node = node_path("userdata.raw");
        make_node(&raw_node, libc::S_IFBLK, 0o600, raw_dev)?;
        let raw = skyward_block::devnum(&raw_node)?;
        device_mapper_node()?;
        for (role, area) in &config.areas {
            let file = File::open(&raw_node).with_context(|| format!("open {raw_node}"))?;
            let mut header = vec![0u8; HEADER as usize];
            let first = area.extents.first().context("an area with no extents")?;
            file.read_exact_at(&mut header, first.0).with_context(|| format!("read the header of {role}"))?;
            area.check(&header).with_context(|| format!("area {role} is no longer where it was made"))?;
            let targets = area.targets(HEADER, area.size - HEADER, raw)?;
            let name = format!("{DM_PREFIX}{}-{role}", config.id);
            let dev = dm::activate(&name, &targets, false).with_context(|| format!("map {role}"))?;
            make_node(&node_path(role), libc::S_IFBLK, 0o600, dev)?;
            log(&format!("mapped {role}: {} bytes", area.size - HEADER));
        }
        Ok(())
    }

    fn device_mapper_node() -> Result<()> {
        if node_exists(DEVICE_MAPPER) {
            return Ok(());
        }
        device_mapper()
    }

    /// The logical partitions of a dynamic ROM, laid out over the group's
    /// system and vendor areas from the metadata the ROM wrote there.
    fn logical_partitions(config: &GroupConfig) -> Result<()> {
        let entries = skyward_block::fstab::entries(&config.fstab);
        if !entries.iter().any(|entry| entry.extras.iter().any(|flag| flag == "logical")) {
            return Ok(());
        }
        let super_name = skyward_block::boot_param("androidboot.super_partition")?
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| if config.areas.contains_key("super") { "super" } else { "system" }.to_string());
        let super_node = if config.areas.contains_key(&super_name) {
            node_path(&super_name)
        } else {
            bail!("the ROM keeps its logical partitions in {super_name}, which the group does not have");
        };
        let metadata = skyward_lp::read(Path::new(&super_node), 0)
            .with_context(|| format!("read the logical partition metadata from {super_node}"))?;
        if super_name == "system" {
            let capacities = skyward_lp::raphael::installed_backing_names(&metadata)?.iter()
                .map(|name| config.capacity(name).with_context(|| format!("the group lacks LP backing {name}")))
                .collect::<Result<Vec<_>>>()?;
            skyward_lp::raphael::validate_installed(&metadata, &capacities)?;
        }
        let mut backings = Vec::new();
        for device in &metadata.block_devices {
            let path = if device.partition_name == super_name {
                super_node.clone()
            } else if config.areas.contains_key(&device.partition_name) {
                node_path(&device.partition_name)
            } else {
                bail!("the ROM's logical partitions use {}, which the group does not have", device.partition_name);
            };
            backings.push(skyward_block::devnum(&path)?);
        }
        for partition in &metadata.partitions {
            let mut targets = Vec::new();
            for extent in &partition.extents {
                match *extent {
                    Extent::Linear { sectors, device, sector } => {
                        let backing = *backings.get(device).context("a logical extent names an unknown backing")?;
                        targets.push(dm::Target::Linear { sectors, device: backing, offset: sector });
                    }
                    Extent::Zero { sectors } => targets.push(dm::Target::Zero { sectors }),
                }
            }
            if targets.is_empty() {
                continue;
            }
            let read_only = partition.attributes & skyward_lp::ATTR_READONLY != 0;
            let dev = dm::activate(&partition.name, &targets, read_only).with_context(|| format!("map logical {}", partition.name))?;
            make_node(&node_path(&partition.name), libc::S_IFBLK, 0o600, dev)?;
            log(&format!("mapped logical {}: {} bytes", partition.name, partition.bytes()));
        }
        Ok(())
    }

    fn mount_entry(entry: &Entry, prefix: &str) -> Result<()> {
        let mount_point = format!("{prefix}{}", entry.mount_point);
        let device = if entry.extras.iter().any(|flag| flag == "logical") {
            let name = entry.device.trim_start_matches("/dev/block/by-name/");
            node_path(name)
        } else {
            rewrite_device(&entry.device)
        };
        ensure!(node_exists(&device), "{device} was not laid out for {}", entry.mount_point);
        mkdir(&mount_point)?;
        let (flags, data) = skyward_block::mount::split_options(&entry.options);
        mount(&device, &mount_point, Some(&entry.filesystem), flags as libc::c_ulong, (!data.is_empty()).then_some(data.as_str()))
            .with_context(|| format!("mount {} on {}", entry.mount_point, mount_point))
    }

    fn mount_entries<'a>(entries: impl IntoIterator<Item = &'a Entry>, prefix: &str) -> Result<()> {
        let mut pending = Vec::<(&str, Vec<&Entry>)>::new();
        for entry in entries {
            if let Some((_, alternatives)) = pending.iter_mut().find(|(point, _)| *point == entry.mount_point) {
                alternatives.push(entry);
            } else {
                pending.push((&entry.mount_point, vec![entry]));
            }
        }
        for (point, alternatives) in pending {
            let mut result = Ok(());
            for entry in alternatives {
                log(&format!("mounting {point} from {} as {}", entry.device, entry.filesystem));
                result = mount_entry(entry, prefix);
                match &result {
                    Ok(()) => break,
                    Err(error) => log(&format!("mount {point} as {} failed: {error:#}", entry.filesystem)),
                }
            }
            result?;
        }
        Ok(())
    }

    fn patch_fstab_files(prefix: &str) -> Result<()> {
        let mut count = 0;
        for base in ["/vendor/etc", "/system/etc", "/odm/etc"] {
            let directory = format!("{prefix}{base}");
            let Ok(entries) = fs::read_dir(&directory) else { continue };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with("fstab.") {
                    continue;
                }
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else { continue };
                if !meta.file_type().is_file() || meta.len() > 256 * 1024 {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&path) else { continue };
                let rewritten = rewrite_fstab(&text);
                let target = format!("/skyward/fstab-{count}");
                fs::write(&target, rewritten).with_context(|| format!("write {target}"))?;
                bind_mount(&target, path.to_str().context("a fstab path is not UTF-8")?)?;
                log(&format!("pointed {} at the group's devices", path.display()));
                count += 1;
            }
        }
        Ok(())
    }

    fn legacy_mount_paths(config: &GroupConfig, root: &str) -> Result<()> {
        let mut paths = BTreeMap::new();
        for role in config.areas.keys() {
            let (major, minor) = skyward_block::devnum(&node_path(role))?;
            let event = fs::read_to_string(format!("/sys/dev/block/{major}:{minor}/uevent"))?;
            let name = event.lines().find_map(|line| line.strip_prefix("DEVNAME="))
                .filter(|name| name.strip_prefix("dm-").is_some_and(|minor| !minor.is_empty() && minor.bytes().all(|byte| byte.is_ascii_digit())))
                .with_context(|| format!("no device-mapper node for {role}"))?;
            paths.insert(role.as_str(), format!("/dev/block/{name}"));
        }
        let device = |path: &str| paths.get(by_name(path)?).cloned();
        let mut index = 0;
        for directory in ["", "/vendor/etc", "/system/etc", "/odm/etc"] {
            let directory = PathBuf::from(format!("{root}{directory}"));
            patch_legacy_files(&directory, false, &device, &mut index)?;
            if directory != Path::new(root) {
                patch_legacy_files(&directory.join("init"), true, &device, &mut index)?;
            }
        }
        Ok(())
    }

    fn patch_legacy_files(
        directory: &Path,
        recursive: bool,
        device: &impl Fn(&str) -> Option<String>,
        index: &mut usize,
    ) -> Result<()> {
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).with_context(|| format!("read {}", directory.display())),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if recursive && kind.is_dir() {
                patch_legacy_files(&path, true, device, index)?;
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let fstab = name.starts_with("fstab.");
            if !kind.is_file() || !(fstab || name.ends_with(".rc")) {
                continue;
            }
            let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
            let rewritten = if fstab { rewrite_fstab_with(&text, device) } else { rewrite_init_rc(&text, device) };
            if rewritten != text {
                let source = format!("/skyward/legacy-mount-{index}");
                fs::write(&source, rewritten).with_context(|| format!("write {source}"))?;
                bind_mount(&source, path.to_str().context("a mount configuration path is not UTF-8")?)?;
                log(&format!("pointed {} at the group's devices", path.display()));
                *index += 1;
            }
        }
        Ok(())
    }

    fn unescape_mount(path: &str) -> String {
        let bytes = path.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut at = 0;
        while at < bytes.len() {
            if bytes[at] == b'\\' && at + 3 < bytes.len() && bytes[at + 1..at + 4].iter().all(u8::is_ascii_digit) {
                let value = (bytes[at + 1] - b'0') * 64 + (bytes[at + 2] - b'0') * 8 + (bytes[at + 3] - b'0');
                out.push(value);
                at += 4;
            } else {
                out.push(bytes[at]);
                at += 1;
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Go over to the filesystem mounted at `new_root`, taking every other
    /// mount along inside it, as the first stage of the system's own init
    /// goes over to the system partition.
    fn switch_root(new_root: &str) -> Result<()> {
        let mounts = fs::read_to_string("/proc/mounts").context("read /proc/mounts")?;
        let mut moved: Vec<String> = Vec::new();
        for line in mounts.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let Some(point) = fields.get(1) else { continue };
            let point = unescape_mount(point);
            if point == "/" || point == new_root || point.starts_with(&format!("{new_root}/")) {
                continue;
            }
            if moved.iter().any(|earlier| point == *earlier || point.starts_with(&format!("{earlier}/"))) {
                continue;
            }
            let target = format!("{new_root}{point}");
            if let Err(error) = mkdir(&target).and_then(|()| move_mount(&point, &target)) {
                if matches!(point.as_str(), "/second_stage_resources" | "/debug_ramdisk" | "/apex") && !node_exists(&target) {
                    log(&format!("optional mount {point} not moved: {error:#}"));
                    continue;
                }
                return Err(error).with_context(|| format!("keep {point} during the root switch"));
            }
            moved.push(point);
        }
        let root = c(new_root);
        if unsafe { libc::chdir(root.as_ptr()) } != 0 {
            return Err(errno()).with_context(|| format!("go into {new_root}"));
        }
        move_mount(new_root, "/")?;
        if unsafe { libc::chroot(c(".").as_ptr()) } != 0 {
            return Err(errno()).context("make the new root the root");
        }
        if unsafe { libc::chdir(c("/").as_ptr()) } != 0 {
            return Err(errno()).context("go to the new root");
        }
        Ok(())
    }

    fn exec_init(init: Init) -> Result<std::convert::Infallible> {
        let (program, argument) = init.command();
        log(&format!("starting {program}{}", argument.map_or("", |_| " selinux_setup")));
        persist_log();
        unsafe {
            libc::setenv(c("PATH").as_ptr(), c("/sbin:/system/sbin:/system/bin:/system/xbin:/vendor/bin:/vendor/xbin").as_ptr(), 1);
            libc::setenv(c("ANDROID_ROOT").as_ptr(), c("/system").as_ptr(), 1);
            libc::setenv(c("ANDROID_DATA").as_ptr(), c("/data").as_ptr(), 1);
        }
        let path = c(program);
        let argument = argument.map(c);
        let argv = [path.as_ptr(), argument.as_ref().map_or(std::ptr::null(), |arg| arg.as_ptr()), std::ptr::null()];
        unsafe { libc::execv(path.as_ptr(), argv.as_ptr()) };
        Err(errno()).with_context(|| format!("start {program}"))
    }

    /// Mount the group's system image read-only, trying the filesystem the
    /// layout names and then the ones a system image is made with.
    fn mount_system(device: &str, target: &str, filesystem: &str) -> Result<()> {
        let mut kinds: Vec<&str> = Vec::new();
        if !filesystem.is_empty() {
            kinds.push(filesystem);
        }
        for kind in ["ext4", "erofs", "f2fs"] {
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        let mut last = None;
        for kind in kinds {
            match mount(device, target, Some(kind), libc::MS_RDONLY, None) {
                Ok(()) => {
                    log(&format!("mounted system image as {kind}"));
                    return Ok(());
                }
                Err(error) => {
                    log(&format!("mount system as {kind} failed: {error:#}"));
                    last = Some(error);
                }
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("the group has no system filesystem")))
    }

    fn boot(config: &GroupConfig) -> Result<std::convert::Infallible> {
        let entries = skyward_block::fstab::entries(&config.fstab);
        if config.legacy_sar {
            // The system partition is the root itself; the ROM's own first
            // stage would already be running from it.
            let system = node_path("system");
            ensure!(node_exists(&system), "the group has no system device");
            mkdir(NEW_ROOT)?;
            mount_system(&system, NEW_ROOT, &config.system_filesystem).context("mount the system image as the root")?;
            mount_entries(entries.iter().filter(|entry| !matches!(entry.mount_point.as_str(), "/" | "/system" | "/data" | "/cache")
                && entry.extra("voldmanaged").is_none() && !entry.extras.iter().any(|flag| flag == "recoveryonly")), NEW_ROOT)?;
            let init = Init::select(
                Path::new(&format!("{NEW_ROOT}/system/bin/init")).is_file(),
                true,
                Path::new(&format!("{NEW_ROOT}/init")).is_file(),
            ).context("the group's system root holds neither /system/bin/init nor /init")?;
            match init {
                Init::Split => patch_fstab_files(NEW_ROOT)?,
                Init::Legacy => legacy_mount_paths(config, NEW_ROOT)?,
            }
            log("switching root to the group's system image");
            persist_log();
            start_kernel_log();
            switch_root(NEW_ROOT)?;
            log("root switched");
            persist_log();
            exec_init(init)
        } else {
            mount_entries(entries.iter().filter(|entry| entry.mount_point == "/metadata"), "")?;
            logical_partitions(config)?;
            mount_entries(entries.iter().filter(|entry| {
                entry.extras.iter().any(|flag| flag == "first_stage_mount")
                    && !matches!(entry.mount_point.as_str(), "/metadata" | "/data" | "/cache")
            }), "")?;
            patch_fstab_files("")?;
            ensure!(node_exists("/system/bin/init"), "the group's system holds no /system/bin/init");
            log("switching root to the group's system");
            persist_log();
            start_kernel_log();
            switch_root("/system")?;
            log("root switched");
            persist_log();
            exec_init(Init::Split)
        }
    }

    fn fail(why: &str) -> ! {
        let line = reason(why);
        log(&format!("stopped: {line}"));
        persist_log();
        let mut misc = PathBuf::from(node_path("misc"));
        if !node_exists(&misc.to_string_lossy()) {
            misc = Path::new(BY_NAME).join("misc");
        }
        if node_exists(&misc.to_string_lossy()) {
            let request = skyward_sys::bcb::Bcb { command: "boot-recovery".into(), args: vec![format!("--reason={line}")] };
            if let Err(error) = skyward_sys::bcb::write(&misc, &request) {
                log(&format!("could not leave the reason in misc: {error:#}"));
                persist_log();
            }
        } else {
            log("misc partition not found, so the recovery is not told why");
            persist_log();
        }
        unsafe { libc::sync() };
        let recovery = c("recovery");
        unsafe {
            libc::syscall(libc::SYS_reboot, libc::LINUX_REBOOT_MAGIC1, libc::LINUX_REBOOT_MAGIC2, libc::LINUX_REBOOT_CMD_RESTART2, recovery.as_ptr());
        }
        log("the restart did not finish, so the phone restarts at once");
        let _ = fs::write("/proc/sysrq-trigger", "b");
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }

    fn start() -> Result<std::convert::Infallible> {
        set_init_started_at()?;
        basics()?;
        let text = fs::read_to_string(format!("/{CONFIG}")).with_context(|| format!("read /{CONFIG}"))?;
        let config = GroupConfig::parse(&text)?;
        log(&format!("starting group {} ({})", config.id, if config.legacy_sar { "legacy SAR" } else { "ramdisk" }));
        log(&format!("first-stage fstab: {:?}", config.fstab));
        real_nodes()?;
        map_areas(&config)?;
        persist_log();
        boot(&config)
    }

    pub fn run() -> libc::c_int {
        std::panic::set_hook(Box::new(|info| {
            fail(&format!("panicked: {info}"));
        }));
        match start() {
            Ok(never) => match never {},
            Err(error) => {
                let why = format!("{error:#}");
                fail(&why)
            }
        }
    }
}
