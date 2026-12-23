use std::fmt;

use crate::host::PathError;
use crate::images::{ImageId, ImageStore};
use crate::vm::disks::{self, DiskStore, ImageRecordError};

pub fn remove(images: &ImageStore, disks: &DiskStore, id: &ImageId) -> Result<(), RemoveError> {
    let change = images.lock_for_change()?;
    let starts_excluded = change
        .try_exclude_starts()?
        .ok_or(RemoveError::VmStarting)?;

    if !starts_excluded.is_stored(id)? {
        return Err(RemoveError::NotStored);
    }

    require_no_vm(disks, id)?;
    starts_excluded.remove(id)?;

    Ok(())
}

fn require_no_vm(disks: &DiskStore, id: &ImageId) -> Result<(), RemoveError> {
    let mut users = Vec::new();
    let mut unreadable = Vec::new();

    for record in disks::image_records(disks)? {
        match record.image {
            Ok(image) if image == *id => users.push(record.vm),
            Ok(_) => {}
            Err(error) => unreadable.push(error),
        }
    }

    if !users.is_empty() {
        users.sort();
        return Err(RemoveError::InUse { vms: users });
    }

    // One of these VMs can need the image.
    if !unreadable.is_empty() {
        return Err(RemoveError::UnreadableRecords(unreadable));
    }

    Ok(())
}

#[derive(Debug)]
pub enum RemoveError {
    VmStarting,
    NotStored,
    InUse { vms: Vec<String> },
    UnreadableRecords(Vec<ImageRecordError>),
    Path(PathError),
}

impl From<PathError> for RemoveError {
    fn from(error: PathError) -> Self {
        Self::Path(error)
    }
}

impl fmt::Display for RemoveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VmStarting => formatter.write_str("a VM is starting, try again"),
            Self::NotStored => formatter.write_str("the image is not in the store"),
            Self::InUse { vms } => {
                write!(
                    formatter,
                    "disks of these VMs need the image: {}",
                    vms.join(", ")
                )
            }
            Self::UnreadableRecords(errors) => {
                formatter.write_str("the image of these VMs is not known:")?;
                for error in errors {
                    write!(formatter, "\n  {error}")?;
                }
                Ok(())
            }
            Self::Path(error) => error.fmt(formatter),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    use super::*;
    use crate::images::examples::{image_id, leased_image};

    struct Fixture {
        directory: PathBuf,
    }

    impl Fixture {
        fn new(label: &str) -> Self {
            let directory = std::env::temp_dir()
                .join(format!("segno-vmd-remove-{label}-{}", std::process::id()));
            fs::create_dir_all(directory.join("vms")).unwrap();

            let fixture = Self { directory };
            fs::create_dir_all(fixture.image().join("disks")).unwrap();
            fixture
        }

        fn images(&self) -> PathBuf {
            self.directory.join("images")
        }

        fn image(&self) -> PathBuf {
            self.images().join(image_id('a').hex())
        }

        fn add_vm(&self, vm: &str, record: &str) {
            let directory = self.directory.join("vms").join(vm);
            fs::create_dir(&directory).unwrap();
            fs::write(directory.join("image-id"), record).unwrap();
        }

        fn remove(&self, id: char) -> Result<(), RemoveError> {
            remove(
                &ImageStore::new(self.images()),
                &DiskStore::new(self.directory.join("vms")),
                &image_id(id),
            )
        }

        fn refusal(&self) -> String {
            let refusal = self.remove('a').unwrap_err().to_string();

            assert!(self.image().exists());
            refusal
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.directory).unwrap();
        }
    }

    #[test]
    fn an_image_without_vms_is_removed() {
        let fixture = Fixture::new("free");
        fixture.add_vm("other", &image_id('b').to_string());
        // An unfinished copy has no VM.
        fs::create_dir(fixture.directory.join("vms/.new-x")).unwrap();

        fixture.remove('a').unwrap();

        assert!(!fixture.image().exists());
        assert!(!fixture.images().join(".trash").exists());
        assert!(matches!(fixture.remove('a'), Err(RemoveError::NotStored)));
    }

    #[test]
    fn an_image_with_vms_stays() {
        let fixture = Fixture::new("used");
        for vm in ["two", "one"] {
            fixture.add_vm(vm, &image_id('a').to_string());
        }

        assert_eq!(
            fixture.refusal(),
            "disks of these VMs need the image: one, two"
        );
    }

    #[test]
    fn a_vm_without_a_valid_record_blocks_the_removal() {
        let fixture = Fixture::new("unknown");
        fixture.add_vm("damaged", "sha256:a");
        fs::create_dir(fixture.directory.join("vms/missing")).unwrap();

        let refusal = fixture.refusal();

        assert!(refusal.contains("vms/damaged/image-id: "), "{refusal}");
        assert!(refusal.contains("vms/missing/image-id: "), "{refusal}");
    }

    #[test]
    fn a_vm_that_is_deleted_during_the_scan_does_not_count() {
        let fixture = Fixture::new("deleted");
        // Like a deleted directory, it has a name and no content.
        symlink("nowhere", fixture.directory.join("vms/deleted")).unwrap();

        fixture.remove('a').unwrap();
    }

    #[test]
    fn each_starting_vm_blocks_the_removal() {
        let fixture = Fixture::new("starting");
        let lease = || leased_image(&fixture.images(), image_id('b'), vec![]);
        let (first, second) = (lease(), lease());

        drop(first);
        assert_eq!(fixture.refusal(), "a VM is starting, try again");

        drop(second);
        fixture.remove('a').unwrap();
    }
}
