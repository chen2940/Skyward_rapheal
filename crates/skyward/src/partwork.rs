//! Work on whole partitions on a thread of its own, one after another:
//! erasing the partitions a wipe package lists and undoing shared blocks,
//! which the system asks for before the recovery starts, and repairing or
//! making afresh the filesystem of one partition, which the filesystem
//! page asks for.

use anyhow::{Context, Result};
#[cfg(test)]
use skyward_block::erase;
use skyward_block::fsck::{self, Fixed};
use skyward_block::fstab::{self, Entry};
use skyward_block::{mount, probe};
use std::io::Write;
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};


pub enum Task {
    /// Repair a filesystem, or make it afresh when a format is specified.
    Filesystem { part: Part, format: Option<String>, raphael: bool, wifi: Option<crate::wlan::Interlock> },
    SwitchLayout { current: Box<skyward_config::DeviceConfig>, change: LayoutChange, wifi: Option<crate::wlan::Interlock> },
    BootSwitch { current: Box<skyward_config::DeviceConfig>, root: PathBuf, target: skyward_ui::app::BootProfile, allow_write: bool },
    BootProfile { root: PathBuf, command: crate::recovery_cli::BootProfileCommand },
    MultiAndroidPreflight { input: PathBuf, package: skyward_ui::app::MultiAndroidPackage, data_gib: u64, backing: [Option<u64>; 2] },
    InstallMultiAndroid {
        cfg: Box<skyward_config::DeviceConfig>, input: PathBuf, from_data: bool, data_gib: u64,
        options: skyward_ui::app::MultiAndroidOptions,
    },
    ManageMultiAndroid { cfg: Box<skyward_config::DeviceConfig>, id: [u8; 16], delete: bool },
    UpdateMultiAndroid { cfg: Box<skyward_config::DeviceConfig>, id: [u8; 16], input: PathBuf, options: skyward_ui::app::MultiAndroidOptions },
    /// Write (true) or drop (false) the firmware a ZIP installer changed.
    MultiAndroidFirmware { apply: bool },
}

pub enum LayoutChange {
    Switch(bool),
    Resize { dynamic: bool, expected: [u64; 3], target: [u64; 3] },
    RestoreStock { bytes: u64, capacity: u16 },
}

/// A partition the filesystem page works on.
pub enum Part {
    /// The data partition, reached through its decryption under the key
    /// the phone keeps for it.
    Data,
    /// A partition of the phone's table, by its entry.
    Entry(Entry),
    RaphaelFormat { name: String, dynamic: bool },
}

/// How one partition ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Fixed(Fixed),
    Made,
    Failed(String),
}

/// Why the work stopped before going through the partitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    Failed(String),
}

pub enum Event {
    /// The partitions the work goes through, in order.
    Listed(Vec<String>),
    /// The partition at this index is under way.
    At(usize),
    /// The partition at this index ended this way, the program working on
    /// it having said what follows.
    Ended(usize, Item, String),
    LayoutStage(usize),
    LayoutBlocked,
    GptAlreadyStock,
    BootSwitchBlocked,
    BootProfile(Result<String, String>),
    MultiAndroidStage(skyward_ui::app::MultiAndroidProgress),
    MultiAndroidOutput(String),
    MultiAndroidFirmware(Vec<skyward_ui::app::MultiAndroidFirmware>),
    MultiAndroidFirmwareDone(Result<bool, String>),
    MultiAndroidDone { outcome: Result<(), String>, gpt: bool },
    MultiAndroidPreflight {
        package: skyward_ui::app::MultiAndroidPackage,
        data_gib: u64,
        backing: [Option<u64>; 2],
        outcome: Result<skyward_ui::app::MultiAndroidCapacity, String>,
    },
    /// Every partition has ended, or the work stopped before them.
    Done(Result<(), Stop>),
}

pub struct Worker {
    /// The screen lets it go once the work has ended.
    worker: skyward_sys::worker::Worker<Event>,
}

impl Worker {
    pub fn start(task: Task) -> Result<Worker> {
        let worker = skyward_sys::worker::Worker::start("partitions", move |teller| {
            let mut tell = |event: Event| {
                teller.tell(event);
            };
            let done = match task {
                Task::Filesystem { part, format, raphael, wifi } => {
                    match crate::wlan::pause_for(wifi.as_ref(), "filesystem") {
                        Ok(_guard) => match format {
                            Some(filesystem) => remake(part, &filesystem, raphael, &mut tell),
                            None => repair(part, raphael, &mut tell),
                        },
                        Err(error) => Err(Stop::Failed(said(&error))),
                    }
                }
                Task::BootSwitch { current, root, target, allow_write } => {
                    crate::raphael_boot::switch(&current, &root, &target, allow_write, |stage| tell(Event::LayoutStage(stage)))
                        .map_err(|(error, recovery_only)| {
                            if recovery_only { tell(Event::BootSwitchBlocked); }
                            Stop::Failed(said(&error))
                        })
                }
                Task::BootProfile { root, command } => {
                    let result = crate::raphael_boot::profile_command(&root, command).map_err(|error| said(&error));
                    tell(Event::BootProfile(result));
                    return;
                }
                Task::MultiAndroidPreflight { input, package, data_gib, backing } => {
                    let outcome = crate::raphael_resize::multi_android_preflight(&input, data_gib, backing).map_err(|error| {
                        let error = said(&error);
                        let _ = skyward_sys::kmsg(&format!("multi-Android preflight for {} ({data_gib} GiB):\n{error}", input.display()));
                        error
                    });
                    tell(Event::MultiAndroidPreflight { package, data_gib, backing, outcome });
                    return;
                }
                Task::InstallMultiAndroid { cfg, input, from_data, data_gib, options } => {
                    multi_android_install(&mut tell, false, |report| {
                        crate::raphael_resize::multi_system::install(&cfg, &input, from_data, data_gib, options, report)
                    });
                    return;
                }
                Task::ManageMultiAndroid { cfg, id, delete } => {
                    let outcome = crate::raphael_resize::multi_system::manage(&cfg, id, delete, |stage| tell(Event::MultiAndroidStage(stage)));
                    let gpt = outcome.is_err();
                    tell(Event::MultiAndroidDone { outcome: outcome.map_err(|error| said(&error)), gpt });
                    return;
                }
                Task::UpdateMultiAndroid { cfg, id, input, options } => {
                    multi_android_install(&mut tell, false, |report| {
                        crate::raphael_resize::multi_system::update(&cfg, id, &input, options, report)
                    });
                    return;
                }
                Task::MultiAndroidFirmware { apply } => {
                    let mut log = std::fs::OpenOptions::new().append(true).create(true).open(skyward_install::SCRIPT_LOG).ok();
                    let outcome = if apply {
                        crate::raphael_resize::firmware::apply(&mut |line| {
                            if let Some(log) = &mut log { let _ = writeln!(log, "{line}"); }
                            tell(Event::MultiAndroidOutput(line));
                        }).map(|()| true)
                    } else {
                        crate::raphael_resize::firmware::discard().map(|()| false)
                    };
                    tell(Event::MultiAndroidFirmwareDone(outcome.map_err(|error| said(&error))));
                    return;
                }
                Task::SwitchLayout { current, change, wifi } => {
                    let guard = match crate::wlan::pause_for(wifi.as_ref(), "layout-switch") {
                        Ok(guard) => guard,
                        Err(error) => {
                            tell(Event::LayoutBlocked);
                            tell(Event::Done(Err(Stop::Failed(said(&error)))));
                            return;
                        }
                    };
                    let mut writing = false;
                    let stage = |index| {
                        // Layout and resize report a nonzero stage before
                        // committing anything that must survive a restart.
                        writing |= index != 0;
                        tell(Event::LayoutStage(index));
                    };
                    let result = match change {
                        LayoutChange::Resize { dynamic, expected, target } => crate::raphael_resize::start(&current, dynamic, expected, target, stage),
                        LayoutChange::Switch(dynamic) => crate::raphael_layout::switch(&current, dynamic, stage),
                        LayoutChange::RestoreStock { bytes, capacity } => {
                            match crate::raphael_resize::restore_stock(&current, bytes, capacity, stage) {
                                Ok(false) => {
                                    drop(guard);
                                    tell(Event::GptAlreadyStock);
                                    return;
                                }
                                result => result.map(|_| ()),
                            }
                        }
                    };
                    if writing {
                        if let Some(guard) = guard { guard.until_restart(); }
                    } else if result.is_err() {
                        if let Err(error) = crate::prepare_unslotted(&current, false) {
                            let _ = skyward_sys::kmsg(&format!("restore Raphael ROM mounts after a blocked layout switch: {error:#}"));
                        }
                        tell(Event::LayoutBlocked);
                    }
                    result.map_err(|error| Stop::Failed(said(&error)))
                }
            };
            tell(Event::Done(done));
        })?;
        Ok(Worker { worker })
    }

    /// Readable while events wait.
    pub fn fd(&self) -> RawFd {
        self.worker.fd()
    }

    /// The events since the last call.
    pub fn events(&self) -> Vec<Event> {
        self.worker.events()
    }
}

fn multi_android_install(
    tell: &mut impl FnMut(Event), gpt: bool,
    run: impl FnOnce(&mut dyn FnMut(crate::raphael_resize::multi_system::InstallEvent)) -> Result<()>,
) {
    use crate::raphael_resize::multi_system::InstallEvent;
    let mut log = std::fs::File::create(skyward_install::SCRIPT_LOG).ok();
    let mut report = |event| {
        let output = match event {
            InstallEvent::Progress(stage) => {
                tell(Event::MultiAndroidStage(stage));
                stage.output()
            }
            InstallEvent::Output(output) => Some(output),
            InstallEvent::Firmware(parts) => {
                tell(Event::MultiAndroidFirmware(parts));
                None
            }
        };
        if let Some(output) = output {
            for line in output.lines().map(str::trim).filter(|line| !line.is_empty()) {
                if let Some(log) = &mut log {
                    let _ = writeln!(log, "{line}");
                }
                tell(Event::MultiAndroidOutput(line.to_owned()));
            }
        }
    };
    let outcome = run(&mut report).map_err(|error| {
        let output = said(&error);
        report(InstallEvent::Output(output.clone()));
        // Firmware is only offered for an install that went through.
        if let Err(cleanup) = crate::raphael_resize::firmware::discard() {
            report(InstallEvent::Output(format!("discard captured firmware: {cleanup:#}")));
        }
        output
    });
    // A switch that did not finish leaves a boot request behind; only then
    // does Recovery need to restart.
    let gpt = gpt || outcome.is_err();
    tell(Event::MultiAndroidDone { outcome, gpt });
}

/// Why something failed, as the page shows it.
fn said(e: &anyhow::Error) -> String {
    format!("{e:#}")
}







/// Check the whole of the filesystem a partition holds, found as it is
/// reached, and fix what is wrong, telling what the program said. The data
/// partition is closed first and reached through a mapping of its own,
/// which goes again once the work is done; another partition is unmounted
/// for it and mounted again read-only after.
fn repair(part: Part, raphael: bool, tell: &mut dyn FnMut(Event)) -> Result<(), Stop> {
    tell(Event::Listed(vec![name(&part)]));
    tell(Event::At(0));
    let done = reach(&part, raphael, |device| {
        let filesystem = probe::filesystem(device)?.context("the partition holds no filesystem blkid knows")?;
        let (fixed, ran) = fsck::repair(device, &filesystem)?;
        Ok((Item::Fixed(fixed), ran.said))
    });
    let (item, words) = done.unwrap_or_else(|e| (Item::Failed(said(&e)), String::new()));
    tell(Event::Ended(0, item, words));
    Ok(())
}

/// Make the partition afresh as `filesystem`, with nothing mounted from it.
fn remake(part: Part, filesystem: &str, raphael: bool, tell: &mut dyn FnMut(Event)) -> Result<(), Stop> {
    tell(Event::Listed(vec![name(&part)]));
    tell(Event::At(0));
    let made = match &part {
        Part::Entry(entry) => crate::wipe::prepare_auxiliary(entry, raphael).and_then(|()| {
            if entry.mount_point == "/cache" { crate::wipe::remake_cache(entry, filesystem) }
            else { crate::wipe::remake(entry, filesystem) }
        }),
        Part::RaphaelFormat { name, dynamic } => crate::raphael_parts::format(*dynamic, name, filesystem),
        Part::Data => Err(anyhow::anyhow!("the data partition is made afresh as another filesystem by a factory reset")),
    };
    let item = match made {
        Ok(()) => Item::Made,
        Err(e) => Item::Failed(said(&e)),
    };
    tell(Event::Ended(0, item, String::new()));
    Ok(())
}

/// The partition's name, as the pages list it.
fn name(part: &Part) -> String {
    match part {
        Part::Data => "data".into(),
        Part::Entry(entry) => entry.mount_point.trim_start_matches('/').to_string(),
        Part::RaphaelFormat { name, .. } => name.clone(),
    }
}

/// Do `work` with the device the partition's filesystem is reached through,
/// nothing mounted from it.
fn reach<T>(part: &Part, raphael: bool, work: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    match part {
        Part::RaphaelFormat { name, dynamic: true } if crate::raphael_parts::extra_filesystem(name) =>
            crate::retrofit::with_logical(name, true, work),
        Part::RaphaelFormat { name, dynamic: false } if crate::raphael_parts::extra_filesystem(name) =>
            crate::raphael_parts::with_unmounted_physical(false, name, work),
        Part::RaphaelFormat { .. } => anyhow::bail!("only formatting is available for this partition"),
        Part::Data => {
            crate::wipe::release_data_for_work(raphael)?;
            let reached = crate::decrypt::reach_unmounted(raphael).map_err(anyhow::Error::msg)?;
            let done = work(&reached.device);
            match (done, reached.close()) {
                (result, Ok(())) => result,
                (Ok(_), Err(error)) => Err(error).context("release the Data mapping after repair"),
                (Err(error), Err(cleanup)) => Err(error.context(format!("releasing the Data mapping also failed: {cleanup:#}"))),
            }
        }
        Part::Entry(entry) => {
            let at = Path::new(&entry.mount_point);
            let mounted = mount::is_mount_point(at)?;
            crate::wipe::prepare_auxiliary(entry, raphael)?;
            if mounted && !raphael {
                mount::umount(at)?;
            }
            let device = PathBuf::from(fstab::device(entry)?);
            let done = work(&device);
            if mounted {
                mount::mount_ro(&device, at)?;
            }
            done
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_the_phone_a_partition_of_the_table_is_repaired_and_mounted_again_read_only() {
        let root = std::env::temp_dir().join(format!("skyward-partwork-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let at = root.join("mnt");
        std::fs::create_dir_all(&at).unwrap();
        let image = root.join("part.img");
        std::fs::File::create(&image).unwrap().set_len(128 << 20).unwrap();
        let out = std::process::Command::new("/system/bin/losetup").args(["-f", "--show"]).arg(&image).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let device = String::from_utf8(out.stdout).unwrap().trim().to_string();
        // Held open throughout, so nothing lets the device go before the
        // test does.
        let held = std::fs::File::open(&device).unwrap();
        erase::make(Path::new(&device), "f2fs", &[], false).unwrap();
        mount::mount_ro(Path::new(&device), &at).unwrap();
        let mount_point = at.to_string_lossy().into_owned();
        let entry = Entry {
            device: device.clone(),
            mount_point: mount_point.clone(),
            filesystem: "f2fs".into(),
            options: Vec::new(),
            extras: Vec::new(),
        };

        let mut told = Vec::new();
        assert_eq!(repair(Part::Entry(entry), false, &mut |event| told.push(event)), Ok(()));

        let [Event::Listed(names), Event::At(0), Event::Ended(0, item, said)] = &told[..] else {
            panic!("told {} events", told.len())
        };
        assert_eq!(names, &[mount_point.trim_start_matches('/').to_string()]);
        assert_eq!(item, &Item::Fixed(Fixed::Clean), "{said}");
        assert!(mount::is_mount_point(&at).unwrap(), "mounted again");
        let written = std::fs::write(at.join("note"), b"x").unwrap_err();
        assert_eq!(written.raw_os_error(), Some(libc::EROFS), "read-only");
        mount::umount(&at).unwrap();
        drop(held);
        let detached = std::process::Command::new("/system/bin/losetup").args(["-d", &device]).status().unwrap();
        assert!(detached.success(), "let {device} go");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
