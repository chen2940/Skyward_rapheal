//! The installer: a thread that installs one package, telling the screen
//! how it goes, or serves `adb rescue` command after command. A package
//! from the computer comes over USB, taken over for sideload or rescue and
//! handed back to adb after; a file on the phone is read where it is, and
//! a package the system left on a partition through the map of its blocks.

use crate::adb::{self, Connection, Offer, Service};
use crate::asked::Asked;
use crate::blockmap::BlockMap;
use crate::ffs::{Endpoints, Shared, Usb};
use crate::fuse::{self, Fault, LocalFile, Mount};
use crate::image::{self, Image, ImageKind, Layout, Place, RaphaelImageRoute, Target};
#[cfg(feature = "ab")]
use crate::keep::Kept;
#[cfg(feature = "ab")]
use crate::ota::{self, Log, Status};
use crate::package::{self, Package, RetrofitScript};
#[cfg(feature = "ab")]
use crate::package::{Build, Phone, Update};
use crate::script::{self, Bar, Request};
use crate::script_stage::{ExecutableStage, InstallScratch};
use crate::signature::{self, Verdict};
use crate::{Command, Event, Failure, Options, Outcome, RaphaelSystem, Refusal, Stage, SCRIPT_LOG};
#[cfg(feature = "ab")]
use crate::{Reflash, ENGINE_LOG};
use anyhow::{anyhow, bail, ensure, Context as _, Result};
use skyward_sys::worker::{Teller, Worker};
use skyward_sys::{kmsg, prop};
use skyward_vab::Slot;
#[cfg(feature = "ab")]
use skyward_vab::{SlotMaps, SnapshotState};
#[cfg(feature = "ab")]
use std::collections::HashSet;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// What runs right before update_engine or an install script starts
/// writing. Either may write over the installed system's partitions, so
/// whatever still runs from them has to move off first.
pub type Detach = Box<dyn Fn() -> Result<()> + Send>;

#[cfg(feature = "ab")]
const METADATA: &str = "/metadata";
#[cfg(feature = "ab")]
const DATA: &str = "/data";

/// Where a zip's install script is put to run, as Android's recovery puts
/// it, and the version of the interface the script is told it runs under.
const BINARY: &str = "/tmp/update-binary";
const API_VERSION: &str = "3";
const RETRY: &str = "retry";

/// Scripts written for other recoveries start with the shell they find
/// here, and look for programs where those recoveries keep them.
const SBIN_SHELL: &str = "/sbin/sh";
const SHELL: &str = "/system/bin/sh";
const SCRIPT_PATH: &str = "/sbin:/system/bin:/system/xbin";

/// How long what an install script leaves running may keep its output open
/// once the script has ended, before it is ended too; and after that, how
/// long its output is waited on before it is let go.
const LINGER: Duration = Duration::from_secs(1);

/// The most often progress is told.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

pub struct Installer {
    _write_guard: Arc<Mutex<Option<Box<dyn Send>>>>,
    commands: Sender<Command>,
    shared: Arc<Shared>,
    /// The screen lets it go once it has finished.
    worker: Worker<Event>,
}

impl Installer {
    /// Take USB over and wait for `adb sideload`, from a thread of its own.
    /// `detach` runs before an update package or an install script writes;
    /// `options` say what else the install does.
    pub fn start(detach: Detach, options: Options) -> Result<Installer> {
        Installer::spawn(Origin::Computer, detach, options, run)
    }

    /// Install the file at `path`, from a thread of its own; `detach` and
    /// `options` as for [`Installer::start`].
    pub fn open(path: PathBuf, detach: Detach, options: Options) -> Result<Installer> {
        Installer::spawn(Origin::File, detach, options, move |ctx| run_file(ctx, &path))
    }

    /// Install the package the system asked for, from a thread of its own,
    /// with no one at the screen to agree to it: an update package or a zip
    /// with an install script, as Android's own recovery installs one.
    /// `retry` when the install started before and a restart cut it off;
    /// `detach` and `options` as for [`Installer::start`].
    pub fn asked(package: Asked, retry: bool, detach: Detach, options: Options) -> Result<Installer> {
        Installer::spawn(Origin::Asked { retry }, detach, options, move |ctx| match &package {
            Asked::File(path) => run_file(ctx, path),
            Asked::Mapped(map) => run_mapped(ctx, map),
        })
    }

    /// Take USB over and wait for `adb rescue`, from a thread of its own:
    /// packages it sends are installed as for [`Installer::start`], what
    /// the phone is is answered, and erasing all user data is asked of the
    /// screen with [`Event::Wipe`]. The computer stays on for command after
    /// command, until it asks the phone to leave or the screen cancels.
    pub fn rescue(detach: Detach, options: Options) -> Result<Installer> {
        Installer::spawn(Origin::Computer, detach, options, rescue)
    }

    fn spawn(
        origin: Origin,
        detach: Detach,
        options: Options,
        work: impl FnOnce(&mut Context) -> Outcome + Send + 'static,
    ) -> Result<Installer> {
        let (commands, command_rx) = mpsc::channel();
        let shared = Arc::new(Shared::default());
        let theirs = shared.clone();
        let write_guard = Arc::new(Mutex::new(None));
        let guard = write_guard.clone();
        let worker = Worker::start("installer", move |events| {
            let mut ctx = Context { events, commands: command_rx, shared: theirs, detach: Some(detach), options, origin, write_guard: guard };
            let outcome = work(&mut ctx);
            let _ = kmsg(&format!("install: {outcome:?}"));
            ctx.send(Event::Finished(outcome));
        })?;
        Ok(Installer { commands, shared, worker, _write_guard: write_guard })
    }

    /// Readable while events wait.
    pub fn fd(&self) -> RawFd {
        self.worker.fd()
    }

    /// The events since the last call.
    pub fn events(&self) -> Vec<Event> {
        self.worker.events()
    }

    /// Write the image the installer holds to `partition` in `slots`.
    pub fn flash(&self, partition: String, slots: Vec<Slot>) {
        // Only a finished installer stops listening, and then there is
        // nothing left to write.
        let _ = self.commands.send(Command::Flash { partition, slots });
    }

    /// Install the update the installer holds.
    pub fn install(&self) {
        let _ = self.commands.send(Command::Install);
    }

    /// Install the system the installer holds with a root of `size` bytes.
    pub fn install_system(&self, size: u64) {
        let _ = self.commands.send(Command::InstallSystem { size });
    }

    /// Tell rescue whether the user data the computer asked to be erased
    /// was.
    pub fn wiped(&self, erased: bool) {
        let _ = self.commands.send(Command::Wiped(erased));
    }

    /// Stop waiting for the computer, for where an image goes, or for an
    /// update to be agreed to.
    pub fn cancel(&self) -> Result<()> {
        let _ = self.commands.send(Command::Cancel);
        if self.shared.cancel() {
            // A read the computer never answers ends when the function goes
            // away.
            skyward_sys::set_prop("sys.usb.config", "none")?;
        }
        Ok(())
    }
}

/// Where the package comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    /// The computer, with `adb sideload` or `adb rescue`.
    Computer,
    /// A file on the phone.
    File,
    /// The system, which asked before the recovery started for a package
    /// on the phone to be installed; `retry` when the install started
    /// before and a restart cut it off.
    Asked { retry: bool },
}

struct Context {
    events: Teller<Event>,
    commands: Receiver<Command>,
    shared: Arc<Shared>,
    detach: Option<Detach>,
    options: Options,
    write_guard: Arc<Mutex<Option<Box<dyn Send>>>>,
    origin: Origin,
}

impl Context {
    fn send(&self, event: Event) {
        self.events.tell(event);
    }
}

fn run(ctx: &mut Context) -> Outcome {
    let (usb, endpoints) = match Usb::open(ctx.shared.clone()) {
        Ok(usb) => usb,
        Err(e) => return failed(e.context("set USB up for sideload")),
    };
    ctx.send(Event::Waiting);
    let mut conn = Connection::new(endpoints, banner(adb::SIDELOAD));
    ctx.shared.accepting(true);
    let accepted = conn.accept();
    ctx.shared.accepting(false);
    let (outcome, conn) = match accepted {
        // Cancelled as the computer started sending.
        Ok(_) if ctx.shared.cancelled() => {
            finish(&mut conn, adb::DONE);
            (Outcome::Cancelled, conn)
        }
        Ok(offer) => receive(ctx, conn, offer, false),
        Err(adb::Error::Interrupted) => (Outcome::Cancelled, conn),
        Err(adb::Error::OldHost) => (Outcome::Refused(Refusal::OldHost), conn),
        Err(e) => (failed(anyhow!(e).context("wait for adb sideload")), conn),
    };
    if let Err(e) = usb.close(conn.into_link()) {
        let _ = kmsg(&format!("install: USB not handed back to adb: {e:#}"));
    }
    // Cancelling while the transfer starts cuts it off.
    if ctx.shared.cancelled() && matches!(outcome, Outcome::Failed(_)) {
        return Outcome::Cancelled;
    }
    outcome
}

/// What installing came to while the package was still served.
enum Done {
    Decided(Outcome),
    /// update_engine failed with this code.
    #[cfg(feature = "ab")]
    Engine(i32),
    /// The install script ended with this status; `wipe_cache` when it
    /// asked for the cache partition to be erased after.
    Script { code: i32, wipe_cache: bool },
    Error(anyhow::Error),
}

/// Install the package the computer offers. `rescue` tells the computer
/// how the install went, as rescue does, where sideload only says the
/// package was read.
fn receive(ctx: &mut Context, mut conn: Connection<Endpoints>, offer: Offer, rescue: bool) -> (Outcome, Connection<Endpoints>) {
    let _ = kmsg(&format!("install: {} bytes offered in blocks of {}", offer.size, offer.block_size));
    let ending = |outcome: &Outcome| match (rescue, outcome) {
        (true, Outcome::Installed { .. } | Outcome::Flashed { .. } | Outcome::Ran { .. } | Outcome::SystemInstalled { .. }) | (false, _) => adb::DONE,
        (true, _) => adb::FAILED,
    };
    if let Err(e) = offer.check() {
        let outcome = failed(anyhow!(e));
        finish(&mut conn, ending(&outcome));
        return (outcome, conn);
    }
    ctx.send(Event::Checking { size: offer.size });
    let mounted = match fuse::mount(offer) {
        Ok(mounted) => mounted,
        Err(e) => {
            let outcome = failed(e);
            finish(&mut conn, ending(&outcome));
            return (outcome, conn);
        }
    };
    let mount = mounted.serve(conn);
    let done = install(ctx, &mount, offer.size, None).unwrap_or_else(Done::Error);
    let (mut conn, served) = mount.unmount();
    let outcome = conclude(done, served, ctx.origin);
    finish(&mut conn, ending(&outcome));
    (outcome, conn)
}

/// Install the file at `path`, read where it is.
fn run_file(ctx: &mut Context, path: &Path) -> Outcome {
    let (file, offer) = match LocalFile::open(path) {
        Ok(opened) => opened,
        Err(e) => return Outcome::Failed(Failure::Unreadable(format!("{e:#}"))),
    };
    let _ = kmsg(&format!("install: {}, {} bytes", path.display(), offer.size));
    serve_local(ctx, file, offer, path, path.file_name().and_then(|name| name.to_str()))
}

/// Install the package the system left on a partition, read through the
/// map of its blocks at `map`.
fn run_mapped(ctx: &mut Context, map: &Path) -> Outcome {
    let (blocks, offer) = match BlockMap::read(map).and_then(|m| m.open()) {
        Ok(opened) => opened,
        Err(e) => return Outcome::Failed(Failure::Unreadable(format!("{e:#}"))),
    };
    let _ = kmsg(&format!("install: the package {} maps, {} bytes", map.display(), offer.size));
    serve_local(ctx, blocks, offer, map, None)
}

/// Serve a package the phone holds, which `path` names, and install it;
/// `file_name` is the name of its file, where it lies in one of its own.
fn serve_local<S: fuse::Source + Send + 'static>(ctx: &mut Context, source: S, offer: Offer, path: &Path, file_name: Option<&str>) -> Outcome {
    if offer.size == 0 {
        return Outcome::Refused(Refusal::Unknown);
    }
    if let Err(e) = offer.check() {
        return failed(anyhow!(e).context(format!("serve {}", path.display())));
    }
    ctx.send(Event::Checking { size: offer.size });
    let mounted = match fuse::mount(offer) {
        Ok(mounted) => mounted,
        Err(e) => return failed(e),
    };
    let mount = mounted.serve(source);
    let done = install(ctx, &mount, offer.size, file_name).unwrap_or_else(Done::Error);
    let (_, served) = mount.unmount();
    conclude(done, served, ctx.origin)
}

/// Tell the computer the package has been read, so `adb sideload` ends; in
/// rescue, how installing it went.
fn finish(conn: &mut Connection<Endpoints>, message: &[u8; 8]) {
    if let Err(e) = conn.finish_with(message) {
        let _ = kmsg(&format!("install: the computer did not take the end of the transfer: {e}"));
    }
}

/// Serve `adb rescue` until the computer asks the phone to leave, the cable
/// is pulled for good, or the screen cancels: each command is carried out
/// and answered, and the screen hears how each install ended. Gives how
/// the last install ended, or that none was made.
fn rescue(ctx: &mut Context) -> Outcome {
    let (usb, endpoints) = match Usb::open(ctx.shared.clone()) {
        Ok(usb) => usb,
        Err(e) => return failed(e.context("set USB up for rescue")),
    };
    ctx.send(Event::Waiting);
    let mut conn = Connection::new(endpoints, banner(adb::RESCUE));
    let mut last = Outcome::Cancelled;
    let ended = loop {
        ctx.shared.accepting(true);
        let accepted = conn.accept_service();
        ctx.shared.accepting(false);
        let (service, remote) = match accepted {
            Ok(opened) => opened,
            Err(adb::Error::Interrupted) => break Ok(()),
            Err(e) => break Err(anyhow!(e).context("wait for adb rescue")),
        };
        let _ = kmsg(&format!("rescue: the computer asks for {service:?}"));
        let served = match service {
            Service::RescueInstall(offer) => match conn.take(remote) {
                Ok(()) => {
                    let (outcome, back) = receive(ctx, conn, offer, true);
                    conn = back;
                    ctx.send(Event::Done(outcome.clone()));
                    last = outcome;
                    // The screen may have left the page meanwhile.
                    if ctx.shared.cancelled() {
                        break Ok(());
                    }
                    Ok(())
                }
                Err(e) => Err(e),
            },
            Service::RescueGetprop(name) => conn.take(remote).and_then(|()| conn.answer(rescue_answer(&name).as_bytes())),
            Service::RescueWipe { target, size } if target == "userdata" => {
                ctx.send(Event::Wipe);
                let erased = match ctx.commands.recv() {
                    Ok(Command::Wiped(erased)) => erased,
                    Ok(Command::Cancel) | Err(_) => break Ok(()),
                    Ok(other) => break Err(anyhow!("rescue waiting for user data to be erased was told {other:?}")),
                };
                conn.take(remote).and_then(|()| conn.answer(&adb::rescue_wiped(erased, size)))
            }
            Service::Reboot(target) => {
                // Taken and closed at once, as the phone leaves.
                if let Err(e) = conn.take(remote).and_then(|()| conn.end()) {
                    let _ = kmsg(&format!("rescue: the computer's reboot was not answered: {e}"));
                }
                ctx.send(Event::Reboot(target));
                break Ok(());
            }
            // What rescue does not serve is refused, as minadbd refuses it.
            _ => conn.send(&adb::Packet::new(adb::CLSE, 0, remote, [])),
        };
        if let Err(e) = served {
            let _ = kmsg(&format!("rescue: the computer went away mid-command: {e}"));
        }
    };
    if let Err(e) = usb.close(conn.into_link()) {
        let _ = kmsg(&format!("rescue: USB not handed back to adb: {e:#}"));
    }
    match ended {
        Ok(()) => last,
        Err(e) => failed(e),
    }
}

/// What rescue answers for `name`: the phone's properties it may give, and
/// its charge.
fn rescue_answer(name: &str) -> String {
    adb::rescue_getprop(name, |key| match key {
        adb::BATTERY_LEVEL => skyward_info::battery_now().ok().flatten().map(|b| b.level.to_string()),
        key => prop(key),
    })
}

/// The outcome, given how serving the package went: a package that stopped
/// being readable explains whatever failed after.
fn conclude(done: Done, served: Result<Option<Fault>>, origin: Origin) -> Outcome {
    match (done, served) {
        (Done::Decided(outcome), served) => {
            if let Err(e) = served {
                let _ = kmsg(&format!("install: after the package was read: {e:#}"));
            }
            outcome
        }
        // A script that ended well read what it needed, whatever it tried
        // to read past.
        (Done::Script { code: 0, wipe_cache }, served) => {
            if !matches!(served, Ok(None)) {
                let _ = kmsg(&format!("install: the package stopped being readable while the script ran: {served:?}"));
            }
            Outcome::Ran { wipe_cache }
        }
        (_, Err(e)) => failed(e.context("serve the package")),
        (_, Ok(Some(Fault::Transfer(why)))) => Outcome::Failed(match origin {
            Origin::Computer => Failure::Disconnected,
            Origin::File | Origin::Asked { .. } => Failure::Unreadable(why),
        }),
        (_, Ok(Some(Fault::Changed(_)))) => Outcome::Failed(Failure::Changed),
        #[cfg(feature = "ab")]
        (Done::Engine(code), Ok(None)) => Outcome::Failed(Failure::Engine(code)),
        (Done::Script { code, .. }, Ok(None)) => Outcome::Failed(Failure::Script(code)),
        (Done::Error(e), Ok(None)) => failed(e),
    }
}

/// Install the package being served, `size` bytes; `file_name` is the name
/// of its file, where it is one on the phone.
fn install<S>(ctx: &mut Context, _mount: &Mount<S>, size: u64, file_name: Option<&str>) -> Result<Done> {
    let file = File::open(fuse::PACKAGE).context("open the package")?;
    let retrofit = ctx.options.prepare_raphael_system.is_some();
    let package = package::identify_for(BufReader::with_capacity(1 << 16, file), retrofit)?;
    let _ = kmsg(&format!("install: {}", describe(&package)));
    match package {
        #[cfg(feature = "ab")]
        Package::Update(update) => update_system(ctx, _mount, &update),
        // The system asks for packages that install themselves, as Android's
        // own recovery takes nothing else; an image needs someone to say
        // where it goes.
        Package::Image(image) if matches!(ctx.origin, Origin::Asked { .. }) => Ok(Done::Decided(Outcome::Refused(match image.kind {
            ImageKind::Other => Refusal::Unknown,
            _ => Refusal::Image,
        }))),
        Package::Image(image) => flash_image(ctx, &image, file_name),
        Package::Script => {
            let script = if retrofit || ctx.options.check_raphael_static.is_some() {
                let file = File::open(fuse::PACKAGE).context("open the script package")?;
                package::retrofit_script(BufReader::with_capacity(1 << 16, file))?
            } else {
                RetrofitScript::Ordinary
            };
            run_script(ctx, size, script)
        }
        #[cfg(feature = "ab")]
        Package::System(contents) => install_system(ctx, &contents),
        Package::Unknown => Ok(Done::Decided(Outcome::Refused(Refusal::Unknown))),
    }
}

/// Install the system in the package beside the installed one, once the
/// user has picked how much room its root takes: its root goes into the
/// data partition, which has to be open, and nothing of the installed
/// system is written.
#[cfg(feature = "ab")]
fn install_system(ctx: &Context, contents: &skyward_systems::package::Contents) -> Result<Done> {
    let refused = |r| Ok(Done::Decided(Outcome::Refused(r)));
    if matches!(ctx.origin, Origin::Asked { .. }) {
        return refused(Refusal::SystemAsked);
    }
    if let Some(refusal) = short_of_charge(ctx.origin)? {
        return refused(refusal);
    }
    let state = skyward_vab::snapshot_state()?;
    if state != SnapshotState::None {
        return refused(Refusal::Pending(state));
    }
    if !skyward_block::mount::is_mount_point(Path::new(DATA))? {
        return refused(Refusal::DataClosed);
    }
    if let Some(other) = skyward_systems::install::state()?.system {
        return refused(Refusal::SystemInstalled(other.name));
    }
    let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
    let room = skyward_systems::install::room_now(slot)?;
    let sizes = skyward_systems::install::sizes(contents.least(), room);
    if sizes.is_empty() {
        return refused(Refusal::NoRoom { least: contents.least(), room });
    }
    // The screen may have left the page before it heard the package came.
    if ctx.shared.cancelled() {
        return Ok(Done::Decided(Outcome::Cancelled));
    }
    let name = contents.manifest.name.clone();
    ctx.send(Event::System { name: name.clone(), version: contents.manifest.version.clone(), sizes: sizes.clone() });
    let size = match ctx.commands.recv() {
        Ok(Command::InstallSystem { size }) => size,
        Ok(Command::Cancel) | Err(_) => return Ok(Done::Decided(Outcome::Cancelled)),
        Ok(other) => bail!("a system waiting for its size was told {other:?}"),
    };
    ensure!(sizes.contains(&size), "{size} bytes is not among the sizes offered, {sizes:?}");
    let program = Path::new("/").join(skyward_config::ramdisk::SYSTEM_INIT);
    let program = fs::read(&program).with_context(|| format!("read {}", program.display()))?;
    let mut zip = package::open_zip(BufReader::with_capacity(1 << 20, File::open(fuse::PACKAGE).context("open the package")?)).context("read the package")?;
    let mut told: Option<Instant> = None;
    skyward_systems::install::install(&mut zip, contents, size, &program, slot, &mut |step| {
        let stage = match step {
            skyward_systems::install::Step::Allocating { done, total } => Stage::Allocating { done, total },
            skyward_systems::install::Step::Writing { done, total } => Stage::Root { done, total },
            skyward_systems::install::Step::Finishing => Stage::Storing,
        };
        let last = matches!(stage, Stage::Storing) || matches!(stage, Stage::Allocating { done, total } | Stage::Root { done, total } if done == total);
        if last || told.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
            ctx.send(Event::Progress(stage));
            told = Some(Instant::now());
        }
    })?;
    let _ = kmsg(&format!("install: {name} installed beside the installed system, with {size} bytes for its root"));
    Ok(Done::Decided(Outcome::SystemInstalled { name }))
}

/// Whether the install waits for the user to agree before it writes. A
/// file a single tap picked always does, and so does an update from the
/// computer that erases all user data; what the system asked for it agreed
/// to itself, as with Android's own recovery.
#[cfg(feature = "ab")]
fn waits(origin: Origin, wipe: bool) -> bool {
    match origin {
        Origin::File => true,
        Origin::Computer => wipe,
        Origin::Asked { .. } => false,
    }
}

/// Why there is too little charge to install, if there is: an install the
/// system asked for that a restart cut off goes on whatever the charge, as
/// Android's own recovery has it, the charge having been enough to start.
fn short_of_charge(origin: Origin) -> Result<Option<Refusal>> {
    match origin {
        Origin::Asked { retry: true } => Ok(None),
        _ => battery(),
    }
}

/// Put the installed system's boot set back into the boot partitions where
/// the second system's is, before anything writes them: Skyward is the only
/// one to write over the boot set it keeps track of, so that it never puts
/// back one older than what is there.
#[cfg(feature = "ab")]
fn installed_boot_set() -> Result<()> {
    if skyward_systems::install::ensure_installed().context("put the installed system's boot set back")? {
        let _ = kmsg("install: the installed system's boot set went back into the boot partitions first");
    }
    Ok(())
}

/// Move off the installed system before any write that needs it released.
/// On retrofit, a Magisk package in a rescue session can remount system
/// between two writes, so its release callback must remain available.
fn detach_system(ctx: &mut Context) -> Result<()> {
    if ctx.options.prepare_raphael_system.is_some() {
        if let Some(detach) = &ctx.detach {
            detach().context("move off the installed system")?;
        }
        return Ok(());
    }
    match ctx.detach.take() {
        Some(detach) => detach().context("move off the installed system"),
        None => Ok(()),
    }
}

fn describe(package: &Package) -> String {
    match package {
        #[cfg(feature = "ab")]
        Package::Update(u) => format!("an update to {}", u.version().unwrap_or("an unnamed version")),
        Package::Image(image) if image.layout.sparse => format!("a sparse image of {:?}, {} bytes in its partition", image.kind, image.layout.size),
        Package::Image(image) => format!("an image of {:?}", image.kind),
        Package::Script => "a zip with an install script".into(),
        #[cfg(feature = "ab")]
        Package::System(c) => format!("the system {} {}, to install beside the installed one", c.manifest.name, c.manifest.version),
        Package::Unknown => "a file of no known kind".into(),
    }
}

#[cfg(feature = "ab")]
fn update_system<S>(ctx: &mut Context, mount: &Mount<S>, update: &Update) -> Result<Done> {
    let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
    if let Err(refusal) = package::check(update, &phone(slot)?) {
        return Ok(Done::Decided(Outcome::Refused(refusal)));
    }
    if let Some(refusal) = short_of_charge(ctx.origin)? {
        return Ok(Done::Decided(Outcome::Refused(refusal)));
    }
    let state = skyward_vab::snapshot_state()?;
    if state != SnapshotState::None {
        return Ok(Done::Decided(Outcome::Refused(Refusal::Pending(state))));
    }
    // The screen may have left the page before it heard the package came.
    if ctx.shared.cancelled() {
        return Ok(Done::Decided(Outcome::Cancelled));
    }
    let version = update.version().map(str::to_string);
    let wipe = update.wipes();
    if waits(ctx.origin, wipe) {
        ctx.send(Event::Ready { version: version.clone(), wipe });
        match ctx.commands.recv() {
            Ok(Command::Install) => {}
            Ok(Command::Cancel) | Err(_) => return Ok(Done::Decided(Outcome::Cancelled)),
            Ok(other) => bail!("an update waiting to be agreed to was told {other:?}"),
        }
    }
    ctx.send(Event::Installing { version });
    let kept = hold(ctx, slot)?;
    installed_boot_set()?;
    detach_system(ctx)?;
    // update_engine mounts /metadata itself, as in the stock recovery, keeps
    // the update's state there, and unmounts it when done. The recovery
    // reads the state from it read-only again afterwards.
    let metadata = Path::new(METADATA);
    if skyward_block::mount::is_mount_point(metadata)? {
        skyward_block::mount::umount(metadata)?;
    }
    let code = apply(ctx, mount, update);
    if let Err(e) = remount_metadata() {
        let _ = kmsg(&format!("install: /metadata not mounted again: {e:#}"));
    }
    Ok(match code? {
        0 => {
            if let Some(kept) = &kept {
                reflash(ctx, kept, Ok(slot.other()));
            }
            Done::Decided(Outcome::Installed { slot: slot.other(), wipe })
        }
        code => Done::Engine(code),
    })
}

/// This recovery, held before an install writes, when the screen asked to
/// keep it in the recovery partitions; none when it was started without
/// being flashed.
#[cfg(feature = "ab")]
fn hold(ctx: &Context, current: Slot) -> Result<Option<Kept>> {
    if !ctx.options.keep {
        return Ok(None);
    }
    let kept = Kept::hold(Path::new(skyward_block::BY_NAME), current).context("hold this recovery from its partition")?;
    if kept.is_none() {
        let _ = kmsg("install: the recovery partition does not hold Skyward, so there is none to keep");
    }
    Ok(kept)
}

/// Write this recovery back into the recovery partitions the install wrote
/// over and into that of `next`, the slot that starts next, telling the
/// screen how far it is and then how it went.
#[cfg(feature = "ab")]
fn reflash(ctx: &Context, kept: &Kept, next: Result<Slot>) {
    let slots = match next.and_then(|next| kept.wanted(next)) {
        Ok(slots) if slots.is_empty() => return,
        Ok(slots) => slots,
        Err(e) => return ctx.send(Event::Reflashed(Reflash::Failed(format!("{e:#}")))),
    };
    let mut told: Option<Instant> = None;
    let written = kept.write(&slots, &mut |done, total| {
        if done == total || told.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
            ctx.send(Event::Progress(Stage::Reflashing { done, total }));
            told = Some(Instant::now());
        }
    });
    let _ = kmsg(&format!("install: this recovery written back to {slots:?}: {written:?}"));
    ctx.send(Event::Reflashed(match written {
        Ok(()) => Reflash::Written(slots),
        Err(e) => Reflash::Failed(format!("{e:#}")),
    }));
}

#[cfg(feature = "ab")]
fn remount_metadata() -> Result<()> {
    let metadata = Path::new(METADATA);
    if !skyward_block::mount::is_mount_point(metadata)? {
        skyward_block::mount::mount_ro(&Path::new(skyward_block::BY_NAME).join("metadata"), metadata)?;
    }
    Ok(())
}

/// The phone, and the system on it as its mounted partitions tell.
#[cfg(feature = "ab")]
fn phone(slot: Slot) -> Result<Phone> {
    let props = skyward_info::installed_props(slot)?;
    let installed = match (props.get("ro.build.date.utc"), props.get("ro.build.version.security_patch")) {
        (Some(time), Some(patch)) => Some(Build {
            timestamp: time.parse().with_context(|| format!("ro.build.date.utc {time:?}"))?,
            security_patch: patch.clone(),
        }),
        _ => None,
    };
    Ok(Phone {
        device: prop("ro.product.device").context("ro.product.device is unset")?,
        serial: prop("ro.serialno").unwrap_or_default(),
        installed,
    })
}

/// Why there is too little charge to install, if there is.
fn battery() -> Result<Option<Refusal>> {
    Ok(skyward_info::battery_now()?.as_ref().and_then(crate::battery_refusal))
}

/// A line update_engine wrote that matters here.
#[cfg(feature = "ab")]
enum Line {
    Status(Status),
    Log(Log),
}

/// Run update_engine on the package, telling the screen how far it is,
/// and give its exit code.
#[cfg(feature = "ab")]
fn apply<S>(ctx: &Context, mount: &Mount<S>, update: &Update) -> Result<i32> {
    // How far the program is in writing the system is how much of the
    // payload it has read, followed from before it starts so that none of
    // its reads is missed.
    mount.follow(update.payload_offset, update.payload_size);
    let (status_read, status_write) = pipe()?;
    let status_fd = status_write.as_raw_fd();
    let mut command = std::process::Command::new(ota::PROGRAM);
    command
        .args(ota::arguments(fuse::PACKAGE, update, status_fd))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // The program keeps its end of the status pipe across exec.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(status_fd, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().with_context(|| format!("start {}", ota::PROGRAM))?;
    drop(status_write);
    let stderr = child.stderr.take().expect("stderr is piped");
    let mut log = File::create(ENGINE_LOG).with_context(|| format!("create {ENGINE_LOG}"))?;

    let (tx, rx) = mpsc::channel();
    let status_tx = tx.clone();
    let status = thread::spawn(move || {
        lines(File::from(status_read), |line| {
            if let Some(s) = ota::status(line) {
                let _ = status_tx.send(Line::Status(s));
            }
            Ok(())
        })
    });
    let logged = thread::spawn(move || {
        lines(stderr, |line| {
            if let Some(l) = ota::log(line) {
                let _ = tx.send(Line::Log(l));
            }
            writeln!(log, "{line}")
        })
    });

    let total = update.payload_size;
    let mut stage = Stage::Writing { done: 0, total };
    ctx.send(Event::Progress(stage.clone()));
    let mut told = Instant::now();
    let (mut partitions, mut verifying, mut finishing, mut error) = (0, None, false, None);
    loop {
        match rx.recv_timeout(PROGRESS_EVERY) {
            Ok(Line::Status(Status::Step(step))) => finishing = step == 2,
            Ok(Line::Status(Status::Error(code))) => error = Some(code),
            Ok(Line::Log(Log::Partition(_))) => partitions += 1,
            Ok(Line::Log(Log::Overwriting)) => ctx.send(Event::Overwriting),
            Ok(Line::Log(Log::Hashing { index, partition })) => verifying = Some((index, partition)),
            Err(RecvTimeoutError::Timeout) => {}
            // Both outputs closed: the program has ended.
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let now = if finishing {
            Stage::Finishing
        } else if let Some((index, partition)) = &verifying {
            Stage::Verifying { index: *index, count: partitions.max(index + 1), partition: partition.clone() }
        } else {
            Stage::Writing { done: mount.followed(), total }
        };
        let moved_on = std::mem::discriminant(&now) != std::mem::discriminant(&stage);
        if now != stage && (moved_on || told.elapsed() >= PROGRESS_EVERY) {
            stage = now;
            ctx.send(Event::Progress(stage.clone()));
            told = Instant::now();
        }
    }
    let ended = child.wait().context("wait for update_engine")?;
    status.join().expect("the status reader does not panic").context("read update_engine's status")?;
    logged.join().expect("the log reader does not panic").context("read update_engine's log")?;
    match (ended.code(), error) {
        (_, Some(code)) => Ok(code),
        (Some(code), None) => Ok(code),
        (None, None) => bail!("update_engine was ended by {ended}"),
    }
}

/// Hand each line of `from` to `each` without its line ending, until the
/// writer closes it.
fn lines(from: impl Read, mut each: impl FnMut(&str) -> io::Result<()>) -> io::Result<()> {
    let mut reader = BufReader::new(from);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        each(String::from_utf8_lossy(&line).trim_end_matches(['\n', '\r']))?;
    }
}

/// Write the image being served to the partition the screen picks among
/// those it can go to; `file_name` is the name of its file, where it is
/// one on the phone. A partition the phone has in each slot is written as
/// it lies. A logical one is first made as large as the image, and super
/// is written whole, both once the recovery has moved off the installed
/// system, and neither while an update is in flight, whose partitions
/// they are.
fn flash_image(ctx: &mut Context, image: &Image, file_name: Option<&str>) -> Result<Done> {
    let dynamic = ctx.options.prepare_raphael_system.is_some();
    if dynamic || ctx.options.check_raphael_static.is_some() {
        let Some(route) = image::raphael_image_route(dynamic, image.kind, file_name.map(image::named)) else {
            return Ok(Done::Decided(Outcome::Refused(Refusal::NoPartition)));
        };
        return flash_raphael_image(ctx, image, route);
    }
    #[cfg(not(feature = "ab"))]
    return Ok(Done::Decided(Outcome::Refused(Refusal::NoPartition)));
    #[cfg(feature = "ab")]
    flash_slotted_image(ctx, image, file_name)
}

#[cfg(feature = "ab")]
fn flash_slotted_image(ctx: &mut Context, image: &Image, file_name: Option<&str>) -> Result<Done> {
    let dir = Path::new(skyward_block::BY_NAME);
    let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
    // A super that does not read lists no partition to write into.
    let logical = skyward_vab::slot_names(slot).unwrap_or_else(|e| {
        let _ = kmsg(&format!("install: super lists no logical partitions: {e:#}"));
        Vec::new()
    });
    let all = image::targets(image.kind, file_name.map(image::named), dir, &logical)?;
    let state = skyward_vab::snapshot_state()?;
    let partitions: Vec<Target> = all.iter().filter(|t| state == SnapshotState::None || t.place == Place::Slotted).cloned().collect();
    if partitions.is_empty() {
        let refusal = match image.kind {
            _ if !all.is_empty() => Refusal::Pending(state),
            ImageKind::Other => Refusal::Unknown,
            _ => Refusal::NoPartition,
        };
        return Ok(Done::Decided(Outcome::Refused(refusal)));
    }
    let layout = &image.layout;
    ctx.send(Event::Image { kind: image.kind, size: layout.size, partitions: partitions.clone() });
    let (partition, slots) = match ctx.commands.recv() {
        Ok(Command::Flash { partition, slots }) => (partition, slots),
        Ok(Command::Cancel) | Err(_) => return Ok(Done::Decided(Outcome::Cancelled)),
        Ok(other) => bail!("an image waiting for its partition was told {other:?}"),
    };
    let target = partitions.iter().find(|t| t.name == partition).with_context(|| format!("{partition} is not among {partitions:?}"))?;
    let mut file = BufReader::with_capacity(1 << 20, File::open(fuse::PACKAGE).context("open the package")?);
    match target.place {
        Place::Slotted => {
            ensure!(!slots.is_empty(), "no slot chosen for {partition}");
            if [skyward_systems::store::BOOT, skyward_systems::store::INIT_BOOT].contains(&partition.as_str()) {
                installed_boot_set()?;
            }
            let devices: Vec<_> = slots.iter().map(|&slot| image::device(dir, &partition, slot)).collect();
            write_unmounted(ctx, &mut file, layout, &devices)?;
        }
        Place::Single => {
            ensure!(slots.is_empty(), "{partition} is in no slot, and was sent to {slots:?}");
            let device = dir.join(&partition);
            image::check_super(&mut image::Expanded::new(&mut file, layout), skyward_block::size_bytes(&device)?)?;
            detach_system(ctx)?;
            write_image(ctx, &mut file, layout, &[device], false)?;
        }
        Place::RetrofitLogical => bail!("unexpected unslotted logical target on an A/B device"),
        Place::Logical => {
            ensure!(slots == [slot], "{partition} is a logical partition of slot {slot:?}, and was sent to {slots:?}");
            skyward_vab::can_remake(slot, &partition, layout.size)?;
            detach_system(ctx)?;
            ctx.send(Event::Progress(Stage::Resizing));
            let remade = skyward_vab::remake(slot, &partition, layout.size)?;
            let written = write_image(ctx, &mut file, layout, std::slice::from_ref(&remade.device), false);
            let settled = skyward_vab::settle(&remade).with_context(|| format!("put the mapping of {} away", remade.name));
            written?;
            settled?;
        }
    }
    Ok(Done::Decided(Outcome::Flashed { partition, slots }))
}

fn prepare_raphael_write(ctx: &Context) -> Result<()> {
    if let Some(before) = &ctx.options.before_raphael_write {
        let mut guard = ctx.write_guard.lock().expect("installer write guard");
        if guard.is_none() {
            *guard = Some(before().context("release WLAN resources before writing")?);
        }
    }
    Ok(())
}

fn flash_raphael_image(ctx: &mut Context, image: &Image, route: RaphaelImageRoute) -> Result<Done> {
    if let Some(refusal) = short_of_charge(ctx.origin)? {
        return Ok(Done::Decided(Outcome::Refused(refusal)));
    }
    let layout = &image.layout;
    if route == RaphaelImageRoute::StandardFilesystem("system") {
        ensure!(image::raphael_writes_standard_header(layout), "the system image does not replace the standard layout marker");
    }
    let Some(destination) = raphael_image_destination(&ctx.options, route, layout.size)? else {
        return Ok(Done::Decided(Outcome::Refused(Refusal::NoPartition)));
    };
    use RaphaelImageRoute::*;
    let (name, place) = match route {
        Logical(name) => (name, Place::RetrofitLogical),
        Physical(name) | StandardFilesystem(name) | IndependentFilesystem(name) => (name, Place::Single),
    };
    ctx.send(Event::Image { kind: image.kind, size: layout.size, partitions: vec![Target { name: name.into(), place }] });
    let (partition, slots) = match ctx.commands.recv() {
        Ok(Command::Flash { partition, slots }) => (partition, slots),
        Ok(Command::Cancel) | Err(_) => return Ok(Done::Decided(Outcome::Cancelled)),
        Ok(other) => bail!("an image waiting for its partition was told {other:?}"),
    };
    ensure!(slots.is_empty() && partition == name, "invalid Raphael image target {partition}");
    prepare_raphael_write(ctx)?;
    match route {
        Logical(_) => detach_system(ctx)?,
        StandardFilesystem("system" | "vendor") => {
            ctx.options.prepare_raphael_static.context("no Raphael standard partition release handler")?()?;
        }
        _ => {}
    }
    ensure!(raphael_image_destination(&ctx.options, route, layout.size)?.as_ref() == Some(&destination),
        "the Raphael image destination changed after confirmation");
    let mut file = BufReader::with_capacity(1 << 20, File::open(fuse::PACKAGE).context("open the partition image")?);
    match destination {
        RaphaelImageDestination::Logical { metadata, devices } => {
            write_raphael_logical(ctx, &metadata, &devices, &partition, &mut file, layout)?;
        }
        RaphaelImageDestination::Physical { path, number, .. } => {
            ensure_no_raphael_holders(number)?;
            write_unmounted(ctx, &mut file, layout, &[path])?;
        }
    }
    Ok(Done::Decided(Outcome::Flashed { partition, slots }))
}

const RAPHAEL_LINKS: [&str; 2] = [skyward_block::BY_NAME, "/dev/block/bootdevice/by-name"];
type DeviceNumber = (u32, u32);

#[derive(PartialEq, Eq)]
enum RaphaelImageDestination {
    Physical { path: PathBuf, number: DeviceNumber, capacity: u64 },
    Logical { metadata: skyward_lp::Metadata, devices: Vec<DeviceNumber> },
}

fn raphael_image_device(name: &str) -> Result<Option<(PathBuf, DeviceNumber)>> {
    let mut found = None;
    for dir in RAPHAEL_LINKS {
        let path = Path::new(dir).join(name);
        if path.try_exists()? {
            let number = skyward_block::devnum(&path)?;
            if let Some((_, other)) = &found {
                ensure!(number == *other, "Raphael device links disagree on {name}");
            } else {
                let label = fs::read_to_string(format!("/sys/dev/block/{}:{}/uevent", number.0, number.1))?;
                ensure!(label.lines().any(|line| line.strip_prefix("PARTNAME=") == Some(name)),
                    "{name} does not lead to the corresponding physical Raphael partition");
                found = Some((path, number));
            }
        }
    }
    Ok(found)
}

fn raphael_image_destination(options: &Options, route: RaphaelImageRoute, size: u64) -> Result<Option<RaphaelImageDestination>> {
    use RaphaelImageRoute::*;
    ensure!(skyward_block::slot_suffix()?.is_none(), "Raphael image installation requires an unslotted device");
    for dir in RAPHAEL_LINKS.map(Path::new) {
        for name in ["super", "boot_a", "boot_b", "system_a", "system_b", "vendor_a", "vendor_b"] {
            ensure!(!dir.join(name).try_exists()?, "{name} indicates a different partition layout");
        }
    }
    let name = match route {
        Logical(name) => {
            let (metadata, devices) = raphael_image_metadata()?;
            return Ok(image::raphael_logical_target(&metadata, name, size).is_some()
                .then_some(RaphaelImageDestination::Logical { metadata, devices }));
        }
        StandardFilesystem(name) => {
            options.check_raphael_static.context("no Raphael standard layout check")?()?;
            if name == "system" {
                let (vendor, _) = raphael_image_device("vendor")?.context("missing physical Raphael vendor")?;
                let capacity = skyward_block::size_bytes(&vendor)?;
                let kind = image::open(&mut File::open(&vendor)?, capacity)?.kind;
                ensure!(kind == ImageKind::Filesystem(image::Filesystem::Ext4), "flash the standard vendor image before system");
            }
            name
        }
        Physical(name) | IndependentFilesystem(name) => name,
    };
    let Some((path, number)) = raphael_image_device(name)? else { return Ok(None) };
    if matches!(route, IndependentFilesystem(_)) {
        let (metadata, devices) = raphael_image_metadata()?;
        if !image::raphael_independent_target(&metadata, &devices, name, number) {
            return Ok(None);
        }
    }
    let capacity = skyward_block::size_bytes(&path)?;
    Ok((size > 0 && size <= capacity).then_some(RaphaelImageDestination::Physical { path, number, capacity }))
}

fn raphael_image_metadata() -> Result<(skyward_lp::Metadata, Vec<DeviceNumber>)> {
    use skyward_lp::raphael;
    let (system, _) = raphael_image_device("system")?.context("missing physical Raphael system")?;
    let metadata = skyward_lp::read(&system, 0).context("read Raphael logical partition metadata")?;
    ensure!(metadata.damaged.is_empty(), "Raphael logical partition metadata is damaged");
    let mut devices = Vec::new();
    let mut capacities = Vec::new();
    for name in raphael::installed_backing_names(&metadata)? {
        let (path, number) = raphael_image_device(name)?.with_context(|| format!("missing Raphael backing {name}"))?;
        ensure!(!devices.contains(&number), "Raphael backing device {name} aliases another backing device");
        devices.push(number);
        capacities.push(skyward_block::size_bytes(&path)?);
    }
    if !matches!(capacities.as_slice(), &[system, vendor] if raphael::is_empty_layout(&metadata, [system, vendor])) {
        raphael::validate_installed(&metadata, &capacities)?;
    }
    Ok((metadata, devices))
}

fn ensure_no_raphael_holders(number: DeviceNumber) -> Result<()> {
    let holders = format!("/sys/dev/block/{}:{}/holders", number.0, number.1);
    ensure!(fs::read_dir(holders)?.next().transpose()?.is_none(), "Raphael partition {}:{} is held by another device", number.0, number.1);
    Ok(())
}

fn write_raphael_logical<R: Read + io::Seek>(ctx: &Context, metadata: &skyward_lp::Metadata, devices: &[DeviceNumber],
    partition: &str, file: &mut R, layout: &Layout) -> Result<()> {
    use skyward_block::{dm, mount};
    let part = image::raphael_logical_target(metadata, partition, layout.size).context("the logical partition no longer fits the image")?;
    for &number in devices {
        ensure_no_raphael_holders(number)?;
        ensure!(mount::points_of(number)?.is_empty(), "Raphael backing device {}:{} is mounted", number.0, number.1);
    }
    let targets: Vec<_> = part.extents.iter().map(|extent| match *extent {
        skyward_lp::Extent::Linear { sectors, device, sector } => dm::Target::Linear { sectors, device: devices[device], offset: sector },
        skyward_lp::Extent::Zero { .. } => unreachable!("checked for linear extents"),
    }).collect();
    let name = format!("skyward-flash-{partition}");
    let node = dm::create(&name, &targets, false)?;
    let written = write_image(ctx, file, layout, &[node], false);
    match (written, dm::remove(&name)) {
        (result, Ok(())) => result,
        (Ok(()), Err(error)) => Err(error).context("close the writable logical mapping"),
        (Err(error), Err(cleanup)) => Err(error.context(format!("closing the mapping also failed: {cleanup:#}"))),
    }
}

/// Write the image `file` holds to `devices` as `layout` lays it out and
/// read it back, telling the screen how far it is.
fn write_image<R: Read + io::Seek>(ctx: &Context, file: &mut R, layout: &Layout, devices: &[PathBuf], footer: bool) -> Result<()> {
    let mut told: Option<Instant> = None;
    image::write(file, layout, devices, footer, &mut |done, total| {
        if done == total || told.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
            ctx.send(Event::Progress(Stage::Flashing { done, total }));
            told = Some(Instant::now());
        }
    })
}

/// Write the image to partitions the phone has in each slot. One of them
/// that is mounted, as the one the firmware the phone's programs load is
/// on, comes off its mount points while it is written, and goes back on
/// them after, holding what was written; where a program holds it there,
/// nothing is written. One marked read-only, as Android marks what it
/// mounts read-only, has the mark off while it is written, as
/// update_engine takes it off the partitions it writes, and on again
/// after.
fn write_unmounted<R: Read + io::Seek>(ctx: &Context, file: &mut R, layout: &Layout, devices: &[PathBuf]) -> Result<()> {
    let mut released = Vec::new();
    let mut unmarked = Vec::new();
    let readied = (|| -> Result<()> {
        for device in devices {
            let mounts = skyward_block::mount::release(device).with_context(|| format!("take {} off its mount points", device.display()))?;
            released.push((device, mounts));
            if skyward_block::read_only(device)? {
                skyward_block::set_read_only(device, false)?;
                unmarked.push(device);
            }
        }
        Ok(())
    })();
    let ended = readied.and_then(|()| write_image(ctx, file, layout, devices, true));
    for device in unmarked {
        if let Err(e) = skyward_block::set_read_only(device, true) {
            let _ = kmsg(&format!("install: {} is left writable: {e:#}", device.display()));
        }
    }
    for (device, mounts) in released.iter().filter(|(_, mounts)| !mounts.is_empty()) {
        match skyward_block::mount::restore(device, mounts) {
            Ok(()) => {
                let _ = kmsg(&format!("install: {} is mounted again where it was", device.display()));
            }
            Err(e) => {
                let _ = kmsg(&format!("install: {} is not mounted again where it was: {e:#}", device.display()));
            }
        }
    }
    ended
}

/// Run the install script of the zip being served, `size` bytes, once the
/// user agrees, or at once where the system asked for it, as Android's
/// recovery runs one, among what the recoveries such scripts are written
/// for give them: their shell at /sbin and the phone's block devices.
/// Where the screen asked for it, the zip is first checked to be signed
/// with one of the phone's update keys.
fn run_script(ctx: &mut Context, size: u64, script: RetrofitScript) -> Result<Done> {
    if let Some(refusal) = short_of_charge(ctx.origin)? {
        return Ok(Done::Decided(Outcome::Refused(refusal)));
    }
    if ctx.options.signed {
        match verify_signature(ctx, size)? {
            Verdict::Signed => {}
            Verdict::Unsigned => return Ok(Done::Decided(Outcome::Refused(Refusal::Unsigned))),
            Verdict::Unverified => return Ok(Done::Decided(Outcome::Refused(Refusal::Unverified))),
            Verdict::Stopped => return Ok(Done::Decided(Outcome::Cancelled)),
        }
    }
    // The screen may have left the page before it heard the package came.
    if ctx.shared.cancelled() {
        return Ok(Done::Decided(Outcome::Cancelled));
    }
    check_raphael_rom(&ctx.options, &script)?;
    // A script may write over any partition, so whoever is at the screen
    // agrees to it first; the system agreed to what it asked for.
    if !matches!(ctx.origin, Origin::Asked { .. }) {
        ctx.send(Event::Script);
        match ctx.commands.recv() {
            Ok(Command::Install) => {}
            Ok(Command::Cancel) | Err(_) => return Ok(Done::Decided(Outcome::Cancelled)),
            Ok(other) => bail!("a script waiting to be agreed to was told {other:?}"),
        }
    }
    #[cfg(feature = "ab")]
    let slot = skyward_vab::current_slot()?;
    #[cfg(not(feature = "ab"))]
    let slot: Option<Slot> = {
        ensure!(skyward_block::slot_suffix()?.is_none(), "this installer requires an unslotted device");
        None
    };
    check_raphael_rom(&ctx.options, &script)?;
    if slot.is_none() {
        for dir in [skyward_block::BY_NAME, "/dev/block/bootdevice/by-name"] {
            ensure!(!Path::new(dir).join("super").try_exists()?, "cannot prepare dynamic partitions without a boot slot");
        }
    }
    let scratch = match &script {
        RetrofitScript::Dynamic(plan) => plan.install_scratch.map(InstallScratch::data).transpose()?,
        _ => None,
    };
    extract_script()?;
    shell_at_sbin()?;
    prepare_raphael_write(ctx)?;
    let system = if let Some(prepare) = ctx.options.prepare_raphael_system {
        ensure!(slot.is_none(), "Raphael retrofit requires an unslotted device");
        match script {
            RetrofitScript::Magisk => Some(prepare().context("prepare Raphael's logical system for Magisk")?),
            RetrofitScript::Ordinary | RetrofitScript::Dynamic(_) | RetrofitScript::Static(_) => {
                detach_system(ctx)?;
                if matches!(script, RetrofitScript::Dynamic(_)) {
                    let prepare_legacy_ota = ctx.options.prepare_raphael_legacy_ota.context("no Raphael dynamic OTA handler")?;
                    prepare_legacy_ota().context("prepare Raphael LP backing sizes for the dynamic installer")?;
                }
                None
            }
        }
    } else {
        if matches!(script, RetrofitScript::Static(_)) {
            let prepare = ctx.options.prepare_raphael_static.context("no Raphael static OTA handler")?;
            prepare().context("release Raphael physical partitions for the static installer")?;
        }
        None
    };
    let (code, wipe_cache) = match slot {
        #[cfg(feature = "ab")]
        Some(slot) => run_slotted_script(ctx, slot)?,
        _ => run_binary(ctx, true, system, matches!(script, RetrofitScript::Magisk), scratch.as_ref())?,
    };
    Ok(Done::Script { code, wipe_cache })
}

fn check_raphael_rom(options: &Options, script: &RetrofitScript) -> Result<()> {
    script.check_waiting_for_rom(options.raphael_waiting_for_rom)?;
    script.check_profile(
        options.prepare_raphael_system.is_some() && options.check_raphael_dynamic.is_some() && options.prepare_raphael_legacy_ota.is_some(),
        options.prepare_raphael_system.is_none() && options.check_raphael_static.is_some() && options.prepare_raphael_static.is_some(),
    )?;
    match script {
        RetrofitScript::Dynamic(plan) => {
            let check = options.check_raphael_dynamic.context("no Raphael dynamic OTA layout check")?;
            ensure!(skyward_block::slot_suffix()?.is_none(), "Raphael retrofit requires an unslotted device");
            let dir = Path::new(skyward_block::BY_NAME);
            if let Some(required) = plan.cust_bytes {
                let actual = skyward_block::size_bytes(dir.join("cust")).context("find physical CUST for the Raphael ROM")?;
                ensure!(required <= actual, "Raphael ROM needs {required} bytes in physical CUST, but only {actual} are available; expand CUST first");
            }
            let capacities = check()?;
            let current = skyward_lp::read(&dir.join("system"), 0).context("a dynamic ROM requires an existing Raphael LP table; switch the layout manually first")?;
            plan.check(current, capacities)?;
        }
        RetrofitScript::Static(required) => {
            let check = options.check_raphael_static.context("no Raphael static OTA layout check")?;
            package::check_static(*required, check()?)?;
        }
        RetrofitScript::Ordinary | RetrofitScript::Magisk => {}
    }
    Ok(())
}

#[cfg(feature = "ab")]
fn run_slotted_script(ctx: &mut Context, slot: Slot) -> Result<(i32, bool)> {
    let kept = hold(ctx, slot)?;
    installed_boot_set()?;
    detach_system(ctx)?;
    // While an update is in flight, the slot's partitions in super are its
    // and stay unmapped.
    let mapped = match skyward_vab::snapshot_state()? {
        SnapshotState::None => skyward_vab::map_slot(slot)?,
        state => {
            let _ = kmsg(&format!("install: the slot's partitions stay unmapped while an update is in flight ({state:?})"));
            SlotMaps::default()
        }
    };
    let mounted = skyward_block::mount::mount_ids()?;
    let ran = run_binary(ctx, false, None, false, None);
    if let Err(e) = clean_up(&mounted, &mapped) {
        let _ = kmsg(&format!("install: not all the script left behind was taken away: {e:#}"));
    }
    // What the script wrote over goes back however it ended, and so does
    // the recovery of the slot that starts next, which a package that
    // installs to the other slot switches to.
    if let Some(kept) = &kept {
        reflash(ctx, kept, skyward_vab::boot::next_slot().context("ask which slot starts next"));
    }
    ran
}

/// Check the zip being served, `size` bytes, was signed with one of the
/// phone's update keys, telling the screen how much of it the check has
/// read; the screen leaving the page stops it.
fn verify_signature(ctx: &Context, size: u64) -> Result<Verdict> {
    let certificates = File::open(signature::CERTIFICATES).with_context(|| format!("open {}", signature::CERTIFICATES))?;
    let keys = signature::keys(BufReader::new(certificates)).with_context(|| format!("read {}", signature::CERTIFICATES))?;
    let package = File::open(fuse::PACKAGE).context("open the package")?;
    let mut told: Option<Instant> = None;
    let verdict = signature::verify(package, size, &keys, |done, total| {
        if done == total || told.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
            ctx.send(Event::Progress(Stage::Signature { done, total }));
            told = Some(Instant::now());
        }
        !ctx.shared.cancelled()
    })?;
    let _ = kmsg(&format!("install: the zip's signature: {verdict:?}"));
    Ok(verdict)
}

/// Put the zip's install script where it runs from, for anyone to run.
fn extract_script() -> Result<()> {
    let zip = File::open(fuse::PACKAGE).context("open the package")?;
    let mut zip = package::open_zip(BufReader::with_capacity(1 << 16, zip)).context("read the zip directory")?;
    let mut script = zip.by_name(package::UPDATE_BINARY).context("open the install script")?;
    match fs::remove_file(BINARY) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("take away the {BINARY} an earlier install left")),
    }
    let mut out = OpenOptions::new().write(true).create_new(true).open(BINARY).with_context(|| format!("make {BINARY}"))?;
    io::copy(&mut script, &mut out).with_context(|| format!("write {BINARY}"))?;
    out.set_permissions(fs::Permissions::from_mode(0o755)).with_context(|| format!("make {BINARY} runnable"))
}

/// Give scripts written for other recoveries the shell they start with.
fn shell_at_sbin() -> Result<()> {
    let link = Path::new(SBIN_SHELL);
    match fs::symlink_metadata(link) {
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("look at {SBIN_SHELL}")),
    }
    let dir = link.parent().expect("the link is in a folder");
    fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
    symlink(SHELL, link).with_context(|| format!("link {SBIN_SHELL} to {SHELL}"))
}

/// A line one of the install script's outputs gave.
enum Said {
    Request(Request),
    /// A line on the request pipe asking for nothing this recovery knows.
    Unknown(String),
    /// A line the script, or a program it ran, wrote to its output.
    Output(String),
}

/// A process group, all that is still in it ended once this is let go.
struct Group(libc::pid_t);

impl Drop for Group {
    fn drop(&mut self) {
        // A group that has ended already is no one's to end.
        unsafe { libc::kill(-self.0, libc::SIGKILL) };
    }
}

/// Run the install script: show what it prints and how far it says it is,
/// keep all it asks for and writes in the log, and give how it ended and
/// whether it asked for the cache partition to be erased after. What it
/// leaves running is ended with it.
fn run_binary(ctx: &Context, private_mounts: bool, system: Option<RaphaelSystem>, magisk: bool, scratch: Option<&InstallScratch>) -> Result<(i32, bool)> {
    let system = system.map(|system| -> Result<_> {
        let logical = CString::new(system.logical.as_os_str().as_encoded_bytes())?;
        let backing = CString::new(system.backing.as_os_str().as_encoded_bytes())?;
        Ok((logical, backing))
    }).transpose()?;
    let mut log = File::create(SCRIPT_LOG).with_context(|| format!("create {SCRIPT_LOG}"))?;
    ensure!((!magisk && scratch.is_none()) || private_mounts, "legacy installer staging requires a private mount namespace");
    let stage = if magisk {
        let mounted = |name: &'static str| -> Result<Option<&'static Path>> {
            let path = Path::new(name);
            Ok(skyward_block::mount::is_mount_point(path)?.then_some(path))
        };
        ExecutableStage::magisk(mounted("/data")?, mounted("/cache")?)?
    } else {
        None
    };
    if let Some(stage) = &stage {
        writeln!(log, "[installer-only executable view: {}]", stage.path().to_string_lossy())?;
    }
    let (requests_read, requests_write) = pipe()?;
    let (output_read, output_write) = pipe()?;
    let fd = requests_write.as_raw_fd();
    let scratch_mount = scratch.map(InstallScratch::mount);
    let mut command = std::process::Command::new(BINARY);
    command.args([API_VERSION, &fd.to_string(), fuse::PACKAGE]);
    // A script started again after a restart cut it off is told so, as
    // Android's own recovery tells it, to pick up where it was.
    if ctx.origin == (Origin::Asked { retry: true }) {
        command.arg(RETRY);
    }
    command
        .current_dir("/")
        .env("PATH", SCRIPT_PATH)
        .stdin(Stdio::null())
        .stdout(Stdio::from(output_write.try_clone().context("share the script's output")?))
        .stderr(Stdio::from(output_write));
    if magisk {
        command.env("KEEPFORCEENCRYPT", "true");
    }
    // The script keeps its end of the request pipe across exec, makes files
    // as Android's recovery has it make them, and leads a process group of
    // its own, for what it leaves running to be ended with it.
    unsafe {
        command.pre_exec(move || {
            libc::umask(0o022);
            if libc::setpgid(0, 0) == -1 || libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            // Keep the recovery's /data and vendor mounts when a legacy
            // installer unmounts them. Inherit the mounts (including the
            // FUSE package), but stop propagation in both directions.
            if private_mounts {
                if libc::unshare(libc::CLONE_NEWNS) == -1 {
                    return Err(io::Error::last_os_error());
                }
                if libc::mount(
                    std::ptr::null(),
                    c"/".as_ptr(),
                    std::ptr::null(),
                    libc::MS_REC | libc::MS_PRIVATE,
                    std::ptr::null(),
                ) == -1 {
                    return Err(io::Error::last_os_error());
                }
                // Magisk finds system through the unsuffixed by-name links.
                // Bind over their common target inside this namespace only.
                if let Some((logical, backing)) = &system
                    && libc::mount(logical.as_ptr(), backing.as_ptr(), std::ptr::null(), libc::MS_BIND, std::ptr::null()) == -1
                {
                    return Err(io::Error::last_os_error());
                }
                if let Some(stage) = &stage {
                    stage.enter()?;
                }
                if let Some(scratch) = &scratch_mount {
                    scratch.enter()?;
                }
            }
            Ok(())
        });
    }
    let mut child = command.spawn().with_context(|| format!("start {BINARY}"))?;
    let group = Group(child.id() as libc::pid_t);
    ctx.send(Event::Running);
    // The outputs close once only the script and what it runs hold them.
    drop(command);
    drop(requests_write);

    let (tx, rx) = mpsc::channel();
    let output_tx = tx.clone();
    // Neither reader is waited for: what the script leaves running may
    // hold its outputs open past its end.
    thread::spawn(move || {
        lines(File::from(requests_read), |line| {
            let said = script::parse(line).map_or_else(|| Said::Unknown(line.to_string()), Said::Request);
            let _ = tx.send(said);
            Ok(())
        })
    });
    thread::spawn(move || {
        lines(File::from(output_read), |line| {
            let _ = output_tx.send(Said::Output(line.to_string()));
            Ok(())
        })
    });

    let started = Instant::now();
    let mut bar = Bar::default();
    let thousandths = |bar: &Bar| bar.share(started.elapsed()).map(|share| (share * 1000.0).round() as u16);
    let (mut shown, mut told) = (None, Instant::now());
    let mut wipe_cache = false;
    let mut ended = None;
    let mut others_ended = false;
    loop {
        match rx.recv_timeout(PROGRESS_EVERY) {
            // An empty line only ends the one before it, in the recoveries
            // these scripts are written for.
            Ok(Said::Request(Request::Print(text))) if text.is_empty() => {}
            Ok(Said::Request(Request::Print(text))) => {
                writeln!(log, "{text}").context("write the log")?;
                ctx.send(Event::Print(text));
            }
            Ok(Said::Request(Request::WipeCache)) => {
                writeln!(log, "[asked for the cache partition to be erased after]").context("write the log")?;
                wipe_cache = true;
            }
            Ok(Said::Request(Request::Log(text))) => writeln!(log, "{text}").context("write the log")?,
            Ok(Said::Request(Request::Other(what))) => writeln!(log, "[asked for {what}]").context("write the log")?,
            Ok(Said::Request(moving)) => bar.hear(&moving, started.elapsed()),
            Ok(Said::Unknown(line)) => writeln!(log, "[unknown request] {line}").context("write the log")?,
            Ok(Said::Output(line)) => writeln!(log, "{line}").context("write the log")?,
            Err(RecvTimeoutError::Timeout) => {}
            // Every output has closed: the script, and all it ran, are done.
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if let Some(now) = thousandths(&bar).filter(|&now| shown != Some(now) && told.elapsed() >= PROGRESS_EVERY) {
            shown = Some(now);
            told = Instant::now();
            ctx.send(Event::Progress(Stage::Script { thousandths: now }));
        }
        if ended.is_none() {
            ended = child.try_wait().context("see whether the install script has ended")?.map(|status| (status, Instant::now()));
        }
        if let Some((_, at)) = ended {
            if at.elapsed() >= LINGER && !others_ended {
                unsafe { libc::kill(-group.0, libc::SIGKILL) };
                others_ended = true;
            }
            if at.elapsed() >= LINGER * 2 {
                writeln!(log, "[a program the script ran still holds its output, and is left]").context("write the log")?;
                break;
            }
        }
    }
    // Where the script got last, which telling the screen at most so often
    // may have held back.
    if let Some(last) = thousandths(&bar).filter(|&last| shown != Some(last)) {
        ctx.send(Event::Progress(Stage::Script { thousandths: last }));
    }
    let status = match ended {
        Some((status, _)) => status,
        None => child.wait().context("wait for the install script")?,
    };
    writeln!(log, "[ended: {status}]").context("write the log")?;
    Ok((status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0)), wipe_cache))
}

/// Take away what the script mounted and left mounted, the latest first,
/// and undo how the slot's partitions were mapped for it; and mount
/// /metadata again as the recovery keeps it, for a script that took it
/// away.
#[cfg(feature = "ab")]
fn clean_up(before: &[(i32, PathBuf)], mapped: &SlotMaps) -> Result<()> {
    let kept: HashSet<i32> = before.iter().map(|(id, _)| *id).collect();
    for (_, point) in skyward_block::mount::mount_ids()?.into_iter().rev().filter(|(id, _)| !kept.contains(id)) {
        skyward_block::mount::umount_detach(&point)?;
    }
    skyward_vab::unmap_slot(mapped)?;
    remount_metadata()
}

/// What the phone tells the computer it is.
fn banner(mode: &str) -> Vec<u8> {
    let p = |name| prop(name).unwrap_or_default();
    adb::banner(mode, &p("ro.product.name"), &p("ro.product.model"), &p("ro.product.device"))
}

fn failed(e: anyhow::Error) -> Outcome {
    Outcome::Failed(Failure::Error(format!("{e:#}")))
}

/// A pipe, both ends closed on exec.
fn pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error()).context("make a pipe");
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null;

    fn mount_fixture(path: &std::ffi::CStr, fs: &std::ffi::CStr, flags: libc::c_ulong) -> io::Result<()> {
        let options = if fs == c"tmpfs" { c"mode=0700,size=4m" } else { c"mode=0700" };
        if unsafe { libc::mount(fs.as_ptr(), path.as_ptr(), fs.as_ptr(), flags, options.as_ptr().cast()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires root in an Android Recovery with mount namespaces"]
    fn android_installer_limits_exec_to_magisk_data_or_cache() -> Result<()> {
        const FIXTURE: &str = "SKYWARD_TEST_INSTALLER_PRIVATE_FIXTURE";
        let noexec = libc::MS_NOEXEC | libc::MS_NOSUID | libc::MS_NODEV;
        if std::env::var_os(FIXTURE).is_none() {
            let executable = File::open(std::env::current_exe()?)?;
            let mut test = std::process::Command::new(format!("/proc/self/fd/{}", executable.as_raw_fd()));
            test.env(FIXTURE, "1").args(["--ignored", "--exact", "run::tests::android_installer_limits_exec_to_magisk_data_or_cache", "--nocapture"]);
            unsafe {
                test.pre_exec(move || {
                    if libc::fcntl(executable.as_raw_fd(), libc::F_SETFD, 0) != 0
                        || libc::unshare(libc::CLONE_NEWNS) != 0
                        || libc::mount(null(), c"/".as_ptr(), null(), libc::MS_REC | libc::MS_PRIVATE, null()) != 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    mount_fixture(c"/data", c"ramfs", noexec)?;
                    for (path, flags) in [(c"/cache", noexec), (c"/tmp", libc::MS_NOSUID | libc::MS_NODEV),
                        (c"/skyward/run", noexec)] {
                        mount_fixture(path, c"tmpfs", flags)?;
                    }
                    Ok(())
                });
            }
            ensure!(test.status().context("start the isolated installer test")?.success(), "isolated installer test failed");
            return Ok(());
        }

        for (path, expected) in [(c"/data", 0x858458f6_u32), (c"/cache", 0x01021994), (c"/tmp", 0x01021994), (c"/skyward/run", 0x01021994)] {
            let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
            ensure!(unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) == 0 && stat.assume_init().f_type as u32 == expected },
                "installer tests require a RAM mount at {}", path.to_string_lossy());
        }

        let (events, told) = skyward_sys::worker::telling()?;
        let (_send, commands) = mpsc::channel();
        let ctx = Context { events, commands, shared: Arc::new(Shared::default()), detach: None, options: Options::default(), origin: Origin::File, write_guard: Arc::default() };
        let write_script = |script| -> Result<()> {
            fs::write(BINARY, script)?;
            fs::set_permissions(BINARY, fs::Permissions::from_mode(0o755))?;
            Ok(())
        };
        write_script("#!/system/bin/sh\nmkdir -p /data/adb || exit 10\ncp /system/bin/toybox /data/adb/toybox || exit 11\nexec /data/adb/toybox true\n")?;
        assert_eq!(run_binary(&ctx, true, None, false, None)?, (126, false));
        assert!(!fs::read_to_string(SCRIPT_LOG)?.contains("installer-only executable view"));

        fs::copy("/system/bin/toybox", "/data/toybox")?;
        write_script("#!/system/bin/sh\n[ \"$KEEPFORCEENCRYPT\" = true ] || exit 12\n/data/adb/toybox true || exit 13\n/data/toybox true\n[ \"$?\" -eq 126 ]\n")?;
        assert_eq!(run_binary(&ctx, true, None, true, None)?, (0, false));
        assert!(fs::read_to_string(SCRIPT_LOG)?.contains("[installer-only executable view: /data/adb]"));
        assert_eq!(std::process::Command::new("/data/adb/toybox").arg("true").status().unwrap_err().raw_os_error(), Some(libc::EACCES));

        assert_eq!(unsafe { libc::mount(null(), c"/data".as_ptr(), null(), libc::MS_REMOUNT | libc::MS_RDONLY | noexec, null()) }, 0);
        assert!(!Path::new("/cache/data_adb").exists());
        write_script("#!/system/bin/sh\n[ \"$KEEPFORCEENCRYPT\" = true ] || exit 14\ncp /system/bin/toybox /cache/data_adb/toybox || exit 15\nexec /cache/data_adb/toybox true\n")?;
        let cache_outcome = run_binary(&ctx, true, None, true, None)?;
        let cache_log = fs::read_to_string(SCRIPT_LOG)?;
        assert_eq!(cache_outcome, (0, false), "{cache_log}");
        assert!(cache_log.contains("[installer-only executable view: /cache/data_adb]"));
        assert_eq!(std::process::Command::new("/cache/data_adb/toybox").arg("true").status().unwrap_err().raw_os_error(), Some(libc::EACCES));

        mount_fixture(c"/data", c"tmpfs", noexec)?;
        assert_eq!(run_binary(&ctx, true, None, true, None)?, (0, false));
        assert!(fs::read_to_string(SCRIPT_LOG)?.contains("[installer-only executable view: /cache/data_adb]"));
        assert!(!Path::new("/data/adb").exists());
        assert!(told.take().contains(&Event::Running));
        Ok(())
    }
}
