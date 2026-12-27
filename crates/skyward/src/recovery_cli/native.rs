use anyhow::{ensure, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use super::Setting;

#[cfg(target_os = "android")]
use super::{volume_name, Action};

#[derive(Parser)]
#[command(name = "skyward", about = "Skyward recovery commands")]
struct Cli {
    #[command(subcommand)]
    operation: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Show all device and recovery information from the About page.
    About,
    /// List, read or change Recovery settings.
    #[command(after_help = super::settings::HELP)]
    Set {
        #[arg(value_enum)]
        key: Option<Setting>,
        #[arg(requires = "key")]
        value: Option<String>,
    },
    /// Install a local Skyward release ZIP, or check online and ask before updating.
    Update { zip: Option<PathBuf> },
    /// Write an image to a partition supported by the installer and verify the write.
    Flash { partition: String, image: PathBuf },
    /// Manage boot profiles for systems already installed on Raphael.
    BootProfile {
        #[command(subcommand)]
        command: BootProfileCommand,
    },
    /// Save the selected groups and partition images in a Skyward backup.
    Backup {
        #[arg(long = "to", value_enum, default_value = "internal")]
        location: BackupLocation,
        /// Folder name under Skyward/backups. Defaults to the current timestamp.
        #[arg(long, value_parser = parse_backup_name)]
        name: Option<String>,
        #[arg(long)]
        compress: bool,
        /// Save partition images as individual image files.
        #[arg(long)]
        raw_images: bool,
        /// Read the backup password from one line on standard input.
        #[arg(long)]
        password_stdin: bool,
        #[command(flatten)]
        selection: BackupSelection,
    },
    /// Verify a Skyward backup and restore the selected groups and images.
    #[command(override_usage = "skyward restore <NAME> [OPTIONS] <GROUPS|--image <PARTITION>>")]
    Restore {
        /// Folder name under Skyward/backups.
        #[arg(value_parser = parse_backup_name)]
        name: String,
        #[arg(long = "from", value_enum, default_value = "internal")]
        location: BackupLocation,
        /// Read the backup password from one line on standard input.
        #[arg(long)]
        password_stdin: bool,
        #[command(flatten)]
        selection: BackupSelection,
    },
}

#[derive(Subcommand, Deserialize, Serialize)]
pub(crate) enum BootProfileCommand {
    /// List profiles and identify the currently installed boot payload.
    List,
    /// Import boot.img and optional dtbo.img and SHA256SUMS from a directory.
    Import { name: String, directory: PathBuf },
    /// Save the device's current boot and dtbo partitions before switching.
    Save { name: String },
}

#[derive(Clone, Copy, Deserialize, Serialize, ValueEnum)]
pub(crate) enum BackupLocation {
    Internal,
    Usb,
}

#[derive(Args, Deserialize, Serialize)]
#[group(required = true, multiple = true)]
pub(crate) struct BackupSelection {
    /// Backup groups to include.
    #[arg(value_enum)]
    groups: Vec<BackupGroup>,
    /// Include a single partition image. Repeat to select more partitions.
    #[arg(long = "image", value_name = "PARTITION")]
    pub(crate) images: Vec<String>,
}

impl BackupSelection {
    pub(crate) fn parts(&self) -> [bool; 5] {
        use skyward_backup::Part;
        Part::ALL.map(|part| self.groups.iter().any(|group| group.part() == part))
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, ValueEnum)]
enum BackupGroup {
    Boot,
    System,
    Data,
    Media,
    Efs,
}

impl BackupGroup {
    fn part(self) -> skyward_backup::Part {
        use skyward_backup::Part;
        match self {
            Self::Boot => Part::Boot,
            Self::System => Part::System,
            Self::Data => Part::Data,
            Self::Media => Part::Media,
            Self::Efs => Part::Efs,
        }
    }
}

pub(crate) fn backup_name(name: &str) -> Result<()> {
    ensure!(!name.is_empty() && !name.starts_with('.') && !name.ends_with(['.', ' '])
        && !name.chars().any(|c| c.is_control() || "<>:/\\|?*\"".contains(c)),
        "invalid backup folder name {name:?}");
    Ok(())
}

fn parse_backup_name(name: &str) -> Result<String> {
    backup_name(name)?;
    Ok(name.into())
}

#[cfg(target_os = "android")]
pub(super) fn matches(args: &[&str]) -> bool {
    let command = if let ["help", rest @ ..] = args { rest } else { args };
    matches!(command, ["about" | "set" | "update" | "flash" | "boot-profile" | "backup" | "restore", ..])
}

#[cfg(target_os = "android")]
pub(super) fn parse(args: &[&str]) -> Result<Action> {
    let cli = Cli::parse_from(std::iter::once("skyward").chain(args.iter().copied()));
    Ok(match cli.operation {
        Operation::About => Action::About,
        Operation::Set { key, value } => Action::Set { key, value },
        Operation::Update { zip: Some(zip) } => Action::UpdateLocal { zip },
        Operation::Update { zip: None } => Action::UpdateCheck,
        Operation::Flash { partition, image } => Action::Flash { partition: volume_name(&partition)?.into(), image },
        Operation::BootProfile { command } => Action::BootProfile(command),
        Operation::Backup { name, location, selection, compress, raw_images, password_stdin } => Action::Backup {
            name, location, selection, compress, raw_images, password: password(password_stdin)?,
        },
        Operation::Restore { name, location, selection, password_stdin } => Action::Restore {
            name, location, selection, password: password(password_stdin)?,
        },
    })
}

pub(super) fn update_answer(answer: &str) -> Option<bool> {
    match answer.trim() {
        "y" | "Y" => Some(true),
        "n" | "N" => Some(false),
        _ => None,
    }
}

#[cfg(target_os = "android")]
fn password(from_stdin: bool) -> Result<Option<String>> {
    use std::io::{BufRead, Read};
    if !from_stdin {
        return Ok(None);
    }
    let mut password = String::new();
    std::io::stdin().lock().take(131).read_line(&mut password)?;
    if password.ends_with('\n') {
        password.pop();
        if password.ends_with('\r') {
            password.pop();
        }
    }
    ensure!(!password.is_empty() && password.len() <= 128, "backup password must contain 1 to 128 UTF-8 bytes");
    Ok(Some(password))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_accepts_list_query_and_write_forms() {
        assert!(matches!(Cli::try_parse_from(["skyward", "set"]).unwrap().operation,
            Operation::Set { key: None, value: None }));
        assert!(matches!(Cli::try_parse_from(["skyward", "set", "brightness"]).unwrap().operation,
            Operation::Set { key: Some(Setting::Brightness), value: None }));
        assert!(matches!(Cli::try_parse_from(["skyward", "set", "wallpaper", "/sdcard/Blue Sky.png"]).unwrap().operation,
            Operation::Set { key: Some(Setting::Wallpaper), value: Some(path) } if path == "/sdcard/Blue Sky.png"));
        assert!(Cli::try_parse_from(["skyward", "set", "unknown", "on"]).is_err());
        assert!(Cli::try_parse_from(["skyward", "set", "theme", "dark", "light"]).is_err());
    }

    #[test]
    fn update_accepts_one_local_zip_and_requires_explicit_confirmation_online() {
        let parse = |args| Cli::try_parse_from(args).unwrap().operation;
        assert!(matches!(parse(vec!["skyward", "about"]), Operation::About));
        assert!(matches!(parse(vec!["skyward", "update"]), Operation::Update { zip: None }));
        assert!(matches!(parse(vec!["skyward", "update", "path with spaces.zip"]),
            Operation::Update { zip: Some(path) } if path == std::path::Path::new("path with spaces.zip")));
        assert!(Cli::try_parse_from(["skyward", "update", "one.zip", "two.zip"]).is_err());
        assert_eq!(update_answer("Y\r\n"), Some(true));
        assert_eq!(update_answer("n\n"), Some(false));
        for input in ["", "\n", "yes", "maybe", "y n"] {
            assert_eq!(update_answer(input), None);
        }
    }

    #[test]
    fn backup_selections_are_explicit_and_use_the_worker_order() {
        let cli = Cli::try_parse_from(["skyward", "backup", "--image", "recovery", "efs", "data"]).unwrap();
        let Operation::Backup { selection, .. } = cli.operation else { panic!("expected backup") };
        assert_eq!(selection.parts(), [false, false, true, false, true]);
        assert_eq!(selection.images, ["recovery"]);
        assert!(Cli::try_parse_from(["skyward", "backup", "--image", "recovery"]).is_ok());
        assert!(Cli::try_parse_from(["skyward", "backup"]).is_err());
        assert!(Cli::try_parse_from(["skyward", "restore", "daily"]).is_err());
        assert!(Cli::try_parse_from(["skyward", "restore", "daily", "--image", "recovery"]).is_ok());
    }

    #[test]
    fn restore_cannot_escape_the_backup_directory() {
        for name in ["", ".", "..", "../other", "/sdcard/daily", "dir/daily", "dir\\daily", "hidden\n"] {
            assert!(backup_name(name).is_err(), "{name:?}");
        }
        assert!(backup_name("Before OTA 01").is_ok());
    }
}
