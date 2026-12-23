//! The service and its commands run as root. The service takes requests from a normal user.

mod config;
mod connection;
mod host;
mod images;
mod log;
mod names;
mod protocol;
mod registry;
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
use crate::images::{ImageStore, ImportError};
use crate::log::Event;

const USAGE: &str = "usage:
  segno-vmd serve <config.json>
  segno-vmd import <directory>";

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
        let [name, argument] = arguments else {
            return None;
        };

        match name.to_str()? {
            "serve" => Some(Self::Serve {
                config_file: argument.into(),
            }),
            "import" => Some(Self::Admin(AdminCommand::Import {
                directory: argument.into(),
            })),
            _ => None,
        }
    }
}

enum AdminCommand {
    Import { directory: PathBuf },
}

impl AdminCommand {
    fn run(self, paths: &HostPaths) -> Result<(), AdminError> {
        if !geteuid().is_root() {
            return Err(AdminError::NotRoot);
        }

        host::create_state_directories(paths)?;
        let images = ImageStore::new(paths.images());

        match self {
            Self::Import { directory } => {
                let id = images::import(&images, &directory)?;
                println!("{id}");
            }
        }

        Ok(())
    }
}

enum AdminError {
    NotRoot,
    Path(PathError),
    Import(ImportError),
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

impl fmt::Display for AdminError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRoot => formatter.write_str("only root can run this command"),
            Self::Path(error) => error.fmt(formatter),
            Self::Import(error) => error.fmt(formatter),
        }
    }
}
