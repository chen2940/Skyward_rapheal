use std::{
    io::{self, Read},
    net::Shutdown,
    os::fd::{AsRawFd, OwnedFd},
    os::unix::net::{UnixListener, UnixStream},
    process::{Child, Command, Stdio},
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[cfg(target_os = "android")]
const SOCKET: &[u8] = b"aera-browser-audio-v1";
// Protocol magic, 48 kHz, two channels, and 16-bit PCM, all little endian.
const HELLO: [u8; 16] = [0x41, 0x50, 0x52, 0x41, 0x80, 0xbb, 0, 0, 2, 0, 0, 0, 16, 0, 0, 0];
const TICK: Duration = Duration::from_millis(25);
const HANDSHAKE: Duration = Duration::from_secs(1);
const PLAYER_GRACE: Duration = Duration::from_millis(500);

pub(super) struct AudioBridge {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl AudioBridge {
    #[cfg(target_os = "android")]
    pub(super) fn start(volume: u8) -> io::Result<Self> {
        use std::os::{android::net::SocketAddrExt, unix::net::SocketAddr};

        let listener = UnixListener::bind_addr(&SocketAddr::from_abstract_name(SOCKET)?)?;
        Self::serve(listener, super::downloads::BROWSER_UID, move |pcm| {
            Command::new(crate::media::PLAYER).env_clear().current_dir("/")
                .args(["raphael-speaker", &volume.to_string()])
                .stdin(pcm).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
        })
    }

    fn serve(listener: UnixListener, uid: u32, mut player: impl FnMut(Stdio) -> io::Result<Child> + Send + 'static) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let worker = thread::Builder::new().name("aera-browser-audio".into()).spawn(move || {
            let stopping = || cancelled.load(Ordering::Relaxed);
            while !stopping() {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if peer_uid(&stream).ok() != Some(uid) || !handshake(&mut stream, stopping) || stopping() { continue; }
                        let result = stream.try_clone().and_then(|input| player(Stdio::from(OwnedFd::from(input))));
                        match result {
                            Ok(child) => play(child, &stream, stopping),
                            Err(_error) => {
                                #[cfg(target_os = "android")]
                                let _ = skyward_sys::kmsg(&format!("AERA audio: start speaker player: {_error}"));
                            }
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(TICK),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                    Err(_) => break,
                }
            }
        })?;
        Ok(Self { stop, worker: Some(worker) })
    }

    pub(super) fn stop(&self) { self.stop.store(true, Ordering::Relaxed); }
}

impl Drop for AudioBridge {
    fn drop(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut peer = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut size = size_of::<libc::ucred>() as libc::socklen_t;
    super::syscall(unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED,
        (&mut peer as *mut libc::ucred).cast(), &mut size) })?;
    if size as usize != size_of::<libc::ucred>() || peer.pid <= 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid AERA audio peer credentials"));
    }
    Ok(peer.uid)
}

fn handshake(stream: &mut UnixStream, stopping: impl Fn() -> bool) -> bool {
    if stream.set_read_timeout(Some(TICK)).is_err() { return false; }
    let deadline = Instant::now() + HANDSHAKE;
    let mut hello = [0; HELLO.len()];
    let mut used = 0;
    while !stopping() && Instant::now() < deadline {
        match stream.read(&mut hello[used..]) {
            Ok(0) => break,
            Ok(n) => {
                used += n;
                if hello[..used] != HELLO[..used] { break; }
                if used == HELLO.len() { return stream.set_read_timeout(None).is_ok(); }
            }
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => (),
            Err(_) => break,
        }
    }
    false
}

fn play(mut child: Child, stream: &UnixStream, stopping: impl Fn() -> bool) {
    while !stopping() {
        match child.try_wait() {
            Ok(Some(_status)) => {
                #[cfg(target_os = "android")]
                if !_status.success() { let _ = skyward_sys::kmsg(&format!("AERA audio: speaker player exited: {_status}")); }
                return;
            }
            Ok(None) => thread::sleep(TICK),
            Err(_) => break,
        }
    }
    if matches!(child.try_wait(), Ok(None)) {
        // Let tinyplay restore its speaker route before resorting to SIGKILL.
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM); }
        let _ = stream.shutdown(Shutdown::Both);
        let until = Instant::now() + PLAYER_GRACE;
        while Instant::now() < until && matches!(child.try_wait(), Ok(None)) { thread::sleep(TICK); }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, sync::mpsc};

    fn listener(directory: &tempfile::TempDir) -> io::Result<UnixListener> {
        UnixListener::bind(directory.path().join("audio.sock"))
    }

    #[test]
    fn forwards_only_pcm_and_accepts_reconnection() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let socket = directory.path().join("audio.sock");
        let output = directory.path().join("received");
        let target = output.clone();
        let uid = unsafe { libc::geteuid() };
        let _bridge = AudioBridge::serve(listener(&directory)?, uid, move |pcm| {
            let capture = std::fs::OpenOptions::new().create(true).append(true).open(&target)?;
            Command::new("/bin/cat").stdin(pcm).stdout(capture).spawn()
        })?;
        {
            let mut bad = UnixStream::connect(&socket)?;
            bad.write_all(b"invalid")?;
        }
        let pcm = [1, 2, 3, 4];
        for _ in 0..2 {
            let mut client = UnixStream::connect(&socket)?;
            client.write_all(&HELLO[..6])?;
            client.write_all(&[&HELLO[6..], &pcm].concat())?;
            client.shutdown(Shutdown::Write)?;
            client.set_read_timeout(Some(HANDSHAKE))?;
            assert_eq!(client.read(&mut [0])?, 0);
        }
        assert_eq!(std::fs::read(output)?, pcm.repeat(2));
        Ok(())
    }

    #[test]
    fn refuses_wrong_uid_without_starting_a_player() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let (player, started) = mpsc::channel();
        let uid = unsafe { libc::geteuid() }.wrapping_add(1);
        let _bridge = AudioBridge::serve(listener(&directory)?, uid, move |_| {
            let _ = player.send(());
            Err(io::Error::other("unexpected audio player"))
        })?;
        let mut client = UnixStream::connect(directory.path().join("audio.sock"))?;
        client.set_read_timeout(Some(HANDSHAKE))?;
        assert_eq!(client.read(&mut [0])?, 0);
        assert!(started.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn shutting_down_reaps_a_player_with_no_eof() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let (player, started) = mpsc::channel();
        let uid = unsafe { libc::geteuid() };
        let bridge = AudioBridge::serve(listener(&directory)?, uid, move |pcm| {
            let child = Command::new("/bin/cat").stdin(pcm).stdout(Stdio::null()).spawn()?;
            let _ = player.send(child.id());
            Ok(child)
        })?;
        let mut client = UnixStream::connect(directory.path().join("audio.sock"))?;
        client.write_all(&HELLO)?;
        let pid = started.recv_timeout(HANDSHAKE).expect("audio player started");
        drop(bridge);
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        Ok(())
    }
}
