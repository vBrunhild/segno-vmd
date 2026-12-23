//! The configuration file of the `NixOS` module.

pub mod trusted_file;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::names::{DiskName, ImageName};
use crate::users::{ClientUserId, RefusedUser};

use self::trusted_file::{FirecrackerBinary, RootOwnedFile, UntrustedFile, VmReadableFile};

#[derive(Debug)]
pub struct Config {
    pub client: ClientUserId,
    pub max_vms: NonZeroU16,
    pub jailer: RootOwnedFile,
    pub firecracker: FirecrackerBinary,
    pub images: BTreeMap<ImageName, Image>,
}

#[derive(Debug)]
pub struct Image {
    pub kernel: VmReadableFile,
    pub initrd: VmReadableFile,
    pub kernel_args: String,
    pub disks: ImageDisks,
    pub memory: MemoryMib,
    pub cpus: CpuCount,
    pub snapshot: Option<Snapshot>,
}

/// No two disks of an image have the same name, because they share one directory in the jail.
#[derive(Debug)]
pub struct ImageDisks {
    read_only: Vec<ReadOnlyDisk>,
    writable: Vec<WriteDisk>,
}

impl ImageDisks {
    pub fn read_only(&self) -> &[ReadOnlyDisk] {
        &self.read_only
    }

    pub fn writable(&self) -> &[WriteDisk] {
        &self.writable
    }
}

#[derive(Debug)]
pub struct ReadOnlyDisk {
    pub name: DiskName,
    pub file: VmReadableFile,
}

/// Root copies the template for each VM, so VM users do not need to read it.
#[derive(Debug)]
pub struct WriteDisk {
    pub name: DiskName,
    pub template: RootOwnedFile,
}

#[derive(Debug)]
pub struct Snapshot {
    pub state: VmReadableFile,
    pub memory: VmReadableFile,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Serialize)]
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

pub fn load(file: &Path, passwd: &Path) -> Result<Config, ConfigError> {
    let json = fs::read(file).map_err(|error| ConfigError::read(file, error))?;
    let raw: RawConfig = serde_json::from_slice(&json).map_err(ConfigError::Syntax)?;

    let users = fs::read_to_string(passwd).map_err(|error| ConfigError::read(passwd, error))?;
    let client = ClientUserId::find(&users, &raw.user).map_err(|reason| ConfigError::User {
        name: raw.user.clone(),
        reason,
    })?;

    raw.resolve(client)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawConfig {
    user: String,
    max_vms: NonZeroU16,
    jailer: PathBuf,
    firecracker: PathBuf,
    images: BTreeMap<ImageName, RawImage>,
}

impl RawConfig {
    fn resolve(self, client: ClientUserId) -> Result<Config, ConfigError> {
        let jailer = RootOwnedFile::resolve(&self.jailer)?;
        let firecracker = FirecrackerBinary::resolve(&self.firecracker)?;

        let images = self
            .images
            .into_iter()
            .map(|(name, image)| {
                let image = image.resolve(&name)?;
                Ok((name, image))
            })
            .collect::<Result<_, ConfigError>>()?;

        Ok(Config {
            client,
            max_vms: self.max_vms,
            jailer,
            firecracker,
            images,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawImage {
    kernel: PathBuf,
    initrd: PathBuf,
    kernel_args: String,
    read_only_disks: Vec<RawDisk>,
    write_disks: Vec<RawDisk>,
    memory_mib: MemoryMib,
    cpus: CpuCount,
    snapshot: Option<RawSnapshot>,
}

impl RawImage {
    fn resolve(self, name: &ImageName) -> Result<Image, ConfigError> {
        let disks = resolve_disks(name, self.read_only_disks, self.write_disks)?;
        let snapshot = self.snapshot.map(RawSnapshot::resolve).transpose()?;

        Ok(Image {
            kernel: VmReadableFile::resolve(&self.kernel)?,
            initrd: VmReadableFile::resolve(&self.initrd)?,
            kernel_args: self.kernel_args,
            disks,
            memory: self.memory_mib,
            cpus: self.cpus,
            snapshot,
        })
    }
}

fn resolve_disks(
    image: &ImageName,
    read_only: Vec<RawDisk>,
    writable: Vec<RawDisk>,
) -> Result<ImageDisks, ConfigError> {
    let mut names = BTreeSet::new();

    for disk in read_only.iter().chain(&writable) {
        if !names.insert(&disk.name) {
            return Err(ConfigError::DiskNameUsedTwice {
                image: image.clone(),
                disk: disk.name.clone(),
            });
        }
    }

    Ok(ImageDisks {
        read_only: read_only
            .into_iter()
            .map(RawDisk::resolve_read_only)
            .collect::<Result<_, _>>()?,
        writable: writable
            .into_iter()
            .map(RawDisk::resolve_writable)
            .collect::<Result<_, _>>()?,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawDisk {
    name: DiskName,
    path: PathBuf,
}

impl RawDisk {
    fn resolve_read_only(self) -> Result<ReadOnlyDisk, UntrustedFile> {
        Ok(ReadOnlyDisk {
            name: self.name,
            file: VmReadableFile::resolve(&self.path)?,
        })
    }

    fn resolve_writable(self) -> Result<WriteDisk, UntrustedFile> {
        Ok(WriteDisk {
            name: self.name,
            template: RootOwnedFile::resolve(&self.path)?,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawSnapshot {
    state: PathBuf,
    memory: PathBuf,
}

impl RawSnapshot {
    fn resolve(self) -> Result<Snapshot, UntrustedFile> {
        Ok(Snapshot {
            state: VmReadableFile::resolve(&self.state)?,
            memory: VmReadableFile::resolve(&self.memory)?,
        })
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Read { path: PathBuf, error: io::Error },
    Syntax(serde_json::Error),
    User { name: String, reason: RefusedUser },
    DiskNameUsedTwice { image: ImageName, disk: DiskName },
    File(UntrustedFile),
}

impl ConfigError {
    fn read(path: &Path, error: io::Error) -> Self {
        Self::Read {
            path: path.to_path_buf(),
            error,
        }
    }
}

impl From<UntrustedFile> for ConfigError {
    fn from(file: UntrustedFile) -> Self {
        Self::File(file)
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, error } => write!(formatter, "{}: {error}", path.display()),
            Self::Syntax(error) => error.fmt(formatter),
            Self::User { name, reason } => write!(formatter, "{reason}: {name}"),
            Self::DiskNameUsedTwice { image, disk } => {
                write!(formatter, "image {image}: disk name used twice: {disk}")
            }
            Self::File(file) => file.fmt(formatter),
        }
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
    use crate::names::examples::{disk_name, image_name};

    fn sample() -> Value {
        json!({
            "user": "segno",
            "maxVms": 2,
            "jailer": "/a/jailer",
            "firecracker": "/a/firecracker",
            "images": {
                "agent": {
                    "kernel": "/a/kernel",
                    "initrd": "/a/initrd",
                    "kernelArgs": "console=ttyS0",
                    "readOnlyDisks": [{"name": "base", "path": "/a/base"}],
                    "writeDisks": [{"name": "data", "path": "/a/data"}],
                    "memoryMib": 256,
                    "cpus": 1,
                    "snapshot": {"state": "/a/state", "memory": "/a/memory"}
                }
            }
        })
    }

    fn parse_changed(change: impl FnOnce(&mut Value)) -> Result<RawConfig, serde_json::Error> {
        let mut value = sample();
        change(&mut value);

        serde_json::from_str(&value.to_string())
    }

    fn refusal(change: impl FnOnce(&mut Value)) -> String {
        parse_changed(change).err().unwrap().to_string()
    }

    #[test]
    fn a_full_sample_parses() {
        let config = parse_changed(|_| {}).unwrap();
        let image = &config.images[&image_name("agent")];

        assert_eq!(config.max_vms.get(), 2);
        assert_eq!(image.memory_mib.get(), 256);
        assert_eq!(image.write_disks[0].path, Path::new("/a/data"));
        assert!(image.snapshot.is_some());
        assert!(parse_changed(|value| value["images"]["agent"]["snapshot"] = Value::Null).is_ok());
    }

    #[test]
    fn unknown_fields_are_refused_in_each_struct() {
        for pointer in [
            "",
            "/images/agent",
            "/images/agent/readOnlyDisks/0",
            "/images/agent/snapshot",
        ] {
            let reason = refusal(|value| value.pointer_mut(pointer).unwrap()["extra"] = json!(1));

            assert!(reason.contains("unknown field"), "{pointer}: {reason}");
        }
    }

    #[test]
    fn missing_fields_and_bad_names_are_refused() {
        assert!(
            refusal(|value| value["images"]["agent"]["snapshot"] = json!({"state": "/a/state"}))
                .contains("missing field")
        );
        assert!(
            refusal(|value| value["images"]["agent"]["writeDisks"][0]["name"] = json!("a-b"))
                .contains("invalid disk name: a-b")
        );
        assert!(
            refusal(|value| value["images"]["a_b"] = value["images"]["agent"].clone())
                .contains("invalid name: a_b")
        );
    }

    #[test]
    fn numbers_outside_their_range_are_refused() {
        for cpus in [0, 33] {
            assert!(
                refusal(|value| value["images"]["agent"]["cpus"] = json!(cpus))
                    .contains("cpus is not in 1..=32")
            );
        }

        assert!(
            refusal(|value| value["images"]["agent"]["memoryMib"] = json!(0)).contains("nonzero")
        );
        assert!(refusal(|value| value["maxVms"] = json!(0)).contains("nonzero"));
        assert!(refusal(|value| value["maxVms"] = json!(65536)).contains("65536"));
    }

    #[test]
    fn a_disk_name_is_unique_in_an_image() {
        let disk = || RawDisk {
            name: disk_name("base"),
            path: "/a/base".into(),
        };

        let error = resolve_disks(&image_name("agent"), vec![disk()], vec![disk()]).unwrap_err();

        assert_eq!(error.to_string(), "image agent: disk name used twice: base");
    }

    #[test]
    fn a_refused_user_stops_the_load() {
        let directory =
            std::env::temp_dir().join(format!("segno-vmd-config-{}", std::process::id()));
        let file = directory.join("config.json");
        let passwd = directory.join("passwd");
        fs::create_dir_all(&directory).unwrap();
        fs::write(&file, sample().to_string()).unwrap();

        let refusal_with = |line: &str| {
            fs::write(&passwd, line).unwrap();
            load(&file, &passwd).unwrap_err().to_string()
        };

        assert_eq!(refusal_with("other:x:1000:"), "unknown user: segno");
        assert_eq!(
            refusal_with("segno:x:0:"),
            "the user must not be root: segno"
        );
        assert_eq!(
            refusal_with("segno:x:1879048192:"),
            "the user ID is in the range of the VMs: segno"
        );
        assert!(refusal_with("segno:x:1000:").starts_with("/a/jailer: "));

        fs::remove_dir_all(&directory).unwrap();
    }
}
