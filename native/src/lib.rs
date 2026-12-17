//! Native NetEase Cloud Music playback and platform integrations for the TSX app.

pub mod audio;
mod display;
pub mod exports;
pub mod media;
pub mod music;
pub mod room;
pub mod theme;
pub mod version;

#[cfg(target_os = "android")]
mod android;
mod android_update;

use nsh_core::prelude::*;

pub use audio::AudioMeter;
pub use display::LyricsDisplay;
pub use exports::MusicEngine;
pub use media::MediaControls;
pub use room::MusicRoom;
pub use theme::SystemTheme;
pub use version::Version;

/// The most the decoded images (covers, avatars) keep in memory. NSH decodes
/// each at the size it is shown and keeps the downloads on disk, but holds
/// the images that left the screen until its budget (a sixteenth of the
/// machine's memory, up to 256 MiB) fills. A small one keeps little more
/// than what is shown: an image shown again is decoded again from the disk
/// cache.
const IMAGE_MEMORY: usize = 24 << 20;
/// Keep a small working set of compressed artwork. The disk cache still
/// serves covers when they're needed again at another size.
const ENCODED_IMAGE_MEMORY: usize = 8 << 20;

/// The crate's UI set: what `App.tsx` imports from `nsh-music/native`.
#[native_module("nsh-music/native")]
fn native(registry: &mut Registry) {
    nsh_core::image::budget().set_limit(IMAGE_MEMORY.min(nsh_core::image::default_budget()));
    nsh_core::image::loader::loader().set_encoded_limit(ENCODED_IMAGE_MEMORY);
    registry
        .class::<MusicEngine>()
        .class::<MusicRoom>()
        .class::<MediaControls>()
        .class::<SystemTheme>()
        .class::<AudioMeter>()
        .class::<LyricsDisplay>()
        .module::<android_update::AndroidUpdate>()
        .module::<Version>();
}
