use anyhow::{anyhow, bail, Context, Result};
use skyward_config::DeviceConfig;
use skyward_sys::{prop, ToldOnce};
use std::collections::HashMap;
use std::ffi::CStr;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::str::FromStr;
use std::sync::Mutex;

/// Version of this build, shown on the About page.
pub const VERSION: &str = match option_env!("SKYWARD_BUILD_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

const CPU: &str = "/sys/devices/system/cpu";
const POWER_SUPPLY: &str = "/sys/class/power_supply";
const SYS_BLOCK: &str = "/sys/class/block";
pub const RAPHAEL_PREMIUM_MODEL: &str = "Redmi K20 Pro Premium Edition";

/// What the recovery shows about the device. A source that may legitimately
/// be absent (no battery driver loaded, build properties missing from the
/// recovery ramdisk) is an `Option`; a source that exists but cannot be read
/// or parsed is an error. The installed system's partitions are the one
/// source the recovery has to do without: where their build properties
/// cannot be read, the details are as where nothing is mounted, and the
/// log says why.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceInfo {
    pub model: String,
    pub codename: String,
    pub soc: Option<skyward_config::Names>,
    pub cpu: Cpu,
    /// `MemTotal` in KiB.
    pub ram_kib: u64,
    /// Panel resolution as width × height in pixels.
    pub panel: Option<(u32, u32)>,
    /// Marketed screen diagonal in inches.
    pub screen: Option<f32>,
    /// Configured build identifier used for update and backup comparisons.
    pub os_version: Option<String>,
    /// Installed ROM version as shown to the user.
    pub os_display_version: Option<String>,
    pub android: Option<String>,
    /// The running system's locale or the installed build's default, such
    /// as `zh-CN`.
    pub locale: Option<String>,
    /// The time zone the installed system is built to start in, by its
    /// name in the tz database, such as `Asia/Shanghai`.
    pub time_zone: Option<String>,
    pub security_patch: Option<PatchLevel>,
    pub kernel: String,
    pub storage: Storage,
    pub battery: Option<Battery>,
    pub boot: Boot,
}

/// `ro.build.version.security_patch`, a calendar date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatchLevel {
    pub year: u16,
    pub month: u8,
    pub day: u8,
}

impl FromStr for PatchLevel {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let parts: Vec<&str> = s.split('-').collect();
        let [y, m, d] = parts.as_slice() else { bail!("security patch {s:?} is not YYYY-MM-DD") };
        let level = PatchLevel { year: parse(y, "patch year")?, month: parse(m, "patch month")?, day: parse(d, "patch day")? };
        if !(1..=12).contains(&level.month) || !(1..=31).contains(&level.day) {
            bail!("security patch {s:?} is not a date");
        }
        Ok(level)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cpu {
    pub cores: u32,
    /// Highest `cpuinfo_max_freq` across cores in kHz; absent until the
    /// cpufreq driver is loaded.
    pub max_khz: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Storage {
    /// Size of the userdata partition in bytes.
    pub total: u64,
    /// Free bytes on /data, counted like `File.getFreeSpace()`, while /data
    /// is mounted.
    pub free: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charge {
    Charging,
    Discharging,
    NotCharging,
    Full,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Battery {
    pub level: u8,
    pub charge: Charge,
    /// Tenths of a degree Celsius.
    pub temp: Option<i32>,
    /// Kernel `POWER_SUPPLY_HEALTH` text such as `Good`.
    pub health: Option<String>,
    pub cycles: Option<u32>,
    /// Design capacity in µAh.
    pub design: Option<u64>,
    /// Present full-charge capacity in µAh.
    pub full: Option<u64>,
    /// Voltage in µV.
    pub voltage: Option<u64>,
    /// A charger charging it quickly, as Xiaomi's Qualcomm phones tell
    /// beside their power supplies.
    pub quick: bool,
    /// A charger or a computer powers the phone, by cable or wirelessly: a
    /// power supply besides the battery is online.
    pub plugged: bool,
}

impl Battery {
    /// Whether it charges, or is full and topped up.
    pub fn charging(&self) -> bool {
        matches!(self.charge, Charge::Charging | Charge::Full)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Boot {
    /// From `androidboot.vbmeta.device_state`.
    pub unlocked: Option<bool>,
    /// `androidboot.verifiedbootstate`: green, yellow, orange or red.
    pub verified: Option<String>,
}

pub fn collect(cfg: &DeviceConfig) -> Result<DeviceInfo> {
    collect_with(cfg, battery_now()?)
}

/// The phone's details with `battery` for the battery, read apart: by one
/// who reads it oftener than the rest, or who goes on without it where it
/// cannot be read, as the pages do when they come up.
pub fn collect_with(cfg: &DeviceConfig, battery: Option<Battery>) -> Result<DeviceInfo> {
    let d = &cfg.display;
    let unlocked = match skyward_block::boot_param("androidboot.vbmeta.device_state")?.as_deref() {
        None => None,
        Some("locked") => Some(false),
        Some("unlocked") => Some(true),
        Some(other) => bail!("androidboot.vbmeta.device_state {other:?}"),
    };
    let system = SystemProps::current(cfg)?;
    let cpu = cpu(Path::new(CPU))?;
    let market_name = system.get("ro.product.marketname");
    let (model, soc) = hardware_names(cfg, cpu.max_khz, market_name.as_deref());
    let os_version = system.get(&cfg.device.os_version_prop);
    let android = system.get("ro.build.version.release");
    let os_display_version = system.display_version(os_version.as_deref(), android.as_deref());
    Ok(DeviceInfo {
        model,
        codename: cfg.device.codename.clone(),
        soc,
        cpu,
        ram_kib: mem_total(&read("/proc/meminfo")?)?,
        panel: (d.width > 0 && d.height > 0).then_some((d.width, d.height)),
        screen: d.diagonal,
        os_version,
        os_display_version,
        android,
        locale: system.locale(),
        time_zone: system.get(TIME_ZONE).filter(|zone| !zone.is_empty()),
        security_patch: system.get("ro.build.version.security_patch").map(|s| s.parse()).transpose()?,
        kernel: kernel_release()?,
        storage: storage()?,
        battery,
        boot: Boot { unlocked, verified: skyward_block::boot_param("androidboot.verifiedbootstate")? },
    })
}

fn hardware_names(cfg: &DeviceConfig, max_khz: Option<u32>, market_name: Option<&str>) -> (String, Option<skyward_config::Names>) {
    if cfg.device.codename == "raphael" {
        match max_khz {
            Some(2_956_800) => return (RAPHAEL_PREMIUM_MODEL.into(), Some(skyward_config::Names {
                hans: "高通骁龙 855+".into(),
                hant: "高通驍龍 855+".into(),
                en: "Qualcomm Snapdragon 855+".into(),
            })),
            Some(2_841_600) => {
                let model = market_name.filter(|name| name.eq_ignore_ascii_case("Mi 9T Pro")).unwrap_or(&cfg.device.model);
                return (model.into(), cfg.device.soc.clone());
            }
            _ => {}
        }
    }
    (market_name.filter(|name| !name.is_empty()).unwrap_or(&cfg.device.model).into(), cfg.device.soc.clone())
}

/// The property Android keeps its time zone under, by the zone's name in
/// the tz database: the one a build starts in among its build properties,
/// and the one set since among the properties init keeps.
const TIME_ZONE: &str = "persist.sys.timezone";

/// The locale Android last set, and the older separate properties it used
/// before keeping one locale tag.
const LOCALE: &str = "persist.sys.locale";
const LANGUAGE: &str = "persist.sys.language";
const COUNTRY: &str = "persist.sys.country";

/// Where init keeps the properties that last from one start to the next,
/// from the top of the data partition.
const KEPT_PROPS: &str = "property/persistent_properties";

/// init's `PersistentProperties` from persistent_properties.proto.
#[derive(Clone, PartialEq, prost::Message)]
struct KeptProps {
    #[prost(message, repeated, tag = "1")]
    properties: Vec<KeptProp>,
}

/// Its `PersistentPropertyRecord`.
#[derive(Clone, PartialEq, prost::Message)]
struct KeptProp {
    #[prost(string, optional, tag = "1")]
    name: Option<String>,
    #[prost(string, optional, tag = "2")]
    value: Option<String>,
}

/// The properties init keeps in the data partition, once it is mounted.
fn kept_properties(data: &Path) -> Result<Option<KeptProps>> {
    use prost::Message;
    let path = data.join(KEPT_PROPS);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let kept = KeptProps::decode(bytes.as_slice()).with_context(|| format!("read {} as init's kept properties", path.display()))?;
    Ok(Some(kept))
}

fn kept_value(kept: &KeptProps, name: &str) -> Option<String> {
    kept.properties.iter().find(|property| property.name.as_deref() == Some(name))
        .and_then(|property| property.value.as_deref()).map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned)
}

/// The locale the installed system is set to, as init keeps it in the data
/// partition mounted at `data`. Older Android releases kept its language and
/// country separately.
pub fn kept_locale(data: &Path) -> Result<Option<String>> {
    let Some(kept) = kept_properties(data)? else { return Ok(None) };
    Ok(kept_value(&kept, LOCALE).or_else(|| locale_parts(kept_value(&kept, LANGUAGE), kept_value(&kept, COUNTRY))))
}

/// The time zone the installed system is set to, by its name in the tz
/// database, as init keeps it in the data partition mounted at `data`. A
/// data partition made afresh keeps none until the system has started from
/// it.
pub fn kept_time_zone(data: &Path) -> Result<Option<String>> {
    let Some(kept) = kept_properties(data)? else { return Ok(None) };
    Ok(kept_value(&kept, TIME_ZONE))
}

/// Build properties of the system the About page describes.
enum SystemProps {
    /// Android is running and keeps them in its property area.
    Running,
    /// Recovery is running; they come from the build.prop files of the
    /// installed system's mounted partitions, none when nothing is mounted.
    Installed(HashMap<String, String>),
}

/// Why the installed system's properties could last not be read, as the
/// log was told: the details are collected again and again.
static PROPS_UNREAD: Mutex<ToldOnce> = Mutex::new(ToldOnce::new());

impl SystemProps {
    /// A recovery has to come up whatever state the installed system's
    /// partitions are in, so properties that cannot be read are none, as
    /// where nothing is mounted, and the log is told why.
    fn current(cfg: &DeviceConfig) -> Result<SystemProps> {
        if !skyward_config::ramdisk::in_recovery() {
            return Ok(SystemProps::Running);
        }
        let read = if cfg.raphael_retrofit {
            retrofit_props()
        } else if cfg.standalone_vendor {
            raphael_standard_props()
        } else {
            Ok(HashMap::new())
        };
        let why = read.as_ref().err().map(|e| format!("{e:#}"));
        if PROPS_UNREAD.lock().expect("nothing panics while it is held").untold(why.as_deref()) {
            skyward_sys::kmsg(&format!("the installed system's properties could not be read, and the phone's details go without them: {}", why.unwrap_or_default()))?;
        }
        Ok(SystemProps::Installed(read.unwrap_or_default()))
    }

    fn get(&self, name: &str) -> Option<String> {
        match self {
            SystemProps::Running => prop(name),
            SystemProps::Installed(props) => props.get(name).cloned(),
        }
    }

    /// The locale Android is running in, or the one an installed system is
    /// built to start in. Android releases and ROMs have written both a
    /// complete locale and separate language and region properties.
    fn locale(&self) -> Option<String> {
        locale_value(self.get(LOCALE))
            .or_else(|| locale_parts(self.get(LANGUAGE), self.get(COUNTRY)))
            .or_else(|| locale_value(self.get("ro.product.locale")))
            .or_else(|| locale_parts(self.get("ro.product.locale.language"), self.get("ro.product.locale.region")))
    }

    fn display_version(&self, build: Option<&str>, android: Option<&str>) -> Option<String> {
        let read = |key| self.get(key).and_then(|value| version_text(&value).map(str::to_owned));
        for (rom, keys) in [
            ("EvolutionX", ["ro.evolution.display.version", "ro.evolution.build.version"]),
            ("crDroid", ["ro.crdroid.display.version", "ro.crdroid.version"]),
            ("LineageOS", ["ro.lineage.display.version", "ro.lineage.version"]),
        ] {
            if let Some(version) = keys.into_iter().find_map(read) {
                return if version.get(..rom.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(rom)) {
                    Some(version)
                } else {
                    Some(format!("{rom} {version}"))
                };
            }
        }
        let display = read("ro.build.display.id").and_then(|version| {
            let id = [" release-keys", " test-keys", " dev-keys"].into_iter()
                .find_map(|suffix| version.strip_suffix(suffix)).unwrap_or(&version);
            has_version_name(id).then(|| id.to_owned())
        });
        if display.as_deref().is_some_and(|id| ["Flyme", "ColorOS"].into_iter().any(|rom| has_rom_prefix(id, rom))) {
            return display;
        }
        if let Some(version) = read("ro.flyme.version.id") {
            return Some(rom_version("Flyme", version));
        }
        if read("ro.build.version.realmeui").is_none() && read("ro.oxygen.version").is_none()
            && let Some(version) = ["ro.build.version.oplusrom", "ro.build.version.opporom"].into_iter().find_map(read)
        {
            return Some(rom_version("ColorOS", version));
        }
        if let Some(version) = read("ro.modversion").filter(|version| has_version_name(version)) {
            return Some(version);
        }
        if let Some(version) = build.and_then(version_text).filter(|version| has_version_name(version)) {
            return Some(version.to_owned());
        }
        display.or_else(|| read("ro.build.id"))
            .or_else(|| android.and_then(version_text).map(str::to_owned))
    }
}

fn locale_value(value: Option<String>) -> Option<String> {
    value.as_deref().map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned)
}

fn locale_parts(language: Option<String>, region: Option<String>) -> Option<String> {
    let language = language.as_deref().map(str::trim).filter(|value| !value.is_empty())?;
    let region = region.as_deref().map(str::trim).filter(|value| !value.is_empty());
    Some(region.map_or_else(|| language.to_owned(), |region| format!("{language}-{region}")))
}

fn has_rom_prefix(value: &str, rom: &str) -> bool {
    value.get(..rom.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(rom))
        && !value.as_bytes().get(rom.len()).is_some_and(u8::is_ascii_alphabetic)
}

fn rom_version(rom: &str, version: String) -> String {
    if has_rom_prefix(&version, rom) { version } else { format!("{rom} {version}") }
}

fn version_text(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && !value.eq_ignore_ascii_case("unknown")).then_some(value)
}

fn has_version_name(value: &str) -> bool {
    value.bytes().any(|byte| byte.is_ascii_alphabetic()) && !matches!(value, "release-keys" | "test-keys" | "dev-keys")
}

/// The order init reads build.prop files in at boot; later files override
/// earlier ones.
const PROP_ORDER: [&str; 8] = ["system", "system_ext", "system_dlkm", "vendor", "vendor_dlkm", "odm_dlkm", "odm", "product"];

/// What init names the properties the bootloader passes.
const BOOT_PROPS: &str = "ro.boot.";


fn retrofit_props() -> Result<HashMap<String, String>> {
    let mut parts = Vec::new();
    for (name, point) in [
        ("system", "/system_root"), ("system_ext", "/system_ext"),
        ("vendor", "/vendor"), ("odm", "/odm"), ("product", "/product"),
    ] {
        let point = Path::new(point);
        let Some(visible) = skyward_block::mount::visible(point)? else { continue };
        let dm_name = format!("skyward-retrofit-{name}");
        if visible.read_only && visible.root == Path::new("/")
            && skyward_block::dm::status(&dm_name)? == Some(visible.device)
        {
            parts.push((name.to_owned(), point));
        }
    }
    partition_props(parts)
}

fn raphael_standard_props() -> Result<HashMap<String, String>> {
    use skyward_block::{devnum, loopdev, mount, BY_NAME};
    let mut parts = Vec::new();
    for (name, point) in [("system", "/system_root"), ("vendor", "/vendor")] {
        let point = Path::new(point);
        let Some(shown) = mount::visible(point)? else { continue };
        let physical = [BY_NAME, "/dev/block/bootdevice/by-name"].iter()
            .any(|dir| devnum(Path::new(dir).join(name)).ok() == Some(shown.device));
        if standard_rom_mount(name, &shown, physical, || loopdev::matches_read_only_slice(shown.device,
            Path::new(loopdev::RAPHAEL_OLD_VENDOR), loopdev::RAPHAEL_OLD_SYSTEM_OFFSET, loopdev::RAPHAEL_OLD_SYSTEM_LENGTH))? {
            parts.push((name.to_owned(), point));
        }
    }
    standard_partition_props(parts)
}

fn standard_rom_mount(name: &str, shown: &skyward_block::mount::Visible, physical: bool,
    relocated: impl FnOnce() -> Result<bool>) -> Result<bool> {
    if !shown.read_only || shown.root != Path::new("/") {
        return Ok(false);
    }
    if physical {
        return Ok(matches!(shown.filesystem.as_str(), "ext4" | "erofs" | "f2fs"));
    }
    if name == "system" && shown.filesystem == "ext4" {
        return relocated();
    }
    Ok(false)
}

fn standard_partition_props(parts: Vec<(String, &Path)>) -> Result<HashMap<String, String>> {
    let embedded = parts.iter().find(|(name, _)| name == "system").map(|(_, root)| root.join("system"));
    let extra: Vec<_> = ["system_ext", "product"].into_iter().filter_map(|name| {
        let path = embedded.as_ref()?.join(name);
        path.symlink_metadata().is_ok_and(|meta| meta.is_dir()).then_some((name, path))
    }).collect();
    let mut ordered: Vec<_> = parts.into_iter().chain(extra.iter().map(|(name, path)| ((*name).to_owned(), path.as_path()))).collect();
    ordered.sort_by_key(|(name, _)| PROP_ORDER.iter().position(|part| *part == name).unwrap_or(PROP_ORDER.len()));
    partition_props(ordered)
}

fn partition_props<'a>(parts: impl IntoIterator<Item = (String, &'a Path)>) -> Result<HashMap<String, String>> {
    let mut props: HashMap<String, String> = skyward_sys::props(BOOT_PROPS).into_iter().collect();
    for (name, point) in parts {
        let files: &[&str] = match name.as_str() {
            "system" => &["build.prop", "system/build.prop"],
            "vendor" => &["default.prop", "build.prop"],
            _ => &["etc/build.prop", "build.prop"],
        };
        for f in files {
            let path = point.join(f);
            match fs::metadata(&path) {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e).with_context(|| format!("stat {}", path.display())),
                Ok(_) => {}
            }
            rsproperties::load_properties_from_file(&path, None, "u:r:init:s0", &mut props)
                .with_context(|| format!("read {}", path.display()))?;
        }
    }
    Ok(props)
}

fn read(path: impl AsRef<Path>) -> Result<String> {
    let p = path.as_ref();
    Ok(fs::read_to_string(p).with_context(|| format!("read {}", p.display()))?.trim().to_string())
}

/// `None` when the file does not exist; any other failure is an error.
fn read_opt(path: impl AsRef<Path>) -> Result<Option<String>> {
    let p = path.as_ref();
    match fs::read_to_string(p) {
        Ok(s) => Ok(Some(s.trim().to_string())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", p.display())),
    }
}

fn parse<T: FromStr>(s: &str, what: &str) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    s.parse().map_err(|e| anyhow!("{what}: {s:?}: {e}"))
}

fn parse_opt<T: FromStr>(path: impl AsRef<Path>, what: &str) -> Result<Option<T>>
where
    T::Err: std::fmt::Display,
{
    read_opt(path)?.map(|s| parse(&s, what)).transpose()
}

fn cpu(root: &Path) -> Result<Cpu> {
    let ids = cpulist(&read(root.join("possible"))?)?;
    let mut max_khz: Option<u32> = None;
    for id in &ids {
        let path = root.join(format!("cpu{id}/cpufreq/cpuinfo_max_freq"));
        if let Some(khz) = parse_opt::<u32>(&path, "cpuinfo_max_freq")? {
            max_khz = Some(max_khz.map_or(khz, |m| m.max(khz)));
        }
    }
    Ok(Cpu { cores: ids.len() as u32, max_khz })
}

/// Kernel cpulist syntax: comma-separated ids and inclusive ranges (`0-3,6`).
fn cpulist(s: &str) -> Result<Vec<u32>> {
    let mut ids = Vec::new();
    for part in s.split(',') {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b): (u32, u32) = (parse(a, "cpulist")?, parse(b, "cpulist")?);
                if a > b {
                    bail!("cpulist range {part:?} runs backwards");
                }
                ids.extend(a..=b);
            }
            None => ids.push(parse(part, "cpulist")?),
        }
    }
    Ok(ids)
}

fn mem_total(meminfo: &str) -> Result<u64> {
    let line = meminfo
        .lines()
        .find(|l| l.starts_with("MemTotal:"))
        .ok_or_else(|| anyhow!("MemTotal missing from /proc/meminfo"))?;
    let kib = line["MemTotal:".len()..]
        .trim()
        .strip_suffix("kB")
        .ok_or_else(|| anyhow!("MemTotal is not in kB: {line:?}"))?;
    parse(kib.trim(), "MemTotal")
}

fn kernel_release() -> Result<String> {
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut u) } != 0 {
        return Err(std::io::Error::last_os_error()).context("uname");
    }
    let release = unsafe { CStr::from_ptr(u.release.as_ptr()) };
    Ok(release.to_str().context("kernel release is not UTF-8")?.to_string())
}

fn storage() -> Result<Storage> {
    let link = Path::new(skyward_block::BY_NAME).join("userdata");
    let dev = fs::canonicalize(&link).with_context(|| format!("resolve {}", link.display()))?;
    let name = dev.file_name().ok_or_else(|| anyhow!("{} has no device name", dev.display()))?;
    let sectors: u64 = parse(&read(Path::new(SYS_BLOCK).join(name).join("size"))?, "block size")?;
    let data = Path::new("/data");
    let free = if is_mountpoint(data)? { Some(skyward_block::mount::space(data).context("read the room in /data")?.free) } else { None };
    Ok(Storage { total: sectors * 512, free })
}

/// A directory is a mountpoint when it lives on a different filesystem from
/// its parent.
fn is_mountpoint(path: &Path) -> Result<bool> {
    let parent = path.parent().ok_or_else(|| anyhow!("{} has no parent", path.display()))?;
    let here = fs::metadata(path).with_context(|| format!("stat {}", path.display()))?;
    let up = fs::metadata(parent).with_context(|| format!("stat {}", parent.display()))?;
    Ok(here.dev() != up.dev())
}

/// The battery as it is now.
pub fn battery_now() -> Result<Option<Battery>> {
    battery(Path::new(POWER_SUPPLY))
}

/// A battery with a usable state of charge, preferring the Android battery node.
fn battery(root: &Path) -> Result<Option<Battery>> {
    let entries = match fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("read {}", root.display())),
    };
    let mut dirs: Vec<_> = entries.map(|e| e.map(|e| e.path())).collect::<Result<_, _>>()?;
    dirs.sort();
    dirs.sort_by_key(|dir| dir.file_name().is_none_or(|name| name != "battery"));
    let mut first = None;
    let mut capacity_error = None;
    let mut plugged = false;
    for dir in dirs {
        let named_bms = dir.file_name().is_some_and(|name| name == "bms");
        match battery_text(&dir, "type").as_deref() {
            Some("Mains") if named_bms => {},
            Some("Battery") if first.is_none() => {
                match parse_opt::<u8>(dir.join("capacity"), "capacity") {
                    Ok(Some(level @ 0..=100)) => first = Some((dir, level)),
                    Ok(Some(level)) => { capacity_error.get_or_insert_with(|| anyhow!("{}: invalid battery capacity {level}", dir.display())); }
                    Err(error) => { capacity_error.get_or_insert(error); }
                    Ok(None) => {}
                }
            }
            Some("Battery" | "BMS") => {}
            Some(_) => plugged |= online(&dir).unwrap_or(false),
            None => {}
        }
    }
    let Some((dir, level)) = first else { return capacity_error.map_or(Ok(None), Err) };
    let charge = match battery_text(&dir, "status").as_deref() {
        Some("Charging") => Charge::Charging,
        Some("Discharging") => Charge::Discharging,
        Some("Not charging") => Charge::NotCharging,
        Some("Full") => Charge::Full,
        _ => Charge::Unknown,
    };
    // Qualcomm FG Gen4 registers `bms` as Mains, not BMS.
    let bms = root.join("bms");
    let bms = (dir.file_name().is_some_and(|name| name == "battery")
        && matches!(battery_text(&bms, "type").as_deref(), Some("BMS" | "Mains"))).then_some(bms.as_path());
    let gauge = |name, valid: fn(u64) -> bool| {
        battery_value(&dir, name).filter(|&v| valid(v))
            .or_else(|| battery_value(bms?, name).filter(|&v| valid(v)))
    };
    Ok(Some(Battery {
        level,
        charge,
        temp: battery_value(&dir, "temp").or_else(|| battery_value(bms?, "temp")),
        health: battery_text(&dir, "health"),
        cycles: gauge("cycle_count", |n| u32::try_from(n).is_ok()).map(|n| n as u32),
        design: gauge("charge_full_design", |n| n > 0),
        full: gauge("charge_full", |n| n > 0),
        voltage: gauge("voltage_now", |n| n > 0),
        // How quickly the charger charges: 0 normally, then fast, flash,
        // turbo and super, which the stock SystemUI all counts quick.
        quick: battery_value::<u8>(&root.with_file_name("qcom-battery"), "quick_charge_type").is_some_and(|k| (1..=4).contains(&k)),
        plugged,
    }))
}

fn battery_text(dir: &Path, name: &str) -> Option<String> {
    read(dir.join(name)).ok().filter(|value| !value.is_empty())
}

fn battery_value<T: FromStr>(dir: &Path, name: &str) -> Option<T> {
    battery_text(dir, name)?.parse().ok()
}

/// Whether the power supply in `dir` says a charger or a computer is
/// attached to it.
fn online(dir: &Path) -> Result<bool> {
    let path = dir.join("online");
    said_online(fs::read_to_string(&path)).with_context(|| format!("read {}", path.display()))
}

/// What a power supply's `online` file says, as reading it went. A supply
/// without one has no say, and one whose driver cannot tell yet, as
/// Qualcomm's USB-C connector cannot early in a boot, answers "try again":
/// either is taken as offline, and the next reading asks again.
fn said_online(read: std::io::Result<String>) -> std::io::Result<bool> {
    match read {
        Ok(s) => Ok(s.trim() == "1"),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::WouldBlock) => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display_version(system: &SystemProps) -> Option<String> {
        system.display_version(
            system.get("ro.build.version.incremental").as_deref(),
            system.get("ro.build.version.release").as_deref(),
        )
    }

    #[test]
    fn raphael_reads_properties_only_from_trusted_standard_rom_mounts() -> Result<()> {
        let mut shown = skyward_block::mount::Visible {
            device: (259, 54), filesystem: "ext4".into(), read_only: true, root: "/".into(),
        };
        for filesystem in ["ext4", "erofs", "f2fs", "tmpfs"] {
            shown.filesystem = filesystem.into();
            for name in ["system", "vendor"] {
                let supported = filesystem != "tmpfs";
                assert_eq!(standard_rom_mount(name, &shown, true, || panic!("physical mount"))?, supported);
                assert_eq!(standard_rom_mount(name, &shown, false, || Ok(true))?, name == "system" && filesystem == "ext4");
            }
        }
        shown.filesystem = "ext4".into();
        assert!(!standard_rom_mount("system", &shown, false, || Ok(false))?);
        shown.filesystem = "erofs".into();
        shown.read_only = false;
        assert!(!standard_rom_mount("system", &shown, true, || Ok(false))?);
        shown.read_only = true;
        shown.root = "/system".into();
        assert!(!standard_rom_mount("system", &shown, true, || Ok(false))?);
        Ok(())
    }

    #[test]
    fn the_system_locale_reads_complete_and_split_android_properties() {
        let locale = |properties: &[(&str, &str)]| {
            SystemProps::Installed(properties.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect()).locale()
        };
        assert_eq!(locale(&[("ro.product.locale", "zh-CN")]).as_deref(), Some("zh-CN"));
        assert_eq!(locale(&[("ro.product.locale.language", "zh"), ("ro.product.locale.region", "TW")]).as_deref(), Some("zh-TW"));
        assert_eq!(locale(&[("ro.product.locale.language", "tr")]).as_deref(), Some("tr"));
        assert_eq!(locale(&[(LOCALE, " vi-VN "), ("ro.product.locale", "en-US")]).as_deref(), Some("vi-VN"), "the current locale wins over the build default");
        assert_eq!(locale(&[(LANGUAGE, "in"), (COUNTRY, "ID"), ("ro.product.locale", "en-US")]).as_deref(), Some("in-ID"), "older current properties win too");
        assert_eq!(locale(&[("ro.product.locale", " ")]), None);
    }

    #[test]
    fn raphael_uses_the_rom_version_from_the_product_build_props() {
        let root = tempfile::tempdir().unwrap();
        let system = root.path().join("system_root");
        let embedded = system.join("system/product");
        let product = root.path().join("product");
        fs::create_dir_all(system.join("system")).unwrap();
        fs::write(system.join("system/build.prop"), "ro.build.version.incremental=1783662972\nro.build.version.release=16\nro.build.display.id=BP4A.251205.006 release-keys\n").unwrap();
        fs::create_dir_all(product.join("etc")).unwrap();
        fs::write(product.join("etc/build.prop"), "ro.evolution.build.version=EvolutionX-16.0-20260710-raphael-11.9-Official\nro.evolution.display.version=v11.9-20260710\nro.lineage.version=23.0-raphael\n").unwrap();
        std::os::unix::fs::symlink(&product, &embedded).unwrap();
        let standard_unmounted = SystemProps::Installed(standard_partition_props(vec![("system".into(), &system)]).unwrap());
        assert_eq!(display_version(&standard_unmounted).as_deref(), Some("BP4A.251205.006"));
        let dynamic = SystemProps::Installed(partition_props([("system".into(), system.as_path()), ("product".into(), product.as_path())]).unwrap());
        fs::remove_file(&embedded).unwrap();
        fs::rename(product, embedded).unwrap();
        let standard = SystemProps::Installed(standard_partition_props(vec![("system".into(), &system)]).unwrap());
        for properties in [dynamic, standard] {
            assert_eq!(display_version(&properties).as_deref(), Some("EvolutionX v11.9-20260710"));
            assert_eq!(properties.get("ro.build.version.incremental").as_deref(), Some("1783662972"));
        }
    }

    #[test]
    fn raphael_preserves_xiaomi_versions_and_ignores_bare_build_numbers() {
        let version = |props: &[(&str, &str)]| {
            display_version(&SystemProps::Installed(props.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()))
        };
        let incremental = "ro.build.version.incremental";
        for build in ["V12.5.6.0.RFKCNXM", "OS4.0.0.16.V2.5"] {
            assert_eq!(version(&[(incremental, build)]).as_deref(), Some(build));
        }
        assert_eq!(version(&[(incremental, "1783662972"), ("ro.crdroid.version", "12.11"), ("ro.lineage.version", "23.0-raphael")]).as_deref(), Some("crDroid 12.11"));
        assert_eq!(version(&[(incremental, "1783662972"), ("ro.lineage.display.version", "23.0-20261201-raphael")]).as_deref(), Some("LineageOS 23.0-20261201-raphael"));
        assert_eq!(version(&[(incremental, "1783662972"), ("ro.evolution.build.version", "EvolutionX-16.0-raphael")]).as_deref(), Some("EvolutionX-16.0-raphael"));
        assert_eq!(version(&[(incremental, "1783662972"), ("ro.build.display.id", "2026.12.07"), ("ro.build.version.release", "16")]).as_deref(), Some("16"));
        assert_eq!(version(&[(incremental, "1783662972"), ("ro.build.display.id", "unknown")]), None);
        assert_eq!(version(&[]), None);
    }

    #[test]
    fn shows_a_reported_build_id_without_combining_it_with_the_android_release() {
        for (release, display, build, expected) in [
            ("11", "RQ2A.210305.006", "RQ2A.210305.005", "RQ2A.210305.006"),
            ("17", "ZK7.260101.123 dev-keys", "ZK7.260101.123", "ZK7.260101.123"),
            ("17", "unknown", "ZK7.260101.124", "ZK7.260101.124"),
        ] {
            let system = SystemProps::Installed([
                ("ro.build.display.id".into(), display.into()), ("ro.build.id".into(), build.into()),
            ].into_iter().collect());
            assert_eq!(system.display_version(None, Some(release)).as_deref(), Some(expected));
        }
    }

    #[test]
    fn raphael_shows_flyme_and_coloros_versions_without_the_android_prefix() {
        let version = |android: &str, props: &[(&str, &str)]| {
            let properties = SystemProps::Installed(props.iter().copied().chain([
                ("ro.build.version.release", android), ("ro.build.version.incremental", "123456789"),
            ]).map(|(key, value)| (key.to_owned(), value.to_owned())).collect());
            display_version(&properties)
        };
        assert_eq!(version("13", &[("ro.build.display.id", "Flyme 10.23.7.27 daily")]).as_deref(), Some("Flyme 10.23.7.27 daily"));
        assert_eq!(version("13", &[("ro.flyme.version.id", "Flyme 10.23.7.27 daily"), ("ro.build.display.id", "TP1A.220624.014")]).as_deref(), Some("Flyme 10.23.7.27 daily"));
        assert_eq!(version("16", &[("ro.build.display.id", "ColorOS16.0.7.200 release-keys"), ("ro.build.version.oplusrom", "V16.0.0")]).as_deref(), Some("ColorOS16.0.7.200"));
        assert_eq!(version("16", &[("ro.build.version.oplusrom", "V16.0.0")]).as_deref(), Some("ColorOS V16.0.0"));
        assert_eq!(version("11", &[("ro.build.version.opporom", "ColorOS 11.1")]).as_deref(), Some("ColorOS 11.1"));
        for marker in ["ro.build.version.realmeui", "ro.oxygen.version"] {
            assert_eq!(version("16", &[(marker, "16"), ("ro.build.version.oplusrom", "V16.0.0")]).as_deref(), Some("16"));
        }
    }

    #[test]
    fn raphael_reports_the_cpu_edition_without_trusting_the_rom_name() {
        let cfg = DeviceConfig::parse(include_str!("../../../devices/local/raphael.toml")).unwrap();
        let (model, soc) = hardware_names(&cfg, Some(2_956_800), Some("Redmi K20 Pro"));
        assert_eq!(model, RAPHAEL_PREMIUM_MODEL);
        assert_eq!(soc.unwrap().en, "Qualcomm Snapdragon 855+");
        assert_eq!(hardware_names(&cfg, Some(2_956_800), None).0, RAPHAEL_PREMIUM_MODEL);
        let (model, soc) = hardware_names(&cfg, Some(2_841_600), Some(RAPHAEL_PREMIUM_MODEL));
        assert_eq!(model, "Redmi K20 Pro");
        assert_eq!(soc.unwrap().en, "Qualcomm Snapdragon 855");
        assert_eq!(hardware_names(&cfg, Some(2_841_600), Some("Mi 9T Pro")).0, "Mi 9T Pro");
        assert_eq!(hardware_names(&cfg, None, None).0, "Redmi K20 Pro");
        let other = DeviceConfig::parse("[device]\ncodename = \"other\"\n").unwrap();
        assert_eq!(hardware_names(&other, Some(2_956_800), Some("Other")).0, "Other");
    }

    #[test]
    fn cpulist_ranges_and_singles() {
        assert_eq!(cpulist("0-7").unwrap(), (0..8).collect::<Vec<_>>());
        assert_eq!(cpulist("0-3,6,8-9").unwrap(), vec![0, 1, 2, 3, 6, 8, 9]);
        assert_eq!(cpulist("0").unwrap(), vec![0]);
        assert!(cpulist("3-1").is_err());
        assert!(cpulist("").is_err());
    }

    #[test]
    fn mem_total_from_meminfo() {
        // Values reported by a Xiaomi 17 Ultra.
        let text = "MemTotal:       15472464 kB\nMemFree:         2381608 kB\n";
        assert_eq!(mem_total(text).unwrap(), 15_472_464);
        assert!(mem_total("MemFree: 1 kB\n").is_err());
    }

    #[test]
    fn the_system_locale_and_time_zone_are_read_from_what_init_keeps() {
        use prost::Message;
        let record = |name: &str, value: &str| KeptProp { name: Some(name.into()), value: Some(value.into()) };
        let data = tempfile::tempdir().unwrap();
        assert_eq!(kept_time_zone(data.path()).unwrap(), None, "a data partition made afresh");
        assert_eq!(kept_locale(data.path()).unwrap(), None);
        let file = data.path().join(KEPT_PROPS);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let kept = KeptProps { properties: vec![record(LOCALE, "tr-TR"), record(TIME_ZONE, "Europe/Istanbul"), record("persist.sys.timezone_confidence", "100")] };
        fs::write(&file, kept.encode_to_vec()).unwrap();
        assert_eq!(kept_locale(data.path()).unwrap().as_deref(), Some("tr-TR"));
        assert_eq!(kept_time_zone(data.path()).unwrap().as_deref(), Some("Europe/Istanbul"));
        fs::write(&file, KeptProps { properties: vec![record(LOCALE, ""), record(LANGUAGE, "zh"), record(COUNTRY, "TW"), record(TIME_ZONE, "")] }.encode_to_vec()).unwrap();
        assert_eq!(kept_locale(data.path()).unwrap().as_deref(), Some("zh-TW"), "older Android kept the locale in two properties");
        assert_eq!(kept_time_zone(data.path()).unwrap(), None, "a system that has set none");
        fs::write(&file, [0xff, 0xff, 0xff]).unwrap();
        assert!(kept_locale(data.path()).is_err(), "a file that is not init's");
        assert!(kept_time_zone(data.path()).is_err(), "a file that is not init's");
    }

    #[test]
    fn patch_level_parses_dates_only() {
        let p: PatchLevel = "2026-10-01".parse().unwrap();
        assert_eq!(p, PatchLevel { year: 2026, month: 10, day: 1 });
        assert!("2026-13-01".parse::<PatchLevel>().is_err());
        assert!("2026-10".parse::<PatchLevel>().is_err());
        assert!("October 2026".parse::<PatchLevel>().is_err());
    }

    #[test]
    fn kernel_release_is_readable() {
        assert!(!kernel_release().unwrap().is_empty());
    }

    #[test]
    fn raphael_keeps_battery_when_individual_sysfs_reads_fail() -> Result<()> {
        let class = tempfile::tempdir()?;
        let supplies = class.path().join("power_supply");
        let add = |name: &str, attrs: &[(&str, &str)]| -> Result<()> {
            let dir = supplies.join(name);
            fs::create_dir_all(&dir)?;
            for (file, value) in attrs {
                fs::write(dir.join(file), value)?;
            }
            Ok(())
        };
        add("aux-battery", &[("type", "Battery"), ("capacity", "100")])?;
        add("battery", &[("type", "Battery"), ("capacity", "62"), ("status", "Discharging"), ("temp", "329"), ("charge_full", "0"), ("voltage_now", "4012000")])?;
        add("bms", &[("type", "BMS"), ("cycle_count", "277"), ("charge_full_design", "4000000"), ("charge_full", "3550000"), ("voltage_now", "3900000")])?;
        add("usb", &[("type", "USB")])?;
        // A directory in place of an attribute gives an actual I/O error,
        // unlike a missing file (which was already treated as optional).
        fs::create_dir(supplies.join("usb/online"))?;
        fs::create_dir(supplies.join("battery/cycle_count"))?;
        let reading = battery(&supplies)?.expect("usable primary battery");
        assert_eq!((reading.level, reading.charge, reading.temp), (62, Charge::Discharging, Some(329)));
        assert_eq!((reading.cycles, reading.design, reading.full, reading.voltage), (Some(277), Some(4_000_000), Some(3_550_000), Some(4_012_000)));
        assert!(!reading.plugged);
        add("battery", &[("charge_full_design", "0")])?;
        add("bms", &[("type", "Mains"), ("online", "1"), ("charge_full_design", "0"), ("charge_full", "3979000")])?;
        let reading = battery(&supplies)?.unwrap();
        assert_eq!((reading.design, reading.full, reading.cycles), (None, Some(3_979_000), Some(277)));
        assert!(!reading.plugged, "the fuel gauge is not a charger");
        add("battery", &[("status", "Driver initializing")])?;
        assert_eq!(battery(&supplies)?.unwrap().charge, Charge::Unknown);
        Ok(())
    }

    #[test]
    fn no_battery_level_is_invented_for_a_missing_or_invalid_capacity() -> Result<()> {
        let class = tempfile::tempdir()?;
        let dir = class.path().join("battery");
        fs::create_dir(&dir)?;
        fs::write(dir.join("type"), "Battery")?;
        assert!(battery(class.path())?.is_none());
        fs::write(dir.join("capacity"), "255")?;
        assert!(battery(class.path()).is_err());
        Ok(())
    }

    #[test]
    fn a_battery_charged_quickly_says_so_beside_the_power_supplies() {
        // The 17 Ultra's in the recovery, on a charger it charges slowly on.
        let class = tempfile::tempdir().unwrap();
        let supplies = class.path().join("power_supply");
        let bat = supplies.join("battery");
        fs::create_dir_all(&bat).unwrap();
        for (name, value) in [("type", "Battery"), ("status", "Charging"), ("capacity", "96"), ("temp", "377")] {
            fs::write(bat.join(name), format!("{value}\n")).unwrap();
        }
        let b = battery(&supplies).unwrap().expect("a battery");
        assert_eq!((b.level, b.temp, b.quick), (96, Some(377), false), "a phone that does not tell charges as it may");
        let qcom = class.path().join("qcom-battery");
        fs::create_dir_all(&qcom).unwrap();
        fs::write(qcom.join("quick_charge_type"), "0\n").unwrap();
        assert!(!battery(&supplies).unwrap().expect("a battery").quick);
        fs::write(qcom.join("quick_charge_type"), "3\n").unwrap();
        assert!(battery(&supplies).unwrap().expect("a battery").quick, "turbo charging is quick");
    }

    #[test]
    fn the_phone_is_plugged_in_while_a_power_supply_besides_the_battery_is_online() {
        // The 13 Ultra's power supplies in the recovery.
        let class = tempfile::tempdir().unwrap();
        let supplies = class.path().join("power_supply");
        let supply = |name: &str, files: &[(&str, &str)]| {
            let dir = supplies.join(name);
            fs::create_dir_all(&dir).unwrap();
            for (file, value) in files {
                fs::write(dir.join(file), format!("{value}\n")).unwrap();
            }
        };
        supply("battery", &[("type", "Battery"), ("status", "Discharging"), ("capacity", "80")]);
        supply("usb", &[("type", "USB"), ("online", "0")]);
        supply("wireless", &[("type", "Wireless"), ("online", "0")]);
        supply("ucsi-source-psy-soc:qcom,pmic_glink:qcom,ucsi1", &[("type", "USB"), ("online", "0")]);
        assert!(!battery(&supplies).unwrap().expect("a battery").plugged, "on its battery alone");
        supply("usb", &[("type", "USB_PD"), ("online", "1")]);
        supply("ucsi-source-psy-soc:qcom,pmic_glink:qcom,ucsi1", &[("online", "1")]);
        assert!(battery(&supplies).unwrap().expect("a battery").plugged, "on a charger's cable");
        supply("usb", &[("type", "USB"), ("online", "0")]);
        supply("ucsi-source-psy-soc:qcom,pmic_glink:qcom,ucsi1", &[("online", "0")]);
        supply("wireless", &[("online", "1")]);
        assert!(battery(&supplies).unwrap().expect("a battery").plugged, "on a wireless charger");
    }

    #[test]
    fn a_power_supply_that_cannot_tell_yet_is_taken_as_offline() {
        use std::io::Error;
        assert!(said_online(Ok("1\n".into())).unwrap());
        assert!(!said_online(Ok("0\n".into())).unwrap());
        assert!(!said_online(Err(Error::from(ErrorKind::WouldBlock))).unwrap(), "Qualcomm's USB-C connector early in a boot");
        assert!(!said_online(Err(Error::from(ErrorKind::NotFound))).unwrap(), "a supply without the file");
        assert!(said_online(Err(Error::from(ErrorKind::PermissionDenied))).is_err(), "anything else is an error");
    }
}
