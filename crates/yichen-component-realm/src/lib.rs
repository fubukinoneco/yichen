//! An isolated author display, independent of local or remote business authority.
//!
//! Asset validation here is not installation approval. The native caller must
//! obtain bytes and callbacks from its authenticated, version-pinned owner.

mod assets;
mod lifecycle;
mod project_page;
#[cfg(any(test, windows))]
mod policy_admission;

pub use assets::{RealmAsset, RealmAssets};
pub use lifecycle::{RealmDisplayLifecycle, RealmPreparationState, RealmRetirement};
pub use project_page::ProjectPageAssets;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{RealmCallbacks, ScopedMediaHandler, WindowsRealm};

pub const MAX_MESSAGE_BYTES: usize = 1_048_576;
pub const MAX_SCRIPT_BYTES: usize = 8 * 1_048_576;
pub const MAX_STYLE_BYTES: usize = 1_048_576;
pub const MAX_MEDIA_BYTES: usize = 8 * 1_048_576;
pub const MAX_MEDIA_ASSETS: usize = 64;
pub const MAX_ASSET_BYTES: usize = 32 * 1_048_576;
pub const PAGE_URL: &str = "http://component.localhost/view";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealmError {
    UnsupportedPlatform,
    InvalidAssets,
    InvalidLayout,
    InvalidBootstrap,
    InvalidMessage,
    WrongThread,
    StaleOwner,
    ProfileUnavailable,
    CreateFailed,
    GuardUnavailable,
    LoadFailed,
    LayoutFailed,
    ReplyFailed,
    Retired,
    NotReady,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RealmLayout {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub visible: bool,
}

impl RealmLayout {
    pub fn validate(self) -> Result<Self, RealmError> {
        if ![self.x, self.y, self.width, self.height]
            .into_iter()
            .all(f64::is_finite)
            || self.x < 0.0
            || self.y < 0.0
            || self.x > 16_384.0
            || self.y > 16_384.0
            || !(1.0..=16_384.0).contains(&self.width)
            || !(1.0..=16_384.0).contains(&self.height)
        {
            return Err(RealmError::InvalidLayout);
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_rejects_nonfinite_and_unbounded_native_dimensions() {
        let layout = RealmLayout {
            x: 0.0,
            y: 0.0,
            width: 640.0,
            height: 480.0,
            visible: true,
        };
        assert_eq!(layout.validate(), Ok(layout));
        for invalid in [
            RealmLayout { x: -1.0, ..layout },
            RealmLayout {
                y: f64::NAN,
                ..layout
            },
            RealmLayout {
                width: 0.0,
                ..layout
            },
            RealmLayout {
                height: 16_385.0,
                ..layout
            },
        ] {
            assert_eq!(invalid.validate(), Err(RealmError::InvalidLayout));
        }
    }
}
