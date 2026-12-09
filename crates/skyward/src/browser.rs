use anyhow::{Context, Result, ensure};
use skyward_sys::worker::Worker;
use skyward_ui::{app::WebInput, media::Frame};
use std::{
    fs,
    io::{Read, Write},
    net::Ipv4Addr,
    os::{fd::{AsRawFd, RawFd}, unix::{fs::MetadataExt, process::CommandExt}},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex},
};

const RUNTIME: &str = "/skyward/webview-online";

#[derive(Default)]
pub struct Updates {
    pub frame: Option<Frame>,
    pub uri: Option<String>,
    pub notice: Option<String>,
    pub ended: Option<String>,
}

impl Updates {
    fn empty(&self) -> bool {
        self.frame.is_none() && self.uri.is_none() && self.notice.is_none() && self.ended.is_none()
    }
}

pub struct Job {
    process: Child,
    input: ChildStdin,
    worker: Worker<()>,
    latest: Arc<Mutex<Updates>>,
}

impl Job {
    pub fn start(size: (u32, u32), dns: Ipv4Addr) -> Result<Self> {
        for namespace in ["user", "pid", "ipc", "uts", "net"] {
            ensure!(fs::read_link(format!("/proc/self/ns/{namespace}")).is_ok(),
                "WebKit online sandbox unavailable: kernel has no {namespace} namespace");
        }
        let private = fs::symlink_metadata(RUNTIME).context("No trusted WebKit online runtime installed")?;
        ensure!(private.is_dir() && private.uid() == 0 && private.mode() & 0o077 == 0, "WebKit runtime directory must be private to root");
        let launcher = format!("{RUNTIME}/launch-session");
        let binary = fs::symlink_metadata(&launcher).context("Missing WebKit launcher")?;
        ensure!(binary.is_file() && binary.uid() == 0 && binary.mode() & 0o022 == 0, "Unsafe WebKit launcher permissions");
        let (width, height) = size;
        ensure!((1..=540).contains(&width) && (1..=1200).contains(&height), "Invalid WebKit viewport");
        let mut process = Command::new(launcher)
            .args([format!("{RUNTIME}/root"), width.to_string(), height.to_string(), "--online".into(), dns.to_string()])
            .env_clear()
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("Start sandboxed WebKit")?;
        let input = process.stdin.take().unwrap();
        let mut output = process.stdout.take().unwrap();
        let latest = Arc::new(Mutex::new(Updates::default()));
        let publish = Arc::clone(&latest);
        let worker = (|| {
            let fd = input.as_raw_fd();
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            ensure!(flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0,
                "Cannot set WebKit input nonblocking");
            Worker::start("webview", move |tell| {
                loop {
                    let update = (|| -> Result<Updates> {
                        let mut magic = [0; 4];
                        output.read_exact(&mut magic).context("WebKit stopped; check sandbox and runtime readiness")?;
                        if &magic == b"SWV1" {
                            let mut pixels = vec![0; width as usize * height as usize * 4];
                            output.read_exact(&mut pixels).context("Incomplete WebKit frame")?;
                            return Ok(Updates { frame: Some(Frame::rgba(size, pixels)?), ..Updates::default() });
                        }
                        ensure!(matches!(&magic, b"SWU1" | b"SWE1"), "Invalid WebKit record header");
                        let mut length = [0; 4];
                        output.read_exact(&mut length)?;
                        let length = u32::from_le_bytes(length) as usize;
                        ensure!(length <= 2048, "Oversized WebKit record");
                        let mut bytes = vec![0; length];
                        output.read_exact(&mut bytes)?;
                        let text: String = String::from_utf8_lossy(&bytes).chars().filter(|ch| !ch.is_control()).collect();
                        Ok(if &magic == b"SWU1" { Updates { uri: Some(text), ..Updates::default() } }
                            else { Updates { notice: Some(text), ..Updates::default() } })
                    })();
                    let ended = update.is_err();
                    let mut slot = publish.lock().unwrap();
                    let wake = slot.empty();
                    match update {
                        Ok(update) => {
                            if update.frame.is_some() { slot.frame = update.frame; }
                            if update.uri.is_some() { slot.uri = update.uri; slot.notice = None; }
                            if update.notice.is_some() { slot.notice = update.notice; }
                        }
                        Err(error) => slot.ended = Some(format!("{error:#}")),
                    }
                    drop(slot);
                    if (wake && !tell.tell(())) || ended { break; }
                }
            })
        })();
        match worker {
            Ok(worker) => Ok(Self { process, input, worker, latest }),
            Err(error) => { stop(&mut process); Err(error) }
        }
    }

    pub fn fd(&self) -> RawFd { self.worker.fd() }

    pub fn result(&self) -> Updates {
        self.worker.events();
        std::mem::take(&mut *self.latest.lock().unwrap())
    }

    pub fn input(&mut self, input: WebInput) -> Result<()> {
        let mut payload = &[][..];
        let fields = match &input {
            WebInput::Click(x, y) => [1, *x, *y, 0],
            WebInput::Scroll(x, y, delta) => [2, *x, *y, *delta as u32],
            WebInput::Key(key) => [3, *key, 0, 0],
            WebInput::Reload => [4, 0, 0, 0],
            WebInput::Navigate(uri) => {
                payload = uri.as_bytes();
                ensure!(!payload.is_empty() && payload.len() <= 2048, "Invalid WebKit URL length");
                [5, payload.len() as u32, 0, 0]
            }
            WebInput::Back => [6, 0, 0, 0],
            WebInput::Forward => [7, 0, 0, 0],
        };
        let mut bytes = Vec::with_capacity(16 + payload.len());
        for field in fields { bytes.extend_from_slice(&field.to_le_bytes()); }
        bytes.extend_from_slice(payload);
        match self.input.write(&bytes) {
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && matches!(input, WebInput::Scroll(..)) => Ok(()),
            result => {
                ensure!(result.context("Send WebKit input")? == bytes.len(), "Incomplete WebKit input");
                Ok(())
            }
        }
    }
}

fn stop(process: &mut Child) {
    unsafe { libc::kill(-(process.id() as i32), libc::SIGKILL) };
    let _ = process.wait();
}

impl Drop for Job {
    fn drop(&mut self) { stop(&mut self.process); }
}
