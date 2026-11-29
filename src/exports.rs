//! The NetEase Cloud Music engine exported to TSX as `MusicEngine`.
//!
//! One owner per piece of state (mixed.md): the player's state lives in the
//! engine; TSX mirrors it in signals, updated by the listeners, and changes
//! it only through these methods. Every rejection's message is
//! `"E_CODE: message"` (see `ErrorCode`).

use std::{cell::RefCell, rc::Rc};

use nsh_core::{element::CallbackArgs, prelude::*};

use crate::music::{
    AudioQuality, CacheEntryKind, CacheStats, CacheUpdate, CachedCollection, CachedHome, CachedLibrary, CachedLyrics, CachedMe,
    Collection, CoverColor, EngineError, ErrorCode, Health, Home, Library, Lyrics, Me, PlayMode, Player, SearchResults,
    Session, Snapshot,
    cache::{LIKED_COLLECTION_URI, MetaKind},
    command::{Command, CommandOutput},
    engine,
};

struct Listeners<T> {
    next: u64,
    items: Vec<(u64, Callback<T>)>,
}

impl<T> Default for Listeners<T> {
    fn default() -> Self {
        Listeners { next: 0, items: Vec::new() }
    }
}

impl<T: CallbackArgs + Clone + 'static> Listeners<T> {
    fn add(&mut self, cb: Callback<T>) -> u64 {
        let id = self.next;
        self.next += 1;
        self.items.push((id, cb));
        id
    }
    fn remove(&mut self, id: u64) {
        self.items.retain(|(i, _)| *i != id);
    }
    fn post(&self, value: T) {
        for (_, cb) in &self.items {
            cb.post(value.clone());
        }
    }
}

#[derive(Default)]
struct Inner {
    /// What the listeners last heard.
    last: Snapshot,
    last_stats: CacheStats,
    on_player: Listeners<Player>,
    on_health: Listeners<Health>,
    on_signed_in: Listeners<Option<bool>>,
    on_auth: Listeners<()>,
    on_cache_stats: Listeners<CacheStats>,
    on_cache_update: Listeners<CacheUpdate>,
}

impl Inner {
    /// Tells the listeners what changed since `last`.
    fn deliver(&mut self, now: Snapshot) {
        if now.player != self.last.player {
            self.on_player.post(now.player.clone());
        }
        if now.health != self.last.health {
            self.on_health.post(now.health.clone());
        }
        if now.signed_in != self.last.signed_in {
            self.on_signed_in.post(now.signed_in);
        }
        if now.auth != self.last.auth {
            self.on_auth.post(());
        }
        self.last = now;
    }

    fn deliver_stats(&mut self, now: CacheStats) {
        if now != self.last_stats {
            self.last_stats = now.clone();
            self.on_cache_stats.post(now);
        }
    }
}

/// The native NetEase Cloud Music engine.
/// Construct it as often as you like; every instance is a handle onto the
/// one engine of the process, which starts with the first.
#[class]
pub struct MusicEngine {
    session: Session,
    inner: Rc<RefCell<Inner>>,
}

#[class]
impl MusicEngine {
    /// A handle onto the engine, starting it on first use. It uses offline data when `NSH_MUSIC_DEMO` is set.
    pub fn new(cx: CallCx<'_>) -> Self {
        let engine = engine::engine();
        let mut state = engine.subscribe();
        let mut cache_stats = engine.cache().subscribe_stats();
        let mut cache_updates = engine.cache().subscribe_updates();
        let inner = Rc::new(RefCell::new(Inner {
            last: state.borrow_and_update().clone(),
            last_stats: cache_stats.borrow_and_update().clone(),
            ..Inner::default()
        }));
        // Delivers the engine's changes to this handle's listeners, until the
        // handle goes.
        let weak = Rc::downgrade(&inner);
        cx.start(async move {
            let mut updates_open = true;
            loop {
                tokio::select! {
                    res = state.changed() => {
                        if res.is_err() {
                            break;
                        }
                        let now = state.borrow_and_update().clone();
                        let Some(inner) = weak.upgrade() else { break };
                        inner.borrow_mut().deliver(now);
                    }
                    res = cache_stats.changed() => {
                        if res.is_ok() {
                            let now = cache_stats.borrow_and_update().clone();
                            let Some(inner) = weak.upgrade() else { break };
                            inner.borrow_mut().deliver_stats(now);
                        }
                    }
                    res = cache_updates.recv(), if updates_open => {
                        match res {
                            Ok(update) => {
                                let Some(inner) = weak.upgrade() else { break };
                                inner.borrow_mut().on_cache_update.post(update);
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                updates_open = false;
                            }
                        }
                    }
                }
            }
        });
        MusicEngine { session: engine.session().clone(), inner }
    }

    /// The player's current state.
    #[getter]
    pub fn player(&self) -> Player {
        engine::engine().snapshot().player
    }

    /// Where the session is.
    #[getter]
    pub fn health(&self) -> Health {
        engine::engine().snapshot().health
    }

    /// Whether an account is signed in, or null until it is known.
    #[getter]
    pub fn signed_in(&self) -> Option<bool> {
        engine::engine().snapshot().signed_in
    }

    /// Calls `listener` with the player's state now, then after every change.
    pub fn on_player(&self, #[args(player)] listener: Callback<Player>) -> Stop {
        listener.post(self.inner.borrow().last.player.clone());
        let inner = self.inner.clone();
        let id = inner.borrow_mut().on_player.add(listener);
        Stop::new(move || inner.borrow_mut().on_player.remove(id))
    }

    /// Calls `listener` with the session's health now, then when it changes.
    pub fn on_health(&self, #[args(health)] listener: Callback<Health>) -> Stop {
        listener.post(self.inner.borrow().last.health.clone());
        let inner = self.inner.clone();
        let id = inner.borrow_mut().on_health.add(listener);
        Stop::new(move || inner.borrow_mut().on_health.remove(id))
    }

    /// Calls `listener` with whether an account is signed in (null while
    /// unknown) now, then when it changes.
    pub fn on_signed_in(&self, #[args(signed_in)] listener: Callback<Option<bool>>) -> Stop {
        listener.post(self.inner.borrow().last.signed_in);
        let inner = self.inner.clone();
        let id = inner.borrow_mut().on_signed_in.add(listener);
        Stop::new(move || inner.borrow_mut().on_signed_in.remove(id))
    }

    /// Calls `listener` when authentication changes (data that failed
    /// before may now load). Not called on subscribing.
    pub fn on_auth(&self, listener: Callback<()>) -> Stop {
        let inner = self.inner.clone();
        let id = inner.borrow_mut().on_auth.add(listener);
        Stop::new(move || inner.borrow_mut().on_auth.remove(id))
    }

    // --- Cache inspection & control ------------------------------------------

    /// Current usage and configured limits of the native disk/SQLite cache.
    #[getter]
    pub fn cache_stats(&self) -> CacheStats {
        engine::engine().cache().stats()
    }

    /// Calls `listener` with the cache stats now, then whenever cache usage or limits change.
    pub fn on_cache_stats(&self, #[args(stats)] listener: Callback<CacheStats>) -> Stop {
        listener.post(self.inner.borrow().last_stats.clone());
        let inner = self.inner.clone();
        let id = inner.borrow_mut().on_cache_stats.add(listener);
        Stop::new(move || inner.borrow_mut().on_cache_stats.remove(id))
    }

    /// Calls `listener` when a background revalidation saves updated data in the cache.
    pub fn on_cache_update(&self, #[args(update)] listener: Callback<CacheUpdate>) -> Stop {
        let inner = self.inner.clone();
        let id = inner.borrow_mut().on_cache_update.add(listener);
        Stop::new(move || inner.borrow_mut().on_cache_update.remove(id))
    }

    /// Synchronously reads the cached home page and its freshness flag, if present.
    pub fn peek_home(&self) -> Option<CachedHome> {
        let (data, fresh) = engine::engine()
            .cache()
            .peek_current::<Home>(MetaKind::Home, "")?;
        Some(CachedHome { data, fresh })
    }

    /// Synchronously reads a cached playlist, album, artist, or Liked Songs collection and its freshness flag.
    pub fn peek_collection(&self, uri: String) -> Option<CachedCollection> {
        let (kind, key) = if uri == LIKED_COLLECTION_URI {
            (MetaKind::LikedSongs, "")
        } else if uri.starts_with("netease:playlist:") {
            (MetaKind::Playlist, uri.as_str())
        } else if uri.starts_with("netease:album:") {
            (MetaKind::Album, uri.as_str())
        } else if uri.starts_with("netease:artist:") {
            (MetaKind::Artist, uri.as_str())
        } else {
            return None;
        };
        let (data, fresh) = engine::engine()
            .cache()
            .peek_current::<Collection>(kind, key)?;
        Some(CachedCollection { data, fresh })
    }

    /// Synchronously reads the cached user library and its freshness flag, if present.
    pub fn peek_library(&self) -> Option<CachedLibrary> {
        let (data, fresh) = engine::engine()
            .cache()
            .peek_current::<Library>(MetaKind::Library, "")?;
        Some(CachedLibrary { data, fresh })
    }

    /// Synchronously reads the cached user profile and its freshness flag, if present.
    pub fn peek_me(&self) -> Option<CachedMe> {
        let (data, fresh) = engine::engine()
            .cache()
            .peek_current::<Me>(MetaKind::Me, "")?;
        Some(CachedMe { data, fresh })
    }

    /// Synchronously reads cached lyrics for `trackUri` and their freshness flag, if present.
    pub fn peek_lyrics(&self, track_uri: String) -> Option<CachedLyrics> {
        let key = if track_uri.starts_with("netease:track:") {
            track_uri
        } else {
            format!("netease:track:{track_uri}")
        };
        let (data, fresh) = engine::engine()
            .cache()
            .peek_current::<Lyrics>(MetaKind::Lyrics, &key)?;
        Some(CachedLyrics { data, fresh })
    }

    /// Revalidates a stale cache entry in the background; emits `onCacheUpdate` when payload changes.
    pub async fn revalidate(this: Instance<Self>, kind: CacheEntryKind, key: Option<String>) -> Result<(), String> {
        control(this, Command::Revalidate { kind, key }).await
    }

    /// Deletes all cached audio files from disk.
    pub async fn clear_audio_cache(this: Instance<Self>) -> Result<(), String> {
        control(this, Command::ClearAudioCache).await
    }

    /// Deletes all cached page metadata and lyrics from SQLite.
    pub async fn clear_metadata_cache(this: Instance<Self>) -> Result<(), String> {
        control(this, Command::ClearMetadataCache).await
    }

    /// Sets the audio disk cache limit in bytes (`0` disables audio caching and clears cached audio).
    pub async fn set_audio_cache_limit(this: Instance<Self>, limit_bytes: f64) -> Result<(), String> {
        control(this, Command::SetAudioCacheLimit(limit_bytes)).await
    }

    // --- Data ----------------------------------------------------------------

    /// The home page.
    pub async fn home(this: Instance<Self>, force: Option<bool>) -> Result<Home, String> {
        let cmd = Command::Home { force: force.unwrap_or(false) };
        ask(this, cmd.clone()).await?.into_home(&cmd).map_err(String::from)
    }

    /// What a search for `query` finds.
    pub async fn search(this: Instance<Self>, query: String) -> Result<SearchResults, String> {
        let cmd = Command::Search(query);
        ask(this, cmd.clone()).await?.into_search(&cmd).map_err(String::from)
    }

    /// A playlist by URI.
    pub async fn playlist(this: Instance<Self>, uri: String, force: Option<bool>) -> Result<Collection, String> {
        let cmd = Command::Playlist { uri, force: force.unwrap_or(false) };
        ask(this, cmd.clone()).await?.into_collection(&cmd).map_err(String::from)
    }

    /// An album by URI.
    pub async fn album(this: Instance<Self>, uri: String, force: Option<bool>) -> Result<Collection, String> {
        let cmd = Command::Album { uri, force: force.unwrap_or(false) };
        ask(this, cmd.clone()).await?.into_collection(&cmd).map_err(String::from)
    }

    /// An artist by URI: popular tracks, and releases.
    pub async fn artist(this: Instance<Self>, uri: String, force: Option<bool>) -> Result<Collection, String> {
        let cmd = Command::Artist { uri, force: force.unwrap_or(false) };
        ask(this, cmd.clone()).await?.into_collection(&cmd).map_err(String::from)
    }

    /// The signed-in user's Liked Songs.
    pub async fn liked_songs(this: Instance<Self>, force: Option<bool>) -> Result<Collection, String> {
        let cmd = Command::LikedSongs { force: force.unwrap_or(false) };
        ask(this, cmd.clone()).await?.into_collection(&cmd).map_err(String::from)
    }

    /// The signed-in user's library.
    pub async fn library(this: Instance<Self>, force: Option<bool>) -> Result<Library, String> {
        let cmd = Command::Library { force: force.unwrap_or(false) };
        ask(this, cmd.clone()).await?.into_library(&cmd).map_err(String::from)
    }

    /// The signed-in user (`id` keys per-account data).
    pub async fn me(this: Instance<Self>, force: Option<bool>) -> Result<Me, String> {
        let cmd = Command::Me { force: force.unwrap_or(false) };
        ask(this, cmd.clone()).await?.into_me(&cmd).map_err(String::from)
    }

    /// A cover image's extracted color (`hex` empty when unknown), for the
    /// cover-tinted backdrops.
    pub async fn colors(this: Instance<Self>, image_url: String) -> Result<CoverColor, String> {
        let cmd = Command::Colors(image_url);
        ask(this, cmd.clone()).await?.into_colors(&cmd).map_err(String::from)
    }

    /// A track's lyrics by URI (no lines when lyrics are unavailable).
    pub async fn lyrics(this: Instance<Self>, track_uri: String, force: Option<bool>) -> Result<Lyrics, String> {
        let cmd = Command::Lyrics { uri: track_uri, force: force.unwrap_or(false) };
        ask(this, cmd.clone()).await?.into_lyrics(&cmd).map_err(String::from)
    }

    // --- Controls --------------------------------------------------------------

    /// Plays or pauses.
    pub async fn toggle(this: Instance<Self>) -> Result<(), String> {
        control(this, Command::Toggle).await
    }

    /// Plays.
    pub async fn play(this: Instance<Self>) -> Result<(), String> {
        control(this, Command::Play).await
    }

    /// Pauses.
    pub async fn pause(this: Instance<Self>) -> Result<(), String> {
        control(this, Command::Pause).await
    }

    /// Skips to the next track.
    pub async fn next(this: Instance<Self>) -> Result<(), String> {
        control(this, Command::Next).await
    }

    /// Goes to the previous track.
    pub async fn previous(this: Instance<Self>) -> Result<(), String> {
        control(this, Command::Previous).await
    }

    /// Seeks to `ms` milliseconds. While a seek is on its way, only the
    /// latest one asked for is sent next; superseded calls resolve with it.
    pub async fn seek(this: Instance<Self>, ms: f64) -> Result<(), String> {
        control(this, Command::Seek(ms)).await
    }

    /// Sets the volume, 0 to 1 (merged as `seek` is).
    pub async fn set_volume(this: Instance<Self>, volume: f64) -> Result<(), String> {
        control(this, Command::SetVolume(volume)).await
    }

    /// Sets the playback mode.
    pub async fn set_play_mode(this: Instance<Self>, mode: PlayMode) -> Result<(), String> {
        control(this, Command::SetPlayMode(mode)).await
    }

    /// Sets the preferred audio streaming quality.
    pub async fn set_quality(this: Instance<Self>, quality: AudioQuality) -> Result<(), String> {
        control(this, Command::SetQuality(quality)).await
    }

    /// Saves the track to Liked Songs, or removes it.
    pub async fn set_liked(this: Instance<Self>, on: bool) -> Result<(), String> {
        control(this, Command::SetLiked(on)).await
    }

    /// Mutes or unmutes.
    pub async fn set_muted(this: Instance<Self>, on: bool) -> Result<(), String> {
        control(this, Command::SetMuted(on)).await
    }

    /// Plays a playlist, album, artist or Liked Songs, from the track
    /// `trackUri` when given.
    pub async fn play_context(this: Instance<Self>, uri: String, track_uri: Option<String>) -> Result<(), String> {
        control(this, Command::PlayContext { uri, track_uri }).await
    }

    /// Plays one track.
    pub async fn play_track(this: Instance<Self>, uri: String) -> Result<(), String> {
        control(this, Command::PlayTrack(uri)).await
    }

    // --- The account and the engine ---------------------------------------------

    /// Starts QR sign-in.
    pub fn sign_in(&self) {
        self.session.sign_in();
    }

    /// Cancels QR sign-in.
    pub fn cancel_sign_in(&self) {
        self.session.cancel_sign_in();
    }

    /// Signs out of NetEase Cloud Music.
    pub fn sign_out(&self) {
        self.session.sign_out();
    }

    /// Resets the session after a failure.
    pub fn retry(&self) {
        self.session.retry();
    }
}

/// Runs `command` and returns its typed output.
async fn ask(this: Instance<MusicEngine>, command: Command) -> Result<CommandOutput, EngineError> {
    let session = this.with(|s| s.session.clone());
    session
        .command(command)
        .await
        .unwrap_or_else(|_| Err(EngineError::new(ErrorCode::Internal, "the engine dropped the call")))
}

/// A control: the answer's value is ignored.
async fn control(this: Instance<MusicEngine>, command: Command) -> Result<(), String> {
    ask(this, command).await.map(|_| ()).map_err(String::from)
}
