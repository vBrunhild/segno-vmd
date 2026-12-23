use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::images::spec::{
    CpuCount, Disk, DiskNameUsedTwice, Image, ImageDisks, ImageSpec, MemoryMib,
};
use crate::names::{DiskName, ImageName};
use crate::trusted_file::{FirecrackerBinary, RootOwnedFile, UntrustedFile, VmReadableFile};
use crate::users::{ClientUserId, RefusedUser};

#[derive(Debug)]
pub struct Config {
    pub client: ClientUserId,
    pub max_vms: NonZeroU16,
    pub jailer: RootOwnedFile,
    pub firecracker: FirecrackerBinary,
    pub images: BTreeMap<ImageName, Image>,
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
    initrd: Option<PathBuf>,
    kernel_args: String,
    read_only_disks: Vec<RawDisk>,
    write_disks: Vec<RawDisk>,
    memory_mib: MemoryMib,
    cpus: CpuCount,
}

impl RawImage {
    fn resolve(self, name: &ImageName) -> Result<Image, ConfigError> {
        let disks = ImageDisks::new(
            self.read_only_disks.into_iter().map(Disk::from).collect(),
            self.write_disks.into_iter().map(Disk::from).collect(),
        )
        .map_err(|error| ConfigError::Disks {
            image: name.clone(),
            error,
        })?;

        let spec = ImageSpec {
            kernel: self.kernel,
            initrd: self.initrd,
            kernel_args: self.kernel_args,
            memory: self.memory_mib,
            cpus: self.cpus,
            disks,
        };

        Ok(spec.try_map(|_part, path| VmReadableFile::resolve(&path))?)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawDisk {
    name: DiskName,
    path: PathBuf,
}

impl From<RawDisk> for Disk<PathBuf> {
    fn from(disk: RawDisk) -> Self {
        Self {
            name: disk.name,
            file: disk.path,
        }
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Read {
        path: PathBuf,
        error: io::Error,
    },
    Syntax(serde_json::Error),
    User {
        name: String,
        reason: RefusedUser,
    },
    Disks {
        image: ImageName,
        error: DiskNameUsedTwice,
    },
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
            Self::Disks { image, error } => write!(formatter, "image {image}: {error}"),
            Self::File(file) => file.fmt(formatter),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::names::examples::image_name;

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
                    "cpus": 1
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
    }

    #[test]
    fn unknown_fields_are_refused_in_each_struct() {
        for pointer in ["", "/images/agent", "/images/agent/readOnlyDisks/0"] {
            let reason = refusal(|value| value.pointer_mut(pointer).unwrap()["extra"] = json!(1));

            assert!(reason.contains("unknown field"), "{pointer}: {reason}");
        }
    }

    #[test]
    fn missing_fields_and_bad_names_are_refused() {
        assert!(
            refusal(|value| {
                value["images"]["agent"]
                    .as_object_mut()
                    .unwrap()
                    .remove("kernel");
            })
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
