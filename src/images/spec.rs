use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU32;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::names::DiskName;
use crate::trusted_file::VmReadableFile;

use super::id::Digest;

pub type SourceImage = ImageSpec<SourceFileName>;
pub type Manifest = ImageSpec<Digest>;
pub type Image = ImageSpec<VmReadableFile>;

/// `File` is a source name, a digest or a file on the host.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    try_from = "RawImageSpec<File>",
    into = "RawImageSpec<File>",
    bound(
        deserialize = "File: Deserialize<'de>",
        serialize = "File: Clone + Serialize"
    )
)]
pub struct ImageSpec<File> {
    pub kernel: File,
    pub initrd: Option<File>,
    pub kernel_args: String,
    pub memory: MemoryMib,
    pub cpus: CpuCount,
    pub disks: ImageDisks<File>,
}

#[derive(Clone, Copy, Debug)]
pub enum ImagePart<'a> {
    Kernel,
    Initrd,
    Disk(&'a DiskName),
}

impl fmt::Display for ImagePart<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kernel => formatter.write_str("kernel"),
            Self::Initrd => formatter.write_str("initrd"),
            Self::Disk(name) => write!(formatter, "disk {name}"),
        }
    }
}

impl<File> ImageSpec<File> {
    pub fn file_count(&self) -> usize {
        let kernel = 1;
        let initrd = usize::from(self.initrd.is_some());

        kernel + initrd + self.disks.read_only.len() + self.disks.writable.len()
    }

    pub fn try_map<Mapped, Error>(
        self,
        mut map: impl FnMut(ImagePart<'_>, File) -> Result<Mapped, Error>,
    ) -> Result<ImageSpec<Mapped>, Error> {
        Ok(ImageSpec {
            kernel: map(ImagePart::Kernel, self.kernel)?,
            initrd: self
                .initrd
                .map(|file| map(ImagePart::Initrd, file))
                .transpose()?,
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
    map: &mut impl FnMut(ImagePart<'_>, File) -> Result<Mapped, Error>,
) -> Result<Vec<Disk<Mapped>>, Error> {
    disks
        .into_iter()
        .map(|disk| {
            Ok(Disk {
                file: map(ImagePart::Disk(&disk.name), disk.file)?,
                name: disk.name,
            })
        })
        .collect()
}

/// The JSON form of `image.json` and of the manifest.
/// The order of the fields is part of the image ID.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawImageSpec<File> {
    version: FormatVersion,
    kernel: File,
    initrd: Option<File>,
    kernel_args: String,
    memory_mib: MemoryMib,
    cpus: CpuCount,
    read_only_disks: Vec<Disk<File>>,
    write_disks: Vec<Disk<File>>,
}

impl<File> TryFrom<RawImageSpec<File>> for ImageSpec<File> {
    type Error = DiskNameUsedTwice;

    fn try_from(raw: RawImageSpec<File>) -> Result<Self, Self::Error> {
        Ok(Self {
            kernel: raw.kernel,
            initrd: raw.initrd,
            kernel_args: raw.kernel_args,
            memory: raw.memory_mib,
            cpus: raw.cpus,
            disks: ImageDisks::new(raw.read_only_disks, raw.write_disks)?,
        })
    }
}

impl<File> From<ImageSpec<File>> for RawImageSpec<File> {
    fn from(spec: ImageSpec<File>) -> Self {
        Self {
            version: FormatVersion,
            kernel: spec.kernel,
            initrd: spec.initrd,
            kernel_args: spec.kernel_args,
            memory_mib: spec.memory,
            cpus: spec.cpus,
            read_only_disks: spec.disks.read_only,
            write_disks: spec.disks.writable,
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(try_from = "u8", into = "u8")]
struct FormatVersion;

impl TryFrom<u8> for FormatVersion {
    type Error = UnknownVersion;

    fn try_from(version: u8) -> Result<Self, Self::Error> {
        match version {
            1 => Ok(Self),
            other => Err(UnknownVersion(other)),
        }
    }
}

impl From<FormatVersion> for u8 {
    fn from(_: FormatVersion) -> Self {
        1
    }
}

struct UnknownVersion(u8);

impl fmt::Display for UnknownVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "unknown version: {}", self.0)
    }
}

/// One path component, so it cannot name a file outside the image directory.
#[derive(Clone, PartialEq, Eq, Debug, Deserialize)]
#[serde(try_from = "String")]
pub struct SourceFileName(String);

impl TryFrom<String> for SourceFileName {
    type Error = InvalidSourceFileName;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        if ["", ".", ".."].contains(&name.as_str()) || name.contains(['/', '\0']) {
            Err(InvalidSourceFileName(name))
        } else {
            Ok(Self(name))
        }
    }
}

impl AsRef<Path> for SourceFileName {
    fn as_ref(&self) -> &Path {
        Path::new(&self.0)
    }
}

#[derive(PartialEq, Eq, Debug)]
pub struct InvalidSourceFileName(String);

impl fmt::Display for InvalidSourceFileName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "not the name of a file in the image directory: {:?}",
            self.0
        )
    }
}

/// No two disks of an image have the same name, because they share one directory in the jail.
#[derive(Clone, Debug)]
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

    pub fn writable(&self) -> &[Disk<File>] {
        &self.writable
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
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

#[derive(Debug)]
pub struct ImageLimits {
    pub memory: MemoryMib,
    pub cpus: CpuCount,
}

impl ImageLimits {
    pub const fn allow<File>(&self, image: &ImageSpec<File>) -> bool {
        image.memory.get() <= self.memory.get() && image.cpus.get() <= self.cpus.get()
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
    use serde_json::{Value, json};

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

    fn spec() -> Value {
        json!({
            "version": 1,
            "kernel": "vmlinux",
            "kernelArgs": "console=ttyS0",
            "memoryMib": 256,
            "cpus": 1,
            "readOnlyDisks": [{"name": "base", "file": "base.ext4"}],
            "writeDisks": [{"name": "data", "file": "data.ext4"}]
        })
    }

    fn refusal(change: impl FnOnce(&mut Value)) -> String {
        let mut value = spec();
        change(&mut value);

        serde_json::from_value::<SourceImage>(value)
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn an_image_without_an_initrd_parses() {
        let image: SourceImage = serde_json::from_value(spec()).unwrap();

        assert_eq!(image.initrd, None);
        assert_eq!(image.memory.get(), 256);
        assert_eq!(image.disks.writable()[0].name, disk_name("data"));
    }

    #[test]
    fn a_wrong_spec_is_refused() {
        assert!(refusal(|spec| spec["snapshot"] = Value::Null).contains("unknown field"));
        assert!(
            refusal(|spec| spec["writeDisks"][0]["path"] = json!("x")).contains("unknown field")
        );
        assert!(refusal(|spec| spec["version"] = json!(2)).contains("unknown version: 2"));
        assert!(refusal(|spec| spec["kernel"] = Value::Null).contains("null"));
        assert!(refusal(|spec| spec["cpus"] = json!(33)).contains("cpus is not in 1..=32"));
        assert!(refusal(|spec| spec["memoryMib"] = json!(0)).contains("nonzero"));
        assert!(
            refusal(|spec| spec["writeDisks"][0]["name"] = json!("a-b"))
                .contains("invalid disk name: a-b")
        );
        assert!(
            refusal(|spec| spec["writeDisks"][0]["name"] = json!("base"))
                .contains("disk name used twice: base")
        );
        assert!(refusal(|spec| spec["kernel"] = json!("../vmlinux")).contains("image directory"));
    }

    #[test]
    fn a_source_name_is_one_path_component() {
        for name in ["", ".", "..", "/etc/shadow", "a/b", "../a", "a/", "a\0b"] {
            assert!(SourceFileName::try_from(name.to_owned()).is_err(), "{name}");
        }
        for name in ["vmlinux", "a b", "-a", "...", "é"] {
            assert!(SourceFileName::try_from(name.to_owned()).is_ok(), "{name}");
        }
    }
}
