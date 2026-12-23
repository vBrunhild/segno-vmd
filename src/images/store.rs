//! Only root can reach the store. A stored image never changes.

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::host::{PathError, create_directory, flush, remove_tree, remove_unfinished};

use super::id::ImageId;
use super::spec::ImagePart;

pub struct ImageStore {
    directory: PathBuf,
}

impl ImageStore {
    pub const fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    fn image(&self, id: &ImageId) -> PathBuf {
        self.directory.join(id.hex())
    }

    /// Waits while another command changes the store.
    pub fn lock_for_change(&self) -> Result<StoreChange<'_>, PathError> {
        let path = self.directory.join(".admin.lock");
        let lock = open_lock(&path)?;
        lock.lock().map_err(|error| PathError::new(&path, error))?;

        remove_unfinished(&self.directory)?;

        Ok(StoreChange {
            store: self,
            _lock: lock,
        })
    }
}

fn open_lock(path: &Path) -> Result<File, PathError> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(|error| PathError::new(path, error))
}

pub struct StoreChange<'a> {
    store: &'a ImageStore,
    _lock: File,
}

impl StoreChange<'_> {
    pub fn stage(&self) -> Result<StagedImage<'_>, PathError> {
        // The process ID, because the `cp` of a killed import can still run.
        let directory = self
            .store
            .directory
            .join(format!(".new-{}", std::process::id()));
        create_directory(&directory, 0o700)?;

        let staged = StagedImage {
            store: self.store,
            directory,
        };
        create_directory(&staged.disks(), 0o700)?;

        Ok(staged)
    }
}

pub struct StagedImage<'a> {
    store: &'a ImageStore,
    directory: PathBuf,
}

impl StagedImage<'_> {
    pub fn path_of(&self, part: ImagePart<'_>) -> PathBuf {
        match part {
            ImagePart::Kernel => self.directory.join("kernel"),
            ImagePart::Initrd => self.directory.join("initrd"),
            ImagePart::Disk(name) => self.disks().join(name),
        }
    }

    pub fn manifest(&self) -> PathBuf {
        self.directory.join("manifest.json")
    }

    fn disks(&self) -> PathBuf {
        self.directory.join("disks")
    }

    pub fn publish(self, id: &ImageId) -> Result<(), PathError> {
        let image = self.store.image(id);
        let is_stored = image
            .try_exists()
            .map_err(|error| PathError::new(&image, error))?;

        if !is_stored {
            flush(&self.disks())?;
            flush(&self.directory)?;
            fs::rename(&self.directory, &image).map_err(|error| PathError::new(&image, error))?;
        }

        // Also for a stored image: an earlier import may have died before its flush.
        flush(&self.store.directory)
    }
}

impl Drop for StagedImage<'_> {
    fn drop(&mut self) {
        // After a failure here, the next command removes the directory.
        let _ = remove_tree(&self.directory);
    }
}
