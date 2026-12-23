use std::fmt;
use std::fs;
use std::io;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::images::spec::{CpuCount, ImageLimits, MemoryMib};
use crate::trusted_file::{FirecrackerBinary, RootOwnedFile, UntrustedFile};
use crate::users::{ClientUserId, RefusedUser};

#[derive(Debug)]
pub struct Config {
    pub client: ClientUserId,
    pub max_vms: NonZeroU16,
    pub image_limits: ImageLimits,
    pub jailer: RootOwnedFile,
    pub firecracker: FirecrackerBinary,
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
    max_memory_mib: MemoryMib,
    max_cpus: CpuCount,
    jailer: PathBuf,
    firecracker: PathBuf,
}

impl RawConfig {
    fn resolve(self, client: ClientUserId) -> Result<Config, ConfigError> {
        let jailer = RootOwnedFile::resolve(&self.jailer)?;
        let firecracker = FirecrackerBinary::resolve(&self.firecracker)?;

        Ok(Config {
            client,
            max_vms: self.max_vms,
            image_limits: ImageLimits {
                memory: self.max_memory_mib,
                cpus: self.max_cpus,
            },
            jailer,
            firecracker,
        })
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Read { path: PathBuf, error: io::Error },
    Syntax(serde_json::Error),
    User { name: String, reason: RefusedUser },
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
            Self::File(file) => file.fmt(formatter),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn sample() -> Value {
        json!({
            "user": "segno",
            "maxVms": 2,
            "maxMemoryMib": 256,
            "maxCpus": 1,
            "jailer": "/a/jailer",
            "firecracker": "/a/firecracker"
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

        assert_eq!(config.max_vms.get(), 2);
        assert_eq!(config.max_memory_mib.get(), 256);
        assert_eq!(config.max_cpus.get(), 1);
    }

    #[test]
    fn unknown_and_missing_fields_are_refused() {
        assert!(refusal(|value| value["extra"] = json!(1)).contains("unknown field"));

        for field in [
            "user",
            "maxVms",
            "maxMemoryMib",
            "maxCpus",
            "jailer",
            "firecracker",
        ] {
            let reason = refusal(|value| {
                value.as_object_mut().unwrap().remove(field);
            });

            assert!(reason.contains("missing field"), "{field}: {reason}");
        }
    }

    #[test]
    fn numbers_outside_their_range_are_refused() {
        for cpus in [0, 33] {
            assert!(
                refusal(|value| value["maxCpus"] = json!(cpus)).contains("cpus is not in 1..=32")
            );
        }

        assert!(refusal(|value| value["maxMemoryMib"] = json!(0)).contains("nonzero"));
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
