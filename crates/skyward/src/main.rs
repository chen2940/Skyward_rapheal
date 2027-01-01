use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use skyward_config::{ramdisk, DeviceConfig};
use skyward_sys::{bcb, Power};
use std::path::{Path, PathBuf};

#[cfg(target_os = "android")]
mod backup;
#[cfg(any(target_os = "android", test))]
mod backlight;
#[cfg(any(target_os = "android", test))]
mod boot_font;
#[cfg(target_os = "android")]
mod decrypt;
#[cfg(any(target_os = "android", test))]
mod file_archive;
#[cfg(target_os = "android")]
mod filework;
#[cfg(target_os = "android")]
mod haptics;
#[cfg(target_os = "android")]
mod input;
#[cfg(target_os = "android")]
mod keys;
#[cfg(target_os = "android")]
mod partwork;
#[cfg(target_os = "android")]
mod pty;
mod raphael;
#[cfg(any(target_os = "android", test))]
#[allow(unused_imports)]
use raphael::boot as raphael_boot;
#[cfg(any(target_os = "android", test))]
#[allow(unused_imports)]
use raphael::gpt as raphael_gpt;
#[cfg(any(test, target_os = "android"))]
#[allow(unused_imports)]
use raphael::key_profile as raphael_key_profile;
#[cfg(target_os = "android")]
use raphael::keys as raphael_keys;
#[cfg(any(target_os = "android", test))]
#[allow(unused_imports)]
use raphael::layout as raphael_layout;
#[cfg(any(target_os = "android", test))]
#[allow(unused_imports)]
use raphael::parts as raphael_parts;
#[cfg(target_os = "android")]
use raphael::radio as raphael_radio;
#[cfg(target_os = "android")]
use raphael::resize as raphael_resize;
#[cfg(any(target_os = "android", test))]
#[allow(unused_imports)]
use raphael::unmount as raphael_unmount;
#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
mod root_management;
#[cfg(target_os = "android")]
mod readings;
#[cfg(target_os = "android")]
mod relabel;
#[cfg(any(target_os = "android", test))]
mod remembered;
#[cfg(target_os = "android")]
mod secure;
#[cfg(target_os = "android")]
mod settings;
#[cfg(any(target_os = "android", test))]
mod standalone;
#[cfg(any(target_os = "android", test))]
mod retrofit;
#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
mod recovery_cli;
#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
mod recovery_protect;
#[cfg(target_os = "android")]
mod ui;
#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
mod aera;
#[cfg(target_os = "android")]
mod media;
#[cfg(target_os = "android")]
mod updates;
#[cfg(any(target_os = "android", test))]
mod usb_output;
#[cfg(any(target_os = "android", test))]
mod waveform;
#[cfg(target_os = "android")]
mod wipe;
#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
mod wifi_transfer;
#[cfg(target_os = "android")]
mod wlan;

#[derive(Parser)]
#[command(name = "skyward", version = skyward_info::VERSION, about = "Skyward recovery")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print what the About page shows, plus a partition summary.
    Info {
        /// Raphael device configuration, e.g. devices/local/raphael.toml.
        #[arg(long)]
        config: String,
    },
    /// List modules in dependency load order from a source directory.
    Modules {
        #[arg(long, default_value = "/vendor/lib/modules")]
        source: String,
    },
    /// Load kernel modules and their dependencies from the configured
    /// sources; with no names, the configuration's own list.
    Load {
        #[arg(long, default_value = "/skyward/device.toml")]
        config: String,
        names: Vec<String>,
    },
    /// Run as the recovery service (what init starts as /system/bin/recovery).
    Recovery,
    /// Reboot through init: system, recovery, fastboot, bootloader, edl, or
    /// off.
    Reboot { target: String },
    /// Print the bootloader control block in misc.
    Bcb,
    /// Print the logical partition metadata in super.
    Lp {
        /// The super partition, or an image of its start.
        #[arg(long = "super", default_value = "/dev/block/by-name/super")]
        super_dev: PathBuf,
        /// LP metadata slot, defaults to 0.
        #[arg(long)]
        slot: Option<u32>,
    },
    /// Tell what a package or image is, the way the installer reads it.
    Identify { file: PathBuf },
    /// Preview Raphael A-only multi-Android groups without modifying the disk.
    #[cfg(target_os = "android")]
    MultiAndroidPlan {
        /// Capacity of the secondary userdata in GiB.
        #[arg(long)]
        secondary_data_gib: u64,
        /// Check this ROM ZIP along with the device's installation prerequisites.
        #[arg(long)]
        package: Option<PathBuf>,
        /// Size of the secondary System in GiB. Defaults to the ROM's, or the primary's for installer ZIPs.
        #[arg(long)]
        system_gib: Option<u64>,
        /// Size of the secondary Vendor in GiB.
        #[arg(long)]
        vendor_gib: Option<u64>,
    },
    /// Discard all a block device holds and write zeros over its start, as
    /// a factory reset erases the data partition.
    #[cfg(target_os = "android")]
    Discard { device: PathBuf },
    /// Make a filesystem on a block device, f2fs or ext4, as a factory
    /// reset makes /metadata afresh.
    #[cfg(target_os = "android")]
    Mkfs { device: PathBuf, filesystem: String },
    /// Report legacy ICE and HIDL readiness without mounting or unlocking /data.
    #[cfg(target_os = "android")]
    LegacyKeys,
    /// Verify the stock Keymaster and install device-encrypted keys on read-only userdata.
    #[cfg(target_os = "android")]
    LegacyData {
        /// A dedicated mount point for the stock userdata partition.
        #[arg(long)]
        mount: PathBuf,
        /// Also verify the owner's automatic credential-encrypted unlock.
        #[arg(long)]
        check_ce: bool,
    },
    /// List the display connectors, their modes, CRTCs and planes.
    #[cfg(target_os = "android")]
    Kms {
        #[arg(long, default_value = "/dev/dri/card0")]
        card: String,
    },
    /// Test the vibration motor with a click, screen-off ticks, or a pulse.
    #[cfg(target_os = "android")]
    Haptic {
        #[arg(long, default_value = "/skyward/device.toml")]
        config: String,
        /// Where on the strength slider, from 0 at its left end to 1 at its
        /// right.
        #[arg(long, default_value_t = skyward_ui::app::SLIDER_START)]
        position: f32,
        /// Play the ticks of the screen going off instead of the click.
        #[arg(long)]
        ticks: bool,
        /// Play a single constant pulse on a legacy qti-haptics motor.
        #[arg(long, value_parser = clap::value_parser!(u16).range(20..=500), conflicts_with = "ticks")]
        pulse_ms: Option<u16>,
    },
    /// Save what the panel shows, as raw RGBA files cap-000.rgba onwards.
    #[cfg(target_os = "android")]
    Capture {
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        count: u32,
        /// Pause between captures, in milliseconds.
        #[arg(long, default_value_t = 100)]
        interval: u64,
        #[arg(long, default_value = "/dev/dri/card0")]
        card: String,
    },
    /// Set the system clock from the RTC and the offset Android keeps on
    /// persist, as the recovery does when it starts, and print the time in
    /// China, whose zone the clock keeps until the installed system's is
    /// known or another is chosen.
    #[cfg(target_os = "android")]
    Clock,
    /// Say whether a service has registered with the phone's service
    /// directory, such as android.hardware.security.keymint.IKeyMintDevice/default.
    #[cfg(target_os = "android")]
    Service { name: String },
    /// Report the phone's key service and, given a key directory Android
    /// wrote, unwrap the key it holds and say how long it is.
    #[cfg(target_os = "android")]
    Keymint {
        #[arg(long, default_value = "/metadata/vold/metadata_encryption/key")]
        key: PathBuf,
        /// Report instead what the key service keeps under this name, such
        /// as profile_key_name_decrypt_999.
        #[arg(long)]
        alias: Option<String>,
    },
    /// Say what the phone's credential service answers, which takes no
    /// credential and changes nothing.
    #[cfg(target_os = "android")]
    Gatekeeper,
    /// Say what the phone's weaver says of itself, which reads no slot and
    /// changes nothing.
    #[cfg(target_os = "android")]
    Weaver,
    /// Open the data partition with the key the phone keeps for it, check
    /// it and mount it writable as the phone does, and open each user's
    /// files that open; the owner's shared storage then shows at /sdcard.
    #[cfg(target_os = "android")]
    Data {
        /// What a user would type at their screen lock, where one is set.
        /// A wrong one is counted against that user by the phone's secure
        /// world, the same as a wrong try on the screen itself.
        #[arg(long)]
        credential: Option<String>,
        /// Close the data partition instead, as a factory reset does before
        /// it erases it: every other program holding it ends first.
        #[arg(long, conflicts_with = "credential")]
        close: bool,
    },
    /// Drive the panel and touchscreen with the recovery UI.
    #[cfg(target_os = "android")]
    Ui {
        #[arg(long, default_value = "/skyward/device.toml")]
        config: std::path::PathBuf,
        #[arg(long, default_value = "/skyward/MiSansVF.ttf")]
        font: std::path::PathBuf,
        /// The terminal's monospaced typeface.
        #[arg(long, default_value = "/skyward/KirkMono-Regular.ttf")]
        mono: std::path::PathBuf,
        /// Open on the unlock page instead of the home page.
        #[arg(long)]
        unlock: bool,
        /// After each frame, also write it as raw RGBA to this file.
        #[arg(long)]
        dump: Option<std::path::PathBuf>,
    },
}

fn main() -> Result<()> {
    // init starts the recovery service by path with no arguments.
    let started_as = std::env::args_os().next().unwrap_or_default();
    let name = Path::new(&started_as).file_name().unwrap_or_default();
    if name == "recovery" {
        return recovery();
    }
    // Install scripts run the commands linked to this binary by their names.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(target_os = "android")]
    if name == "twrp" {
        return recovery_cli::run("twrp", &args);
    }
    #[cfg(target_os = "android")]
    if name == "skyward" && ramdisk::in_recovery() {
        if let [command, dev_args @ ..] = args.as_slice() && command == "dev" {
            return run_developer(Cli::parse_from(
                std::iter::once(std::ffi::OsStr::new("skyward dev"))
                    .chain(dev_args.iter().map(std::ffi::OsString::as_os_str)),
            ));
        }
        return recovery_cli::run("skyward", &args);
    }
    if let Some(code) = skyward_install::commands::run(name, &args) {
        std::process::exit(code);
    }
    run_developer(Cli::parse())
}

fn run_developer(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Info { config } => info(&config),
        Cmd::Modules { source } => modules(&source),
        Cmd::Load { config, names } => {
            let cfg = DeviceConfig::load(&config)?;
            let names = if names.is_empty() { cfg.modules.load.clone() } else { names };
            for path in load_modules(&cfg, &names)? {
                println!("{}", path.display());
            }
            Ok(())
        }
        Cmd::Recovery => recovery(),
        Cmd::Reboot { target } => {
            let p = Power::parse(&target).ok_or_else(|| anyhow!("unknown target {target:?}"))?;
            skyward_sys::power(p)
        }
        Cmd::Bcb => {
            let b = bcb::read(&bcb::misc())?;
            println!("command = {:?}", b.command);
            println!("args    = {:?}", b.args);
            println!("request = {:?}", b.request());
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Discard { device } => skyward_block::erase::discard(&device),
        #[cfg(target_os = "android")]
        Cmd::Mkfs { device, filesystem } => skyward_block::erase::make(&device, &filesystem, &[], false),
        Cmd::Lp { super_dev, slot } => lp(&super_dev, slot),
        Cmd::Identify { file } => identify(&file),
        #[cfg(target_os = "android")]
        Cmd::MultiAndroidPlan { secondary_data_gib, package, system_gib, vendor_gib } => {
            let cfg = DeviceConfig::load(Path::new("/").join(ramdisk::CONFIG))?;
            check_profile(&cfg)?;
            anyhow::ensure!(ramdisk::in_recovery() && cfg.raphael_dual_layout, "Raphael dual-layout Recovery is required");
            anyhow::ensure!(std::env::var_os(ramdisk::INSTALLER_MOUNT_NAMESPACE).is_none(), "run the plan from Recovery, outside an installer");
            let plan = if let Some(package) = package {
                let gib = |value: Option<u64>| value.map(|gib| gib.checked_mul(1 << 30).context("size overflow")).transpose();
                let capacity = raphael_resize::multi_android_preflight(&package, secondary_data_gib, [gib(system_gib)?, gib(vendor_gib)?])?;
                serde_json::json!({
                    "read_only": true,
                    "primary_data_before_bytes": capacity.primary_free_before,
                    "primary_data_after_bytes": capacity.primary_free_after,
                    "transaction_bytes": capacity.group_bytes,
                    "primary_data_free_before_bytes": capacity.primary_free_before,
                    "primary_data_free_after_bytes": capacity.primary_free_after,
                    "group_bytes": capacity.group_bytes,
                    "slot": capacity.slot,
                    "system_bytes": capacity.system_bytes,
                    "vendor_bytes": capacity.vendor_bytes,
                    "script": capacity.script,
                    "notes": capacity.notes,
                    "system_bytes": capacity.system_bytes,
                    "vendor_bytes": capacity.vendor_bytes,
                    "runs_zip_installer": capacity.script,
                    "notes": capacity.notes,
                })
            } else {
                raphael_resize::multi_android_plan(secondary_data_gib)?
            };
            println!("{}", serde_json::to_string_pretty(&plan)?);
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::LegacyKeys => keys::report_legacy(),
        #[cfg(target_os = "android")]
        Cmd::LegacyData { mount, check_ce } => keys::probe_legacy_data(&mount, check_ce),
        #[cfg(target_os = "android")]
        Cmd::Kms { card } => {
            print!("{}", skyward_ui::surface::kms::report(&card)?);
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Haptic { config, position, ticks, pulse_ms } => {
            let haptics = DeviceConfig::load(&config)?.haptics.context("the configuration describes no vibration motor")?;
            match pulse_ms {
                Some(ms) => haptics::probe_pulse(&haptics, position, ms),
                None => haptics::probe(&haptics, position, ticks),
            }
        }
        #[cfg(target_os = "android")]
        Cmd::Capture { out, count, interval, card } => {
            std::fs::create_dir_all(&out).with_context(|| format!("create {}", out.display()))?;
            for i in 0..count {
                let t0 = std::time::Instant::now();
                let c = skyward_ui::surface::kms::capture(&card)?;
                let path = out.join(format!("cap-{i:03}.rgba"));
                std::fs::write(&path, &c.data).with_context(|| format!("write {}", path.display()))?;
                println!("{} {}x{} in {} ms", path.display(), c.w, c.h, t0.elapsed().as_millis());
                std::thread::sleep(std::time::Duration::from_millis(interval));
            }
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Clock => {
            let ms = skyward_sys::clock::set_from_rtc()?;
            let china = skyward_ui::app::listed(skyward_ui::app::FIRST_ZONE).context("the first zone is one listed")?;
            println!("{}", skyward_ui::fmt::datetime(skyward_ui::Lang::En, (ms / 1000) as i64, skyward_ui::fmt::rules(china)));
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Service { name } => {
            let binder = skyward_binder::driver::Binder::open()?;
            let described = if skyward_binder::service::declared(&binder, &name)? { "described" } else { "not described" };
            let running = match skyward_binder::service::find(&binder, &name)? {
                Some(_) => "registered",
                None => "not registered",
            };
            println!("{name} is {described} and {running}");
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Keymint { key, alias } => {
            let binder = skyward_binder::driver::Binder::open()?;
            let service = skyward_crypto::keymint::KeyMint::open(&binder)?;
            let hw = service.hardware()?;
            println!("keymint {} version {} at security level {} by {}", hw.name, hw.version, hw.security_level, hw.author);
            if let Some(alias) = alias {
                let held = skyward_crypto::keystore2::key_blob(Path::new(skyward_crypto::keystore2::DATABASE), &alias)?;
                println!("{alias} is a key of {} bytes", held.len());
                for (tag, value) in service.authorizations(&held, &[])? {
                    println!("  tag {tag} = {value} ({value:#x})");
                }
                match service.usable(&held, &[]) {
                    Ok(()) => println!("the key service unwraps it and will use it"),
                    Err(e) => println!("the key service will not use it: {e:#}"),
                }
                return Ok(());
            }
            let stored = skyward_crypto::keystore::StoredKey::load(&key)?;
            for (tag, value) in stored.authorizations(&service)? {
                println!("  tag {tag} = {value}");
            }
            let raw = stored.unwrap(skyward_crypto::keystore::Unwrap::Hardware(&service))?;
            println!("{} holds a key of {} bytes", key.display(), raw.len());
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Gatekeeper => {
            let (binder, hardware) = (skyward_binder::driver::Binder::open()?, skyward_binder::driver::Binder::hardware()?);
            let gatekeeper = skyward_crypto::gatekeeper::Gatekeeper::open(&binder, &hardware)?;
            println!("the credential service answers for {}", gatekeeper.serves()?);
            match gatekeeper.version() {
                Ok(Some(version)) => println!("it serves version {version} of that interface"),
                Ok(None) => println!("it numbers its version in its own name"),
                Err(e) => println!("it will not say which version it serves: {e:#}"),
            }
            // A credential belonging to no one, which the secure world
            // cannot recognise and counts against nobody. What comes back
            // says whether the service takes a check at all, apart from
            // whether it recognises what it is given.
            match gatekeeper.verify(NOBODY, &[], &[]) {
                Ok(_) => println!("it took a credential belonging to no one"),
                Err(e) => println!("asked about a credential belonging to no one it says: {e:#}"),
            }
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Weaver => {
            let binder = skyward_binder::driver::Binder::open()?;
            let c = skyward_crypto::weaver::Weaver::open(&binder)?.config()?;
            println!("the weaver has {} slots, keeps keys of {} bytes and values of {} bytes", c.slots, c.key_bytes, c.value_bytes);
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Data { close: true, .. } => {
            wipe::release_data()?;
            println!("the data partition is closed");
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Data { credential, close: false } => {
            use skyward_crypto::data;
            let binder = skyward_binder::driver::Binder::open()?;
            // A partition the phone's table has encrypted in no way opens
            // with no key service.
            let service = match data::keyed()? {
                true => Some(skyward_crypto::keymint::KeyMint::open(&binder)?),
                false => None,
            };
            let opening = data::open_without_credential(service.as_ref(), false)?;
            match &opening.mounted {
                Some(mounted) => {
                    if let Some(checked) = &mounted.checked {
                        print!("{}", checked.said);
                        println!("the check of {} ended with {}", mounted.mapped.display(), checked.status);
                    }
                    println!("{} holds {} at {}", mounted.mapped.display(), mounted.filesystem, data::MOUNT);
                }
                None => println!("{} is mounted already", data::MOUNT),
            }
            let mut closed = opening.closed;
            let asked = closed.iter().find(|c| !c.made_up).map(|c| c.user);
            if let (Some(credential), Some(user), Some(service)) = (&credential, asked, &service) {
                closed = data::unlock(service, &closed, user, credential.as_bytes())?;
            }
            for c in &closed {
                match &c.why {
                    Some(why) => println!("user {}'s own files stay closed: {why}", c.user),
                    None => println!("user {}'s own files stay closed", c.user),
                }
            }
            if closed.is_empty() {
                println!("every user's own files can be read");
            }
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Ui { config, font, mono, unlock, dump } => {
            let cfg = DeviceConfig::load(&config)?;
            let _raphael_keys = raphael_keys::Services::for_device(&cfg);
            let start = if unlock { skyward_ui::app::Screen::Decrypt } else { skyward_ui::app::Screen::Home };
            // The programs the recovery service started for the phone's
            // keys are read from the partitions again, as it read them;
            // where they do not show, it started none.
            check_profile(&cfg)?;
            let programs = cfg.services.clone();
            ui::run(&cfg, &programs, &font, &mono, bcb::Request::default(), start, dump.as_deref())
        }
    }
}

fn check_profile(cfg: &DeviceConfig) -> Result<()> {
    anyhow::ensure!(cfg.device.codename == "raphael", "this build only supports Raphael");
    Ok(())
}

fn lp(super_dev: &Path, slot: Option<u32>) -> Result<()> {
    let slot = match slot {
        Some(n) => n,
        None => 0,
    };
    let md = skyward_lp::read(super_dev, slot)?;
    let g = md.geometry;
    println!("slot {slot}: version {}.{}, flags {:#x}", md.major_version, md.minor_version, md.header_flags);
    println!(
        "geometry: {} metadata slots of {} bytes, logical block {} bytes",
        g.metadata_slot_count, g.metadata_max_size, g.logical_block_size
    );
    for d in &md.damaged {
        println!("damaged: {d}");
    }
    for d in &md.block_devices {
        println!(
            "device {}: first sector {}, {} bytes, alignment {} offset {}",
            d.partition_name, d.first_logical_sector, d.size, d.alignment, d.alignment_offset
        );
    }
    for gr in &md.groups {
        println!("group {}: max {} bytes", gr.name, gr.maximum_size);
    }
    for p in &md.partitions {
        println!(
            "partition {} group {} attributes {:#x}, {} bytes",
            p.name, md.groups[p.group].name, p.attributes, p.bytes()
        );
        let mut start = 0;
        for e in &p.extents {
            let end = start + e.sectors() - 1;
            match *e {
                skyward_lp::Extent::Linear { device, sector, .. } => {
                    println!("  {start} .. {end} linear {} {sector}", md.block_devices[device].partition_name)
                }
                skyward_lp::Extent::Zero { .. } => println!("  {start} .. {end} zero"),
            }
            start = end + 1;
        }
    }
    Ok(())
}

/// The folders of the module sources the configuration lists, in the
/// order a module is looked for in them.
fn module_folders(cfg: &DeviceConfig) -> Result<Vec<PathBuf>> {
    cfg.modules.sources.iter().map(|s| skyward_modules::source_dir(s)).collect()
}

/// Load `names` from the module sources the configuration lists.
fn load_modules(cfg: &DeviceConfig, names: &[String]) -> Result<Vec<PathBuf>> {
    skyward_modules::load(&module_folders(cfg)?, names)
}








/// A slot of the credential service that belongs to no user, which the
/// phone numbers its own from nothing upwards.
#[cfg(target_os = "android")]
const NOBODY: u32 = u32::MAX;

/// The switch that has the kernel pass the firmware requests it cannot
/// answer itself on to ueventd.
#[cfg(target_os = "android")]
const FIRMWARE_FALLBACK: &str = "/proc/sys/kernel/firmware_config/force_sysfs_fallback";

/// Where the firmware partition is shown as well: the recovery's own
/// ueventd looks in the image folder inside it.
#[cfg(target_os = "android")]
const FIRMWARE_SHOWN: &str = "/firmware";

/// Mount the partition holding the firmware images where and as the
/// phone's own table mounts it, which is where the loaders of the secure
/// world's apps look for theirs, and show it where the recovery's ueventd
/// looks for the rest. Both stay when the recovery service starts again.
#[cfg(target_os = "android")]
fn mount_firmware(partition: &str, raphael_helium_kernel: bool) -> Result<()> {
    use anyhow::ensure;
    use skyward_block::{fstab, mount};
    let shown = Path::new(FIRMWARE_SHOWN);
    if mount::is_mount_point(shown)? {
        return Ok(());
    }
    let at = if raphael_helium_kernel {
        // The retrofit kernel rejects the installed ROM's SELinux context
        // on this VFAT mount. Keep the ROM's other filesystem options.
        let entry = fstab::installed_partition(partition)?.context("missing Raphael firmware in ROM fstab")?;
        ensure!(&entry.mount_point == "/vendor/firmware_mnt" && entry.filesystem == "vfat",
            "unexpected Raphael firmware entry");
        let expected = standalone::device(partition)?;
        let found = fstab::device(&entry)?;
        let number = skyward_block::devnum(&expected)?;
        ensure!(skyward_block::devnum(Path::new(&found))? == number, "fstab points at the wrong firmware device");
        let at = PathBuf::from(&entry.mount_point);
        if let Some(visible) = mount::visible(&at)? {
            ensure!(visible.device == number && visible.read_only && visible.root == Path::new("/"),
                "unexpected mount at {}", at.display());
        } else {
            let mut options: Vec<String> = entry.options.into_iter()
                .filter(|option| !option.starts_with("context=") && option != "rw").collect();
            options.extend(["ro".into(), "nosuid".into(), "nodev".into(), "noexec".into()]);
            mount::mount(&expected, &at, "vfat", &options)?;
        }
        at
    } else {
        fstab::mount(partition)?
    };
    std::fs::create_dir_all(shown).with_context(|| format!("make {}", shown.display()))?;
    skyward_block::mount::bind(&at, shown)?;
    skyward_sys::kmsg(&format!("{partition} is mounted on {}, shown at {}", at.display(), shown.display()))
}

#[cfg(target_os = "android")]
fn mount_raphael_wlan_firmware() -> Result<bool> {
    use skyward_block::{devnum, mount};
    let device = standalone::device("modem")?;
    let at = Path::new(FIRMWARE_SHOWN);
    std::fs::create_dir_all(at)?;
    let mounted = if let Some(shown) = mount::visible(at)? {
        anyhow::ensure!(shown.device == devnum(&device)? && shown.read_only && shown.root == Path::new("/"),
            "unexpected mount at {FIRMWARE_SHOWN}");
        false
    } else {
        let options = ["ro", "nosuid", "nodev", "noexec", "shortname=lower", "gid=1000", "fmask=0337", "dmask=0227"].map(String::from);
        mount::mount(&device, at, "vfat", &options)?;
        true
    };
    if let Err(error) = std::fs::write(FIRMWARE_FALLBACK, "1") {
        skyward_sys::kmsg(&format!("Raphael WLAN firmware fallback switch unavailable: {error}"))?;
    }
    Ok(mounted)
}



/// The recovery service. Its own folder is made and its log kept there from
/// the start, and adb comes up first so a failure later on can be
/// inspected, file transfer joining it
/// once the screen starts; then the boot request in misc is read. A
/// request whose work
/// goes on stays in misc until the work is done; any other is cleared at
/// once, so that any reboot from here boots the system. Failures go to the
/// kernel log and still end the process, which init then starts again.
fn unsupported_request(work: &bcb::Work, retrofit: bool) -> Option<&'static str> {
    use bcb::Work;
    if matches!(work, Work::WipeAb { .. } | Work::UnshareBlocks) {
        return Some("Raphael does not support A/B wipe or unshare-blocks requests");
    }
    if retrofit && matches!(work, Work::Update(_) | Work::Sideload { .. } | Work::Rescue) {
        return Some("Raphael retrofit: use the ROM's recovery for package installation");
    }
    None
}

fn recovery() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let run = || -> Result<()> {
        // Open to the programs the recovery runs as other users, the
        // supplicant among them, whatever the umask.
        std::fs::create_dir_all(skyward_sys::RUN).with_context(|| format!("make {}", skyward_sys::RUN))?;
        std::fs::set_permissions(skyward_sys::RUN, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("open {} to the recovery's other users", skyward_sys::RUN))?;
        skyward_sys::keep_log(Path::new(skyward_sys::LOG))?;
        let panic_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            let _ = skyward_sys::kmsg(&format!("{panic}"));
            panic_hook(panic);
        }));
        // A recovery that ended with a function of its own in the port took
        // the port with it; going through "none" takes that function off.
        if skyward_sys::prop("sys.usb.state").is_some_and(|s| s != "adb") {
            skyward_sys::usb::set("none", std::time::Duration::from_secs(5))?;
        }
        skyward_sys::set_prop("sys.usb.config", "adb")?;
        let misc = bcb::misc();
        let message = bcb::read(&misc)?;
        #[cfg(target_os = "android")]
        let message = if raphael_resize::multi_system::pending(&message) {
            let cfg = DeviceConfig::load(Path::new("/").join(ramdisk::CONFIG))?;
            check_profile(&cfg)?;
            anyhow::ensure!(raphael_resize::multi_android_supported(&cfg), "multi-Android recovery journal requires A-only Raphael");
            if raphael_resize::multi_system::resume()? {
                return Ok(());
            }
            bcb::clear(&misc)?;
            bcb::read(&misc)?
        } else if raphael_resize::pending(&message) {
            let cfg = DeviceConfig::load(Path::new("/").join(ramdisk::CONFIG))?;
            check_profile(&cfg)?;
            anyhow::ensure!(cfg.raphael_dual_layout, "GPT recovery journal requires Raphael dual-layout Recovery");
            if raphael_resize::resume()? {
                return Ok(());
            }
            bcb::clear(&misc)?;
            bcb::read(&misc)?
        } else { message };
        let mut request = message.request();
        if !request.work.lasts() {
            bcb::clear(&misc)?;
        }
        let cfg = DeviceConfig::load(Path::new("/").join(ramdisk::CONFIG))?;
        check_profile(&cfg)?;
        #[cfg(target_os = "android")]
        let cfg = standalone::select_raphael_layout(cfg)?;
        #[cfg(target_os = "android")]
        if raphael_resize::multi_android_supported(&cfg) {
            use bcb::Work;
            use raphael_resize::multi_system::{MainAccess, check_main};
            let access = match request.work {
                Work::Fastboot | Work::Update(_) | Work::Sideload { .. } | Work::Rescue => Some(MainAccess::Boot),
                Work::WipeData { .. } => Some(MainAccess::ResetData),
                Work::WipeCache { .. } => Some(MainAccess::ReplaceCache),
                _ => None,
            };
            if let Some(access) = access && let Err(error) = check_main(access) {
                request.work = Work::Unsupported(format!("{error:#}"));
                bcb::clear(&misc)?;
            }
        }
        #[cfg(target_os = "android")]
        if cfg.raphael_dual_layout {
            raphael_layout::publish_cmdline(cfg.raphael_retrofit)?;
        }
        #[cfg(target_os = "android")]
        if cfg.raphael_waiting_for_rom {
            raphael_layout::use_waiting_fstab(cfg.raphael_retrofit)?;
        }
        if let Some(reason) = unsupported_request(&request.work, cfg.raphael_retrofit) {
            request.work = bcb::Work::Unsupported(reason.into());
            bcb::clear(&misc)?;
        }
        let exit_target = if request.shutdown_after { Power::Off } else { Power::System };
        #[cfg(target_os = "android")]
        if request.work == bcb::Work::Exit && !standalone::rom_allows_power(cfg.raphael_waiting_for_rom, exit_target) {
            skyward_sys::kmsg("ignoring --just_exit: Raphael is waiting for a matching ROM")?;
            request.work = bcb::Work::Menu;
        }
        skyward_sys::kmsg(&format!(
            "{} {} recovery up, misc command {:?} args {:?}, asking for {:?}",
            cfg.device.codename,
            skyward_info::VERSION,
            message.command,
            message.args,
            request.work
        ))?;
        if !request.unknown.is_empty() {
            skyward_sys::kmsg(&format!("misc arguments this recovery does not know: {:?}", request.unknown))?;
        }
        if request.work == bcb::Work::Exit {
            return skyward_sys::power(exit_target);
        }
        // An update the system asked for starts counting its starts in misc,
        // as Android's own recovery counts them, so that one a restart cuts
        // off is taken up again as a retry; one that follows the kernel
        // stopping is not started at all.
        #[cfg(target_os = "android")]
        if let bcb::Work::Update(update) = &request.work
            && update.retry == 0
            && !ui::panicked()
        {
            bcb::write(&misc, &message.with_retry(1))?;
        }
        // The kernel starts the clock from the RTC, days after 1970 on these
        // phones; the screen and the files written still work without the
        // real time, so a failure goes to the kernel log. The WLAN sets it
        // again from the first network that reaches the internet.
        #[cfg(target_os = "android")]
        match skyward_sys::clock::set_from_rtc() {
            Ok(ms) => skyward_sys::kmsg(&format!("clock set to {} ms from the RTC and persist", ms))?,
            Err(e) => skyward_sys::kmsg(&format!("clock not set: {e:#}"))?,
        }
        // The kernel starts every core at its top frequency, and keeps idle
        // ones from powering down, until the phone's own system boots and
        // changes that; left so, the phone drains its battery with the
        // screen off. The recovery works either way, so a failure goes to
        // the kernel log.
        #[cfg(target_os = "android")]
        match skyward_sys::cpu::run_as_system() {
            Ok(done) => skyward_sys::kmsg(&format!("the CPUs run as the system runs them: {}", done.join(", ")))?,
            Err(e) => skyward_sys::kmsg(&format!("the CPUs run as the kernel started them: {e:#}"))?,
        }
        #[cfg(target_os = "android")]
        {
            use skyward_ui::app::Screen;
            // fastbootd rewrites super, which it cannot do while the slot's
            // partitions are mapped and mounted, so fastboot runs without
            // them and without what runs from them. So does work on whole
            // partitions the system asks for, as in Android's own recovery:
            // erasing them, which may take super with them, and undoing
            // shared blocks, which writes to the slot's own.
            let programs = cfg.services.clone();
            let _raphael_keys = raphael_keys::Services::for_device(&cfg);
            if !cfg.raphael_waiting_for_rom && !matches!(request.work, bcb::Work::Fastboot)
                && let Err(e) = prepare_unslotted(&cfg, !matches!(request.work, bcb::Work::Menu))
            {
                skyward_sys::kmsg(&format!("unslotted ROM mounts and services not prepared: {e:#}"))?;
            }
            let root = Path::new("/");
            let mut font = root.join(ramdisk::FONT);
            if let Some(spec) = &cfg.display.boot_font {
                match boot_font::load(spec, Path::new(skyward_sys::RUN)) {
                    Ok(path) => font = path,
                    Err(e) => {
                        let _ = skyward_sys::kmsg(&format!("boot font unavailable, using the recovery font: {e:#}"));
                    }
                }
            }
            ui::run(&cfg, &programs, &font, &root.join(ramdisk::MONO), request, Screen::Home, None)
        }
        #[cfg(not(target_os = "android"))]
        {
            anyhow::bail!("the recovery service runs only on Android")
        }
    };
    run().inspect_err(|e| {
        let _ = skyward_sys::kmsg(&format!("recovery failed: {e:#}"));
    })
}

#[cfg(target_os = "android")]
fn prepare_unslotted(cfg: &DeviceConfig, start_keys: bool) -> Result<()> {
    if cfg.raphael_retrofit {
        return prepare_raphael_retrofit(cfg);
    }
    if !standalone::enabled(cfg) {
        return Ok(());
    }
    if !standalone::rom_ready(cfg)? {
        return Ok(());
    }
    let mounted = prepare_standalone_vendor(cfg);
    if cfg.device.codename == "raphael" {
        if cfg.raphael_dual_layout && !skyward_block::mount::is_mount_point(Path::new("/system_root"))?
            && let Err(error) = standalone::change(true, "system", true)
        {
            skyward_sys::kmsg(&format!("Raphael standard system not mounted for ROM information: {error:#}"))?;
        }
        if start_keys && let Err(error) = raphael_keys::Services::ensure_started() {
            skyward_sys::kmsg(&format!("Raphael Keymaster setup failed: {error:#}"))?;
        }
    }
    mounted
}

#[cfg(target_os = "android")]
fn prepare_raphael_retrofit(cfg: &DeviceConfig) -> Result<()> {
    retrofit::prepare_fstab_partitions()?;
    retrofit::prepare_info_partitions()?;
    if let Some(firmware) = &cfg.firmware
        && (!cfg.raphael_waiting_for_rom || skyward_block::mount::is_mount_point(Path::new("/vendor"))?)
    {
        mount_firmware(&firmware.partition, true)?;
    }
    Ok(())
}

/// Expose the stock fstab and radio firmware without mapping super.
#[cfg(target_os = "android")]
fn prepare_standalone_vendor(cfg: &DeviceConfig) -> Result<()> {
    use skyward_block::mount;
    let at = Path::new("/vendor");
    if !mount::is_mount_point(at)? {
        std::fs::create_dir_all(at)?;
        let by_name = Path::new(skyward_block::BY_NAME).join("vendor");
        let fallback = Path::new("/dev/block/bootdevice/by-name/vendor");
        let vendor = if by_name.exists() { &by_name } else { fallback };
        if cfg.device.codename == "raphael" {
            let (filesystem, options) = standalone::physical_mount(true, "vendor", std::fs::File::open(vendor)?, skyward_block::size_bytes(vendor)?)?;
            let options = options.iter().map(|option| (*option).into()).collect::<Vec<_>>();
            mount::mount(vendor, at, filesystem, &options)?;
        } else {
            mount::mount(vendor, at, "ext4", &["ro".into(), "noload".into()])?;
        }
    }
    if let Some(firmware) = &cfg.firmware {
        mount_firmware(&firmware.partition, cfg.raphael_dual_layout)?;
        if let Err(e) = std::fs::write(FIRMWARE_FALLBACK, "1") {
            skyward_sys::kmsg(&format!("firmware fallback switch unavailable: {e}"))?;
        }
    }
    Ok(())
}


fn info(config: &str) -> Result<()> {
    let cfg = DeviceConfig::load(config)?;
    check_profile(&cfg)?;
    let i = skyward_info::collect(&cfg)?;
    println!("model         = {} ({})", i.model, i.codename);
    println!("soc           = {:?}", i.soc);
    println!("cpu           = {} cores, max {:?} kHz", i.cpu.cores, i.cpu.max_khz);
    println!("ram           = {} KiB", i.ram_kib);
    println!("panel         = {:?}", i.panel);
    println!("screen        = {:?} in", i.screen);
    println!("os_version    = {:?}", i.os_version);
    println!("os_display    = {:?}", i.os_display_version);
    println!("android       = {:?}", i.android);
    println!("patch         = {:?}", i.security_patch);
    println!("kernel        = {}", i.kernel);
    println!("storage       = {} bytes, free {:?}", i.storage.total, i.storage.free);
    println!("battery       = {:?}", i.battery);
    println!("boot          = {:?}", i.boot);
    println!("recovery      = {}", skyward_info::VERSION);
    let parts = skyward_block::list_by_name(skyward_block::BY_NAME)?;
    println!("partitions    = {} under {}", parts.len(), skyward_block::BY_NAME);
    Ok(())
}

fn identify(path: &Path) -> Result<()> {
    use skyward_install::package::{self, Package};
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    match package::identify(std::io::BufReader::new(file))? {
        Package::Image(image) => {
            let how = if image.layout.sparse { ", in the sparse format" } else { "" };
            println!("an image of {:?}, {} bytes in its partition{how}", image.kind, image.layout.size);
        }
        Package::Script => println!("a zip that installs itself with a script"),
        Package::Unknown => println!("nothing this recovery installs"),
    }
    Ok(())
}

fn modules(source: &str) -> Result<()> {
    let graph = skyward_modules::parse_dep(source)?;
    let order = graph.load_order(&[]);
    println!("{} modules in dependency order", order.len());
    for m in &order {
        println!("  {m}");
    }
    Ok(())
}
