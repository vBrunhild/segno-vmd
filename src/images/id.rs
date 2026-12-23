use std::fmt;

use serde::{Deserialize, Serialize};

const PREFIX: &str = "sha256:";

/// The digest of the manifest of an image.
#[derive(Clone, PartialEq, Eq, Debug, Deserialize, Serialize)]
pub struct ImageId(Digest);

impl ImageId {
    pub const fn new(manifest: Digest) -> Self {
        Self(manifest)
    }

    pub fn hex(&self) -> &str {
        &self.0.hex
    }
}

impl TryFrom<String> for ImageId {
    type Error = InvalidDigest;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Digest::try_from(text).map(Self)
    }
}

impl fmt::Display for ImageId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Digest {
    hex: String,
}

impl Digest {
    /// Only lowercase, so the same content never has two IDs.
    pub fn from_hex(hex: &str) -> Result<Self, InvalidDigest> {
        let is_valid = hex.len() == 64
            && hex
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));

        if is_valid {
            Ok(Self {
                hex: hex.to_owned(),
            })
        } else {
            Err(InvalidDigest)
        }
    }
}

impl TryFrom<String> for Digest {
    type Error = InvalidDigest;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let hex = text.strip_prefix(PREFIX).ok_or(InvalidDigest)?;

        Self::from_hex(hex)
    }
}

impl From<Digest> for String {
    fn from(digest: Digest) -> Self {
        digest.to_string()
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{PREFIX}{}", self.hex)
    }
}

#[derive(PartialEq, Eq, Debug)]
pub struct InvalidDigest;

impl fmt::Display for InvalidDigest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "not {PREFIX} and 64 lowercase hex digits")
    }
}

#[cfg(test)]
pub mod examples {
    use super::{Digest, ImageId};

    pub fn image_id(digit: char) -> ImageId {
        ImageId(Digest::from_hex(&digit.to_string().repeat(64)).unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_has_one_spelling() {
        let hex = "0123456789abcdef".repeat(4);
        let text = format!("sha256:{hex}");

        let id: ImageId = serde_json::from_value(text.clone().into()).unwrap();

        assert_eq!(id.hex(), hex);
        assert_eq!(id.to_string(), text);
        assert_eq!(serde_json::to_value(&id).unwrap(), text);
    }

    #[test]
    fn other_texts_are_refused() {
        let hex = "0123456789abcdef".repeat(4);
        for text in [
            String::new(),
            hex.clone(),
            format!("sha512:{hex}"),
            format!("sha256:{}", &hex[1..]),
            format!("sha256:{hex}0"),
            format!("sha256:{}", hex.to_uppercase()),
            format!("sha256:../{}", &hex[3..]),
            format!("sha256:{}\n", &hex[1..]),
        ] {
            assert_eq!(Digest::try_from(text.clone()), Err(InvalidDigest), "{text}");
        }
    }
}
