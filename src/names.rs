use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// It becomes a path component, so it has no `/` and no `.`.
/// The limit keeps the vsock paths short enough for a Unix socket.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Deserialize, Serialize)]
#[serde(try_from = "String")]
pub struct VmId(String);

impl TryFrom<String> for VmId {
    type Error = InvalidVmId;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        if is_short_hyphenated_word(&name) {
            Ok(Self(name))
        } else {
            Err(InvalidVmId(name))
        }
    }
}

fn is_short_hyphenated_word(text: &str) -> bool {
    text.len() <= 64
        && text.starts_with(|first: char| first.is_ascii_alphanumeric())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

impl fmt::Display for VmId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl AsRef<Path> for VmId {
    fn as_ref(&self) -> &Path {
        Path::new(&self.0)
    }
}

/// It becomes a part of a file name, so it has no `/`.
#[derive(Clone, PartialEq, Eq, Debug, Deserialize)]
#[serde(try_from = "String")]
pub struct ImageName(String);

impl TryFrom<String> for ImageName {
    type Error = InvalidImageName;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        if is_short_hyphenated_word(&name) {
            Ok(Self(name))
        } else {
            Err(InvalidImageName(name))
        }
    }
}

impl fmt::Display for ImageName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Firecracker drive IDs allow no `-`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Deserialize, Serialize)]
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
pub struct InvalidVmId(String);

impl fmt::Display for InvalidVmId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "invalid VM ID: {}", self.0)
    }
}

#[derive(PartialEq, Eq, Debug)]
pub struct InvalidImageName(String);

impl fmt::Display for InvalidImageName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "invalid image name: {}", self.0)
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
    use super::{DiskName, ImageName, VmId};

    pub fn vm_id(text: &str) -> VmId {
        VmId::try_from(text.to_owned()).unwrap()
    }

    pub fn image_name(text: &str) -> ImageName {
        ImageName::try_from(text.to_owned()).unwrap()
    }

    pub fn disk_name(text: &str) -> DiskName {
        DiskName::try_from(text.to_owned()).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vm_id_is_one_safe_path_component() {
        assert!(VmId::try_from("a".repeat(64)).is_ok());
        assert!(VmId::try_from("Run-7".to_owned()).is_ok());

        let long = "a".repeat(65);
        for text in ["", &long, "-a", "a/b", "a.b", "a_b", "..", "é"] {
            assert_eq!(
                VmId::try_from(text.to_owned()),
                Err(InvalidVmId(text.to_owned()))
            );
        }
    }

    #[test]
    fn an_image_name_is_a_safe_part_of_a_file_name() {
        assert!(ImageName::try_from("a".repeat(64)).is_ok());
        assert!(ImageName::try_from("web-app-2".to_owned()).is_ok());

        let long = "a".repeat(65);
        for text in ["", &long, "-a", "a/b", "a.b", "a_b", "..", "é"] {
            assert_eq!(
                ImageName::try_from(text.to_owned()),
                Err(InvalidImageName(text.to_owned()))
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
