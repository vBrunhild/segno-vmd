use std::fs::{self, File, Permissions};
use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt, chown, lchown};
use std::path::{Path, PathBuf};

use rustix::io::Errno;
use rustix::mount::{MountFlags, UnmountFlags, mount, mount_bind, mount_remount, unmount};

use crate::config::{Image, Snapshot};
use crate::host::{HostPaths, PathError, ignore_missing};
use crate::names::VmId;
use crate::users::{ClientUserId, Slot, VmUserId};

use super::disks::VmDisks;

// These paths are the same for each VM, because a snapshot contains them.
pub const API_SOCKET: &str = "/run/firecracker.socket";
pub const KERNEL: &str = "/kernel";
pub const INITRD: &str = "/initrd";
pub const DISKS: &str = "/disks";
pub const SNAPSHOT_STATE: &str = "/snapshot/state";
pub const SNAPSHOT_MEMORY: &str = "/snapshot/memory";
pub const VSOCK_SOCKET: &str = "/vsock/vsock.sock";

const SNAPSHOT: &str = "/snapshot";
const VSOCK: &str = "/vsock";
const VSOCK_SOCKET_NAME: &str = "vsock.sock";

pub struct Jail {
    tmpfs: PathBuf,
    vsock_directory: PathBuf,
    user: VmUserId,
}

impl Jail {
    pub fn new(paths: &HostPaths, vm: &VmId, slot: Slot) -> Self {
        Self {
            // The jailer uses the name of its executable and its ID.
            tmpfs: paths.jails().join("firecracker").join(slot.to_string()),
            vsock_directory: paths.vsocks().join(vm),
            user: slot.user_id(),
        }
    }

    pub fn mount(&self, image: &Image, disks: &VmDisks) -> Result<(), PathError> {
        self.mount_root()?;

        bind_read_only(image.kernel.path(), &self.on_host(KERNEL))?;
        bind_read_only(image.initrd.path(), &self.on_host(INITRD))?;
        for disk in image.disks.read_only() {
            bind_read_only(disk.file.path(), &self.on_host(DISKS).join(&disk.name))?;
        }
        for disk in image.disks.writable() {
            let source = disks.path_of(&disk.name);
            self.bind_writable(&source, &self.on_host(DISKS).join(&disk.name))?;
        }

        self.bind_vsock()
    }

    pub fn bind_snapshot(&self, snapshot: &Snapshot) -> Result<(), PathError> {
        bind_read_only(snapshot.state.path(), &self.on_host(SNAPSHOT_STATE))?;
        bind_read_only(snapshot.memory.path(), &self.on_host(SNAPSHOT_MEMORY))
    }

    fn mount_root(&self) -> Result<(), PathError> {
        create_directory(&self.tmpfs, 0o700)?;
        mount(
            "tmpfs",
            &self.tmpfs,
            "tmpfs",
            MountFlags::NOSUID,
            c"size=32m,mode=0700",
        )
        .map_err(|error| PathError::new(&self.tmpfs, error))?;

        create_directory(&self.root(), 0o755)?;
        for directory in [DISKS, VSOCK, SNAPSHOT] {
            create_directory(&self.on_host(directory), 0o755)?;
        }

        Ok(())
    }

    fn bind_writable(&self, source: &Path, target: &Path) -> Result<(), PathError> {
        let user = Some(self.user.as_raw());
        chown(source, user, user).map_err(|error| PathError::new(source, error))?;

        bind_file(source, target)
    }

    fn bind_vsock(&self) -> Result<(), PathError> {
        create_directory(&self.vsock_directory, 0o770)?;
        chown(&self.vsock_directory, Some(0), Some(self.user.as_raw()))
            .map_err(|error| PathError::new(&self.vsock_directory, error))?;

        let target = self.on_host(VSOCK);
        mount_bind(&self.vsock_directory, &target).map_err(|error| PathError::new(&target, error))
    }

    pub fn api_socket(&self) -> PathBuf {
        self.on_host(API_SOCKET)
    }

    pub fn vsock_socket(&self) -> PathBuf {
        self.vsock_directory.join(VSOCK_SOCKET_NAME)
    }

    pub fn hand_vsock_to(&self, client: ClientUserId) -> Result<(), PathError> {
        let client = Some(client.as_raw());
        let socket = self.vsock_socket();
        let facts =
            fs::symlink_metadata(&socket).map_err(|error| PathError::new(&socket, error))?;

        // The VM user can write in the directory, so it can be another kind of file.
        if !facts.file_type().is_socket() {
            return Err(PathError::new(&socket, io::Error::other("not a socket")));
        }
        lchown(&socket, client, None).map_err(|error| PathError::new(&socket, error))?;

        // The client adds `<path>_<port>` sockets here. The VM user may reach them, not add one.
        // The mode first: after the change of the owner it needs CAP_FOWNER.
        fs::set_permissions(&self.vsock_directory, Permissions::from_mode(0o710))
            .map_err(|error| PathError::new(&self.vsock_directory, error))?;
        chown(&self.vsock_directory, client, None)
            .map_err(|error| PathError::new(&self.vsock_directory, error))
    }

    pub fn unmount(&self) -> Result<(), PathError> {
        // DETACH also unmounts what is mounted below the tmpfs.
        match unmount(&self.tmpfs, UnmountFlags::DETACH) {
            // INVAL: nothing is mounted there.
            Ok(()) | Err(Errno::INVAL | Errno::NOENT) => Ok(()),
            Err(error) => Err(PathError::new(&self.tmpfs, error)),
        }
    }

    /// The client must not add a socket during the removal, or the removal fails.
    pub fn take_back_vsock(&self) -> Result<(), PathError> {
        ignore_missing(chown(&self.vsock_directory, Some(0), None))
            .map_err(|error| PathError::new(&self.vsock_directory, error))
    }

    pub fn remove_vsock(&self) -> Result<(), PathError> {
        ignore_missing(fs::remove_dir_all(&self.vsock_directory))
            .map_err(|error| PathError::new(&self.vsock_directory, error))
    }

    pub fn remove_directory(&self) -> Result<(), PathError> {
        ignore_missing(fs::remove_dir(&self.tmpfs))
            .map_err(|error| PathError::new(&self.tmpfs, error))
    }

    fn root(&self) -> PathBuf {
        self.tmpfs.join("root")
    }

    fn on_host(&self, path_in_jail: &str) -> PathBuf {
        // A join with an absolute path would leave the jail.
        self.root().join(path_in_jail.trim_start_matches('/'))
    }
}

fn create_directory(path: &Path, mode: u32) -> Result<(), PathError> {
    fs::create_dir(path).map_err(|error| PathError::new(path, error))?;

    // Not at the creation, because the umask changes that mode.
    fs::set_permissions(path, Permissions::from_mode(mode))
        .map_err(|error| PathError::new(path, error))
}

fn bind_file(source: &Path, target: &Path) -> Result<(), PathError> {
    File::create_new(target).map_err(|error| PathError::new(target, error))?;

    mount_bind(source, target).map_err(|error| PathError::new(source, error))
}

fn bind_read_only(source: &Path, target: &Path) -> Result<(), PathError> {
    bind_file(source, target)?;

    // The flags of a bind mount take effect only with a second call.
    let flags = MountFlags::BIND
        | MountFlags::RDONLY
        | MountFlags::NOSUID
        | MountFlags::NODEV
        | MountFlags::NOEXEC;

    mount_remount(target, flags, "").map_err(|error| PathError::new(target, error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::examples::host_paths;
    use crate::names::examples::vm_id;

    #[test]
    fn the_paths_in_the_jail_are_below_its_root() {
        let jail = Jail::new(&host_paths(Path::new("/h")), &vm_id("a"), Slot::new(3));

        assert_eq!(
            jail.api_socket(),
            Path::new("/h/run/jails/firecracker/3/root/run/firecracker.socket")
        );
    }

    #[test]
    fn both_sides_use_the_same_vsock_socket() {
        let jail = Jail::new(&host_paths(Path::new("/h")), &vm_id("a"), Slot::new(3));

        assert_eq!(jail.vsock_socket(), Path::new("/h/run/vsock/a/vsock.sock"));
        assert_eq!(
            Path::new(VSOCK).join(VSOCK_SOCKET_NAME),
            Path::new(VSOCK_SOCKET)
        );
    }
}
