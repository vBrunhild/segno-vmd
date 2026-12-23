use std::fmt;
use std::fs::{self, File, Permissions};
use std::io;
use std::os::unix::fs::{PermissionsExt, chown};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use crate::users::ClientUserId;

pub struct HostPaths {
    pub run: PathBuf,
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

    pub fn images(&self) -> PathBuf {
        self.state.join("images")
    }
}

/// Also for the commands, because they can run before the first start of the service.
pub fn create_state_directories(paths: &HostPaths) -> Result<(), PathError> {
    for directory in [paths.state.clone(), paths.disks(), paths.images()] {
        ensure_directory(&directory, 0o700)?;
    }

    Ok(())
}

pub fn listen(paths: &HostPaths, client: ClientUserId) -> Result<UnixListener, PathError> {
    remove_leftovers(paths)?;
    create_directories(paths)?;

    bind_for_client(&paths.request_socket(), client)
}

fn remove_leftovers(paths: &HostPaths) -> Result<(), PathError> {
    // The mounts of an earlier service went away with its mount namespace.
    for directory in [paths.vsocks(), paths.jails()] {
        ignore_missing(fs::remove_dir_all(&directory))
            .map_err(|error| PathError::new(&directory, error))?;
    }

    let socket = paths.request_socket();
    ignore_missing(fs::remove_file(&socket)).map_err(|error| PathError::new(&socket, error))
}

fn create_directories(paths: &HostPaths) -> Result<(), PathError> {
    let directories = [
        (paths.run.clone(), 0o755),
        (paths.vsocks(), 0o755),
        (paths.jails(), 0o755),
        (paths.jails().join("firecracker"), 0o755),
    ];
    for (directory, mode) in directories {
        ensure_directory(&directory, mode)?;
    }

    Ok(())
}

fn bind_for_client(socket: &Path, client: ClientUserId) -> Result<UnixListener, PathError> {
    let listener = UnixListener::bind(socket).map_err(|error| PathError::new(socket, error))?;

    // The mode first: after the change of the owner it needs CAP_FOWNER.
    fs::set_permissions(socket, Permissions::from_mode(0o600))
        .map_err(|error| PathError::new(socket, error))?;
    chown(socket, Some(client.as_raw()), None).map_err(|error| PathError::new(socket, error))?;

    Ok(listener)
}

/// systemd puts the service into the cgroup `supervisor` (`DelegateSubgroup`), because
/// a cgroup with processes cannot pass limits to its children. The VMs go next to it.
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
    pub fn new(path: &Path, error: impl Into<io::Error>) -> Self {
        Self {
            path: path.to_path_buf(),
            error: error.into(),
        }
    }

    pub const fn io_error(&self) -> &io::Error {
        &self.error
    }
}

impl fmt::Display for PathError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.path.display(), self.error)
    }
}

fn ensure_directory(path: &Path, mode: u32) -> Result<(), PathError> {
    fs::create_dir_all(path).map_err(|error| PathError::new(path, error))?;

    set_mode(path, mode)
}

pub fn create_directory(path: &Path, mode: u32) -> Result<(), PathError> {
    fs::create_dir(path).map_err(|error| PathError::new(path, error))?;

    // Not at the creation, because the umask changes that mode.
    set_mode(path, mode)
}

fn set_mode(path: &Path, mode: u32) -> Result<(), PathError> {
    fs::set_permissions(path, Permissions::from_mode(mode))
        .map_err(|error| PathError::new(path, error))
}

/// A directory gets its final name only when it is complete. These names are never final.
pub fn remove_unfinished(directory: &Path) -> Result<(), PathError> {
    let failed = |error| PathError::new(directory, error);

    for entry in fs::read_dir(directory).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let name = entry.file_name();
        let name = name.as_encoded_bytes();

        if name.starts_with(b".new-") || name.starts_with(b".trash") {
            remove_tree(&entry.path())?;
        }
    }

    Ok(())
}

pub fn remove_tree(directory: &Path) -> Result<(), PathError> {
    ignore_missing(fs::remove_dir_all(directory)).map_err(|error| PathError::new(directory, error))
}

pub fn flush(path: &Path) -> Result<(), PathError> {
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|error| PathError::new(path, error))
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
