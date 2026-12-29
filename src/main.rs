//! The service and its commands run as root. The service takes requests from a normal user.

mod config;
mod connection;
mod host;
mod images;
mod log;
mod names;
mod protocol;
mod registry;
mod remove;
mod service;
mod tool;
mod trusted_file;
mod users;
mod vm;
mod wait;

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;

use rustix::process::geteuid;

use crate::host::{HostPaths, PathError};
use crate::images::{ImageId, ImageStore, ImportError, InvalidDigest, ProgressDisplay};
use crate::log::Event;
use crate::names::{ImageName, InvalidImageName};
use crate::remove::RemoveError;
use crate::vm::disks::DiskStore;

const USAGE: &str = "usage:
  segno-vmd serve <config.json>
  segno-vmd import <name> <directory>
  segno-vmd remove <image-id>";

fn main() -> ExitCode {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let Some(command) = Command::parse(&arguments) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };

    let paths = HostPaths {
        run: "/run/segno-vmd".into(),
        state: "/var/lib/segno-vmd".into(),
        cgroups: "/sys/fs/cgroup".into(),
    };

    match command {
        Command::Serve { config_file } => match service::serve(&config_file, paths) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                Event::ServiceNotStarted {
                    reason: error.to_string(),
                }
                .write();
                ExitCode::FAILURE
            }
        },
        Command::Admin(command) => match command.run(&paths) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("segno-vmd: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

enum Command {
    Serve { config_file: PathBuf },
    Admin(AdminCommand),
}

impl Command {
    fn parse(arguments: &[OsString]) -> Option<Self> {
        let (command, arguments) = arguments.split_first()?;

        match (command.to_str()?, arguments) {
            ("serve", [config_file]) => Some(Self::Serve {
                config_file: config_file.into(),
            }),
            ("import", [name, directory]) => Some(Self::Admin(AdminCommand::Import {
                name: name.to_string_lossy().into_owned(),
                directory: directory.into(),
            })),
            ("remove", [image]) => Some(Self::Admin(AdminCommand::Remove {
                image: image.to_string_lossy().into_owned(),
            })),
            _ => None,
        }
    }
}

enum AdminCommand {
    Import { name: String, directory: PathBuf },
    Remove { image: String },
}

impl AdminCommand {
    fn run(self, paths: &HostPaths) -> Result<(), AdminError> {
        if !geteuid().is_root() {
            return Err(AdminError::NotRoot);
        }

        host::create_state_directories(paths)?;
        let images = ImageStore::new(paths.images());

        match self {
            Self::Import { name, directory } => {
                let name = ImageName::try_from(name).map_err(AdminError::ImageName)?;
                let display = ProgressDisplay::for_stderr();
                let id = images::import(&images, &name, &directory, display)?;
                println!("{id}");
            }
            Self::Remove { image } => {
                let id = ImageId::try_from(image).map_err(AdminError::ImageId)?;
                remove::remove(&images, &DiskStore::new(paths.disks()), &id)?;
            }
        }

        Ok(())
    }
}

enum AdminError {
    NotRoot,
    Path(PathError),
    Import(ImportError),
    ImageName(InvalidImageName),
    ImageId(InvalidDigest),
    Remove(RemoveError),
}

impl From<PathError> for AdminError {
    fn from(error: PathError) -> Self {
        Self::Path(error)
    }
}

impl From<ImportError> for AdminError {
    fn from(error: ImportError) -> Self {
        Self::Import(error)
    }
}

impl From<RemoveError> for AdminError {
    fn from(error: RemoveError) -> Self {
        Self::Remove(error)
    }
}

impl fmt::Display for AdminError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRoot => formatter.write_str("only root can run this command"),
            Self::Path(error) => error.fmt(formatter),
            Self::Import(error) => error.fmt(formatter),
            Self::ImageName(error) => error.fmt(formatter),
            Self::ImageId(error) => write!(formatter, "image ID: {error}"),
            Self::Remove(error) => error.fmt(formatter),
        }
    }
}
