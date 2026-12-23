use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use crate::names::DiskName;
use crate::trusted_file::VmReadableFile;

pub type Image = ImageSpec<VmReadableFile>;

#[derive(Debug)]
pub struct ImageSpec<File> {
    pub kernel: File,
    pub initrd: Option<File>,
    pub kernel_args: String,
    pub memory: MemoryMib,
    pub cpus: CpuCount,
    pub disks: ImageDisks<File>,
}

impl<File> ImageSpec<File> {
    pub fn try_map<Mapped, Error>(
        self,
        mut map: impl FnMut(File) -> Result<Mapped, Error>,
    ) -> Result<ImageSpec<Mapped>, Error> {
        Ok(ImageSpec {
            kernel: map(self.kernel)?,
            initrd: self.initrd.map(&mut map).transpose()?,
            kernel_args: self.kernel_args,
            memory: self.memory,
            cpus: self.cpus,
            disks: ImageDisks {
                read_only: try_map_disks(self.disks.read_only, &mut map)?,
                writable: try_map_disks(self.disks.writable, &mut map)?,
            },
        })
    }
}

fn try_map_disks<File, Mapped, Error>(
    disks: Vec<Disk<File>>,
    map: &mut impl FnMut(File) -> Result<Mapped, Error>,
) -> Result<Vec<Disk<Mapped>>, Error> {
    disks
        .into_iter()
        .map(|disk| {
            Ok(Disk {
                name: disk.name,
                file: map(disk.file)?,
            })
        })
        .collect()
}

/// No two disks of an image have the same name, because they share one directory in the jail.
#[derive(Debug)]
pub struct ImageDisks<File> {
    read_only: Vec<Disk<File>>,
    writable: Vec<Disk<File>>,
}

impl<File> ImageDisks<File> {
    pub fn new(
        read_only: Vec<Disk<File>>,
        writable: Vec<Disk<File>>,
    ) -> Result<Self, DiskNameUsedTwice> {
        let mut names = BTreeSet::new();

        for disk in read_only.iter().chain(&writable) {
            if !names.insert(&disk.name) {
                return Err(DiskNameUsedTwice(disk.name.clone()));
            }
        }

        Ok(Self {
            read_only,
            writable,
        })
    }

    pub fn read_only(&self) -> &[Disk<File>] {
        &self.read_only
    }

    /// Each VM gets its own copy of these.
    pub fn writable(&self) -> &[Disk<File>] {
        &self.writable
    }
}

#[derive(Debug)]
pub struct Disk<File> {
    pub name: DiskName,
    pub file: File,
}

#[derive(PartialEq, Eq, Debug)]
pub struct DiskNameUsedTwice(DiskName);

impl fmt::Display for DiskNameUsedTwice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "disk name used twice: {}", self.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct MemoryMib(NonZeroU32);

impl MemoryMib {
    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

/// Firecracker allows 1 to 32 CPUs.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(try_from = "u8")]
pub struct CpuCount(u8);

impl CpuCount {
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for CpuCount {
    type Error = InvalidCpuCount;

    fn try_from(count: u8) -> Result<Self, Self::Error> {
        if (1..=32).contains(&count) {
            Ok(Self(count))
        } else {
            Err(InvalidCpuCount)
        }
    }
}

#[derive(PartialEq, Eq, Debug)]
pub struct InvalidCpuCount;

impl fmt::Display for InvalidCpuCount {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("cpus is not in 1..=32")
    }
}

#[cfg(test)]
pub mod examples {
    use super::{CpuCount, MemoryMib, NonZeroU32};

    pub fn memory(mib: u32) -> MemoryMib {
        MemoryMib(NonZeroU32::new(mib).unwrap())
    }

    pub fn cpus(count: u8) -> CpuCount {
        CpuCount::try_from(count).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::examples::disk_name;

    #[test]
    fn a_disk_name_is_unique_in_an_image() {
        let disk = || Disk {
            name: disk_name("base"),
            file: (),
        };

        for (read_only, writable) in [
            (vec![disk()], vec![disk()]),
            (vec![disk(), disk()], vec![]),
            (vec![], vec![disk(), disk()]),
        ] {
            assert_eq!(
                ImageDisks::new(read_only, writable)
                    .unwrap_err()
                    .to_string(),
                "disk name used twice: base"
            );
        }
    }
}
