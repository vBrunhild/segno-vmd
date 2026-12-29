//! Only root can reach the store. A stored image never changes.

use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::host::{PathError, create_directory, flush, remove_tree, remove_unfinished};
use crate::names::ImageName;
use crate::trusted_file::{UntrustedFile, VmReadableFile};

use super::id::{ImageId, InvalidDigest};
use super::spec::{Image, ImageLimits, ImagePart, Manifest};

const NAME_PREFIX: &str = ".name-";

pub struct ImageStore {
    directory: PathBuf,
}

impl ImageStore {
    pub const fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    fn files_of(&self, id: &ImageId) -> ImageFiles {
        ImageFiles {
            directory: self.directory.join(id.hex()),
        }
    }

    fn name_file(&self, name: &ImageName) -> PathBuf {
        self.directory.join(format!("{NAME_PREFIX}{name}"))
    }

    /// Takes no lock, because a name changes with one rename.
    pub fn resolve(&self, name: &ImageName) -> Result<ImageId, ResolveError> {
        let path = self.name_file(name);
        let text = fs::read_to_string(&path).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => ResolveError::Unknown,
            _ => ResolveError::Read(PathError::new(&path, error)),
        })?;

        ImageId::try_from(text).map_err(ResolveError::Damaged)
    }

    pub fn open(&self, id: &ImageId, limits: &ImageLimits) -> Result<LeasedImage, OpenImageError> {
        let lock = UseLock::share(&self.directory)?;
        let files = self.files_of(id);

        if !files.exist()? {
            return Err(OpenImageError::Unknown);
        }

        let manifest = files.read_manifest()?;
        if !limits.allow(&manifest) {
            return Err(OpenImageError::TooLarge);
        }

        let image = manifest
            .try_map(|part, _digest| VmReadableFile::resolve(&files.path_of(part)))
            .map_err(DamagedImage::File)?;

        Ok(LeasedImage {
            id: id.clone(),
            image,
            _lock: lock,
        })
    }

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

pub struct LeasedImage {
    id: ImageId,
    image: Image,
    _lock: UseLock,
}

impl LeasedImage {
    pub const fn id(&self) -> &ImageId {
        &self.id
    }

    pub const fn image(&self) -> &Image {
        &self.image
    }

    pub fn end_lease(self) -> Image {
        self.image
    }
}

struct UseLock {
    file: File,
}

impl UseLock {
    /// Opens the file for each lease: clones of one descriptor share one lock,
    /// and the first unlock would end it for all of them.
    fn share(images: &Path) -> Result<Self, PathError> {
        let path = images.join(".use.lock");
        let file = open_lock(&path)?;
        file.lock_shared()
            .map_err(|error| PathError::new(&path, error))?;

        Ok(Self { file })
    }

    fn try_exclusive(images: &Path) -> Result<Option<Self>, PathError> {
        let path = images.join(".use.lock");
        let file = open_lock(&path)?;

        match file.try_lock() {
            Ok(()) => Ok(Some(Self { file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(PathError::new(&path, error)),
        }
    }
}

impl Drop for UseLock {
    /// A child that another thread forks has a copy of the descriptor until its `exec`.
    /// Without the unlock, that copy keeps the lock.
    fn drop(&mut self) {
        // After a failure, the lock ends when the last copy closes.
        let _ = self.file.unlock();
    }
}

#[derive(Debug)]
pub enum ResolveError {
    Unknown,
    Damaged(InvalidDigest),
    Read(PathError),
}

#[derive(Debug)]
pub enum OpenImageError {
    Unknown,
    TooLarge,
    Damaged(DamagedImage),
    Store(PathError),
}

impl From<DamagedImage> for OpenImageError {
    fn from(damage: DamagedImage) -> Self {
        Self::Damaged(damage)
    }
}

impl From<PathError> for OpenImageError {
    fn from(error: PathError) -> Self {
        Self::Store(error)
    }
}

#[derive(Debug)]
pub enum DamagedImage {
    Path(PathError),
    Manifest {
        path: PathBuf,
        error: serde_json::Error,
    },
    File(UntrustedFile),
}

impl DamagedImage {
    /// Without the path, because a client must not see the paths of the host.
    pub fn cause(&self) -> &dyn fmt::Display {
        match self {
            Self::Path(error) => error.io_error(),
            Self::Manifest { error, .. } => error,
            Self::File(file) => file.reason(),
        }
    }
}

impl fmt::Display for DamagedImage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(error) => error.fmt(formatter),
            Self::Manifest { path, error } => write!(formatter, "{}: {error}", path.display()),
            Self::File(file) => file.fmt(formatter),
        }
    }
}

pub struct ImageFiles {
    directory: PathBuf,
}

impl ImageFiles {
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

    fn exist(&self) -> Result<bool, PathError> {
        self.directory
            .try_exists()
            .map_err(|error| PathError::new(&self.directory, error))
    }

    fn read_manifest(&self) -> Result<Manifest, DamagedImage> {
        let path = self.manifest();
        let json =
            fs::read(&path).map_err(|error| DamagedImage::Path(PathError::new(&path, error)))?;

        serde_json::from_slice(&json).map_err(|error| DamagedImage::Manifest { path, error })
    }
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
            files: ImageFiles { directory },
        };
        create_directory(&staged.files.disks(), 0o700)?;

        Ok(staged)
    }

    pub fn assign_name(&self, name: &ImageName, id: &ImageId) -> Result<(), PathError> {
        let unfinished = self.store.directory.join(".new-name");
        write_private_file(&unfinished, &id.to_string())?;

        let path = self.store.name_file(name);
        fs::rename(&unfinished, &path).map_err(|error| PathError::new(&path, error))?;

        flush(&self.store.directory)
    }

    pub fn try_exclude_starts(&self) -> Result<Option<StartsExcluded<'_>>, PathError> {
        let lock = UseLock::try_exclusive(&self.store.directory)?;

        Ok(lock.map(|lock| StartsExcluded {
            store: self.store,
            lock,
        }))
    }
}

fn write_private_file(path: &Path, text: &str) -> Result<(), PathError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| PathError::new(path, error))?;

    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| PathError::new(path, error))
}

pub struct StartsExcluded<'a> {
    store: &'a ImageStore,
    lock: UseLock,
}

impl StartsExcluded<'_> {
    pub fn is_stored(&self, id: &ImageId) -> Result<bool, PathError> {
        self.store.files_of(id).exist()
    }

    /// The names go first, so a name never belongs to a missing image.
    /// The rename comes before the removal, so an image is never stored in part.
    pub fn remove(self, id: &ImageId) -> Result<(), PathError> {
        self.remove_names(id)?;

        let image = self.store.files_of(id).directory;
        let trash = self.store.directory.join(".trash");

        fs::rename(&image, &trash).map_err(|error| PathError::new(&image, error))?;
        flush(&self.store.directory)?;

        // The removal of a large image must not delay a start.
        drop(self.lock);
        remove_tree(&trash)
    }

    fn remove_names(&self, id: &ImageId) -> Result<(), PathError> {
        let directory = &self.store.directory;
        let failed = |error| PathError::new(directory, error);
        let id = id.to_string();

        for entry in fs::read_dir(directory).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let is_name = entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(NAME_PREFIX.as_bytes());
            if !is_name {
                continue;
            }

            let path = entry.path();
            let recorded = fs::read(&path).map_err(|error| PathError::new(&path, error))?;

            if recorded == id.as_bytes() {
                fs::remove_file(&path).map_err(|error| PathError::new(&path, error))?;
            }
        }

        flush(directory)
    }
}

pub struct StagedImage<'a> {
    store: &'a ImageStore,
    files: ImageFiles,
}

impl StagedImage<'_> {
    pub const fn files(&self) -> &ImageFiles {
        &self.files
    }

    pub fn publish(self, id: &ImageId) -> Result<(), PathError> {
        let stored = self.store.files_of(id);

        if !stored.exist()? {
            flush(&self.files.disks())?;
            flush(&self.files.directory)?;
            fs::rename(&self.files.directory, &stored.directory)
                .map_err(|error| PathError::new(&stored.directory, error))?;
        }

        // Also for a stored image: an earlier import may have died before its flush.
        flush(&self.store.directory)
    }
}

impl Drop for StagedImage<'_> {
    fn drop(&mut self) {
        // After a failure here, the next command removes the directory.
        let _ = remove_tree(&self.files.directory);
    }
}

#[cfg(test)]
pub mod examples {
    use super::{ImageId, LeasedImage, Path, UseLock, VmReadableFile};
    use crate::images::spec::examples::{cpus, memory};
    use crate::images::spec::{Disk, ImageDisks, ImageSpec};
    use crate::trusted_file::examples::vm_readable_file;

    pub fn leased_image(
        images: &Path,
        id: ImageId,
        write_disks: Vec<Disk<VmReadableFile>>,
    ) -> LeasedImage {
        LeasedImage {
            id,
            image: ImageSpec {
                kernel: vm_readable_file("/kernel"),
                initrd: None,
                kernel_args: String::new(),
                memory: memory(256),
                cpus: cpus(1),
                disks: ImageDisks::new(vec![], write_disks).unwrap(),
            },
            _lock: UseLock::share(images).unwrap(),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::images::id::examples::image_id;
    use crate::images::spec::examples::{cpus, memory};
    use crate::names::examples::image_name;

    struct Fixture {
        store: ImageStore,
    }

    impl Fixture {
        fn new(label: &str) -> Self {
            let directory = std::env::temp_dir()
                .join(format!("segno-vmd-store-{label}-{}", std::process::id()));
            fs::create_dir_all(directory.join(image_id('a').hex())).unwrap();

            Self {
                store: ImageStore::new(directory),
            }
        }

        fn write_manifest(&self, text: &str) {
            fs::write(self.store.files_of(&image_id('a')).manifest(), text).unwrap();
        }

        fn refusal(&self, id: char) -> OpenImageError {
            let limits = ImageLimits {
                memory: memory(256),
                cpus: cpus(2),
            };

            self.store.open(&image_id(id), &limits).err().unwrap()
        }

        fn damage(&self) -> DamagedImage {
            match self.refusal('a') {
                OpenImageError::Damaged(damage) => damage,
                other => panic!("not damaged: {other:?}"),
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.store.directory).unwrap();
        }
    }

    fn manifest(memory_mib: u32, cpus: u8) -> String {
        json!({
            "version": 1,
            "kernel": image_id('b'),
            "initrd": null,
            "kernelArgs": "",
            "memoryMib": memory_mib,
            "cpus": cpus,
            "readOnlyDisks": [],
            "writeDisks": []
        })
        .to_string()
    }

    #[test]
    fn an_id_that_is_not_in_the_store_is_unknown() {
        let fixture = Fixture::new("unknown");

        assert!(matches!(fixture.refusal('b'), OpenImageError::Unknown));
    }

    #[test]
    fn a_name_moves_to_the_image_of_its_last_import() {
        let fixture = Fixture::new("name");
        let store = &fixture.store;
        let name = image_name("app");

        assert!(matches!(store.resolve(&name), Err(ResolveError::Unknown)));

        let change = store.lock_for_change().unwrap();
        for digit in ['b', 'a'] {
            change.assign_name(&name, &image_id(digit)).unwrap();
            assert_eq!(store.resolve(&name).unwrap(), image_id(digit));
        }

        let other = image_name("other");
        change.assign_name(&other, &image_id('b')).unwrap();
        let starts_excluded = change.try_exclude_starts().unwrap().unwrap();
        starts_excluded.remove(&image_id('a')).unwrap();

        assert!(matches!(store.resolve(&name), Err(ResolveError::Unknown)));
        assert_eq!(store.resolve(&other).unwrap(), image_id('b'));
    }

    #[test]
    fn a_damaged_name_is_not_unknown() {
        let fixture = Fixture::new("damaged-name");
        let name = image_name("app");
        fs::write(fixture.store.name_file(&name), "sha256:a").unwrap();

        assert!(matches!(
            fixture.store.resolve(&name),
            Err(ResolveError::Damaged(_))
        ));
    }

    #[test]
    fn a_lock_that_does_not_open_is_not_a_damaged_image() {
        let fixture = Fixture::new("lock");
        fs::create_dir(fixture.store.directory.join(".use.lock")).unwrap();

        assert!(matches!(fixture.refusal('a'), OpenImageError::Store(_)));
    }

    #[test]
    fn an_image_over_one_limit_is_too_large() {
        let fixture = Fixture::new("limits");

        for (memory_mib, cpus) in [(257, 2), (256, 3)] {
            fixture.write_manifest(&manifest(memory_mib, cpus));
            assert!(matches!(fixture.refusal('a'), OpenImageError::TooLarge));
        }

        // Within the limits, the open continues to the kernel, which is missing.
        fixture.write_manifest(&manifest(256, 2));
        assert!(matches!(fixture.damage(), DamagedImage::File(_)));
    }

    #[test]
    fn the_cause_of_a_damage_has_no_path() {
        let fixture = Fixture::new("damage");
        let directory = fixture.store.directory.display().to_string();

        for text in [None, Some("{}".to_owned()), Some(manifest(256, 1))] {
            if let Some(text) = &text {
                fixture.write_manifest(text);
            }
            let damage = fixture.damage();

            assert!(damage.to_string().starts_with(&directory), "{damage}");
            assert!(!damage.cause().to_string().contains('/'), "{damage}");
        }
    }
}
