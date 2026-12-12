//! Automatically discovered LAN playback groups.

mod client;
mod discovery;
mod exports;
mod group;
mod protocol;
mod server;
pub(crate) mod sync;

pub use exports::{MusicRoom, RoomState, SyncMetrics};
pub use protocol::{RoomChannel, RoomDevice};

pub(crate) use client::RoomAudioRequest;
pub(crate) use group::{DeviceChange, Group, Output};
pub(crate) use protocol::{Anchor, MAX_PLAYLIST_TRACKS, Media, Playback, Stamp, track_id};

use std::sync::Arc;
use tokio::sync::oneshot;

pub(crate) enum PlayerRequest {
    Enable {
        group: Arc<Group>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Disable {
        group: Arc<Group>,
    },
}

impl PlayerRequest {
    pub(crate) fn unavailable(self) {
        if let Self::Enable { reply, .. } = self {
            let _ = reply.send(Err("ROOM_PLAYER_UNAVAILABLE: 音乐房需要原生播放器".into()));
        }
    }
}

fn random_token<const N: usize>() -> Result<String, String> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn valid_token(token: &str, len: usize) -> bool {
    token.len() == len
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_name(name: String) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 96 || name.chars().any(char::is_control) {
        Err("ROOM_NAME: 名称不能为空、超过 96 字节或包含控制字符".into())
    } else {
        Ok(name.into())
    }
}

#[cfg(test)]
mod tests;
