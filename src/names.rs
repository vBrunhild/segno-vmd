//! Names that are safe as a path component.

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Deserialize, Serialize)]
pub struct VmId(HyphenatedName);

impl fmt::Display for VmId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0.0)
    }
}

impl AsRef<Path> for VmId {
    fn as_ref(&self) -> &Path {
        Path::new(&self.0.0)
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Deserialize)]
pub struct ImageName(HyphenatedName);

impl fmt::Display for ImageName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0.0)
    }
}

/// `[A-Za-z0-9][A-Za-z0-9-]{0,63}`. The limit keeps the vsock paths short enough
/// for a Unix socket.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Deserialize, Serialize)]
#[serde(try_from = "String")]
struct HyphenatedName(String);

impl TryFrom<String> for HyphenatedName {
    type Error = InvalidName;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        let allowed = name.len() <= 64
            && name.starts_with(|first: char| first.is_ascii_alphanumeric())
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');

        if allowed {
            Ok(Self(name))
        } else {
            Err(InvalidName(name))
        }
    }
}

/// `[A-Za-z0-9_]{1,64}`, because Firecracker drive IDs allow no `-`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Deserialize)]
#[serde(try_from = "String")]
pub struct DiskName(String);

impl TryFrom<String> for DiskName {
    type Error = InvalidDiskName;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        let allowed = (1..=64).contains(&name.len())
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');

        if allowed {
            Ok(Self(name))
        } else {
            Err(InvalidDiskName(name))
        }
    }
}

impl fmt::Display for DiskName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl AsRef<Path> for DiskName {
    fn as_ref(&self) -> &Path {
        Path::new(&self.0)
    }
}

#[derive(PartialEq, Eq, Debug)]
pub struct InvalidName(String);

impl fmt::Display for InvalidName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "invalid name: {}", self.0)
    }
}

#[derive(PartialEq, Eq, Debug)]
pub struct InvalidDiskName(String);

impl fmt::Display for InvalidDiskName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "invalid disk name: {}", self.0)
    }
}

#[cfg(test)]
pub mod examples {
    use super::{DiskName, HyphenatedName, ImageName, VmId};

    pub fn vm_id(text: &str) -> VmId {
        VmId(HyphenatedName::try_from(text.to_owned()).unwrap())
    }

    pub fn image_name(text: &str) -> ImageName {
        ImageName(HyphenatedName::try_from(text.to_owned()).unwrap())
    }

    pub fn disk_name(text: &str) -> DiskName {
        DiskName::try_from(text.to_owned()).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_one_safe_path_component() {
        assert!(HyphenatedName::try_from("a".repeat(64)).is_ok());
        assert!(HyphenatedName::try_from("Run-7".to_owned()).is_ok());

        let long = "a".repeat(65);
        for text in ["", &long, "-a", "a/b", "a.b", "a_b", "..", "é"] {
            assert_eq!(
                HyphenatedName::try_from(text.to_owned()),
                Err(InvalidName(text.to_owned()))
            );
        }
    }

    #[test]
    fn each_kind_of_name_is_checked_when_it_is_parsed() {
        assert!(serde_json::from_str::<VmId>(r#""a/b""#).is_err());
        assert!(serde_json::from_str::<ImageName>(r#""a/b""#).is_err());
        assert!(serde_json::from_str::<DiskName>(r#""a/b""#).is_err());
    }

    #[test]
    fn disk_names_allow_underscore_and_no_hyphen() {
        assert!(DiskName::try_from("_data_1".to_owned()).is_ok());
        assert!(DiskName::try_from("a".repeat(64)).is_ok());

        let long = "a".repeat(65);
        for text in ["", &long, "a-b", "a/b", ".."] {
            assert_eq!(
                DiskName::try_from(text.to_owned()),
                Err(InvalidDiskName(text.to_owned()))
            );
        }
    }
}
