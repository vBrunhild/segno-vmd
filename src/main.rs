//! This service runs as root and takes requests from a normal user.

mod config;
mod connection;
mod host;
mod images;
mod log;
mod names;
mod protocol;
mod registry;
mod trusted_file;
mod users;
mod vm;
mod wait;

use std::fmt;
use std::fs;
use std::io;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::config::ConfigError;
use crate::connection::Environment;
use crate::host::{CgroupError, CgroupParent, HostPaths, PathError};
use crate::log::Event;
use crate::registry::Registry;
use crate::vm::VmHost;
use crate::vm::disks::{self, DiskStore};

/// Without free file descriptors, each accept fails at once and the loop would use a full CPU.
/// Without free threads, the delay slows a client that reconnects.
const ACCEPT_RETRY: Duration = Duration::from_secs(1);
const START_LIMIT: Duration = Duration::from_secs(60);

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            Event::ServiceNotStarted {
                reason: error.to_string(),
            }
            .write();
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), ServiceError> {
    let mut arguments = std::env::args_os().skip(1);
    let (Some(config_file), None) = (arguments.next(), arguments.next()) else {
        return Err(ServiceError::Usage);
    };

    // Nothing on the host changes before the configuration is valid.
    let config = config::load(Path::new(&config_file), Path::new("/etc/passwd"))?;

    let cgroup_file = Path::new("/proc/self/cgroup");
    let own_cgroup =
        fs::read_to_string(cgroup_file).map_err(|error| PathError::new(cgroup_file, error))?;
    let cgroup_parent = CgroupParent::parse(&own_cgroup)?;

    let paths = HostPaths {
        run: "/run/segno-vmd".into(),
        state: "/var/lib/segno-vmd".into(),
        cgroups: "/sys/fs/cgroup".into(),
    };
    let disks = DiskStore::new(paths.disks());

    disks::remove_leftovers(&disks)?;
    let listener = host::listen(&paths, config.client)?;

    let environment = Arc::new(Environment {
        registry: Arc::new(Registry::new(config.max_vms)),
        host: VmHost {
            config,
            paths,
            cgroup_parent,
            disks,
            start_limit: START_LIMIT,
        },
    });

    for stream in listener.incoming() {
        if let Err(error) = stream.and_then(|stream| spawn_connection(&environment, stream)) {
            Event::AcceptFailed {
                reason: error.to_string(),
            }
            .write();
            thread::sleep(ACCEPT_RETRY);
        }
    }

    Ok(())
}

fn spawn_connection(environment: &Arc<Environment>, stream: UnixStream) -> io::Result<()> {
    let environment = Arc::clone(environment);

    thread::Builder::new().spawn(move || connection::serve(&environment, &stream))?;

    Ok(())
}

enum ServiceError {
    Usage,
    Config(ConfigError),
    Path(PathError),
    Cgroup(CgroupError),
}

impl From<ConfigError> for ServiceError {
    fn from(error: ConfigError) -> Self {
        Self::Config(error)
    }
}

impl From<PathError> for ServiceError {
    fn from(error: PathError) -> Self {
        Self::Path(error)
    }
}

impl From<CgroupError> for ServiceError {
    fn from(error: CgroupError) -> Self {
        Self::Cgroup(error)
    }
}

impl fmt::Display for ServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage => formatter.write_str("usage: segno-vmd <config.json>"),
            Self::Config(error) => error.fmt(formatter),
            Self::Path(error) => error.fmt(formatter),
            Self::Cgroup(error) => error.fmt(formatter),
        }
    }
}
