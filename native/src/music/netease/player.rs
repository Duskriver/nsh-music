//! Native audio player for NetEase Cloud Music using rodio and audio sample tapping.

use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    num::{NonZeroU16, NonZeroU32},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use log::warn;
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player as RodioPlayer, Source, source::SeekError};

use super::{
    client::{AudioSelection, CancelLoad, DownloadOutcome, NetEaseClient, ProgressiveStreamReader, StreamCancelHandle, StreamResolution},
    http::{AudioHttpError, PLAY_START_TIMEOUT, RequestLimits},
};
use crate::music::cache::CachedAudioFile;
use crate::music::model::{AudioQuality, EngineError, ErrorCode, PlayMode, Player, Track};

/// Number of mono PCM samples per audio-tap broadcast batch (aligned with
/// `audio::analysis::HOP` = 400 samples ≈ 8.3 ms at 48 kHz).
pub const AUDIO_TAP_CHUNK: usize = 400;

/// A fixed-size batch of mono PCM samples sent from the audio playback thread
/// to the spectrum analyzer without per-sample locking or heap allocations.
#[derive(Clone)]
pub struct AudioChunk(pub [f32; AUDIO_TAP_CHUNK]);

static AUDIO_TAP: OnceLock<tokio::sync::broadcast::Sender<AudioChunk>> = OnceLock::new();

/// Maximum audio payload limit for streaming downloads (512 MB).
/// NetEase audio tracks (especially high-bitrate 320kbps MP3s and Hi-Res FLACs)
/// easily exceed ureq's default 10 MB body limit.
const MAX_AUDIO_BYTES: u64 = 512 * 1024 * 1024;

/// Returns the global broadcast channel sender for batched mono audio samples.
pub fn get_audio_tap() -> &'static tokio::sync::broadcast::Sender<AudioChunk> {
    AUDIO_TAP.get_or_init(|| {
        // 32 chunks * 400 samples = 12,800 samples (~267 ms at 48 kHz).
        let (tx, _rx) = tokio::sync::broadcast::channel(32);
        tx
    })
}

fn now_millis() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as f64
}

/// Number of decoded samples between atomic position updates (~5.3 ms at 48 kHz stereo).
const POSITION_SYNC_SAMPLES: u64 = 512;

/// Maximum discrepancy (ms) between the audio decoder's real position and the
/// UI's wall-clock extrapolation before `tick()` publishes a resync snapshot.
const POSITION_DRIFT_MS: f64 = 350.0;

const NO_PENDING_SEEK: u64 = u64::MAX;

/// Lock-free playback position tracker owned by a single decoded audio source.
///
/// Counts only samples actually yielded by this track's decoder, so:
/// - a previous track's final position can never bleed into a new track;
/// - paused time and network buffering stalls do not advance the clock;
/// - seeks update the position atomically only when the decoder seek succeeds.
pub struct PositionTracker {
    pos_us: AtomicU64,
    seek_us: AtomicU64,
}

impl PositionTracker {
    /// Creates a new tracker initialized at `0`.
    pub fn new() -> Self {
        Self {
            pos_us: AtomicU64::new(0),
            seek_us: AtomicU64::new(NO_PENDING_SEEK),
        }
    }

    /// Returns the tracked position in milliseconds.
    pub fn ms(&self) -> f64 {
        self.pos_us.load(Ordering::Acquire) as f64 / 1000.0
    }

    /// Sets the tracked position in microseconds.
    pub fn set_us(&self, us: u64) {
        self.pos_us.store(us, Ordering::Release);
    }

    fn request_seek(&self, ms: f64) {
        let us = ((ms * 1000.0) as u64).min(NO_PENDING_SEEK - 1);
        self.seek_us.store(us, Ordering::Release);
    }

    fn display_ms(&self) -> f64 {
        let pending = self.seek_us.load(Ordering::Acquire);
        if pending == NO_PENDING_SEEK { self.ms() } else { pending as f64 / 1000.0 }
    }
}

impl Default for PositionTracker {
    fn default() -> Self {
        Self::new()
    }
}

/// A wrapper around a rodio Source that copies batched mono samples to the audio tap
/// and tracks the source's exact decoded playback position.
pub struct MeteredSource<S> {
    inner: S,
    channels: NonZeroU16,
    sample_rate: NonZeroU32,
    left_sample: Option<f32>,
    tap: tokio::sync::broadcast::Sender<AudioChunk>,
    tap_enabled: bool,
    tap_buf: [f32; AUDIO_TAP_CHUNK],
    tap_len: usize,
    position: Arc<PositionTracker>,
    base_us: f64,
    samples_since_base: u64,
}

fn decode_stream<R: Read + Seek + Send + Sync + 'static>(
    reader: R,
    byte_len: Option<u64>,
    hint: Option<&str>,
    mime_type: Option<&str>,
) -> Result<MeteredSource<Decoder<R>>, EngineError> {
    let mut builder = Decoder::builder().with_data(reader);
    if let Some(len) = byte_len {
        builder = builder.with_byte_len(len).with_seekable(true);
    }
    if let Some(ext) = hint {
        builder = builder.with_hint(ext);
    }
    if let Some(mime) = mime_type {
        builder = builder.with_mime_type(mime);
    }
    let decoder = builder
        .build()
        .map_err(|e| EngineError::new(ErrorCode::Shape, format!("音频解码失败: {e}")))?;
    Ok(MeteredSource::new(decoder, get_audio_tap().clone()))
}

#[cfg(test)]
fn decode_audio(bytes: Vec<u8>) -> Result<MeteredSource<Decoder<std::io::Cursor<Vec<u8>>>>, EngineError> {
    let len = bytes.len() as u64;
    decode_stream(std::io::Cursor::new(bytes), Some(len), None, None)
}

impl<S: Source<Item = f32>> Source for MeteredSource<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> NonZeroU16 {
        self.channels
    }
    fn sample_rate(&self) -> NonZeroU32 {
        self.sample_rate
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, position: Duration) -> Result<(), SeekError> {
        self.inner.try_seek(position)?;
        let clamped = self
            .inner
            .total_duration()
            .map_or(position, |total| position.min(total));
        let us = clamped.as_micros().min(u64::MAX as u128) as u64;
        self.base_us = us as f64;
        self.samples_since_base = 0;
        self.position.set_us(us);
        // The decoder preserves the active channel. Discard any half-frame
        // and buffered samples from before the jump.
        self.left_sample = None;
        self.tap_len = 0;
        Ok(())
    }
}

impl<S: Source<Item = f32>> MeteredSource<S> {
    fn new(inner: S, tap: tokio::sync::broadcast::Sender<AudioChunk>) -> Self {
        Self {
            channels: inner.channels(),
            sample_rate: inner.sample_rate(),
            inner,
            left_sample: None,
            tap,
            tap_enabled: false,
            tap_buf: [0.0; AUDIO_TAP_CHUNK],
            tap_len: 0,
            position: Arc::new(PositionTracker::new()),
            base_us: 0.0,
            samples_since_base: 0,
        }
    }

    /// Returns a shared handle to this source's live playback position tracker.
    pub fn position_tracker(&self) -> Arc<PositionTracker> {
        Arc::clone(&self.position)
    }

    #[inline]
    fn current_pos_us(&self) -> u64 {
        let denom = self.sample_rate.get() as f64 * self.channels.get() as f64;
        let us = self.base_us + (self.samples_since_base as f64 * 1_000_000.0) / denom;
        us.max(0.0).min(u64::MAX as f64) as u64
    }

    #[inline]
    fn push_mono(&mut self, mono: f32) {
        self.tap_buf[self.tap_len] = mono;
        self.tap_len += 1;
        if self.tap_len == AUDIO_TAP_CHUNK {
            let _ = self.tap.send(AudioChunk(self.tap_buf));
            self.tap_len = 0;
        }
    }
}

impl<S: Source<Item = f32>> Iterator for MeteredSource<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        // Apply the seek on this source only. Network reads during a seek never block the runner.
        // Relaxed load avoids a per-sample acquire barrier; the AcqRel swap establishes ordering.
        if self.position.seek_us.load(Ordering::Relaxed) != NO_PENDING_SEEK {
            let us = self.position.seek_us.swap(NO_PENDING_SEEK, Ordering::AcqRel);
            if us != NO_PENDING_SEEK && let Err(error) = self.try_seek(Duration::from_micros(us)) {
                warn!("audio seek failed: {error}");
            }
        }
        let sample = self.inner.next()?;
        let cur_rate = self.inner.sample_rate();
        let cur_ch = self.inner.channels();
        if cur_rate != self.sample_rate || cur_ch != self.channels {
            self.base_us = self.current_pos_us() as f64;
            self.samples_since_base = 0;
            self.sample_rate = cur_rate;
            self.channels = cur_ch;
            self.left_sample = None;
            self.tap_len = 0;
        }
        self.samples_since_base += 1;
        if self.samples_since_base == 1 || self.samples_since_base % POSITION_SYNC_SAMPLES == 0 {
            self.position.set_us(self.current_pos_us());
            // receiver_count takes the broadcast lock. Check at position updates
            // so attaching a visualizer never puts a lock on every sample.
            self.tap_enabled = self.tap.receiver_count() > 0;
            if !self.tap_enabled {
                self.tap_len = 0;
                self.left_sample = None;
            }
        }
        if !self.tap_enabled {
            return Some(sample);
        }
        let ch = self.channels.get();
        if ch == 1 {
            self.push_mono(sample);
        } else if ch == 2 {
            if self.samples_since_base % 2 == 1 {
                self.left_sample = Some(sample);
            } else if let Some(left) = self.left_sample.take() {
                self.push_mono((left + sample) * 0.5);
            }
        }
        Some(sample)
    }
}

struct StreamState {
    _handle: MixerDeviceSink,
    player: RodioPlayer,
}

/// Audio byte reader backed either by a verified disk cache file or a progressive HTTP stream.
pub enum AudioStreamReader {
    /// Progressive HTTP stream reader (network streaming + `.part` caching).
    Progressive(BufReader<ProgressiveStreamReader>),
    /// Buffered reader over an already verified disk-cached audio file.
    CachedFile(BufReader<File>),
}

impl Read for AudioStreamReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Progressive(r) => r.read(buf),
            Self::CachedFile(r) => r.read(buf),
        }
    }
}

impl Seek for AudioStreamReader {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        match self {
            Self::Progressive(r) => r.seek(pos),
            Self::CachedFile(r) => r.seek(pos),
        }
    }
}

/// Prepared audio source ready to be appended to `rodio::Player`.
pub struct PreparedAudio {
    /// Decoded and metered audio stream.
    pub source: Option<MeteredSource<Decoder<AudioStreamReader>>>,
    /// Per-source playback position tracker.
    pub position: Option<Arc<PositionTracker>>,
    /// Decoded total duration in milliseconds when reported by the decoder.
    pub duration_ms: Option<f64>,
    /// Handle to abort background download on track switch or stop.
    pub cancel: Option<StreamCancelHandle>,
    /// True when the track is already cached on disk or no download is in flight.
    pub download_finished: bool,
}

/// Result of a periodic player tick.
#[derive(Debug, Clone, PartialEq)]
pub enum TickAction {
    /// Nothing changed.
    None,
    /// Position/state changed without changing tracks.
    Changed,
    /// Current track ended under `PlayMode::RepeatOne` and should restart.
    ReplayCurrent,
    /// Current track ended and should advance to the next track.
    Ended,
    /// A progressive download failed after playback began.
    StreamFailed(EngineError),
}

/// Decision produced when initiating a track transition.
#[derive(Debug, Clone)]
pub enum SwitchPlan {
    /// Playback paused (e.g. queue is empty or no playable track was found).
    Paused,
    /// A track was selected and is ready to be loaded in background.
    Load {
        load_id: u64,
        track: Track,
        context_href: String,
        attempts: usize,
        liked_needs_refresh: bool,
    },
}

/// Converts a `netease:` context URI into its canonical href path.
pub fn context_href_of(context_uri: &str) -> String {
    if context_uri == "netease:collection:tracks" {
        "/collection/tracks".to_string()
    } else if let Some(id) = context_uri.strip_prefix("netease:playlist:") {
        format!("/playlist/{id}")
    } else if let Some(id) = context_uri.strip_prefix("netease:album:") {
        format!("/album/{id}")
    } else if let Some(id) = context_uri.strip_prefix("netease:artist:") {
        format!("/artist/{id}")
    } else {
        context_uri.to_string()
    }
}

fn open_cached_audio(cached: &CachedAudioFile) -> Result<PreparedAudio, EngineError> {
    let file = File::open(&cached.path)
        .map_err(|e| EngineError::new(ErrorCode::Internal, format!("打开缓存音频失败: {e}")))?;
    let reader = AudioStreamReader::CachedFile(BufReader::new(file));
    let hint = (!cached.ext.is_empty()).then_some(cached.ext.as_str());
    let mime = (!cached.mime_type.is_empty()).then_some(cached.mime_type.as_str());
    let source = decode_stream(reader, Some(cached.byte_len), hint, mime)?;
    let position = source.position_tracker();
    let duration_ms = source
        .total_duration()
        .map(|d| d.as_secs_f64() * 1000.0)
        .filter(|d| d.is_finite() && *d > 0.0);
    Ok(PreparedAudio {
        source: Some(source),
        position: Some(position),
        duration_ms,
        cancel: None,
        download_finished: true,
    })
}

fn open_and_decode(
    client: &NetEaseClient,
    track_uri: &str,
    selection: AudioSelection,
    resolved: &StreamResolution,
    is_cancelled: CancelLoad,
    deadline: Instant,
    on_download_done: Option<Box<dyn FnOnce(DownloadOutcome) + Send>>,
) -> Result<PreparedAudio, AudioHttpError> {
    let stream = client.open_audio_stream_with_cache(
        &resolved.url,
        MAX_AUDIO_BYTES,
        (track_uri, selection, &resolved.tier),
        is_cancelled,
        deadline,
        on_download_done,
    )?;
    let cancel = stream.cancel.clone();
    match decode_stream(
        AudioStreamReader::Progressive(BufReader::new(stream.reader)),
        stream.byte_len,
        stream.hint.as_deref(),
        stream.mime_type.as_deref(),
    ) {
        Ok(source) => {
            let position = source.position_tracker();
            let duration_ms = source
                .total_duration()
                .map(|d| d.as_secs_f64() * 1000.0)
                .filter(|d| d.is_finite() && *d > 0.0);
            Ok(PreparedAudio {
                source: Some(source),
                position: Some(position),
                duration_ms,
                cancel: Some(cancel),
                download_finished: false,
            })
        }
        Err(e) => {
            cancel.cancel();
            Err(e.into())
        }
    }
}

/// Checks the disk audio cache first, then resolves the stream URL and opens a progressive decoder,
/// retrying once if a cached CDN URL failed.
pub(super) fn prepare_track_audio(
    client: &NetEaseClient,
    track_uri: &str,
    need_audio: bool,
    selection: AudioSelection,
    is_cancelled: CancelLoad,
    deadline: Instant,
    on_download_done: Option<Arc<dyn Fn(DownloadOutcome) + Send + Sync>>,
) -> Result<PreparedAudio, EngineError> {
    if is_cancelled() {
        return Err(EngineError::new(ErrorCode::Internal, "音频加载已取消"));
    }

    // A disk cache hit skips URL resolution and HTTP download.
    if let Some(cached) = client.lookup_cached_audio(track_uri, selection.quality) {
        if !need_audio {
            return Ok(PreparedAudio {
                source: None,
                position: None,
                duration_ms: None,
                cancel: None,
                download_finished: true,
            });
        }
        match open_cached_audio(&cached) {
            Ok(prepared) => return Ok(prepared),
            Err(err) => {
                warn!("cached audio decode failed for {track_uri}, falling back to stream: {err}");
                client.invalidate_audio_cache(track_uri);
            }
        }
    }

    if is_cancelled() {
        return Err(EngineError::new(ErrorCode::Internal, "音频加载已取消"));
    }

    let limits = RequestLimits { deadline: Some(deadline), cancelled: Some(is_cancelled.as_ref()) };
    let resolved = client.stream_url_with_tier(track_uri, selection, limits)?;
    if !need_audio {
        return Ok(PreparedAudio {
            source: None,
            position: None,
            duration_ms: None,
            cancel: None,
            download_finished: true,
        });
    }

    let make_cb = || -> Option<Box<dyn FnOnce(DownloadOutcome) + Send>> {
        on_download_done.as_ref().map(|cb| {
            let cb = Arc::clone(cb);
            Box::new(move |outcome| cb(outcome)) as Box<dyn FnOnce(DownloadOutcome) + Send>
        })
    };

    match open_and_decode(client, track_uri, selection, &resolved, Arc::clone(&is_cancelled), deadline, make_cb()) {
        Ok(prepared) => Ok(prepared),
        Err(AudioHttpError::Expired(first_err)) => {
            limits.remaining(PLAY_START_TIMEOUT)?;
            client.invalidate_stream_cache(track_uri, selection);
            let fresh = client.stream_url_with_tier(track_uri, selection, limits)?;
            if fresh.url == resolved.url {
                return Err(first_err);
            }
            open_and_decode(client, track_uri, selection, &fresh, is_cancelled, deadline, make_cb())
                .map_err(AudioHttpError::into_engine_error)
        }
        Err(AudioHttpError::Failed(error)) => Err(error),
    }
}

struct PublishedSync {
    position_ms: f64,
    wall_ms: f64,
    playing: bool,
    buffering: bool,
    can_previous: bool,
}

/// Native player manager.
pub struct PlayerManager {
    client: Arc<NetEaseClient>,
    stream_state: Option<StreamState>,
    active_stream_cancel: Option<StreamCancelHandle>,
    active_pos: Option<Arc<PositionTracker>>,
    last_sync: Option<PublishedSync>,
    queue: Vec<Track>,
    queue_index: usize,
    next_shuffle_index: Option<usize>,
    shuffle_history: Vec<usize>,
    current_track: Option<Track>,
    context_uri: String,
    context_href: String,
    playing: bool,
    loading: bool,
    load_seq: Arc<AtomicU64>,
    pending_seek_ms: Option<f64>,
    interrupted_position: Option<f64>,
    volume: f64,
    muted: bool,
    play_mode: PlayMode,
    liked: bool,
    position_ms: f64,
    play_started_at: Option<Instant>,
}

impl PlayerManager {
    /// Creates a new player manager.
    pub fn new(client: Arc<NetEaseClient>) -> Self {
        PlayerManager {
            client,
            stream_state: None,
            active_stream_cancel: None,
            active_pos: None,
            last_sync: None,
            queue: Vec::new(),
            queue_index: 0,
            next_shuffle_index: None,
            shuffle_history: Vec::new(),
            current_track: None,
            context_uri: String::new(),
            context_href: String::new(),
            playing: false,
            loading: false,
            load_seq: Arc::new(AtomicU64::new(0)),
            pending_seek_ms: None,
            interrupted_position: None,
            volume: 1.0,
            muted: false,
            play_mode: PlayMode::RepeatAll,
            liked: false,
            position_ms: 0.0,
            play_started_at: None,
        }
    }

    /// Returns whether an audio output sink is active.
    pub fn has_audio_sink(&self) -> bool {
        self.stream_state.is_some()
    }

    /// Opens the output device on the first playback request and reuses it across tracks.
    pub(super) fn ensure_audio_sink(&mut self) -> bool {
        if !self.has_audio_sink() {
            let Ok(handle) = DeviceSinkBuilder::open_default_sink() else {
                warn!("no audio output device available (running headless)");
                return false;
            };
            let player = RodioPlayer::connect_new(handle.mixer());
            self.stream_state = Some(StreamState { _handle: handle, player });
        }
        true
    }

    /// Returns the shared monotonic load generation counter for cancellation checks.
    pub fn load_seq(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.load_seq)
    }

    /// Returns the current queue length.
    pub fn queue_len(&self) -> usize {
        self.queue.len()
    }

    /// Returns the current track if any.
    pub fn current_track(&self) -> Option<&Track> {
        self.current_track.as_ref()
    }

    /// Returns the current context href.
    pub fn context_href(&self) -> &str {
        &self.context_href
    }

    /// Looks up a track by URI in the active playback queue without network requests.
    pub fn find_queued_track(&self, uri: &str) -> Option<Track> {
        self.queue.iter().find(|t| t.uri == uri).cloned()
    }

    /// Returns the active queue if `context_uri` matches and `track_uri` (if given) is in it.
    pub fn reusable_queue(&self, context_uri: &str, track_uri: Option<&str>) -> Option<Vec<Track>> {
        if self.context_uri != context_uri || self.queue.is_empty() {
            return None;
        }
        if let Some(t_uri) = track_uri {
            if !self.queue.iter().any(|t| t.uri == t_uri) {
                return None;
            }
        }
        Some(self.queue.clone())
    }

    fn cancel_active_stream(&mut self) {
        if let Some(cancel) = self.active_stream_cancel.take() {
            cancel.cancel();
        }
    }

    /// Cancels any in-flight track load or active audio stream and stops playback.
    pub fn cancel_pending_load(&mut self) -> u64 {
        self.cancel_active_stream();
        self.active_pos = None;
        if let Some(ref st) = self.stream_state {
            st.player.stop();
        }
        self.loading = false;
        self.pending_seek_ms = None;
        self.interrupted_position = None;
        self.load_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Forgets account-owned playback state while keeping the user's player settings.
    pub fn clear_session_state(&mut self) {
        self.cancel_pending_load();
        self.stream_state = None;
        self.queue.clear();
        self.queue_index = 0;
        self.next_shuffle_index = None;
        self.shuffle_history.clear();
        self.current_track = None;
        self.context_uri.clear();
        self.context_href.clear();
        self.playing = false;
        self.liked = false;
        self.position_ms = 0.0;
        self.play_started_at = None;
    }

    /// Prepares state for an asynchronous metadata + audio load (cold cache path).
    pub fn begin_pending_metadata(&mut self, context_uri: Option<&str>, context_href: String) -> u64 {
        let load_id = self.cancel_pending_load();
        if let Some(uri) = context_uri {
            self.context_uri = uri.to_string();
        } else {
            self.context_uri.clear();
        }
        self.context_href = context_href;
        self.playing = true;
        self.loading = true;
        self.position_ms = 0.0;
        self.play_started_at = None;
        load_id
    }

    /// Returns whether playback is currently waiting for track loading or network buffering.
    pub fn is_buffering(&self) -> bool {
        self.loading
            || (self.playing
                && self
                    .active_stream_cancel
                    .as_ref()
                    .is_some_and(StreamCancelHandle::is_buffering))
    }

    /// Current playback position in milliseconds.
    pub fn position_ms(&self) -> f64 {
        if self.loading {
            return self.pending_seek_ms.unwrap_or(0.0);
        }
        if let Some(ref tracker) = self.active_pos {
            return tracker.display_ms();
        }
        if self.playing {
            if let Some(started) = self.play_started_at {
                let elapsed = started.elapsed().as_millis() as f64;
                return self.position_ms + elapsed;
            }
        }
        self.position_ms
    }

    fn clamped_position_ms(&self) -> f64 {
        let pos = self.position_ms().max(0.0);
        let duration = self.current_track.as_ref().map_or(0.0, |t| t.duration_ms);
        if duration > 0.0 { pos.min(duration) } else { pos }
    }

    /// Records the last player snapshot published to the UI so `tick()` can detect drift.
    pub fn record_published(&mut self, state: &Player) {
        self.last_sync = Some(PublishedSync {
            position_ms: state.position_ms,
            wall_ms: state.at,
            playing: state.playing,
            buffering: state.buffering,
            can_previous: state.can_previous,
        });
    }

    /// Builds the `Player` state object.
    pub fn state(&self) -> Player {
        let (title, artist, album, artwork, track_uri, duration_ms) =
            if let Some(ref t) = self.current_track {
                (
                    t.name.clone(),
                    t.artists.clone(),
                    t.album.clone(),
                    t.image.clone(),
                    t.uri.clone(),
                    t.duration_ms,
                )
            } else {
                (String::new(), String::new(), String::new(), String::new(), String::new(), 0.0)
            };

        let position_ms = self.clamped_position_ms();
        let can_next = self.queue.len() > 1;
        let can_previous = self.queue.len() > 1 || position_ms > 3000.0;

        Player {
            title,
            artist,
            album,
            artwork,
            track_uri,
            context_href: self.context_href.clone(),
            playing: self.playing,
            buffering: self.is_buffering(),
            can_play: true,
            position_ms,
            duration_ms,
            at: now_millis(),
            play_mode: self.play_mode,
            quality: self.client.quality(),
            volume: self.volume,
            muted: self.muted,
            liked: self.liked,
            can_next,
            can_previous,
        }
    }

    /// Updates `self.liked` from the in-memory cache; returns true if the value changed.
    pub fn refresh_liked_from_cache(&mut self) -> bool {
        let Some(ref track) = self.current_track else {
            return false;
        };
        let (liked, _) = self.client.cached_track_liked(&track.uri);
        if liked != self.liked {
            self.liked = liked;
            return true;
        }
        false
    }

    /// Immediately updates player UI state, stops old audio, and returns a load ID
    /// for asynchronous stream preparation.
    pub fn begin_track_load(
        &mut self,
        track: Track,
        context_href: String,
        attempts: usize,
    ) -> SwitchPlan {
        let load_id = self.cancel_pending_load();
        let (liked, liked_needs_refresh) = self.client.cached_track_liked(&track.uri);
        self.liked = liked;
        self.current_track = Some(track.clone());
        self.context_href = context_href.clone();
        self.playing = true;
        self.loading = true;
        self.position_ms = 0.0;
        self.play_started_at = None;
        SwitchPlan::Load {
            load_id,
            track,
            context_href,
            attempts,
            liked_needs_refresh,
        }
    }

    /// Starts playing a single standalone track (clears context URI).
    pub fn start_single_track(&mut self, track: Track, context_href: String) -> SwitchPlan {
        self.context_uri.clear();
        self.next_shuffle_index = None;
        self.shuffle_history.clear();
        self.begin_track_load(track, context_href, 0)
    }

    /// Applies the prepared audio stream if `load_id` is still active.
    pub fn finish_track_load(&mut self, load_id: u64, prepared: PreparedAudio) -> bool {
        if self.load_seq.load(Ordering::Acquire) != load_id {
            if let Some(cancel) = prepared.cancel {
                cancel.cancel();
            }
            return false;
        }
        self.loading = false;
        self.interrupted_position = None;
        if let (Some(track), Some(decoded_ms)) = (self.current_track.as_mut(), prepared.duration_ms) {
            if track.duration_ms <= 0.0 && decoded_ms > 0.0 {
                track.duration_ms = decoded_ms;
            }
        }
        let seek_ms = self.pending_seek_ms.take();
        if let Some(ref mut st) = self.stream_state {
            st.player.stop();
            st.player.set_volume(if self.muted { 0.0 } else { self.volume as f32 });
            if self.playing {
                st.player.play();
            } else {
                st.player.pause();
            }
            self.active_pos = prepared.position;
            if let Some(source) = prepared.source {
                if let (Some(ms), Some(tracker)) = (seek_ms, self.active_pos.as_ref()) {
                    tracker.request_seek(ms);
                }
                st.player.append(source);
            }
            self.active_stream_cancel = prepared.cancel;
            self.position_ms = self
                .active_pos
                .as_ref()
                .map_or(seek_ms.unwrap_or(0.0), |pos| pos.ms());
        } else {
            if let Some(cancel) = prepared.cancel {
                cancel.cancel();
            }
            self.active_pos = None;
            self.position_ms = seek_ms.unwrap_or(0.0);
        }
        self.play_started_at = if self.playing { Some(Instant::now()) } else { None };
        true
    }

    /// Marks an active load as failed and pauses playback if `load_id` is still current.
    pub fn fail_track_load(&mut self, load_id: u64) -> bool {
        if self.load_seq.load(Ordering::Acquire) != load_id {
            return false;
        }
        self.loading = false;
        self.playing = false;
        self.pending_seek_ms = None;
        self.play_started_at = None;
        true
    }

    pub fn fail_audio_load(&mut self, load_id: u64) {
        let position = self.pending_seek_ms.unwrap_or(self.position_ms);
        if self.fail_track_load(load_id) && self.current_track.is_some() {
            self.position_ms = position;
            self.interrupted_position = Some(position);
        }
    }

    fn pick_shuffle_index(&self, len: usize) -> usize {
        if len <= 1 {
            return 0;
        }
        (self.queue_index + 1 + (now_millis() as usize % (len - 1))) % len
    }

    /// Computes and returns the URI of the next likely playable track for background audio prefetch.
    pub fn peek_upcoming_track_uri(&mut self) -> Option<String> {
        let len = self.queue.len();
        if len <= 1
            || self.play_mode == PlayMode::RepeatOne
            || self.client.cache().audio_limit_bytes() == 0
        {
            return None;
        }
        let has_marked_playable = self.queue.iter().any(|t| t.playable);
        let candidate = if self.play_mode == PlayMode::Shuffle {
            match self.next_shuffle_index {
                Some(idx) if idx < len && idx != self.queue_index => idx,
                _ => {
                    let picked = self.pick_shuffle_index(len);
                    self.next_shuffle_index = Some(picked);
                    picked
                }
            }
        } else {
            (self.queue_index + 1) % len
        };

        let mut idx = candidate;
        for _ in 0..len {
            if !has_marked_playable || self.queue[idx].playable {
                if !self.client.is_audio_cached(&self.queue[idx].uri) {
                    return Some(self.queue[idx].uri.clone());
                }
                return None;
            }
            idx = (idx + 1) % len;
        }
        None
    }

    /// Prepares a context (`playlist`, `album`, `artist`, `liked songs`) for playback.
    pub fn prepare_context(
        &mut self,
        context_uri: &str,
        track_uri: Option<&str>,
        tracks: Vec<Track>,
    ) -> Result<SwitchPlan, EngineError> {
        if tracks.is_empty() {
            return Err(EngineError::new(ErrorCode::NotFound, "列表为空，没有可播放的歌曲"));
        }

        let context_href = context_href_of(context_uri);
        let start_index = if let Some(t_uri) = track_uri {
            tracks.iter().position(|t| t.uri == t_uri).unwrap_or(0)
        } else {
            0
        };

        self.context_uri = context_uri.to_string();
        self.queue = tracks;
        self.queue_index = start_index;
        self.next_shuffle_index = None;
        self.shuffle_history.clear();

        if track_uri.is_some() {
            let track_to_play = self.queue[start_index].clone();
            Ok(self.begin_track_load(track_to_play, context_href, 0))
        } else {
            let has_marked_playable = self.queue.iter().skip(start_index).any(|t| t.playable);
            let Some(idx) = (start_index..self.queue.len())
                .find(|&i| !has_marked_playable || self.queue[i].playable)
            else {
                return Err(EngineError::new(ErrorCode::NotFound, "没有可播放的歌曲（可能需要 VIP）"));
            };
            self.queue_index = idx;
            let track = self.queue[idx].clone();
            Ok(self.begin_track_load(track, context_href, idx - start_index))
        }
    }

    /// Plays a given track synchronously (used by tests or direct callers).
    pub fn play_track(&mut self, track: Track, context_href: String) -> Result<(), EngineError> {
        let plan = self.start_single_track(track.clone(), context_href);
        let SwitchPlan::Load { load_id, .. } = plan else {
            return Ok(());
        };
        let need_audio = self.ensure_audio_sink();
        match prepare_track_audio(&self.client, &track.uri, need_audio, self.client.audio_selection(), Arc::new(|| false), Instant::now() + PLAY_START_TIMEOUT, None) {
            Ok(prepared) => {
                self.finish_track_load(load_id, prepared);
                Ok(())
            }
            Err(err) => {
                self.fail_track_load(load_id);
                Err(err)
            }
        }
    }

    /// Plays a context synchronously (used by direct callers).
    pub fn play_context(
        &mut self,
        context_uri: &str,
        track_uri: Option<&str>,
        tracks: Vec<Track>,
    ) -> Result<(), EngineError> {
        let plan = self.prepare_context(context_uri, track_uri, tracks)?;
        let SwitchPlan::Load { load_id, mut track, context_href, mut attempts, .. } = plan else {
            return Ok(());
        };
        let need_audio = self.ensure_audio_sink();
        let mut active_id = load_id;
        let deadline = Instant::now() + PLAY_START_TIMEOUT;
        loop {
            match prepare_track_audio(&self.client, &track.uri, need_audio, self.client.audio_selection(), Arc::new(|| false), deadline, None) {
                Ok(prepared) => {
                    self.finish_track_load(active_id, prepared);
                    return Ok(());
                }
                Err(e) => {
                    warn!("skip unplayable track: {e}");
                    let stop_retry = e.code != ErrorCode::NotFound || track_uri.is_some() || Instant::now() >= deadline;
                    if stop_retry {
                        self.fail_track_load(active_id);
                        return Err(e);
                    }
                    match self.advance_next_after_failure(attempts, context_href.clone()) {
                        Ok(SwitchPlan::Load { load_id: next_id, track: next_track, attempts: next_attempts, .. }) => {
                            active_id = next_id;
                            track = next_track;
                            attempts = next_attempts;
                        }
                        Ok(SwitchPlan::Paused) => return Ok(()),
                        Err(_) => {
                            self.fail_track_load(active_id);
                            return Err(e);
                        }
                    }
                }
            }
        }
    }

    /// Toggles play / pause.
    pub fn toggle(&mut self) -> Result<(), EngineError> {
        if self.playing {
            self.pause()
        } else {
            self.play()
        }
    }

    /// Resumes playback.
    pub fn play(&mut self) -> Result<(), EngineError> {
        if self.current_track.is_none() && !self.loading {
            return Ok(());
        }
        if let Some(ref st) = self.stream_state {
            if !self.loading {
                st.player.play();
            }
        }
        self.playing = true;
        if !self.loading {
            self.play_started_at = Some(Instant::now());
        }
        Ok(())
    }

    /// Pauses playback.
    pub fn pause(&mut self) -> Result<(), EngineError> {
        self.position_ms = self.position_ms();
        self.play_started_at = None;
        self.playing = false;
        if let Some(ref st) = self.stream_state {
            st.player.pause();
        }
        Ok(())
    }

    /// Computes and begins loading the next track in the queue.
    pub fn prepare_next(&mut self) -> Result<SwitchPlan, EngineError> {
        if self.queue.is_empty() {
            return Ok(SwitchPlan::Paused);
        }
        let len = self.queue.len();
        let prev_index = self.queue_index;
        let is_shuffle = self.play_mode == PlayMode::Shuffle;
        let start_next = if is_shuffle {
            self.next_shuffle_index
                .take()
                .filter(|&idx| idx < len && (len == 1 || idx != self.queue_index))
                .unwrap_or_else(|| self.pick_shuffle_index(len))
        } else {
            (self.queue_index + 1) % len
        };

        let plan = self.find_next_playable_load(start_next, 0, self.context_href.clone())?;
        if is_shuffle && len > 1 && self.queue_index != prev_index {
            if self.shuffle_history.len() >= 64 {
                self.shuffle_history.remove(0);
            }
            self.shuffle_history.push(prev_index);
        }
        Ok(plan)
    }

    /// Advances to the next candidate track after an unplayable track failed to load.
    pub fn advance_next_after_failure(&mut self, prev_attempts: usize, context_href: String) -> Result<SwitchPlan, EngineError> {
        if self.queue.is_empty() {
            self.pause()?;
            return Err(EngineError::new(ErrorCode::NotFound, "列表中没有可播放的歌曲（可能需要 VIP）"));
        }
        let len = self.queue.len();
        let next_idx = (self.queue_index + 1) % len;
        let next_attempts = prev_attempts + 1;
        if next_attempts >= len {
            self.pause()?;
            return Err(EngineError::new(ErrorCode::NotFound, "列表中没有可播放的歌曲（可能需要 VIP）"));
        }
        self.find_next_playable_load(next_idx, next_attempts, context_href)
    }

    fn find_next_playable_load(
        &mut self,
        start_idx: usize,
        start_attempts: usize,
        context_href: String,
    ) -> Result<SwitchPlan, EngineError> {
        let len = self.queue.len();
        let has_marked_playable = self.queue.iter().any(|t| t.playable);
        let mut idx = start_idx;
        let mut attempts = start_attempts;
        while attempts < len {
            if has_marked_playable && !self.queue[idx].playable {
                idx = (idx + 1) % len;
                attempts += 1;
                continue;
            }
            self.queue_index = idx;
            let track = self.queue[idx].clone();
            return Ok(self.begin_track_load(track, context_href, attempts));
        }
        self.pause()?;
        Err(EngineError::new(ErrorCode::NotFound, "列表中没有可播放的歌曲（可能需要 VIP）"))
    }

    /// Prepares going to the previous track or rewinding to the beginning.
    pub fn prepare_previous(&mut self) -> Result<SwitchPlan, EngineError> {
        if self.position_ms() > 3000.0 {
            self.seek(0.0)?;
            return Ok(SwitchPlan::Paused);
        }
        if self.queue.is_empty() {
            return Ok(SwitchPlan::Paused);
        }
        let len = self.queue.len();
        let has_marked_playable = self.queue.iter().any(|t| t.playable);
        let from_history = if self.play_mode == PlayMode::Shuffle {
            let mut found = None;
            while let Some(idx) = self.shuffle_history.pop() {
                if idx < len && (len == 1 || idx != self.queue_index) && (!has_marked_playable || self.queue[idx].playable) {
                    found = Some(idx);
                    break;
                }
            }
            found
        } else {
            None
        };
        let prev_idx = from_history.unwrap_or_else(|| (self.queue_index + len - 1) % len);

        self.queue_index = prev_idx;
        let track = self.queue[prev_idx].clone();
        Ok(self.begin_track_load(track, self.context_href.clone(), 0))
    }

    /// Seeks to a position in milliseconds.
    pub fn seek(&mut self, ms: f64) -> Result<(), EngineError> {
        let Some(track) = &self.current_track else {
            return Ok(());
        };
        if !ms.is_finite() {
            return Err(EngineError::new(ErrorCode::Shape, "无效的播放位置"));
        }
        let ms = if track.duration_ms > 0.0 {
            ms.clamp(0.0, track.duration_ms)
        } else {
            ms.max(0.0)
        };
        if self.loading {
            self.pending_seek_ms = Some(ms);
            self.position_ms = ms;
            return Ok(());
        }
        if let Some(tracker) = self.active_pos.as_ref() {
            tracker.request_seek(ms);
        }
        if self.interrupted_position.is_some() {
            self.interrupted_position = Some(ms);
        }
        self.position_ms = ms;
        if self.playing {
            self.play_started_at = Some(Instant::now());
        }
        Ok(())
    }

    /// Sets volume (0.0 to 1.0).
    pub fn set_volume(&mut self, volume: f64) -> Result<(), EngineError> {
        let vol = volume.clamp(0.0, 1.0);
        self.volume = vol;
        self.muted = vol == 0.0;
        if let Some(ref st) = self.stream_state {
            st.player.set_volume(if self.muted { 0.0 } else { vol as f32 });
        }
        Ok(())
    }

    /// Sets muted state.
    pub fn set_muted(&mut self, muted: bool) -> Result<(), EngineError> {
        self.muted = muted;
        if let Some(ref st) = self.stream_state {
            st.player.set_volume(if muted { 0.0 } else { self.volume as f32 });
        }
        Ok(())
    }

    /// Sets the playback mode.
    pub fn set_play_mode(&mut self, mode: PlayMode) -> Result<(), EngineError> {
        self.play_mode = mode;
        if mode != PlayMode::Shuffle {
            self.next_shuffle_index = None;
            self.shuffle_history.clear();
        }
        Ok(())
    }

    /// Sets the preferred audio quality and reloads the current track if one is loaded.
    pub fn set_quality(&mut self, quality: AudioQuality) -> Option<SwitchPlan> {
        if !self.client.set_quality(quality) {
            return None;
        }
        let track = self.current_track.clone()?;
        let pos = self.position_ms();
        let was_playing = self.playing;
        let plan = self.begin_track_load(track, self.context_href.clone(), 0);
        self.playing = was_playing;
        if pos > 500.0 {
            self.pending_seek_ms = Some(pos);
            self.position_ms = pos;
        }
        Some(plan)
    }

    /// Applies a confirmed like only when the affected track is still current.
    pub fn set_liked_state(&mut self, uri: &str, on: bool) {
        if self.current_track.as_ref().is_some_and(|track| track.uri == uri) {
            self.liked = on;
        }
    }

    /// Reloads an interrupted stream and seeks back to the last decoded position.
    pub fn retry_interrupted_stream(&mut self) -> Option<SwitchPlan> {
        let previous = self.interrupted_position?;
        let track = self.current_track.clone()?;
        let plan = self.begin_track_load(track, self.context_href.clone(), 0);
        self.pending_seek_ms = Some(previous);
        self.interrupted_position = Some(previous);
        Some(plan)
    }

    /// Cancels a startup that exceeded its deadline.
    pub fn expire_track_load(&mut self, load_id: u64, audio: bool) {
        if self.load_seq.load(Ordering::Acquire) != load_id {
            return;
        }
        if audio {
            self.fail_audio_load(load_id);
        } else {
            self.fail_track_load(load_id);
        }
        self.load_seq.fetch_add(1, Ordering::AcqRel);
    }

    /// Ticks the player state, reporting whether playback ended, repeated, or drifted.
    /// Returns whether `tick()` needs periodic polling right now.
    pub fn needs_tick(&self) -> bool {
        self.playing || self.loading || self.active_stream_cancel.is_some()
    }

    pub fn tick(&mut self) -> TickAction {
        if let Some(error) = self.active_stream_cancel.as_ref().and_then(StreamCancelHandle::download_error) {
            let position = self.active_pos.as_ref().map_or(self.position_ms, |tracker| tracker.ms());
            self.cancel_pending_load();
            self.playing = false;
            self.play_started_at = None;
            self.position_ms = position;
            self.interrupted_position = Some(position);
            return TickAction::StreamFailed(error);
        }
        if !self.playing || self.loading {
            return TickAction::None;
        }
        let ended = if let Some(ref st) = self.stream_state {
            if self.active_pos.is_some() {
                st.player.empty()
            } else if let Some(ref t) = self.current_track {
                self.position_ms() >= t.duration_ms && t.duration_ms > 0.0
            } else {
                false
            }
        } else if let Some(ref t) = self.current_track {
            self.position_ms() >= t.duration_ms && t.duration_ms > 0.0
        } else {
            false
        };

        if ended {
            if self.play_mode == PlayMode::RepeatOne {
                return TickAction::ReplayCurrent;
            }
            return TickAction::Ended;
        }

        let buffering = self.is_buffering();
        let actual = self.clamped_position_ms();
        let can_previous = self.queue.len() > 1 || actual > 3000.0;
        if let Some(ref sync) = self.last_sync {
            if sync.buffering != buffering || sync.can_previous != can_previous {
                return TickAction::Changed;
            }
            let duration = self.current_track.as_ref().map_or(0.0, |t| t.duration_ms);
            let expected = if sync.playing && !sync.buffering {
                let elapsed = (now_millis() - sync.wall_ms).max(0.0);
                let raw = sync.position_ms + elapsed;
                if duration > 0.0 { raw.min(duration) } else { raw }
            } else {
                sync.position_ms
            };
            if (actual - expected).abs() >= POSITION_DRIFT_MS {
                return TickAction::Changed;
            }
        }
        TickAction::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_tap_resumes_on_complete_frames_after_listeners_change() {
        // The stereo average encodes the frame index, so mispaired channels are visible.
        let samples: Vec<_> = (0..3_000).flat_map(|i| {
            let value = i as f32 / 16384.0;
            [3.0 * value, -value]
        }).collect();
        let pcm = rodio::buffer::SamplesBuffer::new(
            NonZeroU16::new(2).unwrap(),
            NonZeroU32::new(48_000).unwrap(),
            samples,
        );
        let (tap, _) = tokio::sync::broadcast::channel(4);
        let mut source = MeteredSource::new(pcm, tap.clone());
        for _ in 0..101 {
            source.next().unwrap();
        }
        for _ in 0..2 {
            let mut rx = tap.subscribe();
            let first_possible_frame = source.samples_since_base.div_ceil(2);
            let chunk = loop {
                source.next().unwrap();
                if let Ok(chunk) = rx.try_recv() {
                    break chunk;
                }
            };
            let first = (chunk.0[0] * 16384.0) as u64;
            assert!((first_possible_frame..=first_possible_frame + POSITION_SYNC_SAMPLES / 2).contains(&first));
            for (i, sample) in chunk.0.iter().enumerate() {
                assert_eq!(*sample * 16384.0, (first + i as u64) as f32);
            }
            drop(rx);
            for _ in 0..POSITION_SYNC_SAMPLES + 1 {
                source.next().unwrap();
            }
        }
    }

    #[test]
    fn metered_audio_seeks_forward_and_backward() {
        // One second of 8 kHz mono PCM, with a different level in each half.
        let mut wav = Vec::from(&b"RIFF\xA4\x3E\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x40\x1F\x00\x00\x80\x3E\x00\x00\x02\x00\x10\x00data\x80\x3E\x00\x00"[..]);
        for sample in [8_192_i16, -8_192] {
            for _ in 0..4_000 {
                wav.extend_from_slice(&sample.to_le_bytes());
            }
        }
        let mut source = decode_audio(wav).unwrap();
        let tracker = source.position_tracker();
        assert_eq!(tracker.ms(), 0.0);

        // Consume 512 samples (64 ms at 8 kHz mono) and verify tracked position advances.
        assert!(source.next().unwrap() > 0.0);
        for _ in 1..512 {
            source.next().unwrap();
        }
        assert!((tracker.ms() - 64.0).abs() < 1.0, "expected ~64ms, got {}", tracker.ms());

        source.try_seek(Duration::from_millis(750)).unwrap();
        assert!((tracker.ms() - 750.0).abs() < 1.0, "expected ~750ms, got {}", tracker.ms());
        assert!(source.next().unwrap() < 0.0);

        source.try_seek(Duration::from_millis(250)).unwrap();
        assert!((tracker.ms() - 250.0).abs() < 1.0, "expected ~250ms, got {}", tracker.ms());
        assert!(source.next().unwrap() > 0.0);

        // Seeking past the track's total duration clamps tracked position to the end.
        source.try_seek(Duration::from_millis(5_000)).unwrap();
        assert!((tracker.ms() - 1_000.0).abs() < 1.0, "expected ~1000ms, got {}", tracker.ms());
    }

    #[test]
    fn queued_seek_applies_only_the_latest_position_on_the_audio_source() {
        let mut wav = Vec::from(&b"RIFF\xA4\x3E\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x40\x1F\x00\x00\x80\x3E\x00\x00\x02\x00\x10\x00data\x80\x3E\x00\x00"[..]);
        for sample in [8_192_i16, -8_192] {
            for _ in 0..4_000 {
                wav.extend_from_slice(&sample.to_le_bytes());
            }
        }
        let mut source = decode_audio(wav).unwrap();
        let tracker = source.position_tracker();
        tracker.request_seek(200.0);
        tracker.request_seek(750.0);
        assert_eq!(tracker.display_ms(), 750.0);
        assert_eq!(tracker.ms(), 0.0);
        assert!(source.next().unwrap() < 0.0);
        assert!((tracker.ms() - 750.0).abs() < 1.0);
    }

    #[test]
    fn audio_body_reader_allows_tracks_larger_than_default_limit() {
        use std::io::Read;

        let eleven_mb = 11 * 1024 * 1024;

        // Verify that a 10MB limit produces the exact error reported by the user:
        let limited_body = ureq::Body::builder().reader(std::io::repeat(42).take(eleven_mb));
        let err = limited_body
            .into_with_config()
            .limit(10 * 1024 * 1024)
            .read_to_vec()
            .unwrap_err();
        assert!(err.to_string().contains("the response body is larger than request limit: 10485760"));

        // Verify that with MAX_AUDIO_BYTES, large tracks read successfully:
        let audio_body = ureq::Body::builder().reader(std::io::repeat(42).take(eleven_mb));
        let bytes = audio_body
            .into_with_config()
            .limit(MAX_AUDIO_BYTES)
            .read_to_vec()
            .expect("should read audio bodies larger than 10MB");

        assert_eq!(bytes.len(), eleven_mb as usize);
    }

    #[test]
    fn loading_state_defers_seek_prevents_premature_tick_and_reuses_queue() {
        let data = std::env::temp_dir().join(format!("nsh-music-player-loading-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let client = Arc::new(NetEaseClient::new(&data));
        let mut manager = PlayerManager::new(client);

        let tracks = vec![
            Track {
                uri: "netease:track:1".to_string(),
                name: "One".to_string(),
                duration_ms: 1000.0,
                playable: true,
                ..Track::default()
            },
            Track {
                uri: "netease:track:2".to_string(),
                name: "Two".to_string(),
                duration_ms: 2000.0,
                playable: false,
                ..Track::default()
            },
            Track {
                uri: "netease:track:3".to_string(),
                name: "Three".to_string(),
                duration_ms: 3000.0,
                playable: true,
                ..Track::default()
            },
        ];

        let plan = manager
            .prepare_context("netease:playlist:99", Some("netease:track:1"), tracks)
            .unwrap();
        let SwitchPlan::Load { load_id, track, .. } = plan else {
            panic!("expected SwitchPlan::Load");
        };
        assert_eq!(track.uri, "netease:track:1");
        assert!(manager.loading);
        assert!(manager.playing);
        // While loading, tick must not treat an empty sink or zero progress as ended.
        assert_eq!(manager.tick(), TickAction::None);

        // Seeking while loading records a pending seek instead of failing.
        manager.seek(500.0).unwrap();
        assert_eq!(manager.position_ms(), 500.0);

        // Finishing the load clears loading and preserves pending seek position.
        assert!(manager.finish_track_load(
            load_id,
            PreparedAudio {
                source: None,
                position: None,
                duration_ms: None,
                cancel: None,
                download_finished: true,
            }
        ));
        assert!(!manager.loading);
        assert_eq!(manager.pending_seek_ms, None);

        // Reusable queue matches current context without network re-fetch.
        assert!(manager.reusable_queue("netease:playlist:99", Some("netease:track:3")).is_some());
        assert!(manager.reusable_queue("netease:playlist:99", Some("netease:track:999")).is_none());

        // Upcoming track skips unplayable track 2 and picks track 3 for prefetch.
        assert_eq!(manager.peek_upcoming_track_uri(), Some("netease:track:3".to_string()));

        // Next skips unplayable track 2 and immediately selects track 3.
        let next_plan = manager.prepare_next().unwrap();
        let SwitchPlan::Load { track: next_track, .. } = next_plan else {
            panic!("expected next track load");
        };
        assert_eq!(next_track.uri, "netease:track:3");

        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn play_modes_cycle_wrap_replay_and_shuffle_history() {
        let data = std::env::temp_dir().join(format!("nsh-music-play-modes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let client = Arc::new(NetEaseClient::new(&data));
        let mut manager = PlayerManager::new(client);

        let tracks = (1..=4)
            .map(|i| Track {
                uri: format!("netease:track:{i}"),
                name: format!("Track {i}"),
                duration_ms: 10_000.0,
                playable: true,
                ..Track::default()
            })
            .collect();

        let empty_audio = || PreparedAudio {
            source: None,
            position: None,
            duration_ms: None,
            cancel: None,
            download_finished: true,
        };

        let SwitchPlan::Load { load_id, .. } = manager
            .prepare_context("netease:playlist:1", Some("netease:track:4"), tracks)
            .unwrap()
        else {
            panic!("expected SwitchPlan::Load");
        };
        manager.finish_track_load(load_id, empty_audio());
        assert_eq!(manager.state().play_mode, PlayMode::RepeatAll);
        assert!(manager.state().can_next);
        assert!(manager.state().can_previous);

        // RepeatAll wraps around from the last track to the first, and back again on Previous.
        let SwitchPlan::Load { load_id, track, .. } = manager.prepare_next().unwrap() else {
            panic!("expected wrap to first track");
        };
        assert_eq!(track.uri, "netease:track:1");
        manager.finish_track_load(load_id, empty_audio());
        let SwitchPlan::Load { load_id, track, .. } = manager.prepare_previous().unwrap() else {
            panic!("expected wrap to last track");
        };
        assert_eq!(track.uri, "netease:track:4");
        manager.finish_track_load(load_id, empty_audio());

        // RepeatOne replays on tick() end, while manual Next still advances.
        manager.set_play_mode(PlayMode::RepeatOne).unwrap();
        manager.position_ms = 10_000.0;
        manager.stream_state = None;
        assert_eq!(manager.tick(), TickAction::ReplayCurrent);
        let SwitchPlan::Load { load_id, track, .. } = manager.prepare_next().unwrap() else {
            panic!("expected manual next in RepeatOne");
        };
        assert_eq!(track.uri, "netease:track:1");
        manager.finish_track_load(load_id, empty_audio());

        // Shuffle records history so Previous returns to the previous track.
        manager.set_play_mode(PlayMode::Shuffle).unwrap();
        let SwitchPlan::Load { load_id, track: shuffled, .. } = manager.prepare_next().unwrap() else {
            panic!("expected shuffled next");
        };
        assert_ne!(shuffled.uri, "netease:track:1");
        manager.finish_track_load(load_id, empty_audio());
        let SwitchPlan::Load { track: back, .. } = manager.prepare_previous().unwrap() else {
            panic!("expected previous from shuffle history");
        };
        assert_eq!(back.uri, "netease:track:1");

        // Switching away from Shuffle clears shuffle history.
        manager.set_play_mode(PlayMode::RepeatAll).unwrap();
        assert!(manager.shuffle_history.is_empty());

        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn track_switch_resets_position_populates_missing_duration_and_detects_drift() {
        let data = std::env::temp_dir().join(format!("nsh-music-progress-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let client = Arc::new(NetEaseClient::new(&data));
        let mut manager = PlayerManager::new(client);
        manager.stream_state = None;

        let tracks = vec![
            Track {
                uri: "netease:track:10".to_string(),
                name: "First".to_string(),
                duration_ms: 180_000.0,
                playable: true,
                ..Track::default()
            },
            Track {
                uri: "netease:track:20".to_string(),
                name: "Second".to_string(),
                duration_ms: 0.0,
                playable: true,
                ..Track::default()
            },
        ];

        // While loading track 1, buffering is true and position stays at 0.
        let SwitchPlan::Load { load_id, .. } = manager
            .prepare_context("netease:playlist:7", Some("netease:track:10"), tracks)
            .unwrap()
        else {
            panic!("expected SwitchPlan::Load");
        };
        let loading_state = manager.state();
        assert!(loading_state.playing);
        assert!(loading_state.buffering);
        assert_eq!(loading_state.position_ms, 0.0);

        // Simulate track 1 reaching the end (180s).
        let tracker1 = Arc::new(PositionTracker::new());
        manager.finish_track_load(
            load_id,
            PreparedAudio {
                source: None,
                position: Some(Arc::clone(&tracker1)),
                duration_ms: Some(180_000.0),
                cancel: None,
                download_finished: true,
            },
        );
        manager.active_pos = Some(Arc::clone(&tracker1));
        tracker1.set_us(180_000_000);
        assert_eq!(manager.position_ms(), 180_000.0);

        // Advance to track 2 (which has missing metadata duration): new tracker starts at 0,
        // never inheriting track 1's 180s position, and decoder duration fills in the 0 metadata.
        let SwitchPlan::Load { load_id: load2, .. } = manager.prepare_next().unwrap() else {
            panic!("expected second track load");
        };
        assert!(manager.state().buffering);
        assert_eq!(manager.state().position_ms, 0.0);

        let tracker2 = Arc::new(PositionTracker::new());
        manager.finish_track_load(
            load2,
            PreparedAudio {
                source: None,
                position: Some(Arc::clone(&tracker2)),
                duration_ms: Some(210_000.0),
                cancel: None,
                download_finished: true,
            },
        );
        manager.active_pos = Some(Arc::clone(&tracker2));
        let started = manager.state();
        assert!(!started.buffering);
        assert_eq!(started.position_ms, 0.0);
        assert_eq!(started.duration_ms, 210_000.0);
        manager.record_published(&started);

        // Without drift, tick() stays quiet.
        assert_eq!(manager.tick(), TickAction::None);

        // Simulate wall clock moving 2s ahead while decoder stayed at 0 (stall / wake from sleep).
        if let Some(ref mut sync) = manager.last_sync {
            sync.wall_ms -= 2_000.0;
        }
        assert_eq!(manager.tick(), TickAction::Changed);

        // Publishing the resynced snapshot clears the drift condition.
        let resynced = manager.state();
        manager.record_published(&resynced);
        assert_eq!(manager.tick(), TickAction::None);

        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn cached_audio_plays_offline_and_respects_prefetch_rules() {
        use crate::music::cache::{CacheStore, CommitAudioRequest};

        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("native crate lives under the repository root")
            .join("target/agents/tmp")
            .join(format!("player-audio-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let data = base.join("data");
        let cache_dir = base.join("cache");
        std::fs::create_dir_all(&data).unwrap();

        let cache = CacheStore::open(&cache_dir);
        let client = Arc::new(NetEaseClient::new_with_cache(&data, Arc::clone(&cache)));
        let active_quality = client.quality();

        let mut wav = Vec::from(&b"RIFF\xA4\x3E\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x40\x1F\x00\x00\x80\x3E\x00\x00\x02\x00\x10\x00data\x80\x3E\x00\x00"[..]);
        for sample in [4_096_i16, -4_096] {
            for _ in 0..4_000 {
                wav.extend_from_slice(&sample.to_le_bytes());
            }
        }
        let part = cache.begin_audio_part("101", active_quality, "test").unwrap();
        let part_path = part.path().to_path_buf();
        std::fs::write(&part_path, &wav).unwrap();
        cache
            .commit_audio(
                part,
                CommitAudioRequest {
                    track_id: "101".to_string(),
                    requested_quality: active_quality,
                    actual_tier: "exhigh".to_string(),
                    ext: "wav".to_string(),
                    mime_type: "audio/wav".to_string(),
                    part_path,
                    byte_len: wav.len() as u64,
                    clear_gen: cache.audio_clear_gen(),
                },
            )
            .unwrap();

        // Offline unauthenticated client must resolve and decode track 101 solely from disk.
        let prepared = prepare_track_audio(&client, "netease:track:101", true, client.audio_selection(), Arc::new(|| false), Instant::now() + PLAY_START_TIMEOUT, None).unwrap();
        assert!(prepared.download_finished);
        assert!(prepared.cancel.is_none());
        let mut src = prepared.source.unwrap();
        assert!((prepared.duration_ms.unwrap() - 1000.0).abs() < 5.0);
        src.try_seek(Duration::from_millis(500)).unwrap();

        // Different requested quality does not match the cached Exhigh entry.
        assert!(client.set_quality(AudioQuality::Lossless));
        assert!(client.lookup_cached_audio("netease:track:101", client.quality()).is_none());
        assert!(client.set_quality(active_quality));
        assert!(client.lookup_cached_audio("netease:track:101", client.quality()).is_some());

        // Prefetch skips already-cached track 101 and honors RepeatOne.
        let mut manager = PlayerManager::new(Arc::clone(&client));
        let tracks = vec![
            Track {
                uri: "netease:track:100".to_string(),
                name: "Start".to_string(),
                playable: true,
                ..Track::default()
            },
            Track {
                uri: "netease:track:101".to_string(),
                name: "Cached".to_string(),
                playable: true,
                ..Track::default()
            },
            Track {
                uri: "netease:track:102".to_string(),
                name: "Uncached".to_string(),
                playable: true,
                ..Track::default()
            },
        ];
        let _ = manager
            .prepare_context("netease:playlist:9", Some("netease:track:100"), tracks)
            .unwrap();
        assert_eq!(manager.peek_upcoming_track_uri(), None);

        let _ = manager.prepare_next().unwrap();
        assert_eq!(manager.peek_upcoming_track_uri(), Some("netease:track:102".to_string()));
        manager.set_play_mode(PlayMode::RepeatOne).unwrap();
        assert_eq!(manager.peek_upcoming_track_uri(), None);

        let _ = std::fs::remove_dir_all(base);
    }
}
