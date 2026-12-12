use anyhow::{Context, Result, ensure};
#[path = "browser_downloads.rs"]
pub(crate) mod downloads;
use downloads::Downloads;
#[cfg(any(target_os = "android", test))]
#[path = "browser_audio.rs"]
mod audio;
use skyward_ui::{app::{BrowserDownload, WebInput}, media::BrowserFrame};
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    os::unix::process::CommandExt,
    process::{Child, Command, ExitStatus, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

const MAGIC: u32 = 0x41525032;
const PACKET: usize = 2072;
const WIDTH: u32 = 1080;
const HEIGHT: u32 = 2100;
const FRAME: usize = (WIDTH * HEIGHT * 4) as usize;
const SHARED: usize = 2 * FRAME;
const GRACE: Duration = Duration::from_millis(350);
const STARTUP: Duration = Duration::from_secs(25);
const WEB_PROCESS_STOPPED: &str = "Browser process stopped.";

fn syscall(result: i32) -> io::Result<i32> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) }
}

fn packet(kind: u32, sequence: u32, x: u32, y: u32, value: u32, text: &str) -> [u8; PACKET] {
    assert!(text.len() < 2048);
    let mut bytes = [0; PACKET];
    for (field, word) in bytes.chunks_exact_mut(4).zip([MAGIC, kind, sequence, x, y, value]) {
        field.copy_from_slice(&word.to_le_bytes());
    }
    bytes[24..24 + text.len()].copy_from_slice(text.as_bytes());
    bytes
}

enum Update {
    Pixels(u32), Status(String, u32), Error(String), Keyboard(bool), Download(u32, u32, u32, String), Ignore,
}

fn parse(bytes: &[u8; PACKET], previous: u32) -> Result<Update> {
    let [magic, kind, seq, x, y, value] = std::array::from_fn(|index| {
        u32::from_le_bytes(bytes[index * 4..index * 4 + 4].try_into().unwrap())
    });
    let end = bytes[24..].iter().position(|&byte| byte == 0).context("unterminated AERA Browser message")?;
    ensure!(magic == MAGIC, "invalid AERA Browser packet header");
    let label = || String::from_utf8_lossy(&bytes[24..24 + end]).chars()
        .filter(|ch| !ch.is_control()).take(512).collect();
    Ok(match kind {
        32 if seq == previous.wrapping_add(1) && x == WIDTH && y == HEIGHT && value as usize == FRAME => Update::Pixels(seq),
        33 if x <= 1 && y <= 1 && value <= 100 => Update::Status(label(), value),
        34 => Update::Error(label()),
        35 if value <= 10 => Update::Keyboard(true),
        36 => Update::Keyboard(false),
        37..=41 if seq > 0 && x <= 100 && y <= i32::MAX as u32 => Update::Download(kind, seq, x,
            if kind == 39 { std::str::from_utf8(&bytes[24..24 + end]).unwrap_or_default().into() } else { label() }),
        42 | 43 => Update::Ignore,
        _ => anyhow::bail!("invalid AERA Browser worker message ({kind})"),
    })
}

struct Frames {
    shared: *mut libc::c_void,
    snapshots: [Arc<Vec<u8>>; 2],
}

impl Frames {
    fn new() -> Result<(Self, OwnedFd)> {
        let fd = syscall(unsafe { libc::syscall(libc::SYS_memfd_create, c"skyward-aera-frame".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) } as i32)?;
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let raw = fd.as_raw_fd();
        syscall(unsafe { libc::ftruncate(raw, SHARED as libc::off_t) })?;
        syscall(unsafe { libc::fcntl(raw, libc::F_ADD_SEALS, libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL) })?;
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), SHARED, libc::PROT_READ, libc::MAP_SHARED, raw, 0) };
        ensure!(ptr != libc::MAP_FAILED, "map browser frame buffer: {}", io::Error::last_os_error());
        Ok((Self { shared: ptr, snapshots: [Arc::default(), Arc::default()] }, fd))
    }

    fn copy(&mut self, seq: u32) -> Result<BrowserFrame> {
        let slot = seq as usize % 2;
        let snapshot = &mut self.snapshots[slot];
        if Arc::get_mut(snapshot).is_none() {
            *snapshot = Arc::default();
        }
        let pixels = Arc::get_mut(snapshot).expect("private snapshot");
        if pixels.len() < FRAME {
            pixels.reserve_exact(FRAME - pixels.len());
        }
        unsafe {
            let source = self.shared.cast::<u8>().add(slot * FRAME);
            std::ptr::copy_nonoverlapping(source, pixels.as_mut_ptr(), FRAME);
            pixels.set_len(FRAME);
        }
        BrowserFrame::shared_bgrx((WIDTH, HEIGHT), Arc::clone(snapshot))
    }
}

impl Drop for Frames {
    fn drop(&mut self) { unsafe { libc::munmap(self.shared, SHARED); } }
}

#[derive(Default)]
pub struct ViewUpdate {
    pub frame: Option<BrowserFrame>,
    pub copy_us: u64,
    pub uri: Option<String>,
    pub notice: Option<String>,
    pub keyboard: Option<bool>,
    pub progress: Option<(bool, u32)>,
    pub downloads: Vec<(u32, BrowserDownload)>,
}

#[derive(Default)]
pub struct ExitReport {
    pub web_process_stopped: bool,
    pub worker_error: Option<String>,
    pub host_error: Option<String>,
}

impl ExitReport {
    fn worker_error(&mut self, message: &str) {
        if message == WEB_PROCESS_STOPPED { self.web_process_stopped = true; }
        if !message.is_empty() { self.worker_error = Some(message.into()); }
    }
}

pub struct BrowserSession {
    channel: OwnedFd,
    frames: Frames,
    _root: tempfile::TempDir,
    child: Child,
    reaped: bool,
    closing: Option<Instant>,
    forced: bool,
    started: Instant,
    framed: bool,
    sequence: u32,
    report: ExitReport,
    retry_address: Option<String>,
    awaiting_retry_uri: bool,
    downloads: Option<Downloads>,
    #[cfg(target_os = "android")]
    audio: Option<audio::AudioBridge>,
}

#[cfg(any(target_os = "android", test))]
fn stage_font(root: &std::path::Path, bytes: &[u8], family: &str) -> Result<()> {
    use std::{fs, io::Write, os::unix::fs::{OpenOptionsExt, PermissionsExt}};

    ensure!(!family.is_empty() && !family.chars().any(char::is_control), "invalid browser font family");
    let family = family.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let directory = root.join("skyward-font");
    fs::create_dir(&directory)?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o755))?;
    let write = |name: &str, bytes: &[u8]| -> Result<()> {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o644).open(directory.join(name))?;
        file.write_all(bytes)?;
        file.set_permissions(fs::Permissions::from_mode(0o644))?;
        Ok(())
    };
    let extension = if bytes.starts_with(b"OTTO") { "otf" } else { "ttf" };
    write(&format!("selected.{extension}"), bytes)?;
    let mut config = String::from("<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">\n<fontconfig>\n  <include>/etc/fonts/fonts.conf</include>\n  <dir>/skyward-font</dir>\n");
    for generic in ["sans-serif", "system-ui", "serif"] {
        config.push_str(&format!("  <alias binding=\"strong\"><family>{generic}</family><prefer><family>{family}</family></prefer></alias>\n"));
    }
    config.push_str("</fontconfig>\n");
    write("fonts.conf", config.as_bytes())
}

impl BrowserSession {
    #[cfg(target_os = "android")]
    pub fn start(mut package: super::Package, dns: std::net::Ipv4Addr, retry_address: Option<String>, font: Option<(&[u8], &str)>, speaker_volume: Option<u8>) -> Result<Self> {
        const JAIL: &str = "/system/bin/skyward-aera-browser-jail";
        ensure!(package.plugin.kind == super::Kind::Browser && !dns.is_unspecified(), "invalid browser launch configuration");
        ensure!(std::path::Path::new(JAIL).is_file(), "AERA Browser isolation is not packaged in this Recovery");
        let meminfo = std::fs::read_to_string("/proc/meminfo")?;
        let available = meminfo.lines().find_map(|line| line.strip_prefix("MemAvailable:")
            .and_then(|text| text.split_whitespace().next()).and_then(|size| size.parse::<u64>().ok())).unwrap_or(0);
        let font_bytes = font.map_or(0, |(bytes, _)| bytes.len() as u64);
        ensure!(available >= (package.plugin.expanded + font_bytes + SHARED as u64 + (256 << 20)).div_ceil(1024), "not enough available RAM for AERA Browser");
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::Builder::new().prefix("skyward-aera-web-")
            .permissions(std::fs::Permissions::from_mode(0o700)).tempdir_in("/tmp")?;
        package.stage(root.path()).context("stage signed AERA Browser")?;
        let mut command = Command::new(JAIL);
        command.arg(root.path()).arg(dns.to_string());
        if let Some((bytes, family)) = font {
            stage_font(root.path(), bytes, family).context("stage the applied AERA font for the browser")?;
            command.arg("--font");
        }
        let storage = std::path::Path::new(skyward_crypto::data::SDCARD);
        let downloads = if !package.plugin.download_storage { None } else { match (|| {
            ensure!(skyward_block::mount::visible(storage)?.is_some_and(|volume| !volume.read_only),
                "internal storage is not mounted read-write");
            Downloads::new(storage, downloads::BROWSER_UID)
        })() {
            Ok(downloads) => Some(downloads),
            Err(error) => {
                let _ = skyward_sys::kmsg(&format!("AERA Browser: download storage unavailable: {error:#}"));
                None
            }
        } };
        let audio = speaker_volume.filter(|_| package.plugin.official && package.plugin.audio_output
            && std::path::Path::new(crate::media::PLAYER).is_file()).and_then(|volume| match audio::AudioBridge::start(volume) {
            Ok(bridge) => Some(bridge),
            Err(error) => {
                let _ = skyward_sys::kmsg(&format!("AERA audio: cannot start bridge: {error}"));
                None
            }
        });
        let mut session = Self::launch(command, root, downloads)?;
        session.audio = audio;
        session.awaiting_retry_uri = retry_address.is_some();
        session.retry_address = retry_address;
        Ok(session)
    }

    fn launch(mut command: Command, root: tempfile::TempDir, downloads: Option<Downloads>) -> Result<Self> {
        let (frames, memfd) = Frames::new()?;
        let mut pair = [-1; 2];
        syscall(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, pair.as_mut_ptr()) })?;
        let (channel, peer) = unsafe { (OwnedFd::from_raw_fd(pair[0]), OwnedFd::from_raw_fd(pair[1])) };
        let dup = |fd: &OwnedFd| -> Result<OwnedFd> {
            let raw = syscall(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) })?;
            Ok(unsafe { OwnedFd::from_raw_fd(raw) })
        };
        let (in_frames, in_peer) = (dup(&memfd)?, dup(&peer)?);
        let in_downloads = downloads.as_ref().map(|staging| dup(staging.fd())).transpose()?;
        if let Some(downloads) = &downloads {
            command.arg(downloads.session_name());
        }
        let (frames_fd, peer_fd) = (in_frames.as_raw_fd(), in_peer.as_raw_fd());
        let downloads_fd = in_downloads.as_ref().map(AsRawFd::as_raw_fd);
        let first_closed = if downloads_fd.is_some() { 6 } else { 5 };
        let parent = unsafe { libc::getpid() };
        let limit = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
        ensure!((10..=1_048_576).contains(&limit), "unsupported file descriptor limit");
        command.env_clear().stdin(Stdio::null()).stdout(Stdio::null())
            .stderr(Stdio::null()).process_group(0);
        unsafe { command.pre_exec(move || {
            syscall(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM))?;
            if libc::getppid() != parent { return Err(io::Error::from_raw_os_error(libc::ECHILD)); }
            syscall(libc::dup2(frames_fd, 3))?;
            syscall(libc::dup2(peer_fd, 4))?;
            if let Some(fd) = downloads_fd { syscall(libc::dup2(fd, 5))?; }
            if libc::syscall(libc::SYS_close_range, first_closed as u32, u32::MAX, 4_u32) != 0 {
                for fd in first_closed..limit as RawFd {
                    if let Err(error) = syscall(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC))
                        && error.raw_os_error() != Some(libc::EBADF) { return Err(error); }
                }
            }
            Ok(())
        }); }
        let child = command.spawn().context("start trusted AERA Browser launcher")?;
        Ok(Self { channel, frames, _root: root, child, reaped: false, closing: None,
            forced: false, started: Instant::now(), framed: false, sequence: 0,
            report: ExitReport::default(), retry_address: None, awaiting_retry_uri: false, downloads,
            #[cfg(target_os = "android")]
            audio: None,
        })
    }

    fn send(&self, bytes: [u8; PACKET]) -> io::Result<()> {
        let count = unsafe { libc::send(self.channel.as_raw_fd(), bytes.as_ptr().cast(), PACKET, libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
        if count == PACKET as isize { Ok(()) }
        else if count < 0 { Err(io::Error::last_os_error()) }
        else { Err(io::Error::other("short AERA Browser packet")) }
    }

    pub fn input(&self, input: WebInput) -> Result<()> {
        if self.is_closing() { return Ok(()); }
        let discardable = matches!(input, WebInput::Touch(7, ..));
        let bytes = match input {
            WebInput::Back => packet(2, 0, 0, 0, 0, ""),
            WebInput::Forward => packet(3, 0, 0, 0, 0, ""),
            WebInput::Reload => packet(4, 0, 0, 0, 0, ""),
            WebInput::Zoom(zoom) => {
                ensure!((50..=300).contains(&zoom), "invalid browser zoom");
                packet(12, 0, 0, 0, zoom, "")
            }
            WebInput::Touch(kind, x, y) => {
                ensure!((6..=8).contains(&kind) && x < 360 && y < 700, "invalid browser touch");
                packet(kind, 0, x, y, 0, "")
            }
            WebInput::Key(key) => packet(9, 0, 0, 0, key, ""),
            WebInput::Stop => packet(5, 0, 0, 0, 0, ""),
            WebInput::CancelDownload(id) => packet(13, id, 0, 0, 0, ""),
            WebInput::Navigate(uri) => {
                ensure!(uri.len() < 2048 && !uri.contains('\0'), "invalid browser address");
                packet(1, 0, 0, 0, 0, &uri)
            }
        };
        if let Err(error) = self.send(bytes) {
            if discardable && error.kind() == io::ErrorKind::WouldBlock { return Ok(()); }
            return Err(error.into());
        }
        Ok(())
    }

    pub fn update(&mut self) -> Result<ViewUpdate> {
        let mut view = ViewUpdate::default();
        if self.is_closing() { return Ok(view); }
        for _ in 0..64 {
            let bytes = match self.receive() {
                Ok(Some(bytes)) => bytes,
                Ok(None) => { self.close(); break; }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error.into()),
            };
            match parse(&bytes, self.sequence)? {
                Update::Pixels(sequence) => {
                    let copy_at = Instant::now();
                    view.frame = Some(self.frames.copy(sequence)?);
                    view.copy_us = copy_at.elapsed().as_micros() as u64;
                    self.send(packet(10, sequence, 0, 0, 0, ""))?;
                    if !self.framed {
                        self.input(WebInput::Zoom(skyward_ui::app::AERA_BROWSER_DEFAULT_ZOOM))?;
                        if let Some(address) = self.retry_address.take() {
                            self.input(WebInput::Navigate(address))?;
                        }
                    }
                    self.framed = true;
                    self.sequence = sequence;
                    break;
                }
                Update::Status(uri, progress) => {
                    if !self.report.web_process_stopped { self.report.worker_error = None; }
                    if !self.awaiting_retry_uri || (!uri.is_empty() && !uri.starts_with("aera://")) {
                        self.awaiting_retry_uri = false;
                        view.uri = Some(uri);
                        view.progress = Some((progress < 100, progress));
                    }
                }
                Update::Error(message) => {
                    if message == "Frame load interrupted" && !view.downloads.is_empty() { continue; }
                    self.report.worker_error(&message);
                    view.notice = Some(message);
                    view.progress = Some((false, 0));
                }
                Update::Keyboard(show) => view.keyboard = Some(show),
                Update::Download(kind, id, progress, label) => {
                    if view.notice.as_deref() == Some("Frame load interrupted") { view.notice = None; }
                    let status = self.download_status(kind, id, progress, label);
                    view.downloads.push((id, status));
                }
                Update::Ignore => (),
            }
        }
        ensure!(self.framed || self.is_closing() || self.started.elapsed() < STARTUP, "AERA Browser first frame timed out");
        Ok(view)
    }

    fn download_status(&self, kind: u32, id: u32, progress: u32, label: String) -> BrowserDownload {
        use BrowserDownload::*;
        let Some(downloads) = &self.downloads else {
            if kind == 37 { let _ = self.send(packet(13, id, 0, 0, 0, "")); }
            #[cfg(target_os = "android")]
            if kind != 38 { let _ = skyward_sys::kmsg(&format!("AERA download {id}: storage unavailable")); }
            return Unavailable;
        };
        let status = match kind {
            37 | 38 => Progress(label, progress),
            39 => match downloads.publish(&label) {
                Ok(name) => Saved(name),
                Err(error) => Failed(format!("{error:#}")),
            },
            40 => Failed(label),
            41 => Cancelled,
            _ => unreachable!(),
        };
        #[cfg(target_os = "android")]
        if kind != 38 {
            let state = match &status {
                Progress(..) => "started",
                Saved(_) => "saved",
                Failed(_) if kind == 39 => "save failed",
                Failed(_) => "worker failed",
                Cancelled => "cancelled",
                Unavailable => "storage unavailable",
                Interrupted => unreachable!(),
            };
            let _ = skyward_sys::kmsg(&format!("AERA download {id}: {state}"));
        }
        status
    }

    fn receive(&self) -> io::Result<Option<[u8; PACKET]>> {
        let mut bytes = [0; PACKET];
        let count = unsafe { libc::recv(self.channel.as_raw_fd(), bytes.as_mut_ptr().cast(), PACKET, libc::MSG_DONTWAIT | libc::MSG_TRUNC) };
        match count {
            -1 => Err(io::Error::last_os_error()),
            0 => Ok(None),
            n if n == PACKET as isize => Ok(Some(bytes)),
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, "invalid AERA Browser packet size")),
        }
    }

    pub fn fail(&mut self, error: anyhow::Error) {
        let disconnected = error.downcast_ref::<io::Error>().is_some_and(|error| {
            matches!(error.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset | io::ErrorKind::NotConnected)
        });
        if !disconnected && self.report.host_error.is_none() { self.report.host_error = Some(format!("{error:#}")); }
        self.close();
    }

    pub fn exit_report(&mut self) -> ExitReport {
        debug_assert!(self.reaped);
        for _ in 0..128 {
            match self.receive() {
                Ok(Some(bytes)) => {
                    if let Ok(Update::Error(message)) = parse(&bytes, self.sequence) {
                        self.report.worker_error(&message);
                    }
                }
                Err(error) if matches!(error.kind(), io::ErrorKind::Interrupted | io::ErrorKind::InvalidData) => continue,
                _ => break,
            }
        }
        std::mem::take(&mut self.report)
    }

    pub fn is_closing(&self) -> bool { self.closing.is_some() }

    pub fn fd(&self) -> RawFd { self.channel.as_raw_fd() }

    pub fn close(&mut self) {
        if self.is_closing() || self.reaped { return; }
        self.closing = Some(Instant::now());
        #[cfg(target_os = "android")]
        if let Some(audio) = &self.audio { audio.stop(); }
        let _ = self.send(packet(11, 0, 0, 0, 0, ""));
    }

    fn force(&mut self) -> io::Result<()> {
        if self.reaped || self.forced { return Ok(()); }
        let status = unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        if status < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) { return Err(error); }
        }
        self.forced = true;
        Ok(())
    }

    pub fn reap(&mut self) -> Result<Option<ExitStatus>> {
        if let Some(status) = self.child.try_wait()? {
            self.reaped = true;
            return Ok(Some(status));
        }
        if self.closing.is_some_and(|time| time.elapsed() >= GRACE) { self.force()?; }
        Ok(None)
    }
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        if !self.reaped {
            self.close();
            let _ = self.force();
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_selected_font_and_escaped_generic_family_aliases() -> Result<()> {
        let root = tempfile::tempdir()?;
        stage_font(root.path(), b"OTTO example", "Example & <Family>")?;
        let directory = root.path().join("skyward-font");
        assert_eq!(std::fs::read(directory.join("selected.otf"))?, b"OTTO example");
        let config = std::fs::read_to_string(directory.join("fonts.conf"))?;
        assert!(config.contains("<include>/etc/fonts/fonts.conf</include>"));
        assert!(config.contains("<dir>/skyward-font</dir>"));
        assert!(config.contains("<family>sans-serif</family><prefer><family>Example &amp; &lt;Family&gt;</family>"));
        assert!(stage_font(root.path(), b"OTTO other", "Other").is_err());
        assert_eq!(std::fs::read(directory.join("selected.otf"))?, b"OTTO example");
        Ok(())
    }

    #[test]
    fn validates_worker_direction_geometry_and_sequence() -> Result<()> {
        assert!(matches!(parse(&packet(32, 1, WIDTH, HEIGHT, FRAME as u32, ""), 0)?, Update::Pixels(1)));
        assert!(parse(&packet(32, 2, WIDTH, HEIGHT, FRAME as u32, ""), 0).is_err());
        assert!(parse(&packet(32, 1, WIDTH, 0, FRAME as u32, ""), 0).is_err());
        assert!(parse(&packet(11, 0, 0, 0, 0, ""), 0).is_err());
        assert!(matches!(parse(&packet(33, 0, 1, 1, 42, "https://example.org"), 0)?, Update::Status(_, 42)));
        assert!(matches!(parse(&packet(39, 9, 100, 5, 5, "file.zip"), 0)?,
            Update::Download(39, 9, 100, name) if name == "file.zip"));
        assert!(parse(&packet(39, 0, 100, 5, 5, "file.zip"), 0).is_err());
        assert!(parse(&packet(38, 9, 101, 5, 5, "file.zip"), 0).is_err());
        let mut invalid = packet(33, 0, 0, 0, 100, "");
        invalid[24..].fill(1);
        assert!(parse(&invalid, 0).is_err());
        Ok(())
    }

    #[test]
    fn download_events_publish_the_file_even_with_navigation_errors() -> Result<()> {
        let storage = tempfile::tempdir()?;
        let downloads = Downloads::new(storage.path(), unsafe { libc::geteuid() })?;
        let staging = format!("/proc/self/fd/{}/sample.zip", downloads.fd().as_raw_fd());
        std::fs::write(staging, b"sample attachment")?;
        let root = tempfile::tempdir()?;
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exec dd if=\"$1\" bs=2072 count=6 >&4 2>/dev/null", "worker"])
            .arg(root.path().join("packets"));
        let mut packets = Vec::new();
        packets.extend(packet(33, 0, 0, 0, 40, "https://example.org"));
        packets.extend(packet(37, 1, 0, 1, 0, "sample.zip"));
        packets.extend(packet(34, 0, 0, 0, 0, "Could not load frame"));
        packets.extend(packet(37, 2, 0, 1, 0, "other.apk"));
        packets.extend(packet(39, 1, 100, 1, 1, "sample.zip"));
        packets.extend(packet(38, 2, 25, 1, 1, "other.apk"));
        std::fs::write(root.path().join("packets"), packets)?;
        let mut session = BrowserSession::launch(command, root, Some(downloads))?;
        assert!(session.child.wait()?.success());
        let view = session.update()?;
        assert_eq!(view.notice.as_deref(), Some("Could not load frame"));
        assert_eq!(view.progress, Some((false, 0)));
        assert_eq!(view.downloads, vec![
            (1, BrowserDownload::Progress("sample.zip".into(), 0)),
            (2, BrowserDownload::Progress("other.apk".into(), 0)),
            (1, BrowserDownload::Saved("sample.zip".into())),
            (2, BrowserDownload::Progress("other.apk".into(), 25)),
        ]);
        assert_eq!(std::fs::read(storage.path().join("Skyward/Download/sample.zip"))?, b"sample attachment");
        Ok(())
    }

    #[test]
    fn shared_buffer_has_two_fixed_readable_slots() -> Result<()> {
        let (mut frames, fd) = Frames::new()?;
        assert_eq!(unsafe { libc::ftruncate(fd.as_raw_fd(), 0) }, -1);
        let raw = [0x33_u8, 0x22, 0x11, 0x01];
        assert_eq!(unsafe { libc::pwrite(fd.as_raw_fd(), raw.as_ptr().cast(), 4, FRAME as libc::off_t) }, 4);
        let view = frames.copy(1)?;
        let mut canvas = skyward_ui::Canvas::new(1, 1);
        let bounds = skyward_ui::geom::Rect::new(0.0, 0.0, WIDTH as f32, HEIGHT as f32);
        view.draw(&mut canvas, bounds, bounds);
        assert_eq!(&canvas.data[..4], &[0x11, 0x22, 0x33, 0xff]);
        let later = [0x66_u8, 0x55, 0x44, 0x00];
        assert_eq!(unsafe { libc::pwrite(fd.as_raw_fd(), later.as_ptr().cast(), 4, FRAME as libc::off_t) }, 4);
        let next = frames.copy(3)?;
        next.draw(&mut canvas, bounds, bounds);
        assert_eq!(&canvas.data[..4], &[0x44, 0x55, 0x66, 0xff]);
        view.draw(&mut canvas, bounds, bounds);
        assert_eq!(&canvas.data[..4], &[0x11, 0x22, 0x33, 0xff]);
        assert_eq!(&packet(10, 1, 0, 0, 0, "")[4..12], &[10, 0, 0, 0, 1, 0, 0, 0]);
        Ok(())
    }

    #[test]
    fn unresponsive_worker_is_reaped_before_stage_is_removed() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().to_owned();
        let mut command = Command::new("/bin/sleep");
        command.arg("20");
        let mut session = BrowserSession::launch(command, root, None)?;
        session.close();
        session.closing = Some(Instant::now() - GRACE);
        let until = Instant::now() + Duration::from_secs(2);
        while session.reap()?.is_none() {
            ensure!(Instant::now() < until, "test worker did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(path.is_dir());
        assert!(session.forced);
        drop(session);
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn clean_exit_drains_terminal_message_even_with_an_unread_frame() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exec dd if=\"$1\" bs=2072 count=2 >&4 2>/dev/null", "worker"])
            .arg(root.path().join("packets"));
        let mut packets = Vec::new();
        packets.extend(packet(32, 1, WIDTH, HEIGHT, FRAME as u32, ""));
        packets.extend(packet(34, 0, 0, 0, 0, WEB_PROCESS_STOPPED));
        std::fs::write(root.path().join("packets"), packets)?;
        let mut session = BrowserSession::launch(command, root, None)?;
        assert!(session.child.wait()?.success());
        assert!(session.reap()?.unwrap().success());
        let report = session.exit_report();
        assert!(report.web_process_stopped);
        assert_eq!(report.worker_error.as_deref(), Some(WEB_PROCESS_STOPPED));
        assert!(report.host_error.is_none());
        Ok(())
    }

    #[test]
    fn clean_exit_without_error_has_no_worker_reason() -> Result<()> {
        let mut session = BrowserSession::launch(Command::new("/bin/true"), tempfile::tempdir()?, None)?;
        assert!(session.child.wait()?.success());
        assert!(session.reap()?.unwrap().success());
        let report = session.exit_report();
        assert!(!report.web_process_stopped);
        assert!(report.worker_error.is_none() && report.host_error.is_none());
        Ok(())
    }
}
