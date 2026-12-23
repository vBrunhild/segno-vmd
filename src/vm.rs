//! One VM, from its start to its teardown.

mod console;
pub mod disks;
mod firecracker;
mod jail;
mod jailer;
mod stages;

use std::fmt;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use crate::config::{Config, Image, Snapshot};
use crate::host::{CgroupParent, HostPaths, PathError, at};
use crate::log::Event;
use crate::registry::Reservation;

use self::console::ConsoleTail;
use self::disks::{DiskStore, PrepareError, StartKind, VmDisks};
use self::firecracker::{ApiError, FailedRequest};
use self::jail::Jail;
use self::jailer::{Cgroup, JailerProcess, JailerSettings};
use self::stages::{MountedJail, StartPlan};

pub use self::stages::RunningVm;

/// The disk copy is not in it, because its time grows with the size of the disks.
const START_LIMIT: Duration = Duration::from_secs(60);

pub struct VmHost {
    pub config: Config,
    pub paths: HostPaths,
    pub cgroup_parent: CgroupParent,
    pub disks: DiskStore,
}

pub struct StartFailure {
    pub error: StartError,
    pub console: String,
}

pub fn start(
    host: &VmHost,
    mut reservation: Reservation,
    image: &Image,
    client: &UnixStream,
) -> Result<RunningVm, StartFailure> {
    let disks = disks::prepare(
        &host.disks,
        &mut reservation,
        image.disks.writable(),
        client.as_fd(),
    )
    .map_err(|error| StartFailure {
        error: error.into(),
        console: String::new(),
    })?;

    let plan = StartPlan {
        host,
        image,
        mode: start_mode(disks.kind(), image.snapshot.as_ref()),
        client,
        deadline: Instant::now() + START_LIMIT,
    };
    let console = ConsoleTail::default();
    let vm = VmGuard::new(host, reservation, disks, console.clone());

    // A failed stage drops the guard, so the console output is complete here.
    run_stages(vm, plan).map_err(|error| StartFailure {
        error,
        console: console.text(),
    })
}

fn run_stages(vm: VmGuard, plan: StartPlan<'_>) -> Result<RunningVm, StartError> {
    let client = plan.host.config.client;

    MountedJail::mount(vm, plan)?
        .launch()?
        .load()?
        .hand_vsock_to(client)?
        .run()
}

#[derive(Clone, Copy, Debug)]
pub enum StartMode<'a> {
    Restore(&'a Snapshot),
    Boot,
}

/// A snapshot matches only the disks that it was made with.
const fn start_mode(kind: StartKind, snapshot: Option<&Snapshot>) -> StartMode<'_> {
    match (kind, snapshot) {
        (StartKind::First, Some(snapshot)) => StartMode::Restore(snapshot),
        (StartKind::First, None) | (StartKind::Restart, _) => StartMode::Boot,
    }
}

enum DiskFate {
    Keep,
    Discard,
}

/// Its drop is the only teardown of a VM.
struct VmGuard {
    jail: Jail,
    cgroup: Cgroup,
    process: Option<JailerProcess>,
    console: ConsoleTail,
    store: DiskStore,
    disks: VmDisks,
    disk_fate: DiskFate,
    reservation: Reservation,
}

impl VmGuard {
    fn new(host: &VmHost, reservation: Reservation, disks: VmDisks, console: ConsoleTail) -> Self {
        let slot = reservation.slot();

        Self {
            jail: Jail::new(&host.paths, reservation.vm(), slot),
            cgroup: Cgroup::new(&host.paths, &host.cgroup_parent, slot),
            process: None,
            console,
            store: host.disks.clone(),
            disk_fate: match disks.kind() {
                StartKind::First => DiskFate::Discard,
                StartKind::Restart => DiskFate::Keep,
            },
            disks,
            reservation,
        }
    }

    fn launch(&mut self, host: &VmHost, image: &Image) -> Result<OwnedFd, PathError> {
        let settings = JailerSettings {
            jailer: &host.config.jailer,
            firecracker: &host.config.firecracker,
            jails: host.paths.jails(),
            slot: self.reservation.slot(),
            memory: image.memory,
            cpus: image.cpus,
            cgroup_parent: &host.cgroup_parent,
        };

        // The guard owns the process before the next call can fail.
        let process = self
            .process
            .insert(JailerProcess::spawn(&settings, self.console.clone())?);

        at(host.config.jailer.path(), process.pidfd())
    }

    const fn keep_disks(&mut self) {
        self.disk_fate = DiskFate::Keep;
    }

    /// After a failed step, another VM must not get this slot.
    fn finish_step<E: fmt::Display>(&mut self, result: Result<(), E>) {
        if let Err(error) = result {
            Event::TeardownFailed {
                vm: self.reservation.vm(),
                slot: self.reservation.slot(),
                reason: error.to_string(),
            }
            .write();
            self.reservation.retain();
        }
    }
}

impl Drop for VmGuard {
    fn drop(&mut self) {
        let mut process = self.process.take();

        // This works while the jailer is still root. The service has no CAP_KILL,
        // so it fails after the change of the user ID.
        if let Some(process) = &mut process {
            let _ = process.kill();
        }
        // This works after the change of the user ID. The jailer joins the cgroup before it.
        self.finish_step(self.cgroup.kill());
        self.finish_step(process.map_or(Ok(()), JailerProcess::wait));

        self.finish_step(self.cgroup.remove());
        self.finish_step(self.jail.unmount());
        self.finish_step(self.jail.take_back_vsock());
        self.finish_step(self.jail.remove_vsock());
        self.finish_step(self.jail.remove_directory());

        match self.disk_fate {
            DiskFate::Keep => {}
            DiskFate::Discard => self.finish_step(disks::discard_after_failed_start(
                &self.store,
                &self.reservation,
                &self.disks,
            )),
        }
    }
}

#[derive(Debug)]
pub enum StartError {
    Disks(PrepareError),
    Path(PathError),
    Connect(ApiError),
    Request(FailedRequest),
}

impl From<PrepareError> for StartError {
    fn from(error: PrepareError) -> Self {
        Self::Disks(error)
    }
}

impl From<PathError> for StartError {
    fn from(error: PathError) -> Self {
        Self::Path(error)
    }
}

impl From<FailedRequest> for StartError {
    fn from(request: FailedRequest) -> Self {
        Self::Request(request)
    }
}

impl fmt::Display for StartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disks(error) => error.fmt(formatter),
            Self::Path(error) => error.fmt(formatter),
            Self::Connect(error) => error.fmt(formatter),
            Self::Request(request) => request.fmt(formatter),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::*;
    use crate::config::trusted_file::examples::vm_readable_file;
    use crate::host::examples::{cgroup_parent, host_paths};
    use crate::names::examples::vm_id;
    use crate::registry::examples::registry;
    use crate::registry::{Registry, ReserveError};

    /// A guard without a jail and without a process.
    struct Fixture {
        directory: PathBuf,
        paths: HostPaths,
        store: DiskStore,
        registry: Arc<Registry>,
        client: UnixStream,
        _peer: UnixStream,
    }

    impl Fixture {
        fn new(label: &str) -> Self {
            let directory = std::env::temp_dir()
                .join(format!("segno-vmd-guard-{label}-{}", std::process::id()));
            let paths = host_paths(&directory);
            fs::create_dir_all(paths.disks()).unwrap();
            let (client, peer) = UnixStream::pair().unwrap();

            Self {
                store: DiskStore::new(paths.disks()),
                directory,
                paths,
                registry: registry(1),
                client,
                _peer: peer,
            }
        }

        fn guard(&self) -> VmGuard {
            let mut reservation = self.registry.reserve(&vm_id("a")).unwrap();
            let disks =
                disks::prepare(&self.store, &mut reservation, &[], self.client.as_fd()).unwrap();
            let slot = reservation.slot();

            VmGuard {
                jail: Jail::new(&self.paths, reservation.vm(), slot),
                cgroup: Cgroup::new(&self.paths, &cgroup_parent(), slot),
                process: None,
                console: ConsoleTail::default(),
                store: self.store.clone(),
                disk_fate: DiskFate::Discard,
                disks,
                reservation,
            }
        }

        fn disks_exist(&self) -> bool {
            self.paths.disks().join("a").exists()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.directory).unwrap();
        }
    }

    #[test]
    fn a_failed_first_start_frees_the_id_and_its_disks() {
        let fixture = Fixture::new("discard");

        drop(fixture.guard());

        assert!(!fixture.disks_exist());
        assert!(fixture.registry.reserve(&vm_id("a")).is_ok());
    }

    #[test]
    fn a_vm_that_ran_keeps_its_disks() {
        let fixture = Fixture::new("keep");
        let mut guard = fixture.guard();

        guard.keep_disks();
        drop(guard);

        assert!(fixture.disks_exist());
        assert!(fixture.registry.reserve(&vm_id("a")).is_ok());
    }

    #[test]
    fn a_failed_discard_retains_the_reservation() {
        let fixture = Fixture::new("retain");
        let guard = fixture.guard();
        // The discard expects a directory here.
        fs::write(fixture.paths.disks().join(".trash-a"), "").unwrap();

        drop(guard);

        assert_eq!(
            fixture.registry.reserve(&vm_id("a")).err(),
            Some(ReserveError::InUse)
        );
    }

    #[test]
    fn only_a_first_start_restores_a_snapshot() {
        let snapshot = Snapshot {
            state: vm_readable_file("/state"),
            memory: vm_readable_file("/memory"),
        };

        assert!(matches!(
            start_mode(StartKind::First, Some(&snapshot)),
            StartMode::Restore(_)
        ));
        for (kind, snapshot) in [
            (StartKind::First, None),
            (StartKind::Restart, Some(&snapshot)),
            (StartKind::Restart, None),
        ] {
            assert!(matches!(start_mode(kind, snapshot), StartMode::Boot));
        }
    }
}
