//! Versioned messages for LAN peers. A selection is also the identity of its audio relay.

use std::sync::Arc;

use nsh_core::prelude::{JsObject, PropEnum};
use serde::{Deserialize, Serialize};

use crate::music::{AudioQuality, Track};

pub(crate) const VERSION: u8 = 2;
pub(crate) const MAX_FRAME_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_PLAYLIST_TRACKS: usize = 32_000;
pub(crate) const MAX_DEVICES: usize = 32;

/// Which part of a stereo recording to play on one device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, PropEnum)]
#[serde(rename_all = "camelCase")]
#[repr(u8)]
pub enum RoomChannel {
    /// Preserve the recording's original channels.
    #[default]
    Stereo,
    /// Play the left channel through both speakers.
    Left,
    /// Play the right channel through both speakers.
    Right,
}

#[derive(Debug, Clone, PartialEq, JsObject)]
#[non_exhaustive]
pub struct RoomDevice {
    /// Stable ID of the device.
    pub device_id: String,
    /// Display name advertised by the device.
    pub device_name: String,
    /// Whether this device renders room audio.
    pub output_enabled: bool,
    /// Room playback volume, from 0 to 1.
    pub volume: f64,
    /// Channel assignment for this device in the current room.
    pub channel: RoomChannel,
}

impl Default for RoomDevice {
    fn default() -> Self {
        Self {
            device_id: String::new(),
            device_name: String::new(),
            output_enabled: true,
            volume: 1.0,
            channel: RoomChannel::Stereo,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct DeviceKey {
    pub id: String,
    pub incarnation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Stamp {
    pub time: u64,
    pub logical: u64,
    pub author: DeviceKey,
}

impl Stamp {
    pub fn relay_key(&self) -> String {
        format!("{}-{}-{}", self.author.incarnation, self.time, self.logical)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Value<T> {
    pub stamp: Stamp,
    pub value: T,
}

impl<T> Value<T> {
    pub fn merge(&mut self, incoming: Self) {
        if incoming.stamp > self.stamp {
            *self = incoming;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Settings {
    pub device: DeviceKey,
    pub output: Option<Value<bool>>,
    pub volume: Option<Value<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<Value<RoomChannel>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Media {
    pub track: Track,
    pub quality: AudioQuality,
    pub context: String,
    pub playlist: Vec<(u64, bool)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Playback {
    pub id: Stamp,
    pub media: Option<Arc<Media>>,
    // Pause/resume and seek update distinct parts of the same selection.
    pub playing: Value<bool>,
    pub seek: Value<u64>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub(crate) struct Replica {
    pub playback: Option<Playback>,
    // A newer clear wins over delayed copies of the last selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared: Option<Stamp>,
    pub settings: Vec<Settings>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct Anchor {
    pub source_time_us: u64,
    pub position_us: u64,
    pub playing: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct SourceAnchor {
    pub selection: Stamp,
    pub seek: Stamp,
    pub playing: Stamp,
    pub anchor: Anchor,
    // Legacy v2 receivers see a paused anchor while new receivers arm their output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_at_us: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Hello {
    pub version: u8,
    pub device: DeviceKey,
    pub name: String,
    pub port: u16,
    pub audio_token: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub(crate) enum Message {
    Hello(Hello),
    Name {
        name: String,
    },
    Snapshot(Replica),
    Anchor(SourceAnchor),
    Ping {
        sent_us: u64,
    },
    Pong {
        sent_us: u64,
        received_us: u64,
        returned_us: u64,
    },
}

pub(crate) fn track_id(uri: &str) -> Option<&str> {
    let id = uri.strip_prefix("netease:track:").unwrap_or(uri);
    id.parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == id)
        .map(|_| id)
}
