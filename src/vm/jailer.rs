//! The process of one VM and its cgroup. The jailer sets the limits and becomes Firecracker.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::process::{Pid, PidfdFlags, pidfd_open};

use crate::config::trusted_file::{FirecrackerBinary, RootOwnedFile};
use crate::config::{CpuCount, MemoryMib};
use crate::host::{CgroupParent, HostPaths, PathError, at, ignore_missing};
use crate::users::Slot;

use super::console::{self, ConsoleTail};
use super::jail::API_SOCKET;

/// The memory of the VMM process on top of the memory of the guest.
const VMM_MEMORY_MIB: u64 = 128;
/// Firecracker has one thread for each CPU and a few more.
const VMM_THREADS: u32 = 8;
const CPU_PERIOD_MICROSECONDS: u32 = 100_000;

pub struct JailerSettings<'a> {
    pub jailer: &'a RootOwnedFile,
    pub firecracker: &'a FirecrackerBinary,
    pub jails: PathBuf,
    pub slot: Slot,
    pub memory: MemoryMib,
    pub cpus: CpuCount,
    pub cgroup_parent: &'a CgroupParent,
}

impl JailerSettings<'_> {
    fn arguments(&self) -> [OsString; 25] {
        let user_id = self.slot.user_id().to_string();
        let limits = Limits::new(self.memory, self.cpus);

        [
            "--id".into(),
            self.slot.to_string().into(),
            "--exec-file".into(),
            self.firecracker.path().into(),
            "--uid".into(),
            user_id.clone().into(),
            "--gid".into(),
            user_id.into(),
            "--chroot-base-dir".into(),
            self.jails.clone().into(),
            "--cgroup-version".into(),
            "2".into(),
            "--parent-cgroup".into(),
            self.cgroup_parent.as_str().into(),
            "--cgroup".into(),
            format!("memory.max={}", limits.memory_bytes).into(),
            "--cgroup".into(),
            "memory.swap.max=0".into(),
            "--cgroup".into(),
            format!("cpu.max={} {CPU_PERIOD_MICROSECONDS}", limits.cpu_quota).into(),
            "--cgroup".into(),
            format!("pids.max={}", limits.processes).into(),
            "--".into(),
            "--api-sock".into(),
            API_SOCKET.into(),
        ]
    }
}

struct Limits {
    memory_bytes: u64,
    cpu_quota: u32,
    processes: u32,
}

impl Limits {
    fn new(memory: MemoryMib, cpus: CpuCount) -> Self {
        let cpus = u32::from(cpus.get());

        Self {
            memory_bytes: (u64::from(memory.get()) + VMM_MEMORY_MIB) * 1024 * 1024,
            cpu_quota: cpus * CPU_PERIOD_MICROSECONDS,
            processes: cpus + VMM_THREADS,
        }
    }
}

pub struct JailerProcess {
    child: Child,
    console: JoinHandle<()>,
}

impl JailerProcess {
    pub fn spawn(settings: &JailerSettings<'_>, console: ConsoleTail) -> Result<Self, PathError> {
        let jailer = settings.jailer.path();
        let (reader, writer) = at(jailer, io::pipe())?;
        let error_writer = at(jailer, writer.try_clone())?;

        // The command holds the write end of the pipe. It is dropped here, or the console
        // would never end.
        let child = at(
            jailer,
            Command::new(jailer)
                .args(settings.arguments())
                .env_clear()
                .stdin(Stdio::null())
                .stdout(writer)
                .stderr(error_writer)
                .spawn(),
        )?;

        Ok(Self {
            child,
            console: console::drain(reader, console),
        })
    }

    pub fn pidfd(&self) -> io::Result<OwnedFd> {
        Ok(pidfd_open(
            Pid::from_child(&self.child),
            PidfdFlags::empty(),
        )?)
    }

    pub fn kill(&mut self) -> io::Result<()> {
        self.child.kill()
    }

    pub fn wait(mut self) -> io::Result<()> {
        let exited = self.child.wait();
        let drained = self
            .console
            .join()
            .map_err(|_| io::Error::other("the console reader panicked"));

        exited?;
        drained
    }
}

pub struct Cgroup {
    directory: PathBuf,
}

impl Cgroup {
    pub fn new(paths: &HostPaths, parent: &CgroupParent, slot: Slot) -> Self {
        Self {
            directory: paths.cgroups.join(parent.as_str()).join(slot.to_string()),
        }
    }

    pub fn kill(&self) -> Result<(), PathError> {
        let file = self.directory.join("cgroup.kill");

        at(&file, ignore_missing(fs::write(&file, "1")))
    }

    /// A cgroup stays busy for a moment after its processes die.
    pub fn remove(&self) -> Result<(), PathError> {
        let deadline = Instant::now() + Duration::from_secs(5);

        loop {
            match ignore_missing(fs::remove_dir(&self.directory)) {
                Err(error)
                    if error.kind() == io::ErrorKind::ResourceBusy && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                result => return at(&self.directory, result),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::examples::{cpus, memory};
    use crate::config::trusted_file::examples::{firecracker_binary, root_owned_file};
    use crate::host::examples::cgroup_parent;

    #[test]
    fn the_jailer_arguments_set_the_user_and_the_limits() {
        let settings = JailerSettings {
            jailer: &root_owned_file("/store/bin/jailer"),
            firecracker: &firecracker_binary("/store/bin/firecracker"),
            jails: "/run/segno-vmd/jails".into(),
            slot: Slot::new(1),
            memory: memory(256),
            cpus: cpus(2),
            cgroup_parent: &cgroup_parent(),
        };

        let expected = [
            "--id",
            "1",
            "--exec-file",
            "/store/bin/firecracker",
            "--uid",
            "1879048193",
            "--gid",
            "1879048193",
            "--chroot-base-dir",
            "/run/segno-vmd/jails",
            "--cgroup-version",
            "2",
            "--parent-cgroup",
            "system.slice/segno-vmd.service/vms",
            "--cgroup",
            "memory.max=402653184",
            "--cgroup",
            "memory.swap.max=0",
            "--cgroup",
            "cpu.max=200000 100000",
            "--cgroup",
            "pids.max=10",
            "--",
            "--api-sock",
            "/run/firecracker.socket",
        ];
        assert_eq!(settings.arguments(), expected);
    }
}
