use crate::raphael_gpt::{self, Gpt, Profile, TransactionState};
use crate::{raphael_layout, standalone};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use skyward_block::{devnum, mount, size_bytes};
use skyward_sys::{Power, bcb};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const ARGUMENT: &str = "--skyward-raphael-gpt-pending-v1";
const CACHE: &str = "/cache";
const JOURNAL: &str = ".skyward-raphael-gpt-v1";
const MAGIC: &[u8; 8] = b"SKYRGPT1";
const MAX_JOURNAL: u64 = 96 * 1024;

struct Disk {
    path: PathBuf,
    sector: u64,
    bytes: u64,
}

fn read_number(path: &Path) -> Result<u64> {
    Ok(fs::read_to_string(path)?.trim().parse()?)
}

fn sys_partition(path: &Path) -> Result<PathBuf> {
    let (major, minor) = devnum(path)?;
    let sys = fs::canonicalize(format!("/sys/dev/block/{major}:{minor}"))?;
    ensure!(sys.join("partition").is_file(), "{} is not a physical UFS partition", path.display());
    Ok(sys)
}

impl Disk {
    fn from_partition(name: &str) -> Result<Self> {
        let sys = sys_partition(&standalone::device(name)?)?;
        let parent = sys.parent().context("UFS partition has no parent disk")?;
        let path = Path::new("/dev/block").join(parent.file_name().context("UFS disk has no name")?);
        let (major, minor) = devnum(&path)?;
        ensure!(fs::canonicalize(format!("/sys/dev/block/{major}:{minor}"))? == parent
            && !parent.join("partition").exists(), "UFS parent mismatch for {name}");
        let sector = read_number(&parent.join("queue/logical_block_size"))?;
        let bytes = size_bytes(&path)?;
        Ok(Self { path, sector, bytes })
    }

    fn open(&self, write: bool) -> Result<File> {
        OpenOptions::new().read(true).write(write).custom_flags(libc::O_NOFOLLOW).open(&self.path)
            .with_context(|| format!("open UFS disk {}", self.path.display()))
    }

    fn verify(&self, gpt: &Gpt, name: &str) -> Result<()> {
        let part = standalone::device(name)?;
        let sys = sys_partition(&part)?;
        let start = read_number(&sys.join("start"))?.checked_mul(512).context("partition start overflow")?;
        let end = start.checked_add(size_bytes(&part)?).context("partition end overflow")?;
        ensure!(sys.parent().and_then(Path::file_name) == self.path.file_name() && (start, end) == gpt.range(name)?,
            "kernel and GPT do not agree on {name}");
        Ok(())
    }
}

fn disks() -> Result<[Disk; 2]> {
    let data = Disk::from_partition("cust")?;
    let os = Disk::from_partition("vendor")?;
    ensure!(data.path != os.path, "Raphael data and original system must be on different UFS LUNs");
    Ok([data, os])
}

fn tables(disks: &[Disk; 2]) -> Result<[Gpt; 2]> {
    let read = |disk: &Disk| Gpt::read(&disk.open(false)?, disk.sector, disk.bytes);
    Ok([read(&disks[0])?, read(&disks[1])?])
}

fn verify_kernel(disks: &[Disk; 2], tables: &[Gpt; 2], profile: Profile) -> Result<()> {
    for (name, index) in [("cust", 0), ("userdata", 0), ("vendor", 1), ("system", usize::from(!profile.system)), ("cache", 0)] {
        disks[index].verify(&tables[index], name)?;
    }
    Ok(())
}

fn wait_for_kernel(disks: &[Disk; 2], tables: &[Gpt; 2], profile: Profile) -> Result<()> {
    for _ in 0..25 {
        if verify_kernel(disks, tables, profile).is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    verify_kernel(disks, tables, profile)
}

pub(crate) fn choices() -> Result<(Profile, [bool; 4])> {
    let disks = disks()?;
    let tables = tables(&disks)?;
    let profile = raphael_gpt::inspect(&tables[0], &tables[1])?;
    verify_kernel(&disks, &tables, profile)?;
    let available = std::array::from_fn(|mask| {
        let changes = [(mask & 1 != 0).then_some(profile.system), (mask & 2 != 0).then_some(profile.cust)];
        profile.resize(changes).and_then(|target| raphael_gpt::plan(&tables[0], &tables[1], target)).is_ok()
    });
    Ok((profile, available))
}

fn with_cache<T>(action: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    let device = standalone::device("cache")?;
    let directory = Path::new(CACHE);
    fs::create_dir_all(directory)?;
    ensure!(fs::canonicalize(directory)? == directory, "cache mountpoint is not direct");
    let mounted = mount::visible(directory)?;
    if let Some(visible) = mounted {
        ensure!(!visible.read_only && visible.device == devnum(&device)? && visible.root == Path::new("/")
            && visible.filesystem == "ext4", "GPT journal requires the original writable cache partition");
        return action(directory);
    }
    ensure!(mount::points_of(devnum(&device)?)?.is_empty(), "cache is in use at another mountpoint");
    mount::mount(&device, directory, "ext4", &["nodev".into(), "nosuid".into(), "noexec".into()])?;
    let result = action(directory);
    let unmount = mount::umount(directory);
    match result {
        Ok(value) => { unmount?; Ok(value) }
        Err(error) => Err(error),
    }
}

struct Journal {
    original: [Gpt; 2],
    target: Profile,
    dynamic: bool,
    reset_cust: bool,
}

impl Journal {
    fn save(&self) -> Result<()> {
        let mut bytes = Vec::from(MAGIC.as_slice());
        bytes.extend([u8::from(self.target.system), u8::from(self.target.cust), u8::from(self.dynamic) | (u8::from(self.reset_cust) << 1)]);
        for table in &self.original {
            for backup in [false, true] {
                let image = table.copy_bytes(backup);
                bytes.extend((image.len() as u32).to_le_bytes());
                bytes.extend(image);
            }
        }
        bytes.extend(Sha256::digest(&bytes));
        with_cache(|directory| {
            let mut temporary = tempfile::Builder::new().prefix(".skyward-gpt-").tempfile_in(directory)?;
            temporary.write_all(&bytes)?;
            temporary.as_file().sync_all()?;
            temporary.persist(directory.join(JOURNAL))?;
            File::open(directory)?.sync_all()?;
            Ok(())
        })
    }

    fn load(disks: &[Disk; 2]) -> Result<Self> {
        let bytes = with_cache(|directory| {
            let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(directory.join(JOURNAL))?;
            ensure!(file.metadata()?.is_file(), "GPT journal is not a regular file");
            let mut bytes = Vec::new();
            file.take(MAX_JOURNAL + 1).read_to_end(&mut bytes)?;
            Ok(bytes)
        })?;
        ensure!(bytes.len() >= 43 && bytes.len() as u64 <= MAX_JOURNAL && &bytes[..8] == MAGIC
            && bytes[8..10].iter().all(|&byte| byte <= 1) && bytes[10] <= 3, "invalid Raphael GPT journal");
        let (contents, hash) = bytes.split_at(bytes.len() - 32);
        ensure!(&Sha256::digest(contents)[..] == hash, "damaged Raphael GPT journal");
        let mut tail = &contents[11..];
        let mut take = |disk: &Disk| -> Result<Gpt> {
            let mut length = [0; 4];
            tail.read_exact(&mut length)?;
            let length = u32::from_le_bytes(length) as usize;
            ensure!(length <= tail.len(), "truncated GPT journal table");
            let (primary, remaining) = tail.split_at(length);
            let table = Gpt::from_backup(primary, disk.sector, disk.bytes)?;
            tail = remaining;
            let mut length = [0; 4];
            tail.read_exact(&mut length)?;
            let length = u32::from_le_bytes(length) as usize;
            ensure!(length <= tail.len() && table.copy_bytes(true) == tail[..length], "saved backup GPT does not match primary GPT");
            tail = &tail[length..];
            Ok(table)
        };
        let original = [take(&disks[0])?, take(&disks[1])?];
        ensure!(tail.is_empty(), "unexpected trailing GPT journal data");
        let target = Profile { system: bytes[8] != 0, cust: bytes[9] != 0 };
        let dynamic = bytes[10] & 1 != 0;
        let reset_cust = bytes[10] & 2 != 0;
        let previous = raphael_gpt::inspect(&original[0], &original[1])?;
        ensure!(previous != target, "unexpected unchanged Raphael journal target");
        Ok(Self { original, target, dynamic, reset_cust })
    }
}

pub(crate) fn pending(message: &bcb::Bcb) -> bool {
    message.command == "boot-recovery" && message.args.iter().any(|arg| arg == ARGUMENT)
}

pub(crate) fn start(current: &skyward_config::DeviceConfig, dynamic: bool, changes: [Option<bool>; 2], mut stage: impl FnMut(usize)) -> Result<()> {
    stage(0);
    ensure!(current.raphael_dual_layout, "Raphael dual-layout Recovery is required");
    let disks = disks()?;
    let original = tables(&disks)?;
    let previous = raphael_gpt::inspect(&original[0], &original[1])?;
    verify_kernel(&disks, &original, previous)?;
    let target = previous.resize(changes)?;
    let next = raphael_gpt::plan(&original[0], &original[1], target)?;
    raphael_layout::target_header(dynamic, target.backings(&next)?)?;
    skyward_block::tools::find(if dynamic { "make_f2fs" } else { "mke2fs" })?;
    if standalone::present("metadata")? { skyward_block::tools::find("mke2fs")?; }
    let reset_cust = raphael_layout::release(current)?;
    let claims = ["cust", "userdata", "system", "vendor"].map(|name| {
        raphael_layout::claim(&standalone::device(name)?)
    });
    let [cust, data, system, vendor] = claims;
    let _claims = [cust?, data?, system?, vendor?];
    let confirmed = tables(&disks)?;
    ensure!(confirmed.iter().zip(&original).all(|(current, expected)| current.same(expected)), "Raphael GPT changed during preparation");
    let journal = Journal { original, target, dynamic, reset_cust };
    let misc = bcb::misc();
    ensure!(!pending(&bcb::read(&misc)?), "another Raphael GPT operation is pending");
    journal.save()?;
    let request = bcb::Bcb { command: "boot-recovery".into(), args: vec![ARGUMENT.into()] };
    bcb::write(&misc, &request)?;
    ensure!(bcb::read(&misc)? == request, "pending GPT operation could not be verified in misc");
    stage(3);
    for index in target.write_order() {
        if !next[index].same(&journal.original[index]) {
            next[index].write(&disks[index].open(true)?).context("commit GPT; restart Recovery to resume or restore the saved tables")?;
        }
    }
    stage(4);
    Ok(())
}

pub(crate) fn resume() -> Result<bool> {
    let disks = disks()?;
    let journal = Journal::load(&disks)?;
    let previous = raphael_gpt::inspect(&journal.original[0], &journal.original[1])?;
    let next = raphael_gpt::plan(&journal.original[0], &journal.original[1], journal.target)?;
    let files = [disks[0].open(false)?, disks[1].open(false)?];
    let state = raphael_gpt::transaction_state([&files[0], &files[1]], &journal.original, &next)?;
    if state == TransactionState::Target {
        wait_for_kernel(&disks, &next, journal.target)?;
        skyward_sys::kmsg("Raphael GPT: verified new kernel boundaries; initializing target partitions")?;
        raphael_layout::initialize(journal.dynamic, journal.reset_cust || previous.cust != journal.target.cust, |_| {})?;
        skyward_sys::kmsg("Raphael GPT: finished initialization; keeping the prior GPT copies in cache")?;
        return Ok(false);
    }
    if state == TransactionState::Original {
        wait_for_kernel(&disks, &journal.original, previous)?;
        skyward_sys::kmsg("Raphael GPT: operation not committed; original layout verified")?;
        return Ok(false);
    }
    for index in previous.write_order() {
        journal.original[index].write(&disks[index].open(true)?)?;
    }
    skyward_sys::kmsg("Raphael GPT: interrupted commit; restored original GPT, restarting Recovery")?;
    skyward_sys::power(Power::Recovery)?;
    Ok(true)
}
