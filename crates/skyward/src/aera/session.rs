use anyhow::{Context, Result, ensure};
use skyward_ui::app::AeraPage;
use std::{io, os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd}, os::unix::process::CommandExt, process::{Child, Command, Stdio}, time::{Duration, Instant}};

const MAGIC: u32 = 0x41325049;
const PACKET: usize = 1144;
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const RATE_WINDOW: Duration = Duration::from_secs(1);
const MAX_MESSAGES: u32 = 128;
const FEATURES: u32 = (1 << 0) | (1 << 1); // Metrics and page back navigation.

pub struct Session {
    channel: OwnedFd,
    child: Child,
    _root: tempfile::TempDir,
    started: Instant,
    rate: (Instant, u32),
    owns_group: bool,
    connected: bool,
    pending: Option<AeraPage>,
    visible: AeraPage,
}

impl Session {
    #[cfg(target_os = "android")]
    pub fn start(mut package: super::Package, locale: &str) -> Result<Self> {
        ensure!(package.plugin.kind == super::Kind::Ui, "not an AERA Host API 2 worker");
        ensure!(unsafe { libc::geteuid() } == 0, "AERA needs the Recovery root account");
        let root = tempfile::Builder::new().prefix("aera-p2-").tempdir_in("/tmp")?;
        let program = package.stage(root.path())?;
        let loader = root.path().join("lib/ld-musl-aarch64.so.1");
        let loader_present = match std::fs::symlink_metadata(&loader) {
            Ok(meta) => {
                use std::os::unix::fs::MetadataExt;
                ensure!(meta.is_file() && meta.uid() == 0 && meta.mode() & 0o111 != 0, "invalid packaged AERA loader");
                true
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        let runtime = root.path().to_owned();
        let setup = |command: &mut Command| {
            command.env_clear().env("PATH", format!("{}/usr/bin:/system/bin:/system/xbin:/vendor/bin:/vendor/xbin:/sbin", runtime.display()))
                .env("HOME", "/tmp").env("TMPDIR", "/tmp")
                .env("AERA_PLUGIN_FD", "4").env("AERA_HOST_API", "2").env("AERA_PLUGIN_ROOT", &runtime)
                .env("AERA_LOCALE", locale).env("LANG", format!("{locale}.UTF-8"))
                .env("XDG_DATA_DIRS", runtime.join("usr/share")).current_dir(&runtime)
                .arg("--aera-host-api=2");
        };
        let mut command = Command::new(&program);
        setup(&mut command);
        let fallback = loader_present.then(|| {
            let mut command = Command::new(loader);
            command.arg("--library-path").arg(format!("{0}/usr/lib:{0}/lib", runtime.display())).arg(program);
            setup(&mut command);
            command
        });
        Self::launch(command, fallback, root, package.plugin.name)
    }

    fn launch(mut command: Command, fallback: Option<Command>, root: tempfile::TempDir, title: String) -> Result<Self> {
        let descriptor_limit = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
        ensure!((10..=1_048_576).contains(&descriptor_limit), "unsupported descriptor limit");
        let mut pair = [-1; 2];
        if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, pair.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        let (host, worker) = unsafe { (OwnedFd::from_raw_fd(pair[0]), OwnedFd::from_raw_fd(pair[1])) };
        let inherited = unsafe { libc::fcntl(worker.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
        if inherited < 0 { return Err(io::Error::last_os_error().into()); }
        let inherited = unsafe { OwnedFd::from_raw_fd(inherited) };
        let source = inherited.as_raw_fd();
        let spawn = |command: &mut Command| {
            command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
            unsafe { command.pre_exec(move || {
                if libc::dup2(source, 4) < 0 { return Err(io::Error::last_os_error()); }
                if libc::fcntl(3, libc::F_SETFD, libc::FD_CLOEXEC) < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EBADF) {
                    return Err(io::Error::last_os_error());
                }
                if libc::syscall(libc::SYS_close_range, 5_u32, u32::MAX, 4_u32) != 0 {
                    for fd in 5..descriptor_limit as RawFd {
                        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EBADF) {
                            return Err(io::Error::last_os_error());
                        }
                    }
                }
                Ok(())
            }); }
            command.spawn()
        };
        let child = match (spawn(&mut command), fallback) {
            (Err(error), Some(mut fallback)) if error.raw_os_error() == Some(libc::ENOENT) => spawn(&mut fallback),
            (result, _) => result,
        }.context("start AERA worker (runtime must be executable in this recovery)")?;
        drop(worker);
        drop(inherited);
        let started = Instant::now();
        Ok(Self { channel: host, child, _root: root, started, rate: (started, 0), owns_group: true,
            connected: false, pending: None, visible: AeraPage { title, ..Default::default() } })
    }

    pub fn fd(&self) -> RawFd { self.channel.as_raw_fd() }

    fn send(&self, kind: u32, request: u32, value: u32, flags: u32, text: &str) -> Result<()> {
        let bytes = packet(kind, request, value, flags, "", text);
        let count = unsafe { libc::send(self.fd(), bytes.as_ptr().cast(), bytes.len(), libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
        if count < 0 { return Err(io::Error::last_os_error().into()); }
        ensure!(count as usize == PACKET, "short AERA response");
        Ok(())
    }

    pub fn action(&self, id: u32) -> Result<()> {
        ensure!(self.connected && self.visible.buttons.iter().any(|button| button.0 == id && !button.2), "unknown AERA action");
        self.send(65, id, 0, 0, "")
    }

    pub fn update(&mut self) -> Result<(Option<AeraPage>, bool)> {
        let now = Instant::now();
        ensure!(self.connected || now.duration_since(self.started) < HELLO_TIMEOUT, "AERA handshake timed out");
        if now.duration_since(self.rate.0) >= RATE_WINDOW { self.rate = (now, 0); }
        let mut changed = false;
        for _ in 0..64 {
            let mut bytes = [0; PACKET];
            let count = unsafe { libc::recv(self.fd(), bytes.as_mut_ptr().cast(), bytes.len(), libc::MSG_DONTWAIT | libc::MSG_TRUNC) };
            if count < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::WouldBlock { break; }
                if error.kind() == io::ErrorKind::Interrupted { continue; }
                return Err(error.into());
            }
            if count == 0 { return Ok((None, true)); }
            self.rate.1 += 1;
            ensure!(self.rate.1 <= MAX_MESSAGES, "AERA message rate exceeded");
            ensure!(count as usize == PACKET, "invalid AERA packet size");
            let [magic, version, kind, id, value, flags] = words(&bytes);
            ensure!(magic == MAGIC && version == 2, "invalid AERA packet header");
            let (title, text) = (label(&bytes[24..120])?, label(&bytes[120..])?);
            if !self.connected {
                ensure!(kind == 1 && (1..=2).contains(&value) && flags >= 2, "AERA worker did not negotiate protocol 2");
                self.send(64, 0, 2, FEATURES, "")?;
                self.send(66, 0, 1, 0, "")?;
                self.connected = true;
                continue;
            }
            match kind {
                2 => self.pending = Some(AeraPage { title, body: text, ..Default::default() }),
                3 => if let Some(page) = &mut self.pending && page.buttons.len() < 12 && id != 0
                    && !page.buttons.iter().any(|button| button.0 == id) { page.buttons.push((id, title, flags & 4 != 0)); },
                4 => if let Some(page) = self.pending.take() {
                    ensure!(page.back_action.is_none_or(|id| page.buttons.iter().any(|button| button.0 == id && !button.2)),
                        "AERA back action must refer to an enabled button");
                    self.visible = page;
                    changed = true;
                },
                5 => { self.visible.status = text; changed = true; },
                6 => self.send(67, id, 0, 0, "Skyward does not mediate this operation.")?,
                7 => return Ok((None, true)),
                8 => if let Some(page) = &mut self.pending && !title.is_empty()
                    && page.metrics.iter().filter(|row| row.0 == 0).count() < 16 {
                    page.metrics.push((0, title, String::new()));
                },
                9 => if let Some(page) = &mut self.pending && id != 0 && !title.is_empty()
                    && page.metrics.iter().filter(|row| row.0 != 0).count() < 64
                    && !page.metrics.iter().any(|row| row.0 == id) {
                    page.metrics.push((id, title, text));
                },
                10 if id != 0 && self.pending.is_none() => {
                    if let Some(row) = self.visible.metrics.iter_mut().find(|row| row.0 == id) {
                        row.2 = text;
                        changed = true;
                    }
                }
                11 => {
                    ensure!(id != 0 && value == 0 && flags == 0 && title.is_empty() && text.is_empty(), "invalid AERA back action");
                    self.pending.as_mut().context("AERA back action outside a page")?.back_action = Some(id);
                }
                10 | 12..=28 => (),
                _ => anyhow::bail!("unknown AERA command"),
            }
        }
        self.child_exited().map(|exited| (changed.then(|| self.visible.clone()), exited))
    }

    fn child_exited(&mut self) -> Result<bool> {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        if unsafe { libc::waitid(libc::P_PID, self.child.id(), &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) } < 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::ECHILD) => { self.owns_group = false; return Ok(true); }
                Some(libc::EINTR) => return Ok(false),
                _ => return Err(error.into()),
            }
        }
        Ok(unsafe { info.si_pid() } != 0)
    }
}

fn words(bytes: &[u8; PACKET]) -> [u32; 6] {
    std::array::from_fn(|index| u32::from_le_bytes(bytes[index * 4..index * 4 + 4].try_into().unwrap()))
}

fn packet(kind: u32, request: u32, value: u32, flags: u32, title: &str, text: &str) -> [u8; PACKET] {
    let mut bytes = [0; PACKET];
    for (part, value) in bytes[..24].chunks_exact_mut(4).zip([MAGIC, 2, kind, request, value, flags]) {
        part.copy_from_slice(&value.to_le_bytes());
    }
    bytes[24..24 + title.len()].copy_from_slice(title.as_bytes());
    bytes[120..120 + text.len()].copy_from_slice(text.as_bytes());
    bytes
}

fn label(bytes: &[u8]) -> Result<String> {
    let end = bytes.iter().position(|byte| *byte == 0).context("unterminated AERA text")?;
    Ok(std::str::from_utf8(&bytes[..end])?.chars().filter(|letter| !letter.is_control() || *letter == '\n').collect())
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.connected { let _ = self.send(66, 0, 3, 0, ""); }
        let _ = self.child_exited();
        if self.owns_group {
            unsafe { libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL) };
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKER_TEST: &str = "aera::session::tests::worker_process";

    fn send_worker(message: &[u8]) {
        let wrote = unsafe { libc::send(4, message.as_ptr().cast(), message.len(), libc::MSG_NOSIGNAL) };
        assert_eq!(wrote, message.len() as isize);
    }

    fn read_host(kind: u32, id: u32, value: u32, flags: u32) -> [u8; PACKET] {
        let mut bytes = [0; PACKET];
        let read = unsafe { libc::recv(4, bytes.as_mut_ptr().cast(), bytes.len(), libc::MSG_TRUNC) };
        assert_eq!(read, PACKET as isize);
        assert_eq!(words(&bytes), [MAGIC, 2, kind, id, value, flags]);
        bytes
    }

    #[test]
    #[ignore = "invoked as an isolated worker by the socket round-trip tests"]
    fn worker_process() {
        let mode = std::env::var("SKYWARD_TEST_AERA_WORKER");
        match mode.as_deref() {
            Ok("short") => { send_worker(&[0; 12]); return; }
            Ok("round-trip" | "disabled-back") => (),
            _ => return,
        }
        send_worker(&packet(1, 0xa2e2_ffff, 2, 2, "", ""));
        read_host(64, 0, 2, 3);
        read_host(66, 0, 1, 0);
        for message in [
            packet(2, 0, 0, 0, "SysInfo fixture", "System"),
            packet(3, 7, 0, 0, "Refresh", ""),
            packet(3, 8, 0, 4, "Disabled", ""),
            packet(11, if mode.as_deref() == Ok("disabled-back") { 8 } else { 7 }, 0, 0, "", ""),
            packet(8, 0, 0, 0, "Group", ""),
            packet(9, 5, 0, 0, "CPU", "Ready"),
            packet(4, 0, 0, 0, "", ""),
            packet(6, 42, 1, 0, "", ""),
        ] { send_worker(&message); }
        let result = read_host(67, 42, 0, 0);
        assert!(!label(&result[120..]).unwrap().is_empty());
        read_host(65, 7, 0, 0);
        send_worker(&packet(10, 5, 0, 0, "", "Updated"));
        read_host(65, 7, 0, 0);
        send_worker(&packet(5, 0, 0, 0, "", "next"));
        read_host(66, 0, 3, 0);
    }

    fn test_worker(mode: &str) -> Result<Session> {
        let mut command = Command::new(std::env::current_exe()?);
        command.args(["--exact", WORKER_TEST, "--ignored", "--nocapture"]).env("SKYWARD_TEST_AERA_WORKER", mode);
        Session::launch(command, None, tempfile::tempdir()?, "Fixture".into())
    }

    fn next_page(session: &mut Session) -> Result<AeraPage> {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let (page, exited) = session.update()?;
            ensure!(!exited && Instant::now() < deadline, "worker did not update the page");
            if let Some(page) = page { return Ok(page); }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn socket_round_trip_and_cleanup() -> Result<()> {
        let mut session = test_worker("round-trip")?;
        let root = session._root.path().to_owned();
        let page = next_page(&mut session)?;
        assert_eq!(page.title, "SysInfo fixture");
        assert_eq!(page.back_action, Some(7));
        assert_eq!(page.metrics, [(0, "Group".into(), "".into()), (5, "CPU".into(), "Ready".into())]);
        assert!(session.action(8).is_err());
        assert!(session.action(999).is_err());
        session.action(7)?;
        assert_eq!(next_page(&mut session)?.metrics[1].2, "Updated");
        session.rate = (Instant::now(), MAX_MESSAGES);
        session.action(7)?;
        assert!(next_page(&mut session).unwrap_err().to_string().contains("message rate"));
        drop(session);
        assert!(!root.exists());
        Ok(())
    }

    #[test]
    fn rejects_short_packets_and_expired_handshakes() -> Result<()> {
        let mut session = test_worker("short")?;
        assert!(next_page(&mut session).unwrap_err().to_string().contains("packet size"));
        let mut session = test_worker("short")?;
        session.started = Instant::now() - HELLO_TIMEOUT;
        assert!(session.update().unwrap_err().to_string().contains("handshake timed out"));
        Ok(())
    }

    #[test]
    fn rejects_disabled_back_actions() -> Result<()> {
        let mut session = test_worker("disabled-back")?;
        assert!(next_page(&mut session).unwrap_err().to_string().contains("enabled button"));
        Ok(())
    }
}
