use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

mod native;
mod settings;
pub(crate) use native::{BackupLocation, BackupSelection};
pub(crate) use native::BootProfileCommand;
pub(crate) use settings::Setting;
#[cfg(target_os = "android")]
pub(crate) use settings::parse_switch;
#[cfg(target_os = "android")]
pub(crate) use native::backup_name;

#[cfg(target_os = "android")]
const COMMANDS: &str = "\
  mount <volume>
  unmount <volume> (alias: umount)
  listmounts
  install <path.zip>
  sideload
  wipe <data|factory|factoryreset|cache|dalvik|internal>
  format <data|factory|factoryreset>
  decrypt <password> [user]
  reboot [system|recovery|bootloader|fastboot|edl|poweroff]
  mkdir <directory>
  print [text...]";

enum Command {
    Recovery(Action),
    Mkdir { directory: PathBuf },
    Print(String),
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Action {
    About,
    Set { key: Option<Setting>, value: Option<String> },
    UpdateCheck,
    UpdateLocal { zip: PathBuf },
    UpdateOnline { name: String, sha256: String },
    Mount { volume: String },
    Unmount { volume: String },
    ListMounts,
    Install { zip: PathBuf },
    Flash { partition: String, image: PathBuf },
    BootProfile(BootProfileCommand),
    Backup {
        name: Option<String>,
        location: BackupLocation,
        selection: BackupSelection,
        compress: bool,
        raw_images: bool,
        password: Option<String>,
    },
    Restore {
        name: String,
        location: BackupLocation,
        selection: BackupSelection,
        password: Option<String>,
    },
    Sideload,
    Wipe { volume: String },
    Format { volume: String },
    Decrypt { password: String, user: u32 },
    Reboot { target: String },
}

#[cfg(target_os = "android")]
#[derive(Serialize, Deserialize)]
pub(crate) enum UpdateCheck {
    Available { version: String, name: String, size: u64, sha256: String },
    Current { version: String },
    Unavailable { version: String },
}

fn parse(args: &[&str]) -> Result<Command> {
    let action = match args {
        ["mount", volume] => Action::Mount { volume: (*volume).into() },
        ["unmount" | "umount", volume] => Action::Unmount { volume: (*volume).into() },
        ["listmounts"] => Action::ListMounts,
        ["install", zip] => Action::Install { zip: (*zip).into() },
        ["sideload"] => Action::Sideload,
        ["wipe", volume] => Action::Wipe { volume: (*volume).into() },
        ["format", volume] => Action::Format { volume: (*volume).into() },
        ["decrypt", password] => Action::Decrypt { password: (*password).into(), user: 0 },
        ["decrypt", password, user] => Action::Decrypt { password: (*password).into(), user: user.parse()? },
        ["reboot"] => Action::Reboot { target: "system".into() },
        ["reboot", target] => Action::Reboot { target: (*target).into() },
        ["mkdir", directory] => return Ok(Command::Mkdir { directory: (*directory).into() }),
        ["print", text @ ..] => return Ok(Command::Print(text.join(" "))),
        _ => bail!("unsupported command or arguments"),
    };
    Ok(Command::Recovery(action))
}

pub(crate) fn volume_name(volume: &str) -> Result<&str> {
    let name = volume.trim_end_matches('/');
    let name = name.strip_prefix('/').unwrap_or(name);
    ensure!(!name.is_empty() && !name.starts_with('-')
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')),
        "invalid recovery volume {volume:?}");
    Ok(match name {
        "system_root" => "system",
        "userdata" => "data",
        _ => name,
    })
}

pub(crate) fn wipe_volume(volume: &str) -> Result<&str> {
    Ok(match volume_name(volume)? {
        "factory" | "factoryreset" => "data",
        "dalvick" | "dalvikcache" | "dalvickcache" | "dalvik-cache" | "art" => "dalvik",
        "sdcard" => "internal",
        name => name,
    })
}

#[cfg(target_os = "android")]
pub(crate) use android::{list_mounts, run, Reply, Server};

#[cfg(target_os = "android")]
mod android {
    use super::*;
    use anyhow::Context;
    use skyward_block::mount;
    use skyward_config::ramdisk::INSTALLER_MOUNT_NAMESPACE;
    use std::fs;
    use std::io::{self, Read, Write};
    use std::net::Shutdown;
    use std::os::fd::{AsRawFd, RawFd};
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::time::Duration;

    const SOCKET: &str = "/skyward/run/twrp.sock";
    const MAX_REQUEST: u64 = 8192;
    const IO_TIMEOUT: Duration = Duration::from_secs(1);
    type Response = Result<String, String>;

    pub(crate) fn run(name: &str, args: &[std::ffi::OsString]) -> Result<()> {
        let args = args.iter().map(|arg| arg.to_str().context("CLI arguments must be UTF-8"))
            .collect::<Result<Vec<_>>>()?;
        match args.as_slice() {
            [] | ["-h" | "--help" | "help"] => {
                println!("Skyward recovery CLI\nUsage: {name} <command> [arguments]\n\n{COMMANDS}");
                if name == "skyward" {
                    println!("\n  about\n  set [key [value]]\n  update [path.zip]\n  flash <partition> <image>\n  boot-profile <list|import|save>\n  backup [options] [groups...]\n  restore <name> [options] [groups...]\n  dev <command> [arguments] (development tools)");
                    println!("\nRun skyward <command> --help for more about the native commands.");
                }
                return Ok(());
            }
            ["-v" | "--version"] => {
                println!("Skyward {}", skyward_info::VERSION);
                return Ok(());
            }
            _ => {}
        }
        let command = if name == "skyward" && native::matches(&args) {
            Command::Recovery(native::parse(&args)?)
        } else {
            parse(&args).with_context(|| format!("see {name} --help"))?
        };
        match command {
            Command::Mkdir { directory } => {
                fs::create_dir_all(&directory).with_context(|| format!("create {}", directory.display()))
            }
            Command::Print(text) => {
                println!("{text}");
                Ok(())
            }
            Command::Recovery(mut action) => {
                match &mut action {
                    Action::Install { zip } | Action::UpdateLocal { zip } | Action::Flash { image: zip, .. } => {
                        *zip = std::path::absolute(&*zip)?;
                    }
                    Action::BootProfile(BootProfileCommand::Import { directory, .. }) => {
                        *directory = std::path::absolute(&*directory)?;
                    }
                    Action::Set { key: Some(Setting::Wallpaper | Setting::Splash), value: Some(path) } if path != "default" => {
                        *path = std::path::absolute(&*path)?.into_os_string().into_string()
                            .map_err(|_| anyhow::anyhow!("picture paths must be UTF-8"))?;
                    }
                    _ => {}
                }
                let output = match std::env::var(INSTALLER_MOUNT_NAMESPACE).as_deref() {
                    Ok(namespace) => in_installer(action, namespace == "private")?,
                    Err(_) if matches!(action, Action::UpdateCheck) => update_online()?,
                    Err(_) => request(action)?,
                };
                if !output.is_empty() {
                    println!("{output}");
                }
                Ok(())
            }
        }
    }

    fn update_online() -> Result<String> {
        let response = request(Action::UpdateCheck)?;
        let (name, sha256) = match serde_json::from_str::<UpdateCheck>(&response)? {
            UpdateCheck::Current { version } => return Ok(format!("Skyward is up to date. Latest release: {version}")),
            UpdateCheck::Unavailable { version } => bail!("no compatible Skyward package in release {version}"),
            UpdateCheck::Available { version, name, size, sha256 } => {
                println!("Skyward {} → {version}\n{name} ({size} bytes)", skyward_info::VERSION);
                (name, sha256)
            }
        };
        let mut answer = String::new();
        loop {
            print!("Update Skyward? [y/n] ");
            io::stdout().flush()?;
            answer.clear();
            if io::stdin().read_line(&mut answer)? == 0 {
                return Ok("Update cancelled".into());
            }
            match native::update_answer(&answer) {
                Some(true) => return request(Action::UpdateOnline { name, sha256 }),
                Some(false) => return Ok("Update cancelled".into()),
                None => {}
            }
        }
    }

    fn request(action: Action) -> Result<String> {
        let mut stream = UnixStream::connect(SOCKET).context("connect to the Skyward recovery service")?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;
        let payload = serde_json::to_vec(&action)?;
        ensure!(payload.len() as u64 <= MAX_REQUEST, "recovery command is too long");
        stream.write_all(&payload)?;
        stream.shutdown(Shutdown::Write)?;
        let result: Response = serde_json::from_reader(stream).context("Skyward did not return a command result")?;
        result.map_err(anyhow::Error::msg)
    }

    pub(crate) fn list_mounts() -> Result<String> {
        let mut paths = mount::mount_ids()?.into_iter().map(|(_, path)| path).collect::<Vec<_>>();
        paths.sort_unstable();
        paths.dedup();
        Ok(paths.iter().map(|path| path.to_string_lossy()).collect::<Vec<_>>().join("\n"))
    }

    fn in_installer(action: Action, private_mounts: bool) -> Result<String> {
        let (volume, mounting) = match action {
            Action::ListMounts => return list_mounts(),
            Action::Mount { volume } => (volume, true),
            Action::Unmount { volume } => (volume, false),
            _ => bail!("this recovery command cannot run from an update script"),
        };
        let name = volume_name(&volume)?;
        let target = match name {
            "system" if Path::new("/system_root").is_dir() => "/system_root".into(),
            name => format!("/{name}"),
        };
        let at = Path::new(&target);
        if mount::is_mount_point(at)? == mounting {
            return Ok(String::new());
        }
        ensure!(private_mounts, "the installer has no private mount namespace");
        if mounting {
            let status = std::process::Command::new("/system/bin/mount").arg(at).status()
                .with_context(|| format!("mount {target}"))?;
            ensure!(status.success(), "mount {target} failed ({status})");
        } else {
            mount::umount(at)?;
        }
        Ok(String::new())
    }

    pub(crate) struct Reply(UnixStream);

    impl Reply {
        pub(crate) fn send(self, result: Result<String>) {
            let response = result.map_err(|error| format!("{error:#}"));
            let _ = serde_json::to_writer(self.0, &response);
        }
    }

    pub(crate) struct Server(UnixListener);

    impl Server {
        pub(crate) fn open() -> Result<Self> {
            match fs::symlink_metadata(SOCKET) {
                Ok(existing) if existing.file_type().is_socket() => fs::remove_file(SOCKET)?,
                Ok(_) => bail!("{SOCKET} is occupied"),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            let listener = UnixListener::bind(SOCKET).with_context(|| format!("bind {SOCKET}"))?;
            fs::set_permissions(SOCKET, fs::Permissions::from_mode(0o600))?;
            listener.set_nonblocking(true)?;
            Ok(Self(listener))
        }

        pub(crate) fn fd(&self) -> RawFd {
            self.0.as_raw_fd()
        }

        pub(crate) fn receive(&self) -> Result<Option<(Action, Reply)>> {
            let (stream, _) = match self.0.accept() {
                Ok(client) => client,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            stream.set_write_timeout(Some(IO_TIMEOUT))?;
            let reply = Reply(stream);
            match read_action(&reply.0) {
                Ok(action) => Ok(Some((action, reply))),
                Err(error) => {
                    reply.send(Err(error));
                    Ok(None)
                }
            }
        }
    }

    fn read_action(stream: &UnixStream) -> Result<Action> {
        let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
        let mut length = std::mem::size_of_val(&peer) as libc::socklen_t;
        let status = unsafe {
            libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED,
                (&mut peer as *mut libc::ucred).cast(), &mut length)
        };
        if status < 0 {
            return Err(io::Error::last_os_error()).context("identify the recovery CLI client");
        }
        ensure!(peer.uid == 0, "recovery commands require recovery root");
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        let mut payload = Vec::new();
        stream.take(MAX_REQUEST + 1).read_to_end(&mut payload)?;
        ensure!(payload.len() as u64 <= MAX_REQUEST, "recovery command is too long");
        serde_json::from_slice(&payload).map_err(|_| anyhow::anyhow!("invalid recovery command"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn volume_aliases_are_normalized_without_accepting_arbitrary_paths() {
        assert_eq!(volume_name("/system_root/").unwrap(), "system");
        assert_eq!(volume_name("userdata").unwrap(), "data");
        assert_eq!(volume_name("/cache").unwrap(), "cache");
        for invalid in ["/", "/data/media", "../cache", "/dev/block/system", "--all"] {
            assert!(volume_name(invalid).is_err());
        }
    }

    #[test]
    fn cli_preserves_arguments_and_accepts_the_unmount_alias() {
        let command = parse(&["install", "/sdcard/a b.zip"]).unwrap();
        assert!(matches!(command, Command::Recovery(Action::Install { zip })
            if zip == Path::new("/sdcard/a b.zip")));
        assert!(matches!(parse(&["umount", "/cache"]).unwrap(), Command::Recovery(Action::Unmount { .. })));
        assert!(matches!(parse(&["mkdir", "/tmp/a b"]).unwrap(), Command::Mkdir { directory }
            if directory == Path::new("/tmp/a b")));
        assert!(matches!(parse(&["print", "two", "words"]).unwrap(), Command::Print(text) if text == "two words"));
        assert!(parse(&["format"]).is_err());
    }

    #[test]
    fn factory_and_dalvik_aliases_keep_their_wipe_targets() {
        assert_eq!(wipe_volume("factory").unwrap(), "data");
        assert_eq!(wipe_volume("factoryreset").unwrap(), "data");
        assert_eq!(wipe_volume("dalvikcache").unwrap(), "dalvik");
        assert_eq!(wipe_volume("/sdcard").unwrap(), "internal");
        assert!(wipe_volume("/data/media").is_err());
    }
}
