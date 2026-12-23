//! The directories of the service on the host.

use std::fmt;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{PermissionsExt, chown};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use crate::users::ClientUserId;

pub struct HostPaths {
    /// Holds the request socket, the vsock sockets and the jails.
    pub run: PathBuf,
    /// Holds the write disks of the VMs.
    pub state: PathBuf,
    pub cgroups: PathBuf,
}

impl HostPaths {
    pub fn request_socket(&self) -> PathBuf {
        self.run.join("vmd.sock")
    }

    pub fn jails(&self) -> PathBuf {
        self.run.join("jails")
    }

    pub fn vsocks(&self) -> PathBuf {
        self.run.join("vsock")
    }

    pub fn disks(&self) -> PathBuf {
        self.state.join("vms")
    }
}

/// Removes the sockets and the jails that an earlier service left.
pub fn listen(paths: &HostPaths, client: ClientUserId) -> Result<UnixListener, PathError> {
    let socket = paths.request_socket();

    // The mounts of an earlier service went away with its mount namespace.
    for directory in [paths.vsocks(), paths.jails()] {
        at(&directory, ignore_missing(fs::remove_dir_all(&directory)))?;
    }
    at(&socket, ignore_missing(fs::remove_file(&socket)))?;

    let directories = [
        (paths.run.clone(), 0o755),
        (paths.vsocks(), 0o755),
        (paths.jails(), 0o755),
        (paths.jails().join("firecracker"), 0o755),
        (paths.disks(), 0o700),
    ];
    for (directory, mode) in directories {
        at(&directory, fs::create_dir_all(&directory))?;
        at(
            &directory,
            fs::set_permissions(&directory, Permissions::from_mode(mode)),
        )?;
    }

    let listener = at(&socket, UnixListener::bind(&socket))?;

    // The mode first: after the change of the owner it needs CAP_FOWNER.
    at(
        &socket,
        fs::set_permissions(&socket, Permissions::from_mode(0o600)),
    )?;
    at(&socket, chown(&socket, Some(client.as_raw()), None))?;

    Ok(listener)
}

/// The cgroup that holds the cgroups of the VMs, relative to the cgroup root.
/// It is next to the cgroup of the service, which systemd puts into `supervisor`
/// (`DelegateSubgroup`).
#[derive(PartialEq, Eq, Debug)]
pub struct CgroupParent(String);

impl CgroupParent {
    pub fn parse(proc_self_cgroup: &str) -> Result<Self, CgroupError> {
        let path = proc_self_cgroup
            .lines()
            .find_map(|line| line.strip_prefix("0::"))
            .ok_or(CgroupError::NoCgroupV2)?;

        path.strip_prefix('/')
            .and_then(|path| path.strip_suffix("/supervisor"))
            .map(|unit| Self(format!("{unit}/vms")))
            .ok_or_else(|| CgroupError::NotSupervisor(path.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(PartialEq, Eq, Debug)]
pub enum CgroupError {
    NoCgroupV2,
    NotSupervisor(String),
}

impl fmt::Display for CgroupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCgroupV2 => formatter.write_str("no cgroup v2"),
            Self::NotSupervisor(path) => write!(formatter, "not the supervisor cgroup: {path}"),
        }
    }
}

#[derive(Debug)]
pub struct PathError {
    path: PathBuf,
    error: io::Error,
}

impl PathError {
    pub fn new(path: &Path, error: io::Error) -> Self {
        Self {
            path: path.to_path_buf(),
            error,
        }
    }
}

impl fmt::Display for PathError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.path.display(), self.error)
    }
}

pub fn at<T, E: Into<io::Error>>(path: &Path, result: Result<T, E>) -> Result<T, PathError> {
    result.map_err(|error| PathError::new(path, error.into()))
}

pub fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
pub mod examples {
    use super::{CgroupParent, HostPaths, Path};

    pub fn host_paths(directory: &Path) -> HostPaths {
        HostPaths {
            run: directory.join("run"),
            state: directory.join("state"),
            cgroups: directory.join("cgroups"),
        }
    }

    pub fn cgroup_parent() -> CgroupParent {
        CgroupParent("system.slice/segno-vmd.service/vms".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::examples::cgroup_parent;
    use super::*;

    #[test]
    fn the_vm_cgroup_is_next_to_the_supervisor() {
        assert_eq!(
            CgroupParent::parse("0::/system.slice/segno-vmd.service/supervisor\n"),
            Ok(cgroup_parent())
        );
    }

    #[test]
    fn other_cgroups_are_refused() {
        for path in [
            "/system.slice/segno-vmd.service",
            "/system.slice/segno-vmd.service/supervisor/x",
            "/user.slice/not-supervisor",
            "/",
        ] {
            assert_eq!(
                CgroupParent::parse(&format!("0::{path}\n")),
                Err(CgroupError::NotSupervisor(path.to_owned()))
            );
        }

        assert_eq!(
            CgroupParent::parse("1:cpu:/x\n"),
            Err(CgroupError::NoCgroupV2)
        );
    }
}
