//! Typed data, playback state and session health shared by Rust and TSX.
//! Data responses are decoded before crossing into TSX as `JsObject` values.

use std::fmt;

use nsh_core::prelude::*;
use serde::{Deserialize, Serialize};

/// A playlist, album, artist, show, Liked Songs or a track shown as a card.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct Item {
    /// The NetEase Cloud Music URI (`netease:playlist:…`).
    pub uri: String,
    /// `playlist`, `album`, `artist`, `show`, `collection` or `track`.
    pub kind: String,
    /// Its name.
    pub name: String,
    /// The line under the name (owner, artists, year).
    pub subtitle: String,
    /// The cover URL, empty when it has none.
    pub image: String,
}

impl Item {
    /// Whether the app has a page for it (a track has none: it plays).
    pub fn opens(&self) -> bool {
        matches!(self.kind.as_str(), "playlist" | "album" | "artist" | "collection")
    }
}

/// A track of a list.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct Track {
    /// The track's URI (`netease:track:…`).
    pub uri: String,
    /// Its row's id in the list (empty in search results).
    pub uid: String,
    /// Its title.
    pub name: String,
    /// Its artists, joined with commas.
    pub artists: String,
    /// The album's name.
    pub album: String,
    /// The album's URI.
    pub album_uri: String,
    /// The cover URL.
    pub image: String,
    /// Its length, in milliseconds.
    pub duration_ms: f64,
    /// Whether it is marked explicit.
    pub explicit: bool,
    /// Whether it can be played in this account's region.
    pub playable: bool,
    /// When this track was added to the playlist (`""` or ISO-8601 UTC when known).
    pub added_at: String,
    /// The track's or album's release date (`""` or ISO-8601 UTC when known).
    pub release_date: String,
}

/// Which kind of cached entry was updated in the background.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, PropEnum)]
#[serde(rename_all = "camelCase")]
pub enum CacheEntryKind {
    /// Home page (`key` is empty).
    #[default]
    Home,
    /// Signed-in user's library (`key` is empty).
    Library,
    /// Signed-in user's profile (`key` is empty).
    Me,
    /// A playlist (`key` is its `netease:playlist:…` URI).
    Playlist,
    /// An album (`key` is its `netease:album:…` URI).
    Album,
    /// An artist (`key` is its `netease:artist:…` URI).
    Artist,
    /// Liked Songs collection (`key` is empty or `netease:collection:tracks`).
    LikedSongs,
    /// A track's lyrics (`key` is its `netease:track:…` URI).
    Lyrics,
}

/// Event emitted when a background refresh saves updated data in the cache.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct CacheUpdate {
    /// Which kind of cached entry changed.
    pub kind: CacheEntryKind,
    /// The entry's URI or key (empty for singleton entries).
    pub key: String,
}

/// Usage and configured limits of the native SQLite and audio disk cache.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct CacheStats {
    /// Total bytes used by cached audio files on disk.
    pub audio_bytes: f64,
    /// Number of cached audio tracks on disk.
    pub audio_count: f64,
    /// Configured audio disk cache limit in bytes (`0` disables audio caching).
    pub audio_limit_bytes: f64,
    /// Total bytes used by cached page metadata and lyrics in SQLite.
    pub meta_bytes: f64,
    /// Number of cached page metadata and lyrics entries in SQLite.
    pub meta_count: f64,
    /// Built-in metadata and lyrics cache limit in bytes.
    pub meta_limit_bytes: f64,
}

/// Synchronously peeked cached home page alongside its freshness flag.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct CachedHome {
    /// The cached home page data.
    pub data: Home,
    /// Whether the cached value is still within its freshness window.
    pub fresh: bool,
}

/// Synchronously peeked cached collection alongside its freshness flag.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct CachedCollection {
    /// The cached playlist, album, artist, or Liked Songs collection.
    pub data: Collection,
    /// Whether the cached value is still within its freshness window.
    pub fresh: bool,
}

/// Synchronously peeked cached user library alongside its freshness flag.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct CachedLibrary {
    /// The cached user library data.
    pub data: Library,
    /// Whether the cached value is still within its freshness window.
    pub fresh: bool,
}

/// Synchronously peeked cached user profile alongside its freshness flag.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct CachedMe {
    /// The cached user profile.
    pub data: Me,
    /// Whether the cached value is still within its freshness window.
    pub fresh: bool,
}

/// Synchronously peeked cached lyrics alongside its freshness flag.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct CachedLyrics {
    /// The cached lyrics data.
    pub data: Lyrics,
    /// Whether the cached value is still within its freshness window.
    pub fresh: bool,
}

/// The header of a collection's page.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct Header {
    /// The collection's URI.
    pub uri: String,
    /// `playlist`, `album`, `artist` or `collection`.
    pub kind: String,
    /// Its name.
    pub name: String,
    /// The line under the name.
    pub subtitle: String,
    /// The cover URL.
    pub image: String,
    /// Its description, as plain text.
    pub description: String,
}

/// A playlist, album, artist or Liked Songs: its header, tracks and, for an
/// artist, releases.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct Collection {
    /// What the page's header shows.
    pub header: Header,
    /// Its tracks (an artist's popular tracks).
    pub tracks: Vec<Track>,
    /// An artist's albums and singles; empty for the others.
    pub releases: Vec<Item>,
    /// How many tracks it has in all (more than `tracks` holds when long).
    pub total: f64,
}

/// A titled row of cards on the home page.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct Section {
    /// The row's title.
    pub title: String,
    /// Its cards.
    pub items: Vec<Item>,
}

/// The home page.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct Home {
    /// The greeting ("Good morning").
    pub greeting: String,
    /// The rows of cards.
    pub sections: Vec<Section>,
}

/// What a search found.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct SearchResults {
    /// Matching tracks.
    pub tracks: Vec<Track>,
    /// Matching artists.
    pub artists: Vec<Item>,
    /// Matching albums.
    pub albums: Vec<Item>,
    /// Matching playlists.
    pub playlists: Vec<Item>,
}

impl SearchResults {
    /// Whether it found nothing.
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty() && self.artists.is_empty() && self.albums.is_empty() && self.playlists.is_empty()
    }
}

/// The signed-in user's library.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct Library {
    /// Its playlists, albums, artists and Liked Songs.
    pub items: Vec<Item>,
}

/// The signed-in user.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct Me {
    /// The account's stable id (keys per-account caches).
    pub id: String,
    /// The display name.
    pub name: String,
    /// The user name.
    pub username: String,
    /// The avatar URL, empty when there is none.
    pub image: String,
}

/// A cover's extracted color.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default)]
pub struct CoverColor {
    /// `#rrggbb`, empty when unknown.
    pub hex: String,
    /// The cover's own colours (`#rrggbb`), most telling first, up to five;
    /// empty when unknown.
    pub palette: Vec<String>,
}

/// A track's lyrics.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default)]
pub struct Lyrics {
    /// Whether each line has its time (else they are plain words).
    pub synced: bool,
    /// The lines in order; none when lyrics are unavailable.
    pub lines: Vec<LyricLine>,
    /// Who provides them, or empty.
    pub provider: String,
}

/// One line of lyrics.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct LyricLine {
    /// When it starts, ms into the track (0 when the lyrics are not timed).
    pub start_ms: f64,
    /// Its words ("♪" for an instrumental break).
    pub words: String,
    /// Timed syllables, empty for conventional LRC and legacy cache entries.
    pub syllables: Vec<LyricWord>,
}

/// One timed part of a lyric line, with original whitespace.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct LyricWord {
    /// Absolute playback position in milliseconds.
    pub start_ms: f64,
    /// Time sung, in milliseconds.
    pub duration_ms: f64,
    /// Text of this part.
    pub text: String,
}

/// How the player advances through the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, PropEnum)]
#[serde(rename_all = "camelCase")]
pub enum PlayMode {
    /// Loops the current context in order.
    #[default]
    RepeatAll,
    /// Repeats the current track.
    RepeatOne,
    /// Picks the next track at random and keeps looping.
    Shuffle,
}

impl PlayMode {
    /// The serialized name.
    pub fn as_str(self) -> &'static str {
        match self {
            PlayMode::RepeatAll => "repeatAll",
            PlayMode::RepeatOne => "repeatOne",
            PlayMode::Shuffle => "shuffle",
        }
    }
}

/// Preferred audio streaming quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, PropEnum)]
#[serde(rename_all = "camelCase")]
pub enum AudioQuality {
    /// Standard 128 kbps MP3.
    Standard,
    /// High quality 320 kbps MP3.
    #[default]
    Exhigh,
    /// Lossless FLAC.
    Lossless,
    /// Hi-Res FLAC.
    Hires,
}

impl AudioQuality {
    /// The NetEase API quality tier string.
    pub fn as_str(self) -> &'static str {
        match self {
            AudioQuality::Standard => "standard",
            AudioQuality::Exhigh => "exhigh",
            AudioQuality::Lossless => "lossless",
            AudioQuality::Hires => "hires",
        }
    }

    /// Converts from a compact numeric representation.
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => AudioQuality::Standard,
            2 => AudioQuality::Lossless,
            3 => AudioQuality::Hires,
            _ => AudioQuality::Exhigh,
        }
    }

    /// Converts to a compact numeric representation.
    pub fn to_u8(self) -> u8 {
        match self {
            AudioQuality::Standard => 0,
            AudioQuality::Exhigh => 1,
            AudioQuality::Lossless => 2,
            AudioQuality::Hires => 3,
        }
    }
}

/// The player's state (one object per change).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct Player {
    /// The track's title, empty when nothing is loaded.
    pub title: String,
    /// The track's artists.
    pub artist: String,
    /// The album's name.
    pub album: String,
    /// The album art URL.
    pub artwork: String,
    /// The track's URI (`netease:track:…`).
    pub track_uri: String,
    /// The path of the context playing (`/playlist/…`), for linking to it.
    pub context_href: String,
    /// Whether it is playing.
    pub playing: bool,
    /// Whether playback is currently loading or buffering audio before samples
    /// advance (UI keeps the playing state, while holding the progress clock).
    pub buffering: bool,
    /// Whether the player can play at all.
    pub can_play: bool,
    /// The playback position when it was sampled, in milliseconds.
    pub position_ms: f64,
    /// The track's length, in milliseconds.
    pub duration_ms: f64,
    /// When `positionMs` was sampled, in epoch milliseconds: while playing,
    /// the position now is `positionMs + (Date.now() - at)`.
    pub at: f64,
    /// How the player advances through the queue.
    pub play_mode: PlayMode,
    /// Preferred audio streaming quality.
    pub quality: AudioQuality,
    /// The volume, 0 to 1.
    pub volume: f64,
    /// Whether it is muted.
    pub muted: bool,
    /// Whether the track is saved to Liked Songs.
    pub liked: bool,
    /// Whether there is a next track.
    pub can_next: bool,
    /// Whether there is a previous track.
    pub can_previous: bool,
}

/// Where the session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, PropEnum)]
pub enum HealthStatus {
    /// The player is starting.
    #[default]
    Starting,
    /// The player runs; data and controls work.
    Ready,
    /// QR sign-in is in progress.
    SigningIn,
    /// Something keeps the player from running; `error` says what.
    Failed,
}

/// What went wrong, by kind. Every rejection's message starts with one
/// (`"E_TIMEOUT: …"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, PropEnum)]
pub enum ErrorCode {
    /// The player has not loaded yet.
    #[default]
    #[prop(rename = "E_NOT_READY")]
    NotReady,
    /// No NetEase Cloud Music account is signed in.
    #[prop(rename = "E_SIGNED_OUT")]
    SignedOut,
    /// The player did not answer in time.
    #[prop(rename = "E_TIMEOUT")]
    Timeout,
    /// What was asked for does not exist.
    #[prop(rename = "E_NOT_FOUND")]
    NotFound,
    /// The control is disabled right now.
    #[prop(rename = "E_DISABLED")]
    Disabled,
    /// The player answered in a shape the app does not know.
    #[prop(rename = "E_SHAPE")]
    Shape,
    /// An internal engine error.
    #[prop(rename = "E_INTERNAL")]
    Internal,
}

impl ErrorCode {
    /// Every code, for parsing.
    pub const ALL: [ErrorCode; 7] = [
        ErrorCode::NotReady,
        ErrorCode::SignedOut,
        ErrorCode::Timeout,
        ErrorCode::NotFound,
        ErrorCode::Disabled,
        ErrorCode::Shape,
        ErrorCode::Internal,
    ];

    /// Its wire name (`E_TIMEOUT`).
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::NotReady => "E_NOT_READY",
            ErrorCode::SignedOut => "E_SIGNED_OUT",
            ErrorCode::Timeout => "E_TIMEOUT",
            ErrorCode::NotFound => "E_NOT_FOUND",
            ErrorCode::Disabled => "E_DISABLED",
            ErrorCode::Shape => "E_SHAPE",
            ErrorCode::Internal => "E_INTERNAL",
        }
    }

    /// The code named `name`.
    pub fn parse(name: &str) -> Option<ErrorCode> {
        ErrorCode::ALL.into_iter().find(|c| c.as_str() == name)
    }
}

/// An error with its kind: what `Health.error` holds, and what a rejection's
/// message says as `"CODE: message"`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsObject)]
pub struct EngineError {
    /// The kind (`E_TIMEOUT`, …).
    pub code: ErrorCode,
    /// What happened, for people.
    pub message: String,
}

impl EngineError {
    /// An error of `code`.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> EngineError {
        EngineError { code, message: message.into() }
    }

    /// Reads `"E_CODE: message"` (an engine error or exception,
    /// maybe prefixed `Error: `). Text with no known code is `E_INTERNAL`;
    /// an unknown `E_…` code is kept, under `E_INTERNAL`, in the message.
    pub fn parse(text: &str) -> EngineError {
        let line = text.lines().next().unwrap_or("").trim();
        let mut line = line;
        for prefix in ["Uncaught ", "Error: ", "Error "] {
            line = line.strip_prefix(prefix).unwrap_or(line);
        }
        if let Some((code, message)) = line.split_once(':')
            && let Some(code) = ErrorCode::parse(code.trim())
        {
            return EngineError::new(code, message.trim());
        }
        if line.is_empty() {
            return EngineError::new(ErrorCode::Internal, "the player failed with no message");
        }
        EngineError::new(ErrorCode::Internal, line)
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for EngineError {}

impl From<EngineError> for String {
    fn from(error: EngineError) -> String {
        error.to_string()
    }
}

/// Where the session is, as TSX sees it.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, JsObject)]
#[serde(default, rename_all = "camelCase")]
pub struct Health {
    /// `starting`, `ready`, `signingIn` or `failed`.
    pub status: HealthStatus,
    /// Session or playback error, when one needs to be shown.
    pub error: Option<EngineError>,
    /// The QR code image data URI (SVG data URL or empty), when signing in.
    pub qr_image: String,
    /// The same QR code in half-block characters, with its quiet zone, for terminals.
    pub qr_text: String,
    /// Status message or instructions during QR sign-in.
    pub prompt: String,
}

impl Health {
    /// Starting, with no error.
    pub fn starting() -> Health {
        Health {
            status: HealthStatus::Starting,
            error: None,
            qr_image: String::new(),
            qr_text: String::new(),
            prompt: String::new(),
        }
    }
    /// Ready.
    pub fn ready() -> Health {
        Health {
            status: HealthStatus::Ready,
            error: None,
            qr_image: String::new(),
            qr_text: String::new(),
            prompt: String::new(),
        }
    }
    /// QR sign-in is in progress.
    pub fn signing_in() -> Health {
        Health {
            status: HealthStatus::SigningIn,
            error: None,
            qr_image: String::new(),
            qr_text: String::new(),
            prompt: String::new(),
        }
    }
    /// The sign-in screen is open with its QR code and prompt.
    pub fn signing_in_qr(qr_image: impl Into<String>, qr_text: impl Into<String>, prompt: impl Into<String>) -> Health {
        Health {
            status: HealthStatus::SigningIn,
            error: None,
            qr_image: qr_image.into(),
            qr_text: qr_text.into(),
            prompt: prompt.into(),
        }
    }
    /// Failed with `error`.
    pub fn failed(error: EngineError) -> Health {
        Health {
            status: HealthStatus::Failed,
            error: Some(error),
            qr_image: String::new(),
            qr_text: String::new(),
            prompt: String::new(),
        }
    }
}

/// `m:ss` (or `h:mm:ss`) of a duration.
pub fn clock(ms: u64) -> String {
    let seconds = ms / 1000;
    let (h, m, s) = (seconds / 3600, (seconds / 60) % 60, seconds % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(61_000), "1:01");
        assert_eq!(clock(3_725_000), "1:02:05");
    }

    #[test]
    fn error_codes_round_trip() {
        for code in ErrorCode::ALL {
            assert_eq!(ErrorCode::parse(code.as_str()), Some(code));
        }
        assert_eq!(ErrorCode::parse("E_NOPE"), None);
    }

    #[test]
    fn parses_coded_messages() {
        let e = EngineError::parse("Error: E_DISABLED: next is disabled\n    at controls.next (app.js:10)");
        assert_eq!(e, EngineError::new(ErrorCode::Disabled, "next is disabled"));
        let e = EngineError::parse("Uncaught Error: E_NOT_FOUND: no row for netease:track:x");
        assert_eq!(e.code, ErrorCode::NotFound);
        // Uncoded text is internal, kept whole.
        let e = EngineError::parse("TypeError: x is undefined");
        assert_eq!(e, EngineError::new(ErrorCode::Internal, "TypeError: x is undefined"));
        // An unknown code stays in the message.
        assert_eq!(EngineError::parse("E_WHAT: odd").to_string(), "E_INTERNAL: E_WHAT: odd");
        assert_eq!(EngineError::parse("").code, ErrorCode::Internal);
    }
}
