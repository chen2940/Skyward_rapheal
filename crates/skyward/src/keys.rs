//! The phone's own programs that use the keys its secure world keeps.
//! Which they are and how each is started is read from the installed
//! system's own partitions, as its init and its service directories read
//! them, so no phone is told of them by hand, and a system that names them
//! otherwise after an update is followed as it is.

use anyhow::{Context, Result};
#[cfg(feature = "ab")]
use skyward_config::Service;
#[cfg(feature = "ab")]
use skyward_programs::naming::{self, Does};
#[cfg(feature = "ab")]
use skyward_programs::phone::{self, Partition, Phone, PARTITIONS};
#[cfg(feature = "ab")]
use skyward_programs::secure::{self, Driver, Step};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;
#[cfg(feature = "ab")]
use std::path::PathBuf;
#[cfg(feature = "ab")]
use std::time::Duration;

use skyward_crypto::keymaster::DEVICE as LEGACY_KEYMASTER;
const LEGACY_GATEKEEPER: &str = "android.hardware.gatekeeper@1.0::IGatekeeper";
const LEGACY_INSTANCE: &str = "default";

pub fn report_legacy() -> Result<()> {
    let entries = skyward_block::fstab::read("/data")?;
    anyhow::ensure!(skyward_crypto::encryption::legacy_qti_ice(&entries), "the mounted vendor fstab does not describe /data with fileencryption=ice,wrappedkey");
    println!("/data: legacy Qualcomm ICE (wrapped keys)");
    report_qsee_environment();
    let hardware = skyward_binder::driver::Binder::hardware().context("open hwbinder; the stock HIDL services cannot be reached without it")?;
    let registered = skyward_binder::hidl::names(&hardware).context("query hwservicemanager")?;
    let mut ready = true;
    for descriptor in ["vendor.qti.hardware.qseecom@1.0::IQSEECom", LEGACY_KEYMASTER, LEGACY_GATEKEEPER] {
        let interface = format!("{descriptor}/{LEGACY_INSTANCE}");
        let found = registered.contains(&interface);
        ready &= found;
        println!("{interface}: {}", if found { "registered" } else { "not registered" });
    }
    anyhow::ensure!(ready, "one or more stock HIDL services are unavailable");

    let keymaster = skyward_binder::hidl::find(&hardware, LEGACY_KEYMASTER, LEGACY_INSTANCE)?.context("stock Keymaster stopped after registration")?;
    let info = keymaster.transact(1, &skyward_binder::hidl::Message::call(LEGACY_KEYMASTER)).context("call Keymaster 4.0 getHardwareInfo")?;
    let level = skyward_binder::hidl::security_level(info.bytes()).context("read Keymaster 4.0 hardware information")?;
    anyhow::ensure!(level == 1, "expected the default Keymaster to use the TEE (security level 1), found {level}");
    println!("Keymaster 4.0: getHardwareInfo answered from the TEE");

    let gatekeeper = skyward_binder::hidl::find(&hardware, LEGACY_GATEKEEPER, LEGACY_INSTANCE)?.context("stock Gatekeeper stopped after registration")?;
    let descriptor = skyward_binder::hidl::describes(&gatekeeper)?;
    anyhow::ensure!(descriptor == LEGACY_GATEKEEPER, "unexpected Gatekeeper interface: {descriptor}");
    println!("Gatekeeper 1.0: interfaceDescriptor answered");
    Ok(())
}

pub fn probe_legacy_data(mount: &Path) -> Result<()> {
    use skyward_crypto::{keymaster::Keymaster, legacy_ice};
    anyhow::ensure!(mount.is_absolute() && mount != Path::new("/data"), "use a dedicated absolute mount point");
    let hardware = skyward_binder::driver::Binder::hardware()?;
    let service = Keymaster::open(&hardware)?;
    service.initialize_hmac(&hardware)?;
    println!("Keymaster 4.0 completed HMAC initialization");
    let device = legacy_ice::mount_read_only(mount)?;
    let result = (|| {
        println!("Mounted {} read-only", device.display());
        legacy_ice::open_shared(&service, mount)?;
        println!("Installed the shared fscrypt v1 key matching the recorded descriptor");
        let users = legacy_ice::open_user_de(&service, mount)?;
        println!("Installed device-encrypted keys for users {users:?}");
        Ok(())
    })();
    let closed = skyward_block::mount::umount(mount);
    result.and(closed)
}

/// Report the device nodes and service properties needed by QSEE. Reading
/// node metadata follows symlinks without opening any partition.
fn report_qsee_environment() {
    for (path, kind) in [
        ("/dev/qseecom", "character"),
        ("/dev/ion", "character"),
        ("/dev/block/bootdevice/by-name/ssd", "block"),
    ] {
        match std::fs::metadata(path) {
            Ok(node) => {
                let device_type = node.file_type();
                let valid = match kind {
                    "block" => device_type.is_block_device(),
                    _ => device_type.is_char_device(),
                };
                if valid {
                    println!("{path}: {:04o} uid={} gid={}", node.mode() & 0o7777, node.uid(), node.gid());
                } else {
                    println!("{path}: not a {kind} device");
                }
            }
            Err(error) => println!("{path}: {error}"),
        }
    }
    for property in ["hwservicemanager.ready", "init.svc.qseecomd", "vendor.sys.listeners.registered", "sys.listeners.registered"] {
        println!("{property}: {}", skyward_sys::prop(property).as_deref().unwrap_or("unset"));
    }
}

/// What the partitions of an installed system say that the recovery acts
/// on.
#[cfg(feature = "ab")]
pub struct Found {
    /// Every service of the newer kind the phone describes: what its own
    /// service directory takes from the programs that register them, and
    /// what the recovery's is told of, so that each of the phone's
    /// programs registers there all it registers on the phone.
    pub described: Vec<String>,
    /// What to do to use the phone's keys, in order, or why the partitions
    /// do not say.
    pub steps: Result<Vec<Step>>,
}

/// What the partitions of the slot's installed system say. Which build of
/// the hardware a partition describes the phone's init may name itself as
/// the phone starts; where it does and the build has no name yet, the
/// recovery names it first, as the phone's scripts have init name it, and
/// reads the partitions as the phone so named.
///
/// `libraries` is where the libraries the phone's partitions were built
/// against are opened, on a phone that carries them as a bundle of their
/// own: each of its programs is given the folder among its own.
#[cfg(feature = "ab")]
pub fn found(slot: skyward_vab::Slot, libraries: Option<&Path>) -> Result<Found> {
    let mut phone = read(slot, libraries)?;
    let unnamed = naming::steps(&phone)?;
    if !unnamed.is_empty() {
        name(&unnamed)?;
        phone = read(slot, libraries)?;
    }
    Ok(Found { described: phone.told_of(), steps: secure::steps(&phone) })
}

/// The phone as the partitions of the slot's installed system describe it,
/// read with the properties its init has as it reads them: the
/// bootloader's, with those the recovery has set beside them as the
/// phone's init sets them, and the installed build's. `libraries` is as
/// [`found`] takes it.
#[cfg(feature = "ab")]
fn read(slot: skyward_vab::Slot, libraries: Option<&Path>) -> Result<Phone> {
    let properties = skyward_info::installed_props(slot)?;
    let mounted = skyward_vab::mounted_partitions(slot)?;
    let mut partitions = Vec::new();
    for name in PARTITIONS {
        let named = format!("{name}{}", slot.suffix());
        let partition = mounted.iter().find(|m| m.partition == named).with_context(|| format!("{named} is not mounted"))?;
        partitions.push(Partition::mounted(name, &partition.mount_point));
    }
    Phone::read(partitions, properties, libraries)
}

/// Do what the phone's init does to name the builds its partitions
/// describe: run each program to its end, and set each property to its
/// value as the properties stand by then, the programs having set theirs.
/// Init goes on however a program ends, and a property whose value names
/// one nobody has set stays unset, as init leaves it.
#[cfg(feature = "ab")]
fn name(does: &[Does]) -> Result<()> {
    for one in does {
        match one {
            Does::Run(program) => {
                let status = crate::services::once(program)?;
                skyward_sys::kmsg(&format!("ran {} {}, which ended: {status}", program.service.path, program.service.args.join(" ")))?;
            }
            Does::Set { name, value } => match phone::expand(value, skyward_sys::prop) {
                Some(value) => {
                    skyward_sys::set_prop(name, &value)?;
                    skyward_sys::kmsg(&format!("{name} is {value}, as the phone's init sets it"))?;
                }
                None => skyward_sys::kmsg(&format!("{name} stays unset, as the phone's init leaves it: nothing has set what {value} names"))?,
            },
        }
    }
    Ok(())
}

/// The programs among `steps`, as the recovery keeps them running.
#[cfg(feature = "ab")]
pub fn programs(steps: &[Step]) -> Vec<Service> {
    secure::programs(steps).into_iter().map(|started| started.service.clone()).collect()
}

/// Whether the recovery serves the secure element service among `steps`.
#[cfg(feature = "ab")]
pub fn serves_elements(steps: &[Step]) -> bool {
    steps.contains(&Step::ServeElements)
}

/// How long a driver may take to have its node made once its module is
/// loaded: it makes its device as it takes its chip up, and ueventd makes
/// the node once the kernel has told it of the device.
#[cfg(feature = "ab")]
const NODE_MADE: Duration = Duration::from_secs(5);

/// Load the module of `driver` from the first of the `modules` folders
/// that has it, wait for the node it makes, and give the node the owner
/// and permissions the phone's own rules give it, which the secure
/// element's service opens it by.
#[cfg(feature = "ab")]
fn drive(driver: &Driver, modules: &[PathBuf]) -> Result<()> {
    for path in skyward_modules::load(modules, &[driver.module.to_string()])? {
        skyward_sys::kmsg(&format!("loaded {}", path.display()))?;
    }
    skyward_sys::wait_file(Path::new(driver.node), NODE_MADE).with_context(|| format!("wait for the node {} makes", driver.module))?;
    skyward_sys::ueventd::apply_to(driver.node)?;
    skyward_sys::kmsg(&format!("{} is given the owner its phone describes", driver.node))
}

/// Do `steps` in order: start each program and wait until it is ready,
/// load the driver of the chip a secure element is in where one stands
/// among them, from the `modules` folders, and serve the secure element
/// service where it stands among them, which is after the secure elements'
/// own services have registered and before the weaver that reaches its
/// secure element through it starts. Each program names every folder its
/// libraries are looked for in.
#[cfg(feature = "ab")]
pub fn start(steps: &[Step], modules: &[PathBuf]) -> Result<()> {
    for step in steps {
        match step {
            Step::Start(program) => crate::services::start(std::slice::from_ref(program.as_ref()), None)?,
            Step::Drive(driver) => drive(driver, modules)?,
            Step::ServeElements => {
                let readers = skyward_omapi::start()?;
                skyward_sys::kmsg(&format!("{} is served, with a reader for each of {} secure elements: {}", skyward_omapi::SERVICE, readers.len(), readers.join(", ")))?;
            }
        }
    }
    Ok(())
}

/// What `steps` are, a line each, as the `keys` command prints them.
#[cfg(feature = "ab")]
pub fn describe(steps: &[Step]) -> Vec<String> {
    let mut lines = Vec::new();
    for step in steps {
        let program = match step {
            Step::Start(program) => program,
            Step::Drive(driver) => {
                lines.push(format!("load {}, which makes {}", driver.module, driver.node));
                continue;
            }
            Step::ServeElements => {
                lines.push(format!("serve {}", skyward_omapi::SERVICE));
                continue;
            }
        };
        let s = &program.service;
        let mut line = format!("start {}", s.path);
        for word in &s.args {
            line.push_str(&format!(" {word}"));
        }
        line.push_str(&format!("\n  as {} in {}", s.user.as_deref().unwrap_or("root"), if s.groups.is_empty() { "root".to_string() } else { s.groups.join(" ") }));
        if !s.capabilities.is_empty() {
            line.push_str(&format!(", keeping {}", s.capabilities.join(" ")));
        }
        for socket in &program.sockets {
            let owner = format!("{}:{}", socket.user.as_deref().unwrap_or("root"), socket.group.as_deref().unwrap_or("root"));
            line.push_str(&format!("\n  with the socket {} ({:?}, {:o}, {owner})", socket.name, socket.kind, socket.mode));
        }
        for (name, value) in &program.environment {
            line.push_str(&format!("\n  with {name}={value}"));
        }
        for ready in s.ready_property.iter().chain(&s.ready_service).chain(&s.ready_hardware_service) {
            line.push_str(&format!("\n  ready with {ready}"));
        }
        for name in &s.registers {
            line.push_str(&format!("\n  registering {name} as well"));
        }
        if program.anew {
            line.push_str("\n  started anew where an earlier recovery service left it running");
        }
        lines.push(line);
    }
    lines
}
