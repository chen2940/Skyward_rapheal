use anyhow::{ensure, Context, Result};
use clap::{Parser, Subcommand};
use sha2::{Digest, Sha256};
use skyward_config::ramdisk as paths;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

mod avb;
mod described;
mod raphael_kernel;
mod raphael_radio;
mod raphael_media;
mod raphael_ramdisk;

const RAPHAEL_RETROFIT_BASE: &str = "4161f9f59b510d5dac34d1e21138e9f904aab0f9ad4b86664ff908ec8e84b8bf";
const RAPHAEL_STOCK_BASE: &str = "4f75a633c527229d5b71603429880a595bbdb1b90ebb2eb5f94f834dd0a2a90d";

use skyward_bootimg::{BootImage, Ramdisk};

/// Builds Skyward recovery images from a device's own stock images.
#[derive(Parser)]
#[command(name = "skyward-pack")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Refresh the ramdisk of the known Raphael 5.4 test154 recovery.
    RaphaelRamdisk {
        #[arg(long)]
        reference: PathBuf,
        #[arg(long)]
        aera_browser_jail: PathBuf,
        /// Use a larger LZMA dictionary to reduce the compressed ramdisk size.
        #[arg(long)]
        compact: bool,
        /// Omit the audited Helium manifests, app payload and build markers.
        #[arg(long)]
        prune_legacy_metadata: bool,
        #[arg(long)]
        out: PathBuf,
    },
    /// Build Raphael test155 from the device-validated test154 recovery.
    RaphaelTest155 {
        #[arg(long)]
        reference: PathBuf,
        /// ARM64 Recovery binary built with SKYWARD_BUILD_VERSION=0.5.2.raphael.test155.
        #[arg(long)]
        binary: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Build Raphael test156 with the sealed legacy ICE kernel artifacts.
    RaphaelTest156 {
        #[arg(long)]
        reference: PathBuf,
        #[arg(long)]
        binary: PathBuf,
        #[arg(long)]
        artifacts: PathBuf,
        #[arg(long, default_value = "0.5.2.raphael.test156", value_parser = ["0.5.2.raphael.test156", "0.5.2.raphael.test157", "0.5.2.raphael.test158", "0.5.2.raphael.test159", "0.5.2.raphael.test160", "0.5.2.raphael.test161", "0.5.2.raphael.test162", "0.5.2.raphael.test163", "0.5.2.raphael.test164", "0.5.2.raphael.test165", "0.5.2.raphael.test166", "0.5.2.raphael.test167", "0.5.2.raphael.test168", "0.5.2.raphael.test170", "0.5.2.raphael.test171", "0.5.2.raphael.test172"])]
        version: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Replace the kernel and device trees of the known Raphael test33 recovery.
    RaphaelKernel {
        #[arg(long)]
        reference: PathBuf,
        #[arg(long)]
        artifacts: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Print an image's header and the files in its ramdisk.
    List { image: PathBuf },
    /// Write one ramdisk file to stdout.
    Cat { image: PathBuf, path: String },
    /// Unpack and pack an image's ramdisk unchanged, to check that a rebuilt
    /// archive keeps every entry.
    Repack { image: PathBuf, out: PathBuf },
    /// Join a kernel and another image's ramdisk into one boot image.
    Boot {
        /// Image holding the kernel (the device's boot partition).
        #[arg(long)]
        kernel: PathBuf,
        /// Image holding the ramdisk.
        #[arg(long)]
        ramdisk: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Build a Skyward recovery image on top of the device's stock recovery:
    /// its init, adbd, SELinux policy and libraries stay, the recovery
    /// service becomes Skyward. The image fills the whole partition and ends
    /// in an unsigned AVB footer of its own.
    Recovery {
        /// The device's stock recovery image: the whole partition, as the
        /// phone or a full update package holds it, ending in its AVB footer.
        #[arg(long)]
        stock: PathBuf,
        /// Skyward built for the device (aarch64-linux-android).
        #[arg(long)]
        binary: PathBuf,
        /// The first program of a system installed beside the installed
        /// one, skyward-system-init built for the device and linked
        /// statically.
        #[arg(long)]
        system_init: Option<PathBuf>,
        /// The device configuration, devices/<codename>.toml.
        #[arg(long)]
        config: PathBuf,
        /// The UI typeface.
        #[arg(long)]
        font: PathBuf,
        /// Licence for an alternate UI typeface.
        #[arg(long)]
        font_license: Option<PathBuf>,
        /// The terminal's monospaced typeface.
        #[arg(long)]
        mono: PathBuf,
        /// The monospaced typeface's licence, which goes with it.
        #[arg(long)]
        mono_license: PathBuf,
        /// Use LZMA-alone framing on devices with CONFIG_RD_LZMA in the stock kernel.
        #[arg(long)]
        ramdisk_lzma: bool,
        /// Keep the stock boot version and full boot patch date in AVB.
        #[arg(long)]
        keep_boot_build_properties: bool,
        /// Bundle the standalone WLAN supplicant and its license notices.
        #[arg(long, num_args = 2, value_names = ["BINARY", "LICENSES"])]
        wlan_supplicant: Option<Vec<PathBuf>>,
        /// Bundle the trusted launcher for separately installed AERA Browser packages.
        #[arg(long)]
        aera_browser_jail: Option<PathBuf>,
        #[arg(long, num_args = 5, value_names = ["FFMPEG", "FFMPEG_LICENSE", "TINYPLAY", "TINYALSA_LICENSE", "FFPROBE"])]
        media_decoder: Option<Vec<PathBuf>>,
        /// Bundle the signed stock ADSP images and board-specific amplifier firmware.
        #[arg(long, requires = "media_decoder")]
        raphael_media_firmware: Option<PathBuf>,
        #[arg(long)]
        raphael_radio_runtime: Option<PathBuf>,
        /// Replace the kernel and device trees in a Raphael retrofit image.
        #[arg(long)]
        raphael_kernel_artifacts: Option<PathBuf>,
        /// Original Raphael recovery whose physical mount table the dual profile uses.
        #[arg(long)]
        raphael_stock_recovery: Option<PathBuf>,
        #[arg(long)]
        out: PathBuf,
    },
    /// Print the stock build a device's recovery is made on, as lines of
    /// name=value: its version, where its full update package is, and the
    /// SHA-256 of the recovery partition in that package. Given somewhere
    /// to write it, also take that partition out of the package on its
    /// server, reading only what the partition takes, and write it there
    /// once its SHA-256 is that one.
    Stock {
        /// The device configuration, devices/<codename>.toml.
        #[arg(long)]
        config: PathBuf,
        /// Where to write the stock recovery image.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Take what a device's own partitions say of the programs they carry
    /// out of its stock build's full update package on its server: the
    /// init scripts, the service descriptions, the accounts and the build
    /// properties of each partition that carries such programs, written
    /// under `out` as the partition and then the path in it. Only the
    /// parts of the package that hold these files are downloaded, each
    /// checked against the package's own sum of it.
    Described {
        /// The device configuration, devices/<codename>.toml.
        #[arg(long)]
        config: PathBuf,
        /// A partition to take them out of; vendor, odm and system_ext
        /// when none is named.
        #[arg(long = "partition")]
        partitions: Vec<String>,
        /// The folder to write the files under, which is not there yet.
        #[arg(long)]
        out: PathBuf,
    },
    /// Check legacy Qualcomm encryption service declarations in unpacked stock partitions without starting them.
    LegacyQtiKeys {
        /// The directory containing the stock system's bin/ and etc/ (system/ in a system-as-root dump).
        #[arg(long)]
        system: PathBuf,
        /// The root directory of the unpacked stock vendor partition.
        #[arg(long)]
        vendor: PathBuf,
    },
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::RaphaelRamdisk { reference, aera_browser_jail, compact, prune_legacy_metadata, out } => {
            raphael_ramdisk::pack(&reference, &aera_browser_jail, compact, prune_legacy_metadata, &out)
        }
        Cmd::RaphaelTest155 { reference, binary, out } => raphael_ramdisk::pack_test155(&reference, &binary, &out),
        Cmd::RaphaelTest156 { reference, binary, artifacts, version, out } => raphael_ramdisk::pack_ice_release(&reference, &binary, &artifacts, &version, &out),
        Cmd::List { image } => list(&image),
        Cmd::Cat { image, path } => {
            let rd = Ramdisk::decode(&BootImage::read_recovery(&image)?.ramdisk)?;
            let e = rd.find(&path).with_context(|| format!("{path} is not in the ramdisk"))?;
            std::io::stdout().write_all(&e.data)?;
            Ok(())
        }
        Cmd::Repack { image, out } => {
            let mut img = BootImage::read_recovery(&image)?;
            img.ramdisk = Ramdisk::decode(&img.ramdisk)?.encode_like(&img.ramdisk)?;
            write(&out, &img, &img.to_bytes()?)
        }
        Cmd::Boot { kernel, ramdisk, out } => {
            let mut img = BootImage::read(&ramdisk)?;
            img.kernel = BootImage::read(&kernel)?.kernel;
            write(&out, &img, &img.to_bytes()?)
        }
        Cmd::Recovery { stock, binary, system_init, config, font, font_license, mono, mono_license, ramdisk_lzma, keep_boot_build_properties, wlan_supplicant, aera_browser_jail, media_decoder, raphael_media_firmware, raphael_radio_runtime, raphael_kernel_artifacts, raphael_stock_recovery, out } => {
            let size = partition_size(&stock)?;
            let avb_source = raphael_stock_recovery.as_deref().unwrap_or(&stock);
            let rollback_index = avb::stock_rollback_index(File::open(avb_source)?, partition_size(avb_source)?)
                .with_context(|| format!("read AVB rollback index from {}", avb_source.display()))?;
            let mut build_properties = Vec::new();
            if keep_boot_build_properties && raphael_stock_recovery.is_none() {
                build_properties = avb::stock_boot_properties(File::open(&stock)?, size)
                    .with_context(|| format!("read boot build properties from {}", stock.display()))?;
            }
            let mut img = BootImage::read_recovery(&stock)?;
            let mut rd = Ramdisk::decode(&img.ramdisk)?;
            let cfg = skyward_config::DeviceConfig::load(&config)?;
            ensure!(cfg.raphael_dual_layout == raphael_stock_recovery.is_some(),
                "the Raphael dual-layout profile requires --raphael-stock-recovery; other profiles do not use it");
            if let Some(reference) = raphael_stock_recovery {
                ensure!(hex::encode(Sha256::digest(std::fs::read(&reference)?)) == RAPHAEL_STOCK_BASE,
                    "Raphael dual layout requires the original MIUI 12.5.6.0 recovery image as the stock fstab reference");
                let original = BootImage::read_recovery(&reference)?;
                img.copy_recovery_version_from(&original)?;
                img.update_recovery_cmdline(|cmdline| skyward_config::raphael_layout_cmdline(cmdline, false))?;
                build_properties = avb::stock_boot_properties(File::open(&reference)?, partition_size(&reference)?)
                    .with_context(|| format!("read boot build properties from {}", reference.display()))?;
                let original = Ramdisk::decode(&original.ramdisk)?;
                let fstab = original.find("system/etc/recovery.fstab").context("the original Raphael recovery has no fstab")?;
                rd.add("skyward/raphael-stock.fstab", 0o644, fstab.data.clone())?;
            }
            ensure!(raphael_kernel_artifacts.is_none() || cfg.raphael_retrofit,
                "official Raphael kernel artifacts require the Raphael retrofit profile");
            if cfg.raphael_retrofit {
                ensure!(img.header_version() == 1 && size == 64 * 1024 * 1024
                    && hex::encode(Sha256::digest(std::fs::read(&stock)?)) == RAPHAEL_RETROFIT_BASE,
                    "Raphael retrofit requires the 64 MiB Helium Studio twrp_d_3 recovery base");
                rd.entries.retain(|e| e.name != "twres" && !e.name.starts_with("twres/"));
                // This device has a real cache partition. Avoid routing writes
                // meant for it into userdata through the base ramdisk's symlink.
                const INIT_RC: &str = "system/etc/init/hw/init.rc";
                let init = rd.find(INIT_RC).context("the Raphael ramdisk has no init.rc")?;
                let text = std::str::from_utf8(&init.data).context("read Raphael init.rc")?;
                ensure!(text.lines().filter(|line| line.trim() == "symlink /data/cache /cache").count() == 1,
                    "unexpected Raphael cache initialization");
                rd.replace(INIT_RC, text.replace("symlink /data/cache /cache", "mkdir /cache 0770 system cache").into_bytes())?;
                const USB_RC: &str = "init.recovery.usb.rc";
                let usb = rd.find(USB_RC).context("the Raphael ramdisk has no recovery USB rules")?;
                let text = std::str::from_utf8(&usb.data).context("read Raphael recovery USB rules")?;
                rd.replace(USB_RC, raphael_usb_rules(text)?.into_bytes())?;
            } else if let Some(e) = rd.entries.iter().find(|e| e.name == "FFiles" || e.name.starts_with("twres")) {
                anyhow::bail!("{} holds {}, which is not a stock recovery", stock.display(), e.name);
            }
            let read = |p: &PathBuf| std::fs::read(p).with_context(|| format!("read {}", p.display()));
            let raphael = cfg.raphael_image();
            let device = cfg.device;
            ensure!(!device.ab || system_init.is_some(), "--system-init is required for an A/B recovery");
            if img.header_version() == 1 {
                ensure!(!device.ab, "v1 recovery packing requires a non-A/B device profile");
                // The stock recovery UI is replaced by Skyward. Reclaim its
                // artwork in the small partition, keeping other resources.
                rd.entries.retain(|e| e.name != "res/images" && !e.name.starts_with("res/images/"));
            }
            rd.replace(paths::RECOVERY, read(&binary)?)?;
            // Install scripts look for the commands a stock recovery lacks
            // among its programs, and its unzip there too, a link to ziptool
            // until it points here; the recovery binary is each of them.
            let (_, recovery) = paths::RECOVERY.rsplit_once('/').expect("the recovery binary is in a folder");
            if !cfg.raphael_retrofit {
                for command in paths::COMMANDS {
                    rd.link(command, recovery)?;
                }
            }
            if let Some(system_init) = system_init {
                rd.add(paths::SYSTEM_INIT, 0o755, read(&system_init)?)?;
            }
            let standalone_radio = cfg.wlan.as_ref().is_some_and(|wlan| wlan.raphael_standalone_radio);
            ensure!(standalone_radio == raphael_radio_runtime.is_some(),
                "standalone Raphael WLAN profile and --raphael-radio-runtime must be used together");
            if let Some(runtime) = raphael_radio_runtime {
                ensure!(wlan_supplicant.is_some(), "standalone Raphael WLAN requires --wlan-supplicant");
                raphael_radio::pack(&mut rd, &runtime)?;
            }
            if let Some(files) = wlan_supplicant {
                rd.add("system/bin/skyward-wpa_supplicant", 0o755, read(&files[0])?)?;
                rd.add("skyward/wlan-licenses.txt", 0o644, read(&files[1])?)?;
            }
            if let Some(files) = media_decoder {
                rd.add("system/bin/skyward-ffprobe", 0o755, read(&files[4])?)?;
                rd.add("system/bin/skyward-ffmpeg", 0o755, read(&files[0])?)?;
                rd.add("skyward/ffmpeg-LGPL-2.1.txt", 0o644, read(&files[1])?)?;
                rd.add("system/bin/skyward-tinyplay", 0o755, read(&files[2])?)?;
                rd.add("skyward/tinyalsa-LICENSE.txt", 0o644, read(&files[3])?)?;
            }
            if let Some(jail) = aera_browser_jail {
                rd.add("system/bin/skyward-aera-browser-jail", 0o755, read(&jail)?)?;
            }
            if let Some(firmware) = raphael_media_firmware {
                ensure!(raphael, "Raphael media firmware requires a Raphael profile");
                raphael_media::pack(&mut rd, &firmware)?;
            }
            rd.add(paths::CONFIG, 0o644, read(&config)?)?;
            rd.add(paths::FONT, 0o644, read(&font)?)?;
            if let Some(font_license) = font_license {
                rd.add(paths::FONT_LICENSE, 0o644, read(&font_license)?)?;
            }
            rd.add(paths::MONO, 0o644, read(&mono)?)?;
            rd.add(paths::MONO_LICENSE, 0o644, read(&mono_license)?)?;
            // A stock ramdisk may run logd without any scheduling profiles,
            // and logd stops as soon as it cannot find the one it asks for.
            if rd.find(paths::TASK_PROFILES).is_none() {
                rd.add(paths::TASK_PROFILES, 0o644, TASK_PROFILES.to_vec())?;
            }
            rd.add(paths::MTP_RC, 0o644, MTP_RC.to_vec())?;
            // On an unlocked device adbd keeps root when ro.secure is 0 and
            // lets any computer in without authorization when ro.adb.secure is
            // 0; init lets a later line of a property file override an earlier
            // one. update_engine refuses a package built before the recovery
            // itself unless both of the last two are set; the recovery checks
            // packages against the installed system instead.
            let stock_props = &rd
                .find(paths::PROP_DEFAULT)
                .with_context(|| format!("{} is not in the ramdisk", paths::PROP_DEFAULT))?
                .data;
            let mut props = without(stock_props, &BUILD_VERSION);
            props.extend_from_slice(b"\nro.secure=0\nro.adb.secure=0\nro.debuggable=1\nro.ota.allow_downgrade=true\n");
            rd.replace(paths::PROP_DEFAULT, props)?;
            img.ramdisk = if ramdisk_lzma { rd.encode_lzma()? } else { rd.encode_like(&img.ramdisk)? };
            if let Some(artifacts) = raphael_kernel_artifacts {
                raphael_kernel::replace_payload(&mut img, &artifacts)?;
            }
            let bytes = img.to_bytes()?;
            write(&out, &img, &avb::footed(&bytes, "recovery", size, &Sha256::digest(&bytes), &build_properties, rollback_index)?)
        }
        Cmd::Stock { config, out } => {
            let stock = skyward_config::DeviceConfig::load(&config)?.stock.with_context(|| format!("{} names no stock build", config.display()))?;
            println!("version={}\npackage={}\nrecovery={}", stock.version, stock.package, stock.recovery);
            match out {
                Some(out) => take_stock_recovery(&stock, &out),
                None => Ok(()),
            }
        }
        Cmd::Described { config, partitions, out } => {
            let stock = skyward_config::DeviceConfig::load(&config)?.stock.with_context(|| format!("{} names no stock build", config.display()))?;
            let partitions = if partitions.is_empty() { skyward_programs::phone::PARTITIONS.map(str::to_string).to_vec() } else { partitions };
            described::take(&stock.package, &partitions, &out)
        }
        Cmd::LegacyQtiKeys { system, vendor } => legacy_qti_keys(system, vendor),
        Cmd::RaphaelKernel { reference, artifacts, out } => raphael_kernel::pack(&reference, &artifacts, &out),
    }
}

fn legacy_qti_keys(system: PathBuf, vendor: PathBuf) -> Result<()> {
    use skyward_programs::loaded;
    use skyward_programs::phone::{Partition, Phone};
    use skyward_programs::secure;

    let partitions = vec![
        Partition { name: "system".into(), mounted: "/system_root/system".into(), at: system },
        Partition { name: "vendor".into(), mounted: "/vendor".into(), at: vendor },
    ];
    let properties = [("ro.boot.hardware".into(), "qcom".into())].into();
    let phone = Phone::read(partitions, properties, None)?;
    let steps = secure::legacy_qti_steps(&phone)?;
    for program in secure::programs(&steps) {
        let service = &program.service;
        let path = phone.partitions.iter().find_map(|partition| {
            Path::new(&service.path).strip_prefix(&partition.mounted).ok().map(|relative| partition.at.join(relative))
        }).with_context(|| format!("locate {} in the unpacked images", service.path))?;
        let requirements = loaded::arm64_entry(&path)?;
        let ready = service.ready_property.as_deref().or(service.ready_hardware_service.as_deref()).unwrap_or("(none)");
        println!("{}: user={}, groups={}, ready={ready}", service.path, service.user.as_deref().unwrap_or("root"), service.groups.join(","));
        println!("  interpreter: {}", requirements.interpreter);
        println!("  DT_NEEDED: {}", requirements.libraries.join(", "));
    }
    Ok(())
}

/// The partition a recovery is made on, as a full update package names it.
const RECOVERY: &str = "recovery";

/// Take the recovery partition out of the stock build's full update package
/// on its server, reading only what that partition takes of it, and write it
/// to `out` once its SHA-256 is the one the configuration names.
fn take_stock_recovery(stock: &skyward_config::Stock, out: &Path) -> Result<()> {
    let parent = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).with_context(|| format!("make {}", parent.display()))?;
    // Taken out beside where it goes, so it is moved there whole.
    let work = tempfile::Builder::new().prefix(".stock").tempdir_in(parent).with_context(|| format!("make a folder in {}", parent.display()))?;
    let payload = unpayload::Payload::open_url(&stock.package).with_context(|| format!("open {}", stock.package))?;
    let options = unpayload::ExtractOptions { output_dir: work.path().to_path_buf(), partitions: vec![RECOVERY.into()], ..Default::default() };
    let report = |event: unpayload::Event<'_>| match event {
        unpayload::Event::Started { partitions } => {
            for (name, bytes) in partitions {
                println!("taking {name} out of the package: {bytes} bytes");
            }
        }
        unpayload::Event::Extracted(image) => println!("took {} out: {} bytes", image.partition, image.size),
        unpayload::Event::Progress { .. } => {}
    };
    let taken = payload.extract(&options, &report).with_context(|| format!("take {RECOVERY} out of {}", stock.package))?;
    let image = taken.iter().find(|i| i.partition == RECOVERY).with_context(|| format!("{} holds no {RECOVERY} partition", stock.package))?;
    let sum = hex::encode(image.sha256.as_deref().context("the package's own sum of the image was not checked")?);
    ensure!(sum == stock.recovery, "the {RECOVERY} partition in {} has the SHA-256 {sum}, where the configuration names {}", stock.package, stock.recovery);
    std::fs::rename(&image.path, out).with_context(|| format!("move {} to {}", image.path.display(), out.display()))?;
    println!("wrote {} ({} bytes), its SHA-256 the one the configuration names", out.display(), image.size);
    Ok(())
}

/// The size of the partition `stock` fills: all of it, as the phone and a
/// full update package hold it, which its AVB footer ends.
fn partition_size(stock: &Path) -> Result<usize> {
    let mut file = File::open(stock).with_context(|| format!("open {}", stock.display()))?;
    let size = file.metadata().with_context(|| format!("stat {}", stock.display()))?.len();
    let mut magic = [0u8; 4];
    if size >= 64 {
        file.seek(SeekFrom::Start(size - 64)).with_context(|| format!("seek in {}", stock.display()))?;
        file.read_exact(&mut magic).with_context(|| format!("read {}", stock.display()))?;
    }
    ensure!(
        &magic == b"AVBf",
        "{} does not end in an AVB footer; give the whole recovery partition, as the phone or a full update package holds it",
        stock.display()
    );
    Ok(usize::try_from(size)?)
}

/// What a recovery image says about the build it is: the version and patch
/// levels of its own ramdisk's system and vendor partition, which are older
/// than those installed beside it whenever the phone has taken an update.
/// The phone's secure services read these to tell the secure world which
/// build is running, and keys the installed system made are refused when
/// they say the wrong one, so they are left out here for the recovery to
/// fill in from the installed system once it has that mounted.
const BUILD_VERSION: [&str; 3] = ["ro.build.version.release", "ro.build.version.security_patch", "ro.vendor.build.security_patch"];

/// The scheduling profiles a recovery's programs look up by name. A
/// recovery's cgroup setup mounts no controllers, so of all a system's
/// profiles do, only the timer slack applies here.
const TASK_PROFILES: &[u8] = include_bytes!("task_profiles.json");

/// The init rules that give the USB port file transfer beside adb, which a
/// stock recovery does not offer.
const MTP_RC: &[u8] = include_bytes!("mtp.rc");

/// Keep Helium's adbd startup, which has no `sys.usb.config_disable`
/// condition. Remove its gadget binding action so Skyward can bind
/// `ffs.mtp` once both sets of descriptors are ready.
fn raphael_usb_rules(text: &str) -> Result<String> {
    let mut kept = String::with_capacity(text.len());
    let mut skip_action = false;
    let mut removed = 0;
    for line in text.split_inclusive('\n') {
        // An init section starts with an unindented directive. Keep the
        // other actions, services and imports even without blank lines.
        if line.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
            let mut words = line.split_ascii_whitespace();
            let action = words.next() == Some("on");
            let (mut mtp_adb, mut adb_ready) = (false, false);
            for word in words {
                mtp_adb |= word == "property:sys.usb.config=mtp,adb";
                adb_ready |= word == "property:sys.usb.ffs.ready=1";
            }
            skip_action = action && mtp_adb && adb_ready;
            removed += usize::from(skip_action);
        }
        if !skip_action {
            kept.push_str(line);
        }
    }
    ensure!(removed == 1, "expected one Helium mtp,adb binding action, found {removed}");
    Ok(kept)
}

/// A property file without the lines that set any of `names`.
fn without(props: &[u8], names: &[&str]) -> Vec<u8> {
    let mut out = Vec::with_capacity(props.len());
    for line in props.split_inclusive(|b| *b == b'\n') {
        let key = line.split(|b| *b == b'=').next().unwrap_or_default();
        if !names.iter().any(|n| n.as_bytes() == key) {
            out.extend_from_slice(line);
        }
    }
    out
}

/// Write `bytes`, the image `img` makes, to `out`.
fn write(out: &Path, img: &BootImage, bytes: &[u8]) -> Result<()> {
    std::fs::write(out, bytes).with_context(|| format!("write {}", out.display()))?;
    println!(
        "wrote {} ({} bytes kernel, {} bytes ramdisk, {} bytes in all)",
        out.display(),
        img.kernel.len(),
        img.ramdisk.len(),
        bytes.len()
    );
    Ok(())
}

fn list(image: &Path) -> Result<()> {
    let img = BootImage::read_recovery(image)?;
    println!(
        "header v{}  kernel {} bytes  ramdisk {} bytes  {:?}",
        img.header_version(),
        img.kernel.len(),
        img.ramdisk.len(),
        img.os_version_patch()
    );
    if img.ramdisk.is_empty() {
        return Ok(());
    }
    let rd = Ramdisk::decode(&img.ramdisk)?;
    for e in &rd.entries {
        println!("{:06o} {:>5}:{:<5} {:>10}  {}", e.mode, e.uid, e.gid, e.data.len(), e.name);
    }
    println!("{} entries", rd.entries.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raphael_starts_adbd_but_leaves_mtp_binding_to_skyward() {
        let text = concat!(
            "on property:sys.usb.config=mtp,adb && property:sys.usb.configfs=1\n",
            "    start adbd\n\n",
            "on property:sys.usb.config=adb && property:sys.usb.configfs=1\n",
            "    start adbd\n",
            "on property:sys.usb.ffs.ready=1 && property:sys.usb.config=mtp,adb && property:sys.usb.configfs=1\n",
            "    symlink /config/usb_gadget/g1/functions/mtp.gs0 /config/usb_gadget/g1/configs/b.1/f1\n",
            "on property:sys.usb.config=none && property:sys.usb.configfs=1\n",
            "    stop adbd\n",
        );
        assert_eq!(raphael_usb_rules(text).unwrap(), concat!(
            "on property:sys.usb.config=mtp,adb && property:sys.usb.configfs=1\n",
            "    start adbd\n\n",
            "on property:sys.usb.config=adb && property:sys.usb.configfs=1\n",
            "    start adbd\n",
            "on property:sys.usb.config=none && property:sys.usb.configfs=1\n",
            "    stop adbd\n",
        ));
        assert!(raphael_usb_rules("").is_err());
    }

    #[test]
    fn the_lines_that_set_a_name_are_the_only_ones_left_out() {
        let props = b"ro.build.id=TQ\nro.build.version.release=13\nro.build.version.release_or_codename=13\nro.product.name=ishtar\n\
ro.vendor.build.security_patch=2026-10-01\nro.vendor.build.security_patch_level=1\n";
        let out = without(props, &BUILD_VERSION);
        let text = String::from_utf8(out).expect("property files are text");
        assert!(!text.contains("ro.build.version.release=13"));
        assert!(!text.contains("ro.vendor.build.security_patch=2026-10-01"), "the vendor partition's patch level is left out too");
        assert!(text.contains("ro.build.version.release_or_codename=13"), "a longer name is left alone");
        assert!(text.contains("ro.vendor.build.security_patch_level=1"), "a longer name is left alone");
        assert!(text.contains("ro.build.id=TQ") && text.contains("ro.product.name=ishtar"));
    }

    #[test]
    fn the_profiles_name_all_the_recovery_asks_for() {
        let profiles: serde_json::Value = serde_json::from_slice(TASK_PROFILES).expect("the profiles are JSON");
        let names = |key: &str| -> Vec<String> {
            profiles[key].as_array().expect("a list").iter().map(|p| p["Name"].as_str().expect("a name").to_string()).collect()
        };
        let (plain, aggregate) = (names("Profiles"), names("AggregateProfiles"));
        // What libprocessgroup asks for when a program sets its scheduling
        // policy, and what the recovery's own init scripts give logd.
        let asked = [
            "SCHED_SP_DEFAULT",
            "SCHED_SP_BACKGROUND",
            "SCHED_SP_FOREGROUND",
            "SCHED_SP_TOP_APP",
            "SCHED_SP_SYSTEM",
            "SCHED_SP_RT_APP",
            "CPUSET_SP_DEFAULT",
            "CPUSET_SP_BACKGROUND",
            "CPUSET_SP_FOREGROUND",
            "CPUSET_SP_TOP_APP",
            "CPUSET_SP_SYSTEM",
            "CPUSET_SP_RESTRICTED",
            "BlkIOBackground",
            "BlkIOForeground",
            "ServiceCapacityLow",
        ];
        for name in asked {
            assert!(plain.iter().chain(&aggregate).any(|n| n == name), "{name} is missing");
        }
        for a in profiles["AggregateProfiles"].as_array().expect("a list") {
            for part in a["Profiles"].as_array().expect("a list") {
                let part = part.as_str().expect("a name");
                assert!(plain.iter().any(|n| n == part), "{} is made of {part}, which is not a profile", a["Name"]);
            }
        }
    }

    #[test]
    fn the_partition_is_as_large_as_a_stock_image_ending_in_its_footer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recovery.img");
        let mut whole = vec![0u8; 8192];
        whole[8192 - 64..8192 - 60].copy_from_slice(b"AVBf");
        std::fs::write(&path, &whole).unwrap();
        assert_eq!(partition_size(&path).unwrap(), 8192);
        std::fs::write(&path, &whole[..8000]).unwrap();
        assert!(partition_size(&path).is_err(), "an image cut short of its partition's end");
        std::fs::write(&path, b"AVBf").unwrap();
        assert!(partition_size(&path).is_err(), "too short to end in a footer");
    }

    #[test]
    fn a_file_without_a_last_newline_keeps_its_last_line() {
        let out = without(b"a=1\nro.build.version.release=13", &BUILD_VERSION);
        assert_eq!(out, b"a=1\n");
        let kept = without(b"a=1\nb=2", &BUILD_VERSION);
        assert_eq!(kept, b"a=1\nb=2");
    }
}
