mod id;
mod import;
mod progress;
pub mod spec;
mod store;

pub use self::id::{ImageId, InvalidDigest};
pub use self::import::{ImportError, import};
pub use self::progress::ProgressDisplay;
pub use self::store::{ImageStore, LeasedImage, OpenImageError, ResolveError};

#[cfg(test)]
pub mod examples {
    pub use super::id::examples::image_id;
    pub use super::store::examples::leased_image;
}
