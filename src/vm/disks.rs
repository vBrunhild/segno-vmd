//! `<state>/vms/<vm>/` is the only record that a VM was started.

use std::fmt;
use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use rustix::process::{Pid, PidfdFlags, pidfd_open};

use crate::host::{PathError, flush, ignore_missing, remove_tree, remove_unfinished};
use crate::images::spec::Disk;
use crate::images::{ImageId, InvalidDigest, LeasedImage};
use crate::log::Event;
use crate::names::{DiskName, VmId};
use crate::registry::{DeletionClaim, Reservation};
use crate::tool::{self, ToolError};
use crate::trusted_file::VmReadableFile;
use crate::wait::{CopyEvent, exit_or_close};

/// A disk name has no `-`, so this file never collides with a disk.
const IMAGE_RECORD: &str = "image-id";

/// A VM ID cannot start with `.`, so the names of unfinished directories never collide with a VM.
#[derive(Clone)]
pub struct DiskStore {
    vms: PathBuf,
}

impl DiskStore {
    pub const fn new(vms: PathBuf) -> Self {
        Self { vms }
    }

    fn disks_of(&self, vm: &VmId) -> PathBuf {
        self.vms.join(vm)
    }

    fn unfinished_copy_of(&self, vm: &VmId) -> PathBuf {
        self.vms.join(format!(".new-{vm}"))
    }

    fn trash_of(&self, vm: &VmId) -> PathBuf {
        self.vms.join(format!(".trash-{vm}"))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StartKind {
    First,
    Restart,
}

#[derive(Debug)]
pub struct VmDisks {
    directory: PathBuf,
    kind: StartKind,
}

impl VmDisks {
    pub const fn kind(&self) -> StartKind {
        self.kind
    }

    pub fn path_of(&self, disk: &DiskName) -> PathBuf {
        self.directory.join(disk)
    }
}

pub fn prepare(
    store: &DiskStore,
    reservation: &mut Reservation,
    leased: &LeasedImage,
    client: BorrowedFd<'_>,
) -> Result<VmDisks, PrepareError> {
    let directory = store.disks_of(reservation.vm());
    let was_started = directory
        .try_exists()
        .map_err(|error| PathError::new(&directory, error))?;

    let kind = if was_started {
        require_same_image(&directory, leased.id())?;
        require_all_disks(&directory, leased.image().disks.writable())?;
        StartKind::Restart
    } else {
        copy_templates(store, reservation.vm(), leased, client)?;
        publish_copy(store, reservation)?;
        StartKind::First
    };

    Ok(VmDisks { directory, kind })
}

fn require_same_image(directory: &Path, image: &ImageId) -> Result<(), PrepareError> {
    let recorded = read_image_record(directory).map_err(PrepareError::ImageRecord)?;

    if recorded != *image {
        return Err(PrepareError::OtherImage(recorded));
    }

    Ok(())
}

fn read_image_record(directory: &Path) -> Result<ImageId, ImageRecordError> {
    let path = directory.join(IMAGE_RECORD);
    let text = fs::read_to_string(&path)
        .map_err(|error| ImageRecordError::Read(PathError::new(&path, error)))?;

    ImageId::try_from(text).map_err(|error| ImageRecordError::Invalid { path, error })
}

pub struct ImageRecord {
    pub vm: String,
    pub image: Result<ImageId, ImageRecordError>,
}

pub fn image_records(store: &DiskStore) -> Result<Vec<ImageRecord>, PathError> {
    let failed = |error| PathError::new(&store.vms, error);
    let mut records = Vec::new();

    for entry in fs::read_dir(&store.vms).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let vm = entry.file_name().to_string_lossy().into_owned();
        if vm.starts_with('.') {
            continue;
        }

        let directory = entry.path();
        let image = read_image_record(&directory);

        // A delete takes no lock, so the directory can disappear before the read.
        let is_deleted = image.is_err()
            && !directory
                .try_exists()
                .map_err(|error| PathError::new(&directory, error))?;
        if !is_deleted {
            records.push(ImageRecord { vm, image });
        }
    }

    Ok(records)
}

fn write_image_record(directory: &Path, image: &ImageId) -> Result<(), PathError> {
    let path = directory.join(IMAGE_RECORD);
    fs::write(&path, image.to_string()).map_err(|error| PathError::new(&path, error))?;

    flush(&path)
}

fn require_all_disks(
    directory: &Path,
    templates: &[Disk<VmReadableFile>],
) -> Result<(), PrepareError> {
    let missing = templates
        .iter()
        .find(|disk| !directory.join(&disk.name).is_file());

    if let Some(disk) = missing {
        return Err(PrepareError::MissingDisk(disk.name.clone()));
    }

    Ok(())
}

fn copy_templates(
    store: &DiskStore,
    vm: &VmId,
    leased: &LeasedImage,
    client: BorrowedFd<'_>,
) -> Result<(), PrepareError> {
    let unfinished = store.unfinished_copy_of(vm);
    remove_tree(&unfinished)?;

    let copied = copy_all(&unfinished, leased, client);

    if copied.is_err()
        && let Err(error) = remove_tree(&unfinished)
    {
        // The next start of this VM or of the service removes it.
        Event::DiskRemovalFailed {
            vm,
            reason: error.to_string(),
        }
        .write();
    }

    copied
}

fn copy_all(
    directory: &Path,
    leased: &LeasedImage,
    client: BorrowedFd<'_>,
) -> Result<(), PrepareError> {
    DirBuilder::new()
        .mode(0o700)
        .create(directory)
        .map_err(|error| PathError::new(directory, error))?;

    write_image_record(directory, leased.id())?;

    for disk in leased.image().disks.writable() {
        let target = directory.join(&disk.name);
        copy_sparse(disk.file.path(), &target, client)?;

        // Root still owns the file here. Later, a change of the mode needs CAP_FOWNER.
        fs::set_permissions(&target, Permissions::from_mode(0o600))
            .map_err(|error| PathError::new(&target, error))?;
        flush(&target)?;
    }

    flush(directory)?;

    Ok(())
}

/// The disks get their final name only when all of them are complete and on disk.
fn publish_copy(store: &DiskStore, reservation: &mut Reservation) -> Result<(), PrepareError> {
    let unfinished = store.unfinished_copy_of(reservation.vm());
    let directory = store.disks_of(reservation.vm());

    fs::rename(&unfinished, &directory).map_err(|error| PathError::new(&directory, error))?;

    if let Err(error) = flush(&store.vms) {
        if let Err(discard_error) = discard(store, reservation.vm()) {
            Event::DiskRemovalFailed {
                vm: reservation.vm(),
                reason: discard_error.to_string(),
            }
            .write();
            reservation.retain();
        }
        return Err(error.into());
    }

    Ok(())
}

/// `std::fs::copy` does not keep the holes of a disk, so `cp` does the copy.
fn copy_sparse(template: &Path, target: &Path, client: BorrowedFd<'_>) -> Result<(), PrepareError> {
    let copy_error = |reason| PrepareError::Copy {
        template: template.to_path_buf(),
        reason,
    };

    let mut child = Command::new("cp")
        .args(["--sparse=always", "--reflink=auto", "--"])
        .arg(template)
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| copy_error(ToolError::Run(error)))?;

    match wait_for_copy(&child, client) {
        Ok(CopyEvent::Exited) => {}
        Ok(CopyEvent::ClientClosed) => {
            stop_copy(&mut child, template);
            return Err(PrepareError::ClientClosed);
        }
        Err(error) => {
            stop_copy(&mut child, template);
            return Err(copy_error(ToolError::Run(error)));
        }
    }

    let output = child
        .wait_with_output()
        .map_err(|error| copy_error(ToolError::Run(error)))?;

    tool::successful_output(output).map_err(copy_error)?;

    Ok(())
}

/// Without a time limit, because the time of a copy grows with the size of the disk.
fn wait_for_copy(child: &Child, client: BorrowedFd<'_>) -> io::Result<CopyEvent> {
    let pidfd = pidfd_open(Pid::from_child(child), PidfdFlags::empty())?;

    exit_or_close(pidfd.as_fd(), client)
}

fn stop_copy(child: &mut Child, template: &Path) {
    let stopped = child.kill().and_then(|()| child.wait());

    if let Err(error) = stopped {
        Event::CopyStopFailed {
            template: template.display().to_string(),
            reason: error.to_string(),
        }
        .write();
    }
}

pub fn delete(store: &DiskStore, claim: &DeletionClaim) -> Result<(), PathError> {
    discard(store, claim.vm())
}

/// The caller was never told that the VM ran, so it has no data on the disks of a first start.
pub fn discard_after_failed_start(
    store: &DiskStore,
    reservation: &Reservation,
    disks: &VmDisks,
) -> Result<(), PathError> {
    match disks.kind {
        StartKind::First => discard(store, reservation.vm()),
        StartKind::Restart => Ok(()),
    }
}

/// The rename comes before the removal, so a crash never leaves a part of the disks
/// under the name of the VM.
fn discard(store: &DiskStore, vm: &VmId) -> Result<(), PathError> {
    let directory = store.disks_of(vm);
    let trash = store.trash_of(vm);
    remove_tree(&trash)?;

    ignore_missing(fs::rename(&directory, &trash))
        .map_err(|error| PathError::new(&directory, error))?;

    // Also without a rename: an earlier delete may have failed before its flush.
    flush(&store.vms)?;

    remove_tree(&trash)
}

pub fn remove_leftovers(store: &DiskStore) -> Result<(), PathError> {
    remove_unfinished(&store.vms)
}

#[derive(Debug)]
pub enum PrepareError {
    OtherImage(ImageId),
    ImageRecord(ImageRecordError),
    MissingDisk(DiskName),
    ClientClosed,
    Copy {
        template: PathBuf,
        reason: ToolError,
    },
    Path(PathError),
}

impl From<PathError> for PrepareError {
    fn from(error: PathError) -> Self {
        Self::Path(error)
    }
}

impl fmt::Display for PrepareError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OtherImage(image) => write!(formatter, "the disks belong to the image {image}"),
            Self::ImageRecord(error) => error.fmt(formatter),
            Self::MissingDisk(name) => write!(formatter, "write disk is missing: {name}"),
            Self::ClientClosed => formatter.write_str("the client closed the connection"),
            Self::Copy { template, reason } => {
                write!(formatter, "cp {}: {reason}", template.display())
            }
            Self::Path(error) => error.fmt(formatter),
        }
    }
}

#[derive(Debug)]
pub enum ImageRecordError {
    Read(PathError),
    Invalid { path: PathBuf, error: InvalidDigest },
}

impl ImageRecordError {
    /// Without the path, because a client must not see the paths of the host.
    pub fn cause(&self) -> &dyn fmt::Display {
        match self {
            Self::Read(error) => error.io_error(),
            Self::Invalid { error, .. } => error,
        }
    }
}

impl fmt::Display for ImageRecordError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => error.fmt(formatter),
            Self::Invalid { path, error } => write!(formatter, "{}: {error}", path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Shutdown;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    use super::*;
    use crate::images::examples::{image_id, leased_image};
    use crate::names::examples::{disk_name, vm_id};
    use crate::registry::Registry;
    use crate::registry::examples::registry;
    use crate::trusted_file::examples::vm_readable_file;

    const DISK_SIZE: usize = 4 * 1024 * 1024;

    struct Fixture {
        state: PathBuf,
        store: DiskStore,
        registry: Arc<Registry>,
        client: UnixStream,
        peer: UnixStream,
    }

    impl Fixture {
        fn new(label: &str) -> Self {
            let state =
                std::env::temp_dir().join(format!("segno-vmd-{label}-{}", std::process::id()));
            fs::create_dir_all(state.join("vms")).unwrap();

            let template = state.join("template");
            // The zeros must become a hole in the copy.
            let mut content = vec![0; DISK_SIZE];
            content[..4].copy_from_slice(b"data");
            fs::write(&template, content).unwrap();
            fs::set_permissions(&template, Permissions::from_mode(0o444)).unwrap();

            let (client, peer) = UnixStream::pair().unwrap();

            Self {
                store: DiskStore::new(state.join("vms")),
                registry: registry(1),
                state,
                client,
                peer,
            }
        }

        fn reserve(&self) -> Reservation {
            self.registry.reserve(&vm_id("a")).unwrap()
        }

        fn prepare(&self, reservation: &mut Reservation) -> Result<VmDisks, PrepareError> {
            self.prepare_from(image_id('a'), reservation)
        }

        fn prepare_from(
            &self,
            image: ImageId,
            reservation: &mut Reservation,
        ) -> Result<VmDisks, PrepareError> {
            let data = Disk {
                name: disk_name("data"),
                file: vm_readable_file(self.state.join("template")),
            };
            let leased = leased_image(&self.state, image, vec![data]);

            prepare(&self.store, reservation, &leased, self.client.as_fd())
        }

        fn delete(&self) -> Result<(), PathError> {
            let claim = self.registry.claim_deletion(&vm_id("a")).unwrap();
            delete(&self.store, &claim)
        }

        fn entries(&self) -> Vec<String> {
            fs::read_dir(self.state.join("vms"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.state).unwrap();
        }
    }

    #[test]
    fn the_first_start_copies_the_templates() {
        let fixture = Fixture::new("copy");

        let disks = fixture.prepare(&mut fixture.reserve()).unwrap();

        assert_eq!(disks.kind(), StartKind::First);
        assert_eq!(fixture.entries(), ["a"]);

        let disk = disks.path_of(&disk_name("data"));
        assert_eq!(disk, fixture.state.join("vms/a/data"));

        let facts = fs::metadata(&disk).unwrap();
        assert_eq!(facts.len(), DISK_SIZE as u64);
        assert!(facts.blocks() * 512 < DISK_SIZE as u64, "not sparse");
        assert_eq!(facts.mode() & 0o7777, 0o600);

        let directory = fs::metadata(disk.parent().unwrap()).unwrap();
        assert_eq!(directory.mode() & 0o7777, 0o700);
    }

    #[test]
    fn a_restart_keeps_the_disks() {
        let fixture = Fixture::new("restart");
        let mut reservation = fixture.reserve();
        let first = fixture.prepare(&mut reservation).unwrap();
        let disk = first.path_of(&disk_name("data"));
        fs::write(&disk, "changed").unwrap();

        let second = fixture.prepare(&mut reservation).unwrap();

        assert_eq!(second.kind(), StartKind::Restart);
        assert_eq!(fs::read(&disk).unwrap(), b"changed");
    }

    #[test]
    fn a_restart_fails_without_a_write_disk() {
        let fixture = Fixture::new("missing");
        let mut reservation = fixture.reserve();
        let disks = fixture.prepare(&mut reservation).unwrap();
        fs::remove_file(disks.path_of(&disk_name("data"))).unwrap();

        let error = fixture.prepare(&mut reservation).unwrap_err();

        assert_eq!(error.to_string(), "write disk is missing: data");
        assert_eq!(fixture.entries(), ["a"]);
    }

    #[test]
    fn a_restart_needs_the_image_of_the_first_start() {
        let fixture = Fixture::new("other-image");
        let mut reservation = fixture.reserve();
        fixture.prepare(&mut reservation).unwrap();

        let error = fixture
            .prepare_from(image_id('b'), &mut reservation)
            .unwrap_err();

        assert!(matches!(error, PrepareError::OtherImage(image) if image == image_id('a')));
        assert!(fixture.prepare(&mut reservation).is_ok());
    }

    #[test]
    fn a_restart_needs_a_valid_image_record() {
        let fixture = Fixture::new("record");
        let mut reservation = fixture.reserve();
        fixture.prepare(&mut reservation).unwrap();
        let record = fixture.state.join("vms/a").join(IMAGE_RECORD);

        let mut cause = || match fixture.prepare(&mut reservation).unwrap_err() {
            PrepareError::ImageRecord(error) => error.cause().to_string(),
            other => panic!("not a record error: {other}"),
        };

        fs::write(&record, "sha256:a").unwrap();
        assert_eq!(cause(), InvalidDigest.to_string());

        fs::remove_file(&record).unwrap();
        assert!(cause().contains("No such file"));
    }

    #[test]
    fn a_failed_copy_leaves_no_directory() {
        let fixture = Fixture::new("failed");
        fs::remove_file(fixture.state.join("template")).unwrap();

        let error = fixture.prepare(&mut fixture.reserve()).unwrap_err();

        assert!(error.to_string().contains("No such file"), "{error}");
        assert_eq!(fixture.entries(), Vec::<String>::new());
    }

    #[test]
    fn a_closed_client_leaves_no_directory() {
        let fixture = Fixture::new("closed");
        fixture.peer.shutdown(Shutdown::Write).unwrap();

        let error = fixture.prepare(&mut fixture.reserve()).unwrap_err();

        assert_eq!(error.to_string(), "the client closed the connection");
        assert_eq!(fixture.entries(), Vec::<String>::new());
    }

    #[test]
    fn a_failed_first_start_removes_its_disks() {
        let fixture = Fixture::new("discard-first");
        let mut reservation = fixture.reserve();
        let disks = fixture.prepare(&mut reservation).unwrap();

        discard_after_failed_start(&fixture.store, &reservation, &disks).unwrap();

        assert_eq!(fixture.entries(), Vec::<String>::new());
    }

    #[test]
    fn a_failed_restart_keeps_its_disks() {
        let fixture = Fixture::new("discard-restart");
        let mut reservation = fixture.reserve();
        fixture.prepare(&mut reservation).unwrap();
        let disks = fixture.prepare(&mut reservation).unwrap();

        discard_after_failed_start(&fixture.store, &reservation, &disks).unwrap();

        assert_eq!(fixture.entries(), ["a"]);
    }

    #[test]
    fn a_delete_can_run_again() {
        let fixture = Fixture::new("delete");
        fixture.prepare(&mut fixture.reserve()).unwrap();

        fixture.delete().unwrap();
        assert_eq!(fixture.entries(), Vec::<String>::new());

        fixture.delete().unwrap();
    }

    #[test]
    fn a_delete_replaces_old_trash() {
        let fixture = Fixture::new("trash");
        fixture.prepare(&mut fixture.reserve()).unwrap();
        fs::create_dir(fixture.state.join("vms/.trash-a")).unwrap();
        fs::write(fixture.state.join("vms/.trash-a/data"), "old").unwrap();

        fixture.delete().unwrap();

        assert_eq!(fixture.entries(), Vec::<String>::new());
    }

    #[test]
    fn leftovers_are_removed() {
        let fixture = Fixture::new("leftovers");
        for directory in [".new-a", ".trash-b", "c"] {
            fs::create_dir(fixture.state.join("vms").join(directory)).unwrap();
        }

        remove_leftovers(&fixture.store).unwrap();
        assert_eq!(fixture.entries(), ["c"]);
    }
}
