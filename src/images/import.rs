use std::fmt;
use std::fs::{self, File, Permissions};
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use rustix::fs::{Mode, OFlags, open, openat};

use crate::host::{PathError, flush};
use crate::names::ImageName;
use crate::tool::{self, ToolError};

use super::id::{Digest, ImageId, InvalidDigest};
use super::progress::{FileProgress, ImportProgress, ProgressDisplay, Stage};
use super::spec::{Manifest, SourceFileName, SourceImage};
use super::store::ImageStore;

const SPEC_FILE: &str = "image.json";
const SPEC_LIMIT: u64 = 64 * 1024;

pub fn import(
    store: &ImageStore,
    name: &ImageName,
    directory: &Path,
    display: ProgressDisplay,
) -> Result<ImageId, ImportError> {
    let change = store.lock_for_change()?;
    let source = SourceDirectory::open(directory)?;
    let spec = source.read_spec()?;
    let file_count_with_manifest = spec.file_count() + 1;
    let mut progress = ImportProgress::new(display, file_count_with_manifest);

    let staged = change.stage()?;
    let manifest = spec.try_map(|part, name| {
        source.copy(
            &name,
            &staged.files().path_of(part),
            &progress.next_file(part),
        )
    })?;
    let id = write_manifest(
        &manifest,
        &staged.files().manifest(),
        &progress.next_file("manifest"),
    )?;
    staged.publish(&id)?;
    change.assign_name(name, &id)?;

    Ok(id)
}

/// Another user can own the directory and change it at any time.
struct SourceDirectory {
    path: PathBuf,
    handle: OwnedFd,
}

impl SourceDirectory {
    fn open(path: &Path) -> Result<Self, PathError> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let handle =
            open(path, flags, Mode::empty()).map_err(|error| PathError::new(path, error))?;

        Ok(Self {
            path: path.to_path_buf(),
            handle,
        })
    }

    fn open_file(&self, name: &Path) -> Result<File, ImportError> {
        let path = self.path.join(name);
        // NOFOLLOW: a link could lead to a file that only root can read.
        // NONBLOCK: without it, the open of a FIFO waits for a writer.
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file: File = openat(&self.handle, name, flags, Mode::empty())
            .map_err(|error| PathError::new(&path, error))?
            .into();

        let facts = file
            .metadata()
            .map_err(|error| PathError::new(&path, error))?;
        if !facts.is_file() {
            return Err(ImportError::NotRegularFile(path));
        }

        Ok(file)
    }

    fn read_spec(&self) -> Result<SourceImage, ImportError> {
        let mut json = Vec::new();
        self.open_file(Path::new(SPEC_FILE))?
            .take(SPEC_LIMIT + 1)
            .read_to_end(&mut json)
            .map_err(|error| PathError::new(&self.path.join(SPEC_FILE), error))?;

        if json.len() as u64 > SPEC_LIMIT {
            return Err(ImportError::SpecTooLong);
        }

        serde_json::from_slice(&json).map_err(ImportError::InvalidSpec)
    }

    fn copy(
        &self,
        name: &SourceFileName,
        target: &Path,
        progress: &FileProgress,
    ) -> Result<Digest, ImportError> {
        let source = self.open_file(name.as_ref())?;
        let source_size = size(&source, &self.path.join(name))?;

        progress
            .show_during(
                Stage::Copy {
                    source_size,
                    target,
                },
                || {
                    // `std::fs::copy` does not keep the holes of a disk.
                    tool::run(
                        Command::new("cp")
                            .args(["--sparse=always", "--reflink=auto", "--", "/dev/stdin"])
                            .arg(target)
                            .stdin(source),
                    )
                },
            )
            .map_err(|error| ImportError::Copy {
                source: self.path.join(name),
                error,
            })?;

        seal(target, progress)
    }
}

fn write_manifest(
    manifest: &Manifest,
    target: &Path,
    progress: &FileProgress,
) -> Result<ImageId, ImportError> {
    // Cannot fail: a manifest has only strings and numbers.
    let json = serde_json::to_vec(manifest).expect("a manifest is valid JSON");
    fs::write(target, json).map_err(|error| PathError::new(target, error))?;

    seal(target, progress).map(ImageId::new)
}

/// The digest is from the stored file, because the source can change after the copy.
fn seal(file: &Path, progress: &FileProgress) -> Result<Digest, ImportError> {
    // VM users read these files through bind mounts.
    fs::set_permissions(file, Permissions::from_mode(0o444))
        .map_err(|error| PathError::new(file, error))?;
    progress.show_during(Stage::Flush, || flush(file))?;

    hash(file, progress)
}

fn size(file: &File, path: &Path) -> Result<u64, PathError> {
    file.metadata()
        .map(|facts| facts.len())
        .map_err(|error| PathError::new(path, error))
}

fn hash(path: &Path, progress: &FileProgress) -> Result<Digest, ImportError> {
    let file = File::open(path).map_err(|error| PathError::new(path, error))?;
    let size = size(&file, path)?;
    let input = file
        .try_clone()
        .map_err(|error| PathError::new(path, error))?;

    let output = progress
        .show_during(Stage::Check { size, file: &file }, || {
            tool::run(Command::new("sha256sum").stdin(input))
        })
        .map_err(ImportError::Hash)?;

    let hex = output
        .split(|byte| *byte == b' ')
        .next()
        .unwrap_or_default();

    Digest::from_hex(&String::from_utf8_lossy(hex)).map_err(ImportError::HashOutput)
}

#[derive(Debug)]
pub enum ImportError {
    Path(PathError),
    NotRegularFile(PathBuf),
    SpecTooLong,
    InvalidSpec(serde_json::Error),
    Copy { source: PathBuf, error: ToolError },
    Hash(ToolError),
    HashOutput(InvalidDigest),
}

impl From<PathError> for ImportError {
    fn from(error: PathError) -> Self {
        Self::Path(error)
    }
}

impl fmt::Display for ImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(error) => error.fmt(formatter),
            Self::NotRegularFile(path) => {
                write!(formatter, "{}: not a regular file", path.display())
            }
            Self::SpecTooLong => {
                write!(formatter, "{SPEC_FILE}: longer than {SPEC_LIMIT} bytes")
            }
            Self::InvalidSpec(error) => write!(formatter, "{SPEC_FILE}: {error}"),
            Self::Copy { source, error } => write!(formatter, "cp {}: {error}", source.display()),
            Self::Hash(error) => write!(formatter, "sha256sum: {error}"),
            Self::HashOutput(error) => write!(formatter, "sha256sum: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, symlink};
    use std::os::unix::net::UnixListener;

    use rustix::fs::{CWD, FileType, mknodat};
    use serde_json::{Value, json};

    use super::*;
    use crate::names::examples::image_name;

    struct Fixture {
        directory: PathBuf,
        source: PathBuf,
        store: ImageStore,
    }

    impl Fixture {
        fn new(label: &str) -> Self {
            let directory = std::env::temp_dir()
                .join(format!("segno-vmd-import-{label}-{}", std::process::id()));
            let source = directory.join("source");
            fs::create_dir_all(&source).unwrap();
            fs::create_dir(directory.join("images")).unwrap();
            for file in ["vmlinux", "initrd", "base", "data"] {
                fs::write(source.join(file), file).unwrap();
            }

            let fixture = Self {
                store: ImageStore::new(directory.join("images")),
                directory,
                source,
            };
            fixture.write_spec(&spec());
            fixture
        }

        fn write_spec(&self, spec: &Value) {
            fs::write(self.source.join(SPEC_FILE), spec.to_string()).unwrap();
        }

        fn import(&self) -> Result<ImageId, ImportError> {
            import(
                &self.store,
                &image_name("app"),
                &self.source,
                ProgressDisplay::Hidden,
            )
        }

        fn refusal(&self) -> String {
            let refusal = self.import().unwrap_err().to_string();

            assert_eq!(self.stored(), [".admin.lock"]);
            refusal
        }

        fn stored(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(self.directory.join("images"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        fn image(&self, id: &ImageId) -> PathBuf {
            self.directory.join("images").join(id.hex())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.directory).unwrap();
        }
    }

    fn spec() -> Value {
        json!({
            "version": 1,
            "kernel": "vmlinux",
            "initrd": "initrd",
            "kernelArgs": "console=ttyS0",
            "memoryMib": 256,
            "cpus": 1,
            "readOnlyDisks": [{"name": "base", "file": "base"}],
            "writeDisks": [{"name": "data", "file": "data"}]
        })
    }

    #[test]
    fn the_manifest_and_the_id_never_change_their_format() {
        let fixture = Fixture::new("format");

        let id = fixture.import().unwrap();

        let manifest = fs::read_to_string(fixture.image(&id).join("manifest.json")).unwrap();
        assert_eq!(
            manifest,
            concat!(
                r#"{"version":1,"kernel":"sha256:bda53947e9ee31b2381cad6b07dc756f83c688f16dce16bd23ac1386099b36b3","#,
                r#""initrd":"sha256:09e6c018d2c8c4903308613dd1b72484d57eadf12ec50ddc8f52e5accce470f2","#,
                r#""kernelArgs":"console=ttyS0","memoryMib":256,"cpus":1,"#,
                r#""readOnlyDisks":[{"name":"base","file":"sha256:cae662172fd450bb0cd710a769079c05bfc5d8e35efa6576edc7d0377afdd4a2"}],"#,
                r#""writeDisks":[{"name":"data","file":"sha256:3a6eb0790f39ac87c94f3856b2dd2c5d110e6811602261a9a923d3bb23adc8b7"}]}"#,
            )
        );
        assert_eq!(
            id.to_string(),
            "sha256:0c5714b959f24aaff025c66bb74e847caeae3d92bee5ad04b9ad55e14fc827be"
        );
    }

    #[test]
    fn the_format_without_an_initrd_never_changes() {
        let fixture = Fixture::new("format-without-initrd");
        let mut spec = spec();
        spec.as_object_mut().unwrap().remove("initrd");
        spec["readOnlyDisks"] = json!([]);
        spec["writeDisks"] = json!([]);
        fixture.write_spec(&spec);

        let id = fixture.import().unwrap();

        let manifest = fs::read_to_string(fixture.image(&id).join("manifest.json")).unwrap();
        assert_eq!(
            manifest,
            concat!(
                r#"{"version":1,"kernel":"sha256:bda53947e9ee31b2381cad6b07dc756f83c688f16dce16bd23ac1386099b36b3","#,
                r#""initrd":null,"kernelArgs":"console=ttyS0","memoryMib":256,"cpus":1,"#,
                r#""readOnlyDisks":[],"writeDisks":[]}"#,
            )
        );
        assert_eq!(
            id.to_string(),
            "sha256:d302a2d3977470ce7fb940c04d8cc114112dba5cd99fec80b6926bfb84605a9e"
        );
    }

    #[test]
    fn the_stored_files_are_complete_and_read_only() {
        let fixture = Fixture::new("files");
        let image = fixture.image(&fixture.import().unwrap());

        for (stored, content) in [
            ("kernel", "vmlinux"),
            ("initrd", "initrd"),
            ("disks/base", "base"),
            ("disks/data", "data"),
        ] {
            let path = image.join(stored);
            assert_eq!(fs::read_to_string(&path).unwrap(), content);
            assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o444);
        }
        for directory in [image.clone(), image.join("disks")] {
            assert_eq!(fs::metadata(directory).unwrap().mode() & 0o7777, 0o700);
        }
    }

    #[test]
    fn a_second_import_keeps_the_stored_image() {
        let fixture = Fixture::new("twice");
        let id = fixture.import().unwrap();
        let inode = || fs::metadata(fixture.image(&id)).unwrap().ino();
        let first = inode();

        assert_eq!(fixture.import().unwrap(), id);

        assert_eq!(inode(), first);
        assert_eq!(fixture.stored(), [".admin.lock", ".name-app", id.hex()]);
    }

    #[test]
    fn the_names_of_the_source_files_do_not_change_the_id() {
        let fixture = Fixture::new("names");
        let id = fixture.import().unwrap();

        fs::rename(fixture.source.join("vmlinux"), fixture.source.join("other")).unwrap();
        let mut renamed = spec();
        renamed["kernel"] = json!("other");
        fixture.write_spec(&renamed);

        assert_eq!(fixture.import().unwrap(), id);
    }

    #[test]
    fn each_change_of_the_content_changes_the_id() {
        let fixture = Fixture::new("content");
        let id = fixture.import().unwrap();

        // The same bytes, split differently between two disks.
        fs::write(fixture.source.join("base"), "bas").unwrap();
        fs::write(fixture.source.join("data"), "edata").unwrap();
        assert_ne!(fixture.import().unwrap(), id);

        fs::write(fixture.source.join("base"), "base").unwrap();
        fs::write(fixture.source.join("data"), "data").unwrap();
        assert_eq!(fixture.import().unwrap(), id);

        let mut without_initrd = spec();
        without_initrd["initrd"] = Value::Null;
        fixture.write_spec(&without_initrd);
        assert_ne!(fixture.import().unwrap(), id);
    }

    #[test]
    fn only_regular_files_of_the_directory_are_accepted() {
        let fixture = Fixture::new("kinds");
        let secret = fixture.directory.join("secret");
        fs::write(&secret, "secret").unwrap();

        for name in ["base", SPEC_FILE] {
            let file = fixture.source.join(name);

            fs::remove_file(&file).unwrap();
            assert!(fixture.refusal().contains("No such file"), "{name}");

            symlink(&secret, &file).unwrap();
            assert!(fixture.refusal().contains("symbolic links"), "{name}");
            fs::remove_file(&file).unwrap();

            fs::create_dir(&file).unwrap();
            assert!(fixture.refusal().contains("not a regular file"), "{name}");
            fs::remove_dir(&file).unwrap();

            mknodat(CWD, &file, FileType::Fifo, Mode::RUSR, 0).unwrap();
            assert!(fixture.refusal().contains("not a regular file"), "{name}");
            fs::remove_file(&file).unwrap();

            let _socket = UnixListener::bind(&file).unwrap();
            assert!(fixture.refusal().contains("No such device"), "{name}");
            fs::remove_file(&file).unwrap();

            fs::write(&file, name).unwrap();
        }
    }

    #[test]
    fn a_long_spec_is_refused() {
        let fixture = Fixture::new("long");
        let mut long = spec();
        long["kernelArgs"] = json!("a".repeat(64 * 1024));
        fixture.write_spec(&long);

        assert_eq!(fixture.refusal(), "image.json: longer than 65536 bytes");
    }

    #[test]
    fn the_directory_can_be_a_symbolic_link() {
        let fixture = Fixture::new("result");
        let result = fixture.directory.join("result");
        symlink(&fixture.source, &result).unwrap();

        import(
            &fixture.store,
            &image_name("app"),
            &result,
            ProgressDisplay::Hidden,
        )
        .unwrap();
    }

    #[test]
    fn an_import_removes_what_a_killed_import_left() {
        let fixture = Fixture::new("leftovers");
        let leftover = fixture.directory.join("images/.new-1");
        fs::create_dir(&leftover).unwrap();
        fs::write(leftover.join("kernel"), "").unwrap();

        let id = fixture.import().unwrap();

        assert_eq!(fixture.stored(), [".admin.lock", ".name-app", id.hex()]);
    }
}
