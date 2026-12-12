//! NetEase Cloud Music HTTP API client, EAPI requests, session storage, and QR code login.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{
    crypto::eapi_encrypt,
    http::{API_TIMEOUT, PLAY_START_TIMEOUT, AudioHttpError, RequestLimits, RequestSlots, allowed_audio_url,
        http_error, open_audio_response, timeout_error, transport_error},
};
use crate::music::{
    cache::{
        CacheStore, CommitAudioRequest, DAILY_PLAYLIST_URI, GLOBAL_SCOPE, LIKED_COLLECTION_URI,
        MetaKind, MetaRecord, SIGNED_OUT_SCOPE, Singleflight, now_epoch_ms,
    },
    command::CommandOutput,
    model::{
        AudioQuality, CacheEntryKind, Collection, EngineError, ErrorCode, Header, Home, Item,
        Library, LyricLine, Lyrics, Me, SearchResults, Section, Track,
    },
};

const SITE: &str = "https://music.163.com";
const EAPI: &str = "https://interfacepc.music.163.com";
const UA: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15";
const EAPI_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) Safari/537.36 Chrome/91.0.4472.164 NeteaseMusicDesktop/3.1.17.204416";
// Keep cookie names such as MUSIC_U and __csrf intact, as encodeURIComponent does.
const EAPI_COOKIE_ENCODING: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~')
    .remove(b'*').remove(b'\'').remove(b'(').remove(b')');
const COOKIE_NAMES: [&str; 3] = ["MUSIC_U", "__csrf", "NMTID"];
const PROFILE_TTL: Duration = Duration::from_secs(600);
const LIKED_TTL: Duration = Duration::from_secs(300);
const TRACK_MEMORY_TTL: Duration = Duration::from_secs(600);
const STREAM_TTL: Duration = Duration::from_secs(600);
const TRACK_CACHE_MAX: usize = 2000;
const STREAM_PREBUFFER_BYTES: usize = 32 * 1024;
const STREAM_CHUNK_BYTES: usize = 32 * 1024;
const STREAM_MEMORY_BYTES: usize = 256 * 1024;
const PLAYLIST_PREVIEW_LIMIT: usize = 1000;
const SONG_DETAIL_BATCH: usize = 400;
const SONG_DETAIL_CONCURRENCY: usize = 4;
const MAX_AUDIO_CACHE_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// A stored NetEase user profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetEaseProfile {
    /// NetEase numeric user ID as string.
    pub id: String,
    /// User display name.
    pub name: String,
    /// User avatar URL.
    pub avatar_url: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredSession {
    cookies: HashMap<String, String>,
    device_id: String,
    profile: Option<NetEaseProfile>,
}

#[derive(Default)]
pub(super) struct QrAttempt {
    cookies: Mutex<HashMap<String, String>>,
}

pub(super) struct QrLogin {
    pub unikey: String,
    pub image: String,
    pub text: String,
}

pub(super) struct QrCredentials {
    cookies: HashMap<String, String>,
    profile: NetEaseProfile,
}

/// Status returned when polling QR code login.
pub(super) enum QrPollResult {
    /// QR code expired (800).
    Expired,
    /// Waiting for user to scan (801).
    WaitingScan,
    /// Scanned by phone, waiting for user confirmation (802).
    ScannedWaitingConfirm,
    /// Login succeeded (803).
    Success(QrCredentials),
}

struct LikedCache {
    uid: String,
    ids: Vec<String>,
    id_set: HashSet<String>,
    fetched_at_ms: i64,
    at: Instant,
}

/// Resolved audio stream URL paired with the quality tier returned by NetEase.
#[derive(Debug, Clone)]
pub struct StreamResolution {
    pub url: String,
    pub tier: String,
}

#[derive(Clone, Copy)]
pub(super) struct AudioSelection {
    generation: u64,
    pub quality: AudioQuality,
    pub clear_gen: u64,
}

type StreamKey = (u64, u64, AudioQuality);
type MetadataKey = (String, MetaKind, String, u64, u64, u64);
pub(super) type CancelLoad = Arc<dyn Fn() -> bool + Send + Sync>;

pub(super) enum DownloadOutcome {
    Complete,
    Failed(EngineError),
    Cancelled,
}

trait StreamIo: Read + Write + Seek {}
impl<T: Read + Write + Seek> StreamIo for T {}

enum StreamStorage {
    CacheFile(fs::File),
    Spool(tempfile::SpooledTempFile),
}

impl StreamStorage {
    fn io(&mut self) -> &mut dyn StreamIo {
        match self {
            Self::CacheFile(file) => file,
            Self::Spool(spool) => spool,
        }
    }
}

struct StreamBufferInner {
    data: Option<StreamStorage>,
    downloaded: u64,
    eof: bool,
    error: Option<EngineError>,
    total_len: Option<u64>,
}

struct StreamBuffer {
    inner: Mutex<StreamBufferInner>,
    directory: PathBuf,
    cvar: Condvar,
    /// True while a reader is blocked waiting for more bytes from the HTTP download thread.
    stalled: AtomicBool,
}

struct StallGuard<'a>(&'a AtomicBool);

impl Drop for StallGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl StreamBuffer {
    fn new(total_len: Option<u64>, directory: PathBuf, cache_file: Option<fs::File>) -> Arc<Self> {
        let data = cache_file.map_or_else(
            || StreamStorage::Spool(tempfile::spooled_tempfile_in(STREAM_MEMORY_BYTES, &directory)),
            StreamStorage::CacheFile,
        );
        Arc::new(StreamBuffer {
            inner: Mutex::new(StreamBufferInner {
                data: Some(data),
                downloaded: 0,
                eof: false,
                error: None,
                total_len,
            }),
            directory,
            cvar: Condvar::new(),
            stalled: AtomicBool::new(false),
        })
    }

    fn cancel(&self) {
        let mut inner = self.inner.lock().unwrap();
        if inner.data.take().is_some() {
            self.stalled.store(false, Ordering::Release);
            self.cvar.notify_all();
        }
    }

    fn is_stalled(&self) -> bool {
        self.stalled.load(Ordering::Acquire)
    }

    fn is_cancelled(&self) -> bool {
        self.inner.lock().unwrap().data.is_none()
    }

    fn push_chunk(&self, chunk: &[u8]) -> io::Result<bool> {
        let mut inner = self.inner.lock().unwrap();
        let end = inner.downloaded;
        let Some(data) = inner.data.as_mut() else { return Ok(false) };
        if matches!(data, StreamStorage::Spool(spool) if !spool.is_rolled())
            && end + chunk.len() as u64 > STREAM_MEMORY_BYTES as u64
        {
            fs::create_dir_all(&self.directory)?;
        }
        let file = data.io();
        if let Err(error) = file.seek(SeekFrom::Start(end)).and_then(|_| file.write_all(chunk)) {
            let StreamStorage::CacheFile(file) = data else { return Err(error) };
            // Keep playback alive if cache writes fail but a scratch buffer is available.
            let mut spool = tempfile::spooled_tempfile_in(STREAM_MEMORY_BYTES, &self.directory);
            if end + chunk.len() as u64 > STREAM_MEMORY_BYTES as u64 {
                fs::create_dir_all(&self.directory)?;
                spool.roll()?;
            }
            file.seek(SeekFrom::Start(0))?;
            if io::copy(&mut file.take(end), &mut spool)? != end {
                return Err(error);
            }
            spool.write_all(chunk)?;
            *data = StreamStorage::Spool(spool);
        }
        let cache_backed = matches!(data, StreamStorage::CacheFile(_));
        inner.downloaded += chunk.len() as u64;
        self.cvar.notify_all();
        Ok(cache_backed)
    }

    fn finish_eof(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.eof = true;
        self.cvar.notify_all();
    }

    fn finish_error(&self, error: EngineError) {
        let mut inner = self.inner.lock().unwrap();
        inner.error = Some(error);
        self.cvar.notify_all();
    }

    fn wait_prebuffer(&self, min_bytes: usize, limits: RequestLimits<'_>) -> Result<(), EngineError> {
        let mut inner = self.inner.lock().unwrap();
        loop {
            let wait = limits.remaining(Duration::from_millis(50))?;
            if inner.data.is_none() {
                return Err(EngineError::new(ErrorCode::Internal, "音频加载已取消"));
            }
            if let Some(error) = &inner.error {
                return Err(error.clone());
            }
            if inner.downloaded >= min_bytes as u64 || inner.eof {
                return Ok(());
            }
            inner = self.cvar.wait_timeout(inner, wait).unwrap().0;
        }
    }
}

/// Handle for aborting an active progressive audio stream download and unblocking readers.
#[derive(Clone)]
pub struct StreamCancelHandle {
    buffer: Arc<StreamBuffer>,
    mime_type: Option<Arc<str>>,
}

impl StreamCancelHandle {
    /// Cancels the background download and wakes any blocked reader with EOF.
    pub fn cancel(&self) {
        self.buffer.cancel();
    }

    /// Returns whether the audio decoder is currently stalled waiting for HTTP download bytes.
    pub fn is_buffering(&self) -> bool {
        self.buffer.is_stalled()
    }

    pub(super) fn download_error(&self) -> Option<EngineError> {
        let state = self.buffer.inner.lock().unwrap();
        if state.data.is_none() { None } else { state.error.clone() }
    }

    pub(super) fn room_audio_complete(&self) -> bool {
        let state = self.buffer.inner.lock().unwrap();
        state.eof && state.error.is_none() && state.data.is_some()
            && state.total_len.is_none_or(|len| state.downloaded == len)
    }

    pub(crate) fn room_audio_len(&self) -> Option<u64> {
        let state = self.buffer.inner.lock().unwrap();
        state
            .total_len
            .or_else(|| state.eof.then_some(state.downloaded))
    }

    pub(crate) fn room_audio_mime(&self) -> &str {
        self.mime_type
            .as_deref()
            .unwrap_or("application/octet-stream")
    }

    #[cfg(test)]
    pub(crate) fn test_room_audio(len: u64, prefix: &[u8]) -> (Self, impl FnOnce(&[u8])) {
        let buffer = StreamBuffer::new(Some(len), std::env::temp_dir(), None);
        buffer.push_chunk(prefix).unwrap();
        let relay = Self {
            buffer: Arc::clone(&buffer),
            mime_type: Some(Arc::from("audio/wav")),
        };
        (relay, move |rest| {
            buffer.push_chunk(rest).unwrap();
            buffer.finish_eof();
        })
    }

    /// Reads the same spool as the decoder without changing its cursor or buffering state.
    pub(crate) fn read_room_audio(&self, pos: u64, buf: &mut [u8]) -> io::Result<usize> {
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut state = self.buffer.inner.lock().unwrap();
        loop {
            let downloaded = state.downloaded;
            let Some(data) = state.data.as_mut() else {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "audio replaced"));
            };
            if pos < downloaded {
                let n = (downloaded - pos).min(buf.len() as u64) as usize;
                let file = data.io();
                file.seek(SeekFrom::Start(pos))?;
                file.read_exact(&mut buf[..n])?;
                return Ok(n);
            }
            if let Some(error) = &state.error {
                return Err(io::Error::other(error.message.clone()));
            }
            if state.eof {
                return Ok(0);
            }
            let wait = deadline.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "audio download stalled",
                ));
            }
            state = self.buffer.cvar.wait_timeout(state, wait).unwrap().0;
        }
    }

}

/// A seekable HTTP stream backed by the cache part or a bounded temporary spool.
pub struct ProgressiveStreamReader {
    buffer: Arc<StreamBuffer>,
    pos: u64,
}

impl Read for ProgressiveStreamReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut inner = self.buffer.inner.lock().unwrap();
        loop {
            let downloaded = inner.downloaded;
            let Some(data) = inner.data.as_mut() else { return Ok(0) };
            if self.pos < downloaded {
                let n = (downloaded - self.pos).min(buf.len() as u64) as usize;
                let file = data.io();
                file.seek(SeekFrom::Start(self.pos))?;
                file.read_exact(&mut buf[..n])?;
                self.pos += n as u64;
                return Ok(n);
            }
            if let Some(ref err) = inner.error {
                return Err(io::Error::other(err.message.clone()));
            }
            if inner.eof {
                return Ok(0);
            }
            self.buffer.stalled.store(true, Ordering::Release);
            let _guard = StallGuard(&self.buffer.stalled);
            inner = self.buffer.cvar.wait(inner).unwrap();
        }
    }
}

impl Seek for ProgressiveStreamReader {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let mut inner = self.buffer.inner.lock().unwrap();
        let target: i64 = match style {
            SeekFrom::Start(offset) => i64::try_from(offset)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "seek overflow"))?,
            SeekFrom::Current(delta) => (self.pos as i64)
                .checked_add(delta)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek overflow"))?,
            SeekFrom::End(delta) => {
                let end = if let Some(total) = inner.total_len {
                    total
                } else {
                    while !inner.eof && inner.data.is_some() && inner.error.is_none() {
                        self.buffer.stalled.store(true, Ordering::Release);
                        let _guard = StallGuard(&self.buffer.stalled);
                        inner = self.buffer.cvar.wait(inner).unwrap();
                    }
                    if inner.data.is_none() {
                        return Err(io::Error::new(io::ErrorKind::BrokenPipe, "stream cancelled"));
                    }
                    if let Some(ref err) = inner.error {
                        return Err(io::Error::other(err.message.clone()));
                    }
                    inner.downloaded
                };
                (end as i64)
                    .checked_add(delta)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek overflow"))?
            }
        };
        if target < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "negative seek"));
        }
        self.pos = target as u64;
        Ok(self.pos)
    }
}

/// An opened progressive HTTP audio stream ready for immediate decoding.
pub struct ProgressiveAudioStream {
    /// Reader for `rodio::Decoder`.
    pub reader: ProgressiveStreamReader,
    /// Total byte length when known from `Content-Length`.
    pub byte_len: Option<u64>,
    /// File extension hint (e.g. `"mp3"`, `"flac"`).
    pub hint: Option<String>,
    /// MIME type hint (e.g. `"audio/mpeg"`).
    pub mime_type: Option<String>,
    /// Handle to cancel the stream download when switching tracks.
    pub cancel: StreamCancelHandle,
}

struct AudioDownload<'a> {
    response: ureq::http::Response<ureq::Body>,
    url: &'a str,
    max_bytes: u64,
    slot: Option<super::http::RequestSlot>,
    cache_target: Option<(&'a str, AudioSelection, &'a str)>,
}

/// The NetEase API client.
pub struct NetEaseClient {
    session_file: PathBuf,
    device_id: String,
    cache: Arc<CacheStore>,
    singleflight: Singleflight<MetadataKey, CommandOutput>,
    // Serializes session transitions with response commits and session-file writes.
    auth_generation: Mutex<u64>,
    cookies: Mutex<HashMap<String, String>>,
    profile: Mutex<Option<NetEaseProfile>>,
    profile_checked_at: Mutex<Option<Instant>>,
    agent: ureq::Agent,
    download_agent: ureq::Agent,
    api_slots: Arc<RequestSlots>,
    download_slots: Arc<RequestSlots>,
    stream_cache: Mutex<HashMap<StreamKey, (StreamResolution, Instant)>>,
    stream_inflight: Singleflight<StreamKey, StreamResolution>,
    quality: AtomicU8,
    track_cache: Mutex<HashMap<String, (Track, Instant)>>,
    liked_revision: Mutex<u64>,
    liked_cache: Mutex<Option<LikedCache>>,
    liked_refreshing: AtomicBool,
    liked_playlist_id: Mutex<Option<(String, String)>>,
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn generate_device_id() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};

    let mut hex = String::with_capacity(64);
    let now = now_millis();
    let pid = std::process::id();
    for i in 0..4u64 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(now);
        hasher.write_u32(pid);
        hasher.write_u64(i);
        let val = hasher.finish();
        use std::fmt::Write;
        let _ = write!(&mut hex, "{val:016X}");
    }
    hex.truncate(52);
    hex
}

fn value_id_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed == "0" { None } else { Some(trimmed.to_string()) }
        }
        Value::Number(n) => n
            .as_u64()
            .filter(|&id| id > 0)
            .map(|id| id.to_string())
            .or_else(|| n.as_i64().filter(|&id| id > 0).map(|id| id.to_string())),
        _ => None,
    }
}

fn value_id_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64().or_else(|| n.as_i64().and_then(|id| u64::try_from(id).ok())),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn valid_positive_id(raw: &str) -> Result<String, EngineError> {
    let id = raw.trim();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) || id.parse::<u64>().ok().is_none_or(|n| n == 0) {
        return Err(EngineError::new(ErrorCode::NotFound, "无效的网易云音乐 ID"));
    }
    Ok(id.to_string())
}

fn is_music_126_image_cdn_host(host: &str) -> bool {
    let Some(rest) = host.strip_prefix('p') else { return false };
    let Some(digits) = rest.strip_suffix(".music.126.net") else { return false };
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn url_host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return None;
    }
    Some(authority)
}

fn artwork_url(raw: Option<&str>) -> String {
    let Some(url) = raw else { return String::new() };
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let secure = if trimmed.starts_with("http://") {
        trimmed.replacen("http://", "https://", 1)
    } else {
        trimmed.to_string()
    };
    if !secure.starts_with("https://") {
        return secure;
    }
    let Some(host) = url_host(&secure) else { return secure };
    if !is_music_126_image_cdn_host(host) {
        return secure;
    }

    let (base_and_query, fragment) = match secure.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (secure.as_str(), None),
    };
    let (base, query) = match base_and_query.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (base_and_query, None),
    };

    let mut params: Vec<String> = query
        .into_iter()
        .flat_map(|q| q.split('&'))
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let key = pair.split_once('=').map_or(*pair, |(k, _)| k);
            key != "param"
        })
        .map(ToString::to_string)
        .collect();
    params.push("param=300y300".to_string());

    let mut out = format!("{base}?{}", params.join("&"));
    if let Some(frag) = fragment {
        out.push('#');
        out.push_str(frag);
    }
    out
}

fn unix_secs_from_utc(year: i64, month: i64, day: i64, hour: i64, min: i64, sec: i64) -> Option<i64> {
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86_400 + hour * 3_600 + min * 60 + sec)
}

fn parse_month(s: &str) -> Option<i64> {
    match s.to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn parse_http_date_unix(raw: &str) -> Option<i64> {
    // Handles IMF-fixdate / RFC 1123 ("Wed, 09 Jun 2027 10:18:14 GMT") and RFC 850 ("Wednesday, 09-Jun-27 10:18:14 GMT").
    let without_weekday = raw.split_once(',').map_or(raw.trim(), |(_, rest)| rest.trim());
    let parts: Vec<&str> = without_weekday.split_whitespace().collect();
    if parts.len() < 2 {
        return None;
    }
    let (day, month, year, time_str) = if parts[0].contains('-') {
        let date_parts: Vec<&str> = parts[0].split('-').collect();
        if date_parts.len() != 3 {
            return None;
        }
        let d = date_parts[0].parse::<i64>().ok()?;
        let m = parse_month(date_parts[1])?;
        let mut y = date_parts[2].parse::<i64>().ok()?;
        if y < 100 {
            y += if y >= 70 { 1900 } else { 2000 };
        }
        (d, m, y, parts[1])
    } else {
        if parts.len() < 4 {
            return None;
        }
        let d = parts[0].parse::<i64>().ok()?;
        let m = parse_month(parts[1])?;
        let y = parts[2].parse::<i64>().ok()?;
        (d, m, y, parts[3])
    };
    let mut t = time_str.split(':');
    let hour = t.next()?.parse::<i64>().ok()?;
    let min = t.next()?.parse::<i64>().ok()?;
    let sec = t.next()?.parse::<i64>().ok()?;
    unix_secs_from_utc(year, month, day, hour, min, sec)
}

fn apply_set_cookie_header(cookies: &mut HashMap<String, String>, header: &str, now_unix: i64) -> bool {
    let mut segments = header.split(';');
    let Some(pair) = segments.next() else { return false };
    let Some((raw_name, raw_value)) = pair.split_once('=') else { return false };
    let name = raw_name.trim();
    if !COOKIE_NAMES.contains(&name) {
        return false;
    }
    let value = raw_value.trim();

    let mut max_age: Option<i64> = None;
    let mut expires: Option<i64> = None;
    for attr in segments {
        let Some((k, v)) = attr.trim().split_once('=') else { continue };
        if k.trim().eq_ignore_ascii_case("max-age") {
            if let Ok(secs) = v.trim().parse::<i64>() {
                max_age = Some(secs);
            }
        } else if k.trim().eq_ignore_ascii_case("expires")
            && let Some(ts) = parse_http_date_unix(v.trim()) {
                expires = Some(ts);
            }
    }

    let expired = if let Some(ma) = max_age {
        ma <= 0
    } else if let Some(exp) = expires {
        exp <= now_unix
    } else {
        false
    };

    if value.is_empty() || value == "deleted" || value == "\"\"" || expired {
        cookies.remove(name).is_some()
    } else {
        cookies.insert(name.to_string(), value.to_string()).as_deref() != Some(value)
    }
}

fn apply_cookie_str(cookies: &mut HashMap<String, String>, cookie_str: &str) -> bool {
    let mut changed = false;
    for raw_item in cookie_str.split([';', '\n']) {
        let part = raw_item.trim();
        if let Some((k, v)) = part.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            if COOKIE_NAMES.contains(&k) && !v.is_empty() && v != "deleted" && v != "\"\""
                && cookies.insert(k.to_string(), v.to_string()).as_deref() != Some(v) {
                    changed = true;
                }
        }
    }
    changed
}

fn profile_from_response(response: &Value) -> Option<NetEaseProfile> {
    let profile = response.get("profile")?;
    let id = profile.get("userId").and_then(value_id_str)?;
    Some(NetEaseProfile {
        id,
        name: profile.get("nickname").and_then(Value::as_str).unwrap_or("NetEase User").to_string(),
        avatar_url: artwork_url(profile.get("avatarUrl").and_then(Value::as_str)),
    })
}

impl NetEaseClient {
    /// Creates a client with its cache stored under `data_dir/cache` (for tests and direct use).
    pub fn new(data_dir: &Path) -> Self {
        let cache = CacheStore::open(&data_dir.join("cache"));
        Self::new_with_cache(data_dir, cache)
    }

    /// Creates a client sharing an existing `CacheStore` and loading session cookies from `data_dir`.
    pub fn new_with_cache(data_dir: &Path, cache: Arc<CacheStore>) -> Self {
        let session_file = data_dir.join(crate::music::paths::SESSION_FILE);
        let mut device_id = String::new();
        let mut cookies = HashMap::new();
        let mut profile = None;

        if let Ok(bytes) = fs::read(&session_file)
            && let Ok(stored) = serde_json::from_slice::<StoredSession>(&bytes) {
                cookies = stored.cookies;
                cookies.retain(|k, v| COOKIE_NAMES.contains(&k.as_str()) && !v.is_empty());
                device_id = stored.device_id;
                profile = stored.profile;
            }

        if device_id.is_empty() {
            device_id = generate_device_id();
        }

        let signed_in = cookies.get("MUSIC_U").is_some_and(|v| !v.is_empty());
        let initial_scope = if !signed_in {
            Some(SIGNED_OUT_SCOPE.to_string())
        } else {
            profile.as_ref().map(|p| p.id.clone())
        };
        cache.set_scope(initial_scope);

        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(API_TIMEOUT))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .into();

        let download_agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_per_read(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(600)))
            .http_status_as_error(false)
            .build()
            .into();

        NetEaseClient {
            session_file,
            device_id,
            cache,
            singleflight: Singleflight::new(),
            auth_generation: Mutex::new(0),
            cookies: Mutex::new(cookies),
            profile: Mutex::new(profile),
            profile_checked_at: Mutex::new(None),
            agent,
            download_agent,
            api_slots: RequestSlots::new(8),
            download_slots: RequestSlots::new(3),
            stream_cache: Mutex::new(HashMap::new()),
            stream_inflight: Singleflight::new(),
            quality: AtomicU8::new(AudioQuality::default().to_u8()),
            track_cache: Mutex::new(HashMap::new()),
            liked_revision: Mutex::new(0),
            liked_cache: Mutex::new(None),
            liked_refreshing: AtomicBool::new(false),
            liked_playlist_id: Mutex::new(None),
        }
    }

    /// Returns the shared `CacheStore` used by this client.
    pub fn cache(&self) -> &Arc<CacheStore> {
        &self.cache
    }

    /// Returns the current session generation and sign-in status together.
    pub(super) fn auth_state(&self) -> (u64, bool) {
        let generation = self.auth_generation.lock().unwrap();
        (*generation, self.is_signed_in())
    }

    pub(super) fn session_changed() -> EngineError {
        EngineError::new(ErrorCode::SignedOut, "网易云登录状态已变更")
    }

    fn lock_session(&self, expected: u64) -> Result<std::sync::MutexGuard<'_, u64>, EngineError> {
        let generation = self.auth_generation.lock().unwrap();
        if *generation == expected {
            Ok(generation)
        } else {
            Err(Self::session_changed())
        }
    }

    /// Returns the active account cache scope, if known.
    pub fn cache_scope(&self) -> Option<String> {
        self.cache.scope()
    }

    /// Whether an active login session cookie (`MUSIC_U`) exists.
    pub fn is_signed_in(&self) -> bool {
        self.cookies.lock().unwrap().contains_key("MUSIC_U")
    }

    /// The signed-in user's profile, if available.
    pub fn profile(&self) -> Option<NetEaseProfile> {
        if !self.is_signed_in() {
            return None;
        }
        let cached = self.profile.lock().unwrap().clone();
        cached.or_else(|| self.refresh_profile().ok().flatten())
    }

    fn require_profile(&self, generation: u64) -> Result<NetEaseProfile, EngineError> {
        {
            let _session = self.lock_session(generation)?;
            if !self.is_signed_in() {
                return Err(EngineError::new(ErrorCode::SignedOut, "请先扫码登录网易云音乐"));
            }
            let recently_checked = self.profile_checked_at.lock().unwrap().is_some_and(|at| at.elapsed() < PROFILE_TTL);
            if recently_checked && let Some(profile) = self.profile.lock().unwrap().clone() {
                return Ok(profile);
            }
        }
        self.refresh_profile_for_session(generation)?
            .ok_or_else(|| EngineError::new(ErrorCode::SignedOut, "请先扫码登录网易云音乐"))
    }

    fn public_page_profile(&self, generation: u64) -> Result<Option<NetEaseProfile>, EngineError> {
        {
            let _session = self.lock_session(generation)?;
            if !self.is_signed_in() {
                return Ok(None);
            }
        }
        match self.require_profile(generation) {
            Ok(profile) => Ok(Some(profile)),
            Err(error) if error.code == ErrorCode::SignedOut => Err(error),
            Err(_) => {
                let _session = self.lock_session(generation)?;
                Ok(self.profile.lock().unwrap().clone())
            }
        }
    }

    fn read_account_cache<T: DeserializeOwned>(
        &self,
        generation: u64,
        kind: MetaKind,
        key: &str,
    ) -> Result<Option<MetaRecord<T>>, EngineError> {
        let _session = self.lock_session(generation)?;
        Ok(self.cache_scope().and_then(|scope| self.cache.get_meta(&scope, kind, key)))
    }

    /// Clears the login session and account metadata while preserving global lyrics and audio.
    pub fn clear_session(&self) {
        self.clear_session_locked(&mut self.auth_generation.lock().unwrap());
    }

    fn clear_session_locked(&self, generation: &mut u64) {
        self.replace_session_locked(generation, HashMap::new(), None);
        let _ = fs::remove_file(&self.session_file);
    }

    fn replace_session_locked(
        &self,
        generation: &mut u64,
        cookies: HashMap<String, String>,
        profile: Option<NetEaseProfile>,
    ) {
        *generation += 1;
        let outgoing = self.profile.lock().unwrap().take();
        let next_scope = profile.as_ref().map_or_else(|| SIGNED_OUT_SCOPE.to_string(), |p| p.id.clone());
        self.cache.set_scope(None);
        if let Some(previous) = outgoing
            && previous.id != next_scope
        {
            self.cache.clear_scope(&previous.id);
        }
        *self.cookies.lock().unwrap() = cookies;
        *self.profile_checked_at.lock().unwrap() = profile.as_ref().map(|_| Instant::now());
        *self.profile.lock().unwrap() = profile;
        self.stream_cache.lock().unwrap().clear();
        self.clear_metadata_mirrors();
        self.cache.set_scope(Some(next_scope));
    }

    fn clear_metadata_mirrors(&self) {
        self.track_cache.lock().unwrap().clear();
        *self.liked_cache.lock().unwrap() = None;
        *self.liked_playlist_id.lock().unwrap() = None;
    }

    /// Clears in-memory metadata alongside SQLite page and lyrics data.
    pub fn clear_metadata_and_lyrics_cache(&self) {
        let _session = self.auth_generation.lock().unwrap();
        self.cache.clear_metadata_and_lyrics();
        self.clear_metadata_mirrors();
    }

    fn persist_session(&self) {
        let cookies = self.cookies.lock().unwrap().clone();
        if !cookies.get("MUSIC_U").is_some_and(|v| !v.is_empty()) {
            return;
        }
        let profile = self.profile.lock().unwrap().clone();
        let stored = StoredSession {
            cookies,
            device_id: self.device_id.clone(),
            profile,
        };
        if let Ok(bytes) = serde_json::to_vec_pretty(&stored) {
            let saved = self
                .session_file
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .map_or(Ok(()), fs::create_dir_all)
                .and_then(|()| fs::write(&self.session_file, bytes));
            if let Err(error) = saved {
                log::warn!("could not save the NetEase session: {error}");
            }
        }
    }

    #[cfg(test)]
    pub fn save_cookie_str(&self, cookie_str: &str) {
        let _session = self.auth_generation.lock().unwrap();
        let changed = {
            let mut lock = self.cookies.lock().unwrap();
            apply_cookie_str(&mut lock, cookie_str)
        };
        if changed {
            self.persist_session();
        }
    }

    #[cfg(test)]
    fn accept_response_cookies(&self, headers: &ureq::http::HeaderMap) {
        let _ = self.accept_response_cookies_into(headers, &self.cookies, Some(self.auth_state().0));
    }

    fn accept_response_cookies_into(
        &self,
        headers: &ureq::http::HeaderMap,
        target: &Mutex<HashMap<String, String>>,
        expected_generation: Option<u64>,
    ) -> Result<(), EngineError> {
        let mut session = expected_generation.map(|generation| self.lock_session(generation)).transpose()?;
        let now_unix = now_secs() as i64;
        let (was_signed_in, still_signed_in, changed) = {
            let mut lock = target.lock().unwrap();
            let was_signed_in = lock.get("MUSIC_U").is_some_and(|v| !v.is_empty());
            let mut changed = false;
            for value in headers.get_all(ureq::http::header::SET_COOKIE) {
                if let Ok(cookie) = value.to_str()
                    && apply_set_cookie_header(&mut lock, cookie, now_unix) {
                        changed = true;
                    }
            }
            let still_signed_in = lock.get("MUSIC_U").is_some_and(|v| !v.is_empty());
            (was_signed_in, still_signed_in, changed)
        };

        if let Some(generation) = session.as_deref_mut() {
            if was_signed_in && !still_signed_in {
                self.clear_session_locked(generation);
                return Err(EngineError::new(
                    ErrorCode::SignedOut,
                    "网易云登录状态已失效，请重新登录",
                ));
            }
            if changed {
                self.persist_session();
            }
        }
        Ok(())
    }

    fn request_for_session(
        &self,
        path: &str,
        params: &HashMap<&str, Value>,
        is_eapi: bool,
        generation: u64,
    ) -> Result<Value, EngineError> {
        self.request_for_session_with_limits(path, params, is_eapi, generation, RequestLimits::default())
    }

    fn request_for_session_with_limits(
        &self, path: &str, params: &HashMap<&str, Value>, is_eapi: bool, generation: u64, limits: RequestLimits<'_>,
    ) -> Result<Value, EngineError> {
        self.request_with_codes(path, params, is_eapi, &[200], (&self.cookies, Some(generation)), limits)
    }

    fn request_with_codes(
        &self,
        path: &str,
        params: &HashMap<&str, Value>,
        is_eapi: bool,
        allowed_codes: &[i64],
        (cookie_jar, expected_generation): (&Mutex<HashMap<String, String>>, Option<u64>),
        limits: RequestLimits<'_>,
    ) -> Result<Value, EngineError> {
        let response = self.request_raw_into(path, params, is_eapi, cookie_jar, expected_generation, limits)?;
        let code = response_code(&response)?;
        if allowed_codes.contains(&code) {
            return Ok(response);
        }
        if matches!(code, 301 | 302 | 401) {
            if let Some(generation) = expected_generation && self.is_signed_in() {
                // Content can be restricted even while the account is signed in.
                match self.refresh_profile_with_limits(generation, limits) {
                    Ok(Some(_)) => {
                        log::warn!("NetEase {path} returned code {code}; keeping the login session");
                        return Err(EngineError::new(ErrorCode::Internal, "当前账号无权访问该内容"));
                    }
                    Ok(None) => {
                        log::warn!(
                            "NetEase cleared the login session after {path} returned code {code} and the account check confirmed sign-out"
                        );
                    }
                    Err(err) => {
                        log::warn!("NetEase {path} returned code {code} and account verification failed: {err}");
                        return Err(err);
                    }
                }
            }
            return Err(EngineError::new(ErrorCode::SignedOut, "网易云登录已失效，请重新登录"));
        }
        if matches!(code, 405 | 429 | 460 | -460) {
            return Err(EngineError::new(ErrorCode::Internal, "网易云暂时限制了请求，请稍后再试"));
        }
        let msg = response
            .get("message")
            .or_else(|| response.get("msg"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let detail = match msg {
            Some(m) => format!("网易云接口返回错误（{code}）：{m}"),
            None => format!("网易云接口返回错误（{code}）"),
        };
        Err(EngineError::new(ErrorCode::Internal, detail))
    }

    fn request_raw_into(
        &self,
        path: &str,
        params: &HashMap<&str, Value>,
        is_eapi: bool,
        cookie_jar: &Mutex<HashMap<String, String>>,
        expected_generation: Option<u64>,
        limits: RequestLimits<'_>,
    ) -> Result<Value, EngineError> {
        let limits = RequestLimits {
            deadline: limits.deadline.or_else(|| Some(Instant::now() + API_TIMEOUT)),
            ..limits
        };
        let _slot = self.api_slots.acquire(limits)?;
        let timeout = limits.remaining(API_TIMEOUT)?;
        let cookies_snapshot = {
            let _session = expected_generation.map(|generation| self.lock_session(generation)).transpose()?;
            cookie_jar.lock().unwrap().clone()
        };

        let resp = if is_eapi {
            let now_m = now_millis();
            let now_s = now_secs();
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos();
            let rand_val = (nanos / 1000) ^ ((now_m as u32).wrapping_mul(17));
            let mut header_obj = serde_json::Map::new();
            header_obj.insert("osver".into(), json!("Microsoft-Windows-10-Professional-build-19045-64bit"));
            header_obj.insert("deviceId".into(), json!(self.device_id));
            header_obj.insert("os".into(), json!("pc"));
            header_obj.insert("appver".into(), json!("3.1.17.204416"));
            header_obj.insert("versioncode".into(), json!("140"));
            header_obj.insert("mobilename".into(), json!(""));
            header_obj.insert("buildver".into(), json!(now_s.to_string()));
            header_obj.insert("resolution".into(), json!("1920x1080"));
            header_obj.insert("channel".into(), json!("netease"));
            header_obj.insert("requestId".into(), json!(format!("{}_{:04}", now_m, rand_val % 10000)));
            header_obj.insert("__csrf".into(), json!(""));
            for name in COOKIE_NAMES {
                if let Some(val) = cookies_snapshot.get(name)
                    && !val.is_empty() {
                        header_obj.insert(name.into(), json!(val));
                    }
            }

            let mut merged_params = serde_json::Map::new();
            for (k, v) in params {
                merged_params.insert((*k).to_string(), (*v).clone());
            }
            merged_params.insert("header".into(), Value::Object(header_obj.clone()));
            merged_params.insert("e_r".into(), json!(false));

            let text = serde_json::to_string(&merged_params).unwrap_or_default();
            let encrypted = eapi_encrypt(path, &text);
            let eapi_path = path.replace("/api/", "/eapi/");
            let url = format!("{EAPI}{eapi_path}");

            let mut cookie_header = String::new();
            for (k, v) in header_obj {
                if let Some(s) = v.as_str() {
                    if !cookie_header.is_empty() {
                        cookie_header.push_str("; ");
                    }
                    cookie_header.push_str(&format!(
                        "{}={}",
                        percent_encoding::utf8_percent_encode(k.as_str(), EAPI_COOKIE_ENCODING),
                        percent_encoding::utf8_percent_encode(s, EAPI_COOKIE_ENCODING)
                    ));
                }
            }

            let body_str = format!("params={encrypted}");
            let mut req = self.agent.post(&url);
            req = req.header("User-Agent", EAPI_UA);
            req = req.header("Content-Type", "application/x-www-form-urlencoded");
            req = req.header("Referer", format!("{SITE}/"));
            if !cookie_header.is_empty() {
                req = req.header("Cookie", cookie_header);
            }

            req.config().timeout_global(Some(timeout)).build().send(body_str.as_bytes()).map_err(transport_error)?
        } else {
            let mut url = format!("{SITE}{path}");
            let mut query = String::new();
            for (k, v) in params {
                if !query.is_empty() {
                    query.push('&');
                }
                let val_str = match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                query.push_str(&format!(
                    "{}={}",
                    percent_encoding::utf8_percent_encode(k, percent_encoding::NON_ALPHANUMERIC),
                    percent_encoding::utf8_percent_encode(&val_str, percent_encoding::NON_ALPHANUMERIC)
                ));
            }
            if !query.is_empty() {
                url.push('?');
                url.push_str(&query);
            }

            let mut cookie_header = String::new();
            for name in COOKIE_NAMES {
                if let Some(v) = cookies_snapshot.get(name)
                    && !v.is_empty() {
                        if !cookie_header.is_empty() {
                            cookie_header.push_str("; ");
                        }
                        cookie_header.push_str(&format!("{name}={v}"));
                    }
            }

            let mut req = self.agent.get(&url);
            req = req.header("User-Agent", UA);
            req = req.header("Referer", format!("{SITE}/"));
            if !cookie_header.is_empty() {
                req = req.header("Cookie", cookie_header);
            }

            req.config().timeout_global(Some(timeout)).build().call().map_err(transport_error)?
        };

        let status = resp.status();
        if !status.is_success() {
            return Err(http_error(status, resp.headers()));
        }

        let headers = resp.headers().clone();
        let body_bytes = resp
            .into_body()
            .into_with_config()
            .limit(64 * 1024 * 1024)
            .read_to_vec()
            .map_err(transport_error)?;

        let parsed: Value = serde_json::from_slice(&body_bytes)
            .map_err(|e| EngineError::new(ErrorCode::Shape, format!("网易云返回了无效数据: {e}")))?;

        if !parsed.is_object() {
            return Err(EngineError::new(ErrorCode::Shape, "网易云返回了无效数据"));
        }

        limits.remaining(API_TIMEOUT)?;
        response_code(&parsed)?;
        self.accept_response_cookies_into(&headers, cookie_jar, expected_generation)?;

        Ok(parsed)
    }

    /// Starts a QR code login flow and renders the code for graphics and terminals.
    pub(super) fn start_qr_login(&self, attempt: &QrAttempt, limits: RequestLimits<'_>) -> Result<QrLogin, EngineError> {
        let mut params = HashMap::new();
        params.insert("type", json!(3));
        let res = self.request_with_codes(
            "/api/login/qrcode/unikey",
            &params,
            true,
            &[200],
            (&attempt.cookies, None),
            limits,
        )?;
        let unikey = res
            .get("unikey")
            .and_then(|v| v.as_str())
            .ok_or_else(|| EngineError::new(ErrorCode::Internal, "NetEase did not return unikey"))?
            .to_string();

        let qr_url = format!("{SITE}/login?codekey={unikey}");
        let qr = qrcode::QrCode::new(qr_url.as_bytes())
            .map_err(|e| EngineError::new(ErrorCode::Internal, format!("failed to generate QR code: {e}")))?;
        let svg = qr
            .render::<qrcode::render::svg::Color>()
            .min_dimensions(200, 200)
            .build();
        let encoded_svg = percent_encoding::utf8_percent_encode(&svg, percent_encoding::NON_ALPHANUMERIC);
        Ok(QrLogin {
            unikey,
            image: format!("data:image/svg+xml,{encoded_svg}"),
            text: qr.render::<qrcode::render::unicode::Dense1x2>().build(),
        })
    }

    /// Polls the status of an ongoing QR code login.
    pub(super) fn poll_qr_login(&self, unikey: &str, attempt: &QrAttempt, limits: RequestLimits<'_>) -> Result<QrPollResult, EngineError> {
        let mut params = HashMap::new();
        params.insert("key", json!(unikey));
        params.insert("type", json!(3));
        let res = self.request_with_codes(
            "/api/login/qrcode/client/login",
            &params,
            true,
            &[800, 801, 802, 803],
            (&attempt.cookies, None),
            limits,
        )?;
        let code = res.get("code").and_then(|v| v.as_i64()).unwrap_or(801);

        match code {
            800 => Ok(QrPollResult::Expired),
            801 => Ok(QrPollResult::WaitingScan),
            802 => Ok(QrPollResult::ScannedWaitingConfirm),
            803 => self.qr_credentials(&attempt.cookies, &res, limits).map(QrPollResult::Success),
            _ => Ok(QrPollResult::WaitingScan),
        }
    }

    #[cfg(test)]
    fn finish_qr_login(&self, response: &Value) -> Result<(), EngineError> {
        let candidate = self.qr_credentials(&self.cookies, response, RequestLimits::default())?;
        self.commit_qr_login(self.auth_state().0, candidate)
    }

    fn qr_credentials(
        &self,
        source_jar: &Mutex<HashMap<String, String>>,
        response: &Value,
        limits: RequestLimits<'_>,
    ) -> Result<QrCredentials, EngineError> {
        let mut candidate_cookies = {
            let mut lock = source_jar.lock().unwrap();
            for field in ["cookie", "cookies"] {
                if let Some(cookie) = response.get(field).and_then(Value::as_str) {
                    apply_cookie_str(&mut lock, cookie);
                }
            }
            lock.clone()
        };

        if !candidate_cookies.get("MUSIC_U").is_some_and(|v| !v.is_empty()) {
            return Err(EngineError::new(
                ErrorCode::SignedOut,
                "网易云未返回登录凭据，请重新扫码。",
            ));
        }

        let candidate_jar = Mutex::new(std::mem::take(&mut candidate_cookies));
        let profile = if let Some(profile) = profile_from_response(response) {
            profile
        } else {
            match self.fetch_profile_from_jar(&candidate_jar, false, None, limits) {
                Ok(Some(profile)) => profile,
                Ok(None) | Err(_) => match self.fetch_profile_from_jar(&candidate_jar, true, None, limits) {
                    Ok(Some(profile)) => profile,
                    _ => {
                        return Err(EngineError::new(
                            ErrorCode::SignedOut,
                            "无法验证网易云账号，请重新扫码。",
                        ));
                    }
                },
            }
        };

        let cookies = candidate_jar.into_inner().unwrap();
        if !cookies.contains_key("MUSIC_U") {
            return Err(EngineError::new(ErrorCode::SignedOut, "网易云未返回登录凭据，请重新扫码。"));
        }
        Ok(QrCredentials { cookies, profile })
    }

    pub(super) fn commit_qr_login(&self, expected: u64, credentials: QrCredentials) -> Result<(), EngineError> {
        let mut generation = self.lock_session(expected)?;
        self.replace_session_locked(&mut generation, credentials.cookies, Some(credentials.profile));
        self.persist_session();
        Ok(())
    }

    /// Refreshes the user profile from `/api/nuser/account/get`.
    fn refresh_profile(&self) -> Result<Option<NetEaseProfile>, EngineError> {
        self.refresh_profile_for_session(self.auth_state().0)
    }

    fn refresh_profile_for_session(&self, generation: u64) -> Result<Option<NetEaseProfile>, EngineError> {
        self.refresh_profile_with_limits(generation, RequestLimits::default())
    }

    fn refresh_profile_with_limits(
        &self, generation: u64, limits: RequestLimits<'_>,
    ) -> Result<Option<NetEaseProfile>, EngineError> {
        {
            let _session = self.lock_session(generation)?;
            if !self.is_signed_in() {
                return Ok(None);
            }
        }
        let request = |is_eapi| self.fetch_profile_from_jar(&self.cookies, is_eapi, Some(generation), limits);
        let profile = match request(false) {
            Ok(Some(profile)) => Some(profile),
            Ok(None) => request(true)?,
            Err(web_err) if web_err.code == ErrorCode::SignedOut => return Err(web_err),
            Err(web_err) => match request(true) {
                Ok(Some(profile)) => Some(profile),
                Ok(None) => return Err(web_err),
                Err(err) if err.code == ErrorCode::SignedOut => return Err(err),
                Err(_) => return Err(web_err),
            },
        };
        self.commit_profile(generation, profile)
    }

    fn commit_profile(
        &self,
        expected_generation: u64,
        profile: Option<NetEaseProfile>,
    ) -> Result<Option<NetEaseProfile>, EngineError> {
        let mut generation = self.lock_session(expected_generation)?;
        if let Some(profile) = &profile {
            let changed_account = self.profile.lock().unwrap().as_ref().is_some_and(|p| p.id != profile.id);
            if changed_account {
                let cookies = self.cookies.lock().unwrap().clone();
                self.replace_session_locked(&mut generation, cookies, Some(profile.clone()));
            } else {
                *self.profile.lock().unwrap() = Some(profile.clone());
                *self.profile_checked_at.lock().unwrap() = Some(Instant::now());
                self.cache.set_scope(Some(profile.id.clone()));
            }
            self.persist_session();
        } else {
            self.clear_session_locked(&mut generation);
        }
        Ok(profile)
    }

    fn fetch_profile_from_jar(
        &self,
        cookie_jar: &Mutex<HashMap<String, String>>,
        is_eapi: bool,
        expected_generation: Option<u64>,
        limits: RequestLimits<'_>,
    ) -> Result<Option<NetEaseProfile>, EngineError> {
        let response = self.request_raw_into(
            "/api/nuser/account/get",
            &HashMap::new(),
            is_eapi,
            cookie_jar,
            expected_generation,
            limits,
        )?;
        match response.get("code").and_then(Value::as_i64) {
            Some(301 | 302 | 401) => Ok(None),
            Some(200) if response.get("profile") == Some(&Value::Null) => Ok(None),
            Some(200) => profile_from_response(&response).map(Some).ok_or_else(|| {
                EngineError::new(ErrorCode::Shape, "网易云未返回有效的账号资料")
            }),
            code => Err(EngineError::new(
                ErrorCode::Internal,
                format!("NetEase account check returned code {code:?}"),
            )),
        }
    }

    /// Fetches song details by batch from `/api/v3/song/detail`.
    pub(super) fn song_details(&self, ids: &[String], generation: u64) -> Result<Vec<Track>, EngineError> {
        self.song_details_with_fallback(ids, &[], generation, RequestLimits::default())
    }

    fn fetch_song_detail_batch(
        &self, chunk: &[u64], generation: u64, limits: RequestLimits<'_>,
    ) -> Result<SongDetailBatch, EngineError> {
        let c_arr: Vec<Value> = chunk.iter().map(|num| json!({ "id": num })).collect();
        let mut params = HashMap::new();
        let c_str = serde_json::to_string(&c_arr).unwrap_or_default();
        params.insert("c", json!(c_str));
        let response = self.request_for_session_with_limits("/api/v3/song/detail", &params, true, generation, limits)?;
        Ok(SongDetailBatch::from_response(&response))
    }

    fn song_details_with_fallback(
        &self,
        ids: &[String],
        originals: &[Value],
        generation: u64,
        limits: RequestLimits<'_>,
    ) -> Result<Vec<Track>, EngineError> {
        let meta_gen = self.cache.meta_gen();
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        // Deduplicate numeric IDs for batching while preserving the full `ids` order below.
        let unique_nums: Vec<u64> = {
            let mut seen = HashSet::with_capacity(ids.len());
            ids.iter()
                .filter_map(|id| id.parse::<u64>().ok())
                .filter(|&num| seen.insert(num))
                .collect()
        };

        let chunks: Vec<&[u64]> = unique_nums.chunks(SONG_DETAIL_BATCH).collect();
        let batch_results: Vec<Result<SongDetailBatch, EngineError>> = if chunks.len() <= 1 {
            chunks.into_iter().map(|c| self.fetch_song_detail_batch(c, generation, limits)).collect()
        } else {
            let next_idx = AtomicUsize::new(0);
            let slots: Vec<Mutex<Option<Result<SongDetailBatch, EngineError>>>> =
                (0..chunks.len()).map(|_| Mutex::new(None)).collect();
            let workers = chunks.len().min(SONG_DETAIL_CONCURRENCY);
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(|| {
                        loop {
                            let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                            if idx >= chunks.len() {
                                break;
                            }
                            let res = self.fetch_song_detail_batch(chunks[idx], generation, limits);
                            *slots[idx].lock().unwrap() = Some(res);
                        }
                    });
                }
            });
            slots
                .into_iter()
                .map(|slot| {
                    slot.into_inner()
                        .unwrap()
                        .unwrap_or_else(|| Err(EngineError::new(ErrorCode::Internal, "song detail batch failed")))
                })
                .collect()
        };

        let mut songs_by_id = HashMap::with_capacity(unique_nums.len());
        let mut playable_by_id = HashMap::with_capacity(unique_nums.len());
        for batch in batch_results {
            let batch = batch?;
            songs_by_id.extend(batch.tracks);
            playable_by_id.extend(batch.playable);
        }

        let tracks = build_tracks_from_details(ids, songs_by_id, &playable_by_id, originals);
        limits.remaining(API_TIMEOUT)?;
        let _session = self.lock_session(generation)?;
        if self.cache.meta_gen() == meta_gen {
            self.cache_tracks(&tracks);
        }
        Ok(tracks)
    }

    /// Queries Home, returning whether the cached result needs revalidation.
    pub(super) fn query_home(&self, force: bool, generation: u64) -> Result<(Home, bool), EngineError> {
        if !force && let Some(rec) = self.read_account_cache::<Home>(generation, MetaKind::Home, "")? {
            return Ok((rec.value, !rec.fresh));
        }
        Ok((self.fetch_and_cache_home(false, generation)?, false))
    }

    fn fetch_and_cache_home(&self, emit_on_update: bool, generation: u64) -> Result<Home, EngineError> {
        let profile = self.public_page_profile(generation)?;
        let scope = profile.as_ref().map_or_else(|| SIGNED_OUT_SCOPE.to_string(), |p| p.id.clone());
        let meta_gen = self.cache.meta_gen();
        let out = self.singleflight.run((scope.clone(), MetaKind::Home, String::new(), generation, meta_gen, 0), || {
            let (home, complete) = self.fetch_home_uncached(profile.as_ref(), generation)?;
            let _session = self.lock_session(generation)?;
            if !complete {
                let last_complete = self.cache.get_meta::<Home>(&scope, MetaKind::Home, "");
                return Ok(CommandOutput::Home(last_complete.map_or(home, |record| record.value)));
            }
            let outcome = self
                .cache
                .put_meta(Some(meta_gen), &scope, MetaKind::Home, "", &home, now_epoch_ms());
            if emit_on_update && outcome.changed() {
                self.cache.emit_update(CacheEntryKind::Home, String::new());
            }
            Ok(CommandOutput::Home(home))
        })?;
        match out {
            CommandOutput::Home(h) => Ok(h),
            _ => Err(EngineError::new(ErrorCode::Shape, "unexpected home output")),
        }
    }

    fn fetch_home_uncached(&self, profile: Option<&NetEaseProfile>, generation: u64) -> Result<(Home, bool), EngineError> {
        let greeting = if let Some(p) = profile {
            format!("发现音乐 · {}", p.name)
        } else {
            "网易云音乐 · 发现音乐".to_string()
        };

        let (rec_res, top_res, daily_cover) = std::thread::scope(|scope| {
            let rec_handle = scope.spawn(|| {
                let mut params = HashMap::new();
                params.insert("limit", json!(24));
                self.request_for_session("/api/personalized/playlist", &params, false, generation)
            });
            let top_handle = scope.spawn(|| self.request_for_session("/api/toplist/detail", &HashMap::new(), false, generation));
            let daily_handle = profile.map(|p| {
                let uid = p.id.as_str();
                scope.spawn(move || self.daily_cover(uid, generation))
            });
            (
                rec_handle.join().unwrap_or_else(|_| Err(EngineError::new(ErrorCode::Internal, "home request failed"))),
                top_handle.join().unwrap_or_else(|_| Err(EngineError::new(ErrorCode::Internal, "toplist request failed"))),
                daily_handle
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default(),
            )
        });

        let require_array = |response: Value, field| {
            if response.get(field).is_some_and(Value::is_array) {
                Ok(response)
            } else {
                Err(EngineError::new(ErrorCode::Shape, "网易云首页响应缺少列表"))
            }
        };
        let rec_res = rec_res.and_then(|response| require_array(response, "result"));
        let top_res = top_res.and_then(|response| require_array(response, "list"));
        let complete = rec_res.is_ok() && top_res.is_ok();
        let rec_items: Vec<Item> = match &rec_res {
            Ok(res) => res
                .get("result")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| {
                            let id = p.get("id").and_then(value_id_str)?;
                            let name = p.get("name")?.as_str()?.to_string();
                            let image = artwork_url(p.get("picUrl").and_then(Value::as_str));
                            let play_count = p.get("playCount").and_then(Value::as_f64).unwrap_or(0.0);
                            let subtitle = if play_count >= 10000.0 {
                                format!("{:.1} 万播放", play_count / 10000.0)
                            } else {
                                "推荐歌单".to_string()
                            };
                            Some(Item {
                                uri: format!("netease:playlist:{id}"),
                                kind: "playlist".to_string(),
                                name,
                                subtitle,
                                image,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };

        let top_items: Vec<Item> = match &top_res {
            Ok(res) => res
                .get("list")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .take(12)
                        .filter_map(|p| {
                            let id = p.get("id").and_then(value_id_str)?;
                            let name = p.get("name")?.as_str()?.to_string();
                            let image = artwork_url(p.get("coverImgUrl").and_then(Value::as_str));
                            let subtitle = p
                                .get("updateFrequency")
                                .and_then(Value::as_str)
                                .unwrap_or("官方榜单")
                                .to_string();
                            Some(Item {
                                uri: format!("netease:playlist:{id}"),
                                kind: "playlist".to_string(),
                                name,
                                subtitle,
                                image,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };

        if let (Err(rec_err), Err(top_err)) = (&rec_res, &top_res) {
            if rec_err.code == ErrorCode::SignedOut {
                return Err(rec_err.clone());
            }
            if top_err.code == ErrorCode::SignedOut {
                return Err(top_err.clone());
            }
            return Err(rec_err.clone());
        }

        let mut sections = Vec::new();

        // 1. Personalized recommendation section when signed in
        if profile.is_some() {
            let cover0 = rec_items.first().map(|i| i.image.clone()).unwrap_or_default();
            let cover1 = rec_items.get(1).map(|i| i.image.clone()).unwrap_or_else(|| cover0.clone());
            sections.push(Section {
                title: "为你推荐".to_string(),
                items: vec![
                    Item {
                        uri: "netease:playlist:daily".to_string(),
                        kind: "playlist".to_string(),
                        name: "每日推荐".to_string(),
                        subtitle: "每天 6:00 更新 · 专属推荐".to_string(),
                        image: daily_cover,
                    },
                    Item {
                        uri: "netease:collection:tracks".to_string(),
                        kind: "collection".to_string(),
                        name: "我喜欢的音乐".to_string(),
                        subtitle: "红心歌单".to_string(),
                        image: String::new(),
                    },
                    Item {
                        uri: "netease:playlist:3136952023".to_string(),
                        kind: "playlist".to_string(),
                        name: "私人雷达".to_string(),
                        subtitle: "根据你的听歌偏好生成".to_string(),
                        image: cover1,
                    },
                ],
            });
        }

        // 2. Recommended playlists
        if !rec_items.is_empty() {
            sections.push(Section {
                title: "推荐歌单".to_string(),
                items: rec_items,
            });
        }

        // 3. Top lists / Charts
        if !top_items.is_empty() {
            sections.push(Section {
                title: "排行榜".to_string(),
                items: top_items,
            });
        }

        Ok((Home { greeting, sections }, complete))
    }

    /// Searches NetEase for tracks, albums, artists, and playlists.
    pub(super) fn search(&self, query: &str, generation: u64, limits: RequestLimits<'_>) -> Result<SearchResults, EngineError> {
        let text = query.trim();
        if text.is_empty() {
            return Ok(SearchResults::default());
        }

        let search_type = |kind: i64, limit: i64| {
            let mut params = HashMap::new();
            params.insert("s", json!(text));
            params.insert("type", json!(kind));
            params.insert("limit", json!(limit));
            params.insert("offset", json!(0));
            params.insert("total", json!("true"));
            self.request_for_session_with_limits("/api/cloudsearch/pc", &params, false, generation, limits)
        };

        let (track_res, artist_res, album_res, playlist_res) = std::thread::scope(|scope| {
            let t = scope.spawn(|| search_type(1, 30));
            let ar = scope.spawn(|| search_type(100, 8));
            let al = scope.spawn(|| search_type(10, 8));
            let pl = scope.spawn(|| search_type(1000, 8));
            (
                t.join().unwrap_or_else(|_| Err(EngineError::new(ErrorCode::Internal, "search failed"))),
                ar.join().unwrap_or_else(|_| Err(EngineError::new(ErrorCode::Internal, "search failed"))),
                al.join().unwrap_or_else(|_| Err(EngineError::new(ErrorCode::Internal, "search failed"))),
                pl.join().unwrap_or_else(|_| Err(EngineError::new(ErrorCode::Internal, "search failed"))),
            )
        });

        let track_res = track_res?;
        let artist_res = artist_res?;
        let album_res = album_res?;
        let playlist_res = playlist_res?;

        let raw_songs = track_res
            .get("result")
            .and_then(|r| r.get("songs"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let song_ids: Vec<String> = raw_songs
            .iter()
            .filter_map(|s| s.get("id").and_then(value_id_str))
            .collect();
        let tracks = self.song_details_with_fallback(&song_ids, &raw_songs, generation, limits)?;

        let artists: Vec<Item> = artist_res
            .get("result")
            .and_then(|r| r.get("artists"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| {
                        let id = a.get("id").and_then(value_id_str)?;
                        let name = a.get("name")?.as_str()?.to_string();
                        let image = artwork_url(a.get("picUrl").or_else(|| a.get("img1v1Url")).and_then(Value::as_str));
                        Some(Item {
                            uri: format!("netease:artist:{id}"),
                            kind: "artist".to_string(),
                            name,
                            subtitle: "歌手".to_string(),
                            image,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let albums: Vec<Item> = album_res
            .get("result")
            .and_then(|r| r.get("albums"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| {
                        let id = a.get("id").and_then(value_id_str)?;
                        let name = a.get("name")?.as_str()?.to_string();
                        let artist_name = a
                            .get("artist")
                            .and_then(|ar| ar.get("name").and_then(Value::as_str))
                            .unwrap_or("未知歌手");
                        let image = artwork_url(a.get("picUrl").and_then(Value::as_str));
                        Some(Item {
                            uri: format!("netease:album:{id}"),
                            kind: "album".to_string(),
                            name,
                            subtitle: artist_name.to_string(),
                            image,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let playlists: Vec<Item> = playlist_res
            .get("result")
            .and_then(|r| r.get("playlists"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|p| {
                        let id = p.get("id").and_then(value_id_str)?;
                        let name = p.get("name")?.as_str()?.to_string();
                        let owner = p
                            .get("creator")
                            .and_then(|c| c.get("nickname").and_then(Value::as_str))
                            .unwrap_or("网易云歌单");
                        let image = artwork_url(p.get("coverImgUrl").and_then(Value::as_str));
                        Some(Item {
                            uri: format!("netease:playlist:{id}"),
                            kind: "playlist".to_string(),
                            name,
                            subtitle: format!("by {owner}"),
                            image,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(SearchResults {
            tracks,
            artists,
            albums,
            playlists,
        })
    }

    fn normalize_collection_key(kind: MetaKind, id_or_uri: &str) -> Result<String, EngineError> {
        match kind {
            MetaKind::Playlist => {
                if id_or_uri == DAILY_PLAYLIST_URI {
                    return Ok(DAILY_PLAYLIST_URI.to_string());
                }
                let raw_id = valid_positive_id(id_or_uri.strip_prefix("netease:playlist:").unwrap_or(id_or_uri))?;
                Ok(format!("netease:playlist:{raw_id}"))
            }
            MetaKind::Album => {
                let raw_id = valid_positive_id(id_or_uri.strip_prefix("netease:album:").unwrap_or(id_or_uri))?;
                Ok(format!("netease:album:{raw_id}"))
            }
            MetaKind::Artist => {
                let raw_id = valid_positive_id(id_or_uri.strip_prefix("netease:artist:").unwrap_or(id_or_uri))?;
                Ok(format!("netease:artist:{raw_id}"))
            }
            MetaKind::LikedSongs => Ok(String::new()),
            _ => Err(EngineError::new(ErrorCode::Shape, "unsupported collection kind")),
        }
    }

    fn collection_scope(&self, kind: MetaKind, key: &str, generation: u64) -> Result<String, EngineError> {
        if kind == MetaKind::LikedSongs || key == DAILY_PLAYLIST_URI {
            return Ok(self.require_profile(generation)?.id);
        }
        Ok(self.public_page_profile(generation)?.map_or_else(|| SIGNED_OUT_SCOPE.to_string(), |p| p.id))
    }

    /// Queries a playlist, album, artist, or Liked Songs collection with cache + SWR.
    pub(super) fn query_collection(
        &self,
        kind: MetaKind,
        id_or_uri: &str,
        force: bool,
        generation: u64,
    ) -> Result<(Collection, bool), EngineError> {
        let key = Self::normalize_collection_key(kind, id_or_uri)?;
        if !force {
            let _session = self.lock_session(generation)?;
            if let Some(scope) = self.cache_scope()
                && let Some(rec) = self.cache.get_meta::<Collection>(&scope, kind, &key) {
                    self.cache_tracks(&rec.value.tracks);
                    return Ok((rec.value, !rec.fresh));
                }
        }
        let col = self.fetch_and_cache_collection(kind, &key, false, generation)?;
        Ok((col, false))
    }

    fn fetch_and_cache_collection(
        &self,
        kind: MetaKind,
        key: &str,
        emit_on_update: bool,
        generation: u64,
    ) -> Result<Collection, EngineError> {
        let scope = self.collection_scope(kind, key, generation)?;
        let meta_gen = self.cache.meta_gen();
        let liked_version = if kind == MetaKind::LikedSongs {
            *self.liked_revision.lock().unwrap()
        } else {
            0
        };
        let out = self
            .singleflight
            .run((scope.clone(), kind, key.to_string(), generation, meta_gen, liked_version), || {
                let col = match kind {
                    MetaKind::Playlist => self.fetch_playlist_uncached(key, generation)?,
                    MetaKind::Album => self.fetch_album_uncached(key, generation)?,
                    MetaKind::Artist => self.fetch_artist_uncached(key, generation)?,
                    MetaKind::LikedSongs => self.fetch_liked_songs_uncached(&scope, generation)?,
                    _ => return Err(EngineError::new(ErrorCode::Shape, "unsupported collection kind")),
                };
                let _session = self.lock_session(generation)?;
                let _liked_revision = (kind == MetaKind::LikedSongs)
                    .then(|| self.lock_likes(liked_version))
                    .transpose()?;
                let outcome =
                    self.cache
                        .put_meta(Some(meta_gen), &scope, kind, key, &col, now_epoch_ms());
                if emit_on_update && outcome.changed()
                    && let Some(entry_kind) = kind.to_entry_kind() {
                        let event_key = if kind == MetaKind::LikedSongs {
                            String::new()
                        } else {
                            key.to_string()
                        };
                        self.cache.emit_update(entry_kind, event_key);
                    }
                Ok(CommandOutput::Collection(col))
            })?;
        match out {
            CommandOutput::Collection(col) => Ok(col),
            _ => Err(EngineError::new(ErrorCode::Shape, "unexpected collection output")),
        }
    }

    fn fetch_playlist_uncached(&self, uri: &str, generation: u64) -> Result<Collection, EngineError> {
        if uri == DAILY_PLAYLIST_URI {
            let meta_gen = self.cache.meta_gen();
            let profile = self.require_profile(generation)?;
            let res = self.request_for_session("/api/v3/discovery/recommend/songs", &HashMap::new(), false, generation)?;
            let songs = res
                .get("data")
                .and_then(|d| d.get("dailySongs"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let ids: Vec<String> = songs
                .iter()
                .filter_map(|s| s.get("id").and_then(value_id_str))
                .collect();
            let tracks = self.song_details_with_fallback(&ids, &songs, generation, RequestLimits::default())?;

            let collection = Collection {
                header: Header {
                    uri: DAILY_PLAYLIST_URI.to_string(),
                    kind: "playlist".to_string(),
                    name: "每日推荐".to_string(),
                    subtitle: "网易云音乐".to_string(),
                    image: first_track_cover(&tracks),
                    description: "根据你的音乐口味生成，每天 6:00 更新".to_string(),
                },
                total: tracks.len() as f64,
                tracks,
                releases: Vec::new(),
            };
            let _session = self.lock_session(generation)?;
            if self.cache.meta_gen() == meta_gen {
                self.cache_daily_cover(&profile.id, &collection.header.image);
            }
            return Ok(collection);
        }

        let raw_id = valid_positive_id(uri.strip_prefix("netease:playlist:").unwrap_or(uri))?;
        let p = self.fetch_playlist_detail(&raw_id, generation)?;
        let parsed = parse_playlist_detail(&p);
        let mut tracks = self.song_details_with_fallback(&parsed.track_ids, parsed.preview_tracks, generation, RequestLimits::default())?;
        apply_added_at(&mut tracks, &parsed.track_added_at);
        let total = parsed.track_count.unwrap_or(tracks.len() as f64);

        Ok(Collection {
            header: Header {
                uri: format!("netease:playlist:{raw_id}"),
                kind: "playlist".to_string(),
                name: parsed.name,
                subtitle: parsed.subtitle,
                image: parsed.image,
                description: parsed.description,
            },
            total,
            tracks,
            releases: Vec::new(),
        })
    }

    fn fetch_album_uncached(&self, id_or_uri: &str, generation: u64) -> Result<Collection, EngineError> {
        let raw_id = valid_positive_id(id_or_uri.strip_prefix("netease:album:").unwrap_or(id_or_uri))?;
        let path = format!("/api/v1/album/{raw_id}");
        let res = self.request_for_session(&path, &HashMap::new(), false, generation)?;
        let a = res
            .get("album")
            .ok_or_else(|| EngineError::new(ErrorCode::NotFound, "专辑不存在或不可用"))?;

        let name = a.get("name").and_then(Value::as_str).unwrap_or("专辑").to_string();
        let mut subtitle = a
            .get("artists")
            .and_then(Value::as_array)
            .map(|artists| {
                artists
                    .iter()
                    .filter_map(|ar| ar.get("name").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        if subtitle.is_empty() {
            subtitle = a
                .get("artist")
                .and_then(|ar| ar.get("name").and_then(Value::as_str))
                .unwrap_or_default()
                .to_string();
        }
        let image = artwork_url(a.get("picUrl").and_then(Value::as_str));
        let description = a.get("description").and_then(Value::as_str).unwrap_or("").to_string();

        let raw_songs = res
            .get("songs")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let song_ids: Vec<String> = raw_songs
            .iter()
            .filter_map(|s| s.get("id").and_then(value_id_str))
            .collect();

        let tracks = self.song_details_with_fallback(&song_ids, raw_songs, generation, RequestLimits::default())?;

        Ok(Collection {
            header: Header {
                uri: format!("netease:album:{raw_id}"),
                kind: "album".to_string(),
                name,
                subtitle,
                image,
                description,
            },
            total: tracks.len() as f64,
            tracks,
            releases: Vec::new(),
        })
    }

    fn fetch_artist_uncached(&self, id_or_uri: &str, generation: u64) -> Result<Collection, EngineError> {
        let raw_id = valid_positive_id(id_or_uri.strip_prefix("netease:artist:").unwrap_or(id_or_uri))?;
        let artist_path = format!("/api/v1/artist/{raw_id}");
        let albums_path = format!("/api/artist/albums/{raw_id}");

        let (res, alb_res) = std::thread::scope(|scope| {
            let artist_h = scope.spawn(|| self.request_for_session(&artist_path, &HashMap::new(), false, generation));
            let albums_h = scope.spawn(|| {
                let mut album_params = HashMap::new();
                album_params.insert("limit", json!(50));
                self.request_for_session(&albums_path, &album_params, false, generation)
            });
            (
                artist_h.join().unwrap_or_else(|_| Err(EngineError::new(ErrorCode::Internal, "artist request failed"))),
                albums_h.join().unwrap_or_else(|_| Err(EngineError::new(ErrorCode::Internal, "artist albums request failed"))),
            )
        });

        let res = res?;
        let ar = res
            .get("artist")
            .ok_or_else(|| EngineError::new(ErrorCode::NotFound, "歌手不存在或不可用"))?;

        let name = ar.get("name").and_then(Value::as_str).unwrap_or("歌手").to_string();
        let image = artwork_url(ar.get("picUrl").or_else(|| ar.get("img1v1Url")).and_then(Value::as_str));
        let description = ar.get("briefDesc").and_then(Value::as_str).unwrap_or("").to_string();

        let raw_hot = res
            .get("hotSongs")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let hot_ids: Vec<String> = raw_hot
            .iter()
            .filter_map(|s| s.get("id").and_then(value_id_str))
            .collect();
        let tracks = self.song_details_with_fallback(&hot_ids, raw_hot, generation, RequestLimits::default())?;

        let releases = alb_res
            .ok()
            .and_then(|r| r.get("hotAlbums").and_then(Value::as_array).cloned())
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| {
                        let id = a.get("id").and_then(value_id_str)?;
                        let a_name = a.get("name")?.as_str()?.to_string();
                        let a_img = artwork_url(a.get("picUrl").and_then(Value::as_str));
                        Some(Item {
                            uri: format!("netease:album:{id}"),
                            kind: "album".to_string(),
                            name: a_name,
                            subtitle: "专辑".to_string(),
                            image: a_img,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(Collection {
            header: Header {
                uri: format!("netease:artist:{raw_id}"),
                kind: "artist".to_string(),
                name,
                subtitle: "歌手".to_string(),
                image,
                description,
            },
            total: tracks.len() as f64,
            tracks,
            releases,
        })
    }

    fn likes_changed() -> EngineError {
        EngineError::new(ErrorCode::Internal, "收藏状态已变更，请刷新")
    }

    fn lock_likes(&self, expected: u64) -> Result<std::sync::MutexGuard<'_, u64>, EngineError> {
        let revision = self.liked_revision.lock().unwrap();
        if *revision == expected {
            Ok(revision)
        } else {
            Err(Self::likes_changed())
        }
    }

    fn remember_liked_ids(&self, uid: &str, ids: Vec<String>, fetched_at_ms: i64) {
        *self.liked_cache.lock().unwrap() = Some(LikedCache {
            uid: uid.to_string(),
            id_set: ids.iter().cloned().collect(),
            ids,
            fetched_at_ms,
            at: Instant::now(),
        });
    }

    fn liked_ids_for(&self, uid: &str, generation: u64) -> Result<Vec<String>, EngineError> {
        let (meta_gen, revision) = {
            let _session = self.lock_session(generation)?;
            if !self.is_signed_in() || self.cache.scope().as_deref() != Some(uid) {
                return Err(Self::session_changed());
            }
            if let Some(cache) = self.liked_cache.lock().unwrap().as_ref()
                && cache.uid == uid
                && MetaKind::LikedIds.is_fresh("", cache.fetched_at_ms, now_epoch_ms())
                && cache.at.elapsed() < LIKED_TTL
            {
                return Ok(cache.ids.clone());
            }
            if let Some(rec) = self.cache.get_meta::<Vec<String>>(uid, MetaKind::LikedIds, "")
                && rec.fresh
            {
                self.remember_liked_ids(uid, rec.value.clone(), rec.fetched_at);
                return Ok(rec.value);
            }
            (self.cache.meta_gen(), *self.liked_revision.lock().unwrap())
        };

        let mut params = HashMap::new();
        params.insert("uid", json!(uid));
        let res = self.request_for_session("/api/song/like/get", &params, true, generation)?;
        let ids: Vec<String> = res
            .get("ids")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(value_id_str).collect())
            .unwrap_or_default();
        let _session = self.lock_session(generation)?;
        let _revision = self.lock_likes(revision)?;
        if self.cache.meta_gen() == meta_gen {
            let now_ms = now_epoch_ms();
            self.cache.put_meta(Some(meta_gen), uid, MetaKind::LikedIds, "", &ids, now_ms);
            self.remember_liked_ids(uid, ids.clone(), now_ms);
        }
        Ok(ids)
    }

    /// Non-blocking cache lookup for whether `id_or_uri` is liked; returns `(liked, needs_refresh)`.
    pub fn cached_track_liked(&self, id_or_uri: &str) -> (bool, bool) {
        let _session = self.auth_generation.lock().unwrap();
        if !self.is_signed_in() {
            return (false, false);
        }
        let raw_id = id_or_uri.strip_prefix("netease:track:").unwrap_or(id_or_uri);
        if raw_id.is_empty() {
            return (false, false);
        }
        let Some(uid) = self.cache.scope() else {
            return (false, true);
        };
        {
            let lock = self.liked_cache.lock().unwrap();
            if let Some(c) = lock.as_ref().filter(|c| c.uid == uid) {
                let fresh = MetaKind::LikedIds.is_fresh("", c.fetched_at_ms, now_epoch_ms())
                    && c.at.elapsed() < LIKED_TTL;
                return (c.id_set.contains(raw_id), !fresh);
            }
        }
        if let Some(rec) = self.cache.get_meta::<Vec<String>>(&uid, MetaKind::LikedIds, "") {
            let liked = rec.value.iter().any(|id| id == raw_id);
            self.remember_liked_ids(&uid, rec.value, rec.fetched_at);
            return (liked, !rec.fresh);
        }
        (false, true)
    }

    /// Triggers a deduplicated background refresh of the user's liked track IDs.
    pub fn try_start_liked_refresh(self: &Arc<Self>, on_done: impl FnOnce() + Send + 'static) {
        let (generation, signed_in) = self.auth_state();
        if !signed_in {
            return;
        }
        if self.liked_refreshing.swap(true, Ordering::AcqRel) {
            return;
        }
        let client = Arc::clone(self);
        if std::thread::Builder::new()
            .name("netease-liked-refresh".into())
            .spawn(move || {
                struct Reset<'a>(&'a AtomicBool);
                impl Drop for Reset<'_> {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::Release);
                    }
                }
                let _reset = Reset(&client.liked_refreshing);
                let scope = {
                    let Ok(_session) = client.lock_session(generation) else { return };
                    client.cache_scope()
                };
                let uid = scope.or_else(|| client.require_profile(generation).ok().map(|p| p.id));
                if let Some(uid) = uid
                    && client.liked_ids_for(&uid, generation).is_ok()
                {
                    on_done();
                }
            })
            .is_err()
        {
            self.liked_refreshing.store(false, Ordering::Release);
        }
    }

    fn cache_tracks(&self, tracks: &[Track]) {
        if tracks.is_empty() {
            return;
        }
        let mut cache = self.track_cache.lock().unwrap();
        if cache.len() + tracks.len() > TRACK_CACHE_MAX {
            cache.retain(|_, (_, at)| at.elapsed() < TRACK_MEMORY_TTL);
            if cache.len() + tracks.len() > TRACK_CACHE_MAX {
                cache.clear();
            }
        }
        let now = Instant::now();
        for track in tracks {
            if !track.uri.is_empty() && !track.name.is_empty() && track.name != "歌曲暂不可用" {
                cache.insert(track.uri.clone(), (track.clone(), now));
            }
        }
    }

    /// Returns a recently fetched `Track` by URI without performing network requests.
    pub fn cached_track(&self, id_or_uri: &str) -> Option<Track> {
        let uri = if id_or_uri.starts_with("netease:track:") {
            id_or_uri.to_string()
        } else {
            format!("netease:track:{id_or_uri}")
        };
        let mut cache = self.track_cache.lock().unwrap();
        if let Some((track, at)) = cache.get(&uri) {
            if at.elapsed() < TRACK_MEMORY_TTL {
                return Some(track.clone());
            }
            cache.remove(&uri);
        }
        None
    }

    fn patch_daily_cover_in_cached_pages(&self, uid: &str, cover: &str) {
        if cover.is_empty() {
            return;
        }
        let now_ms = now_epoch_ms();
        if let Some(mut home) = self
            .cache
            .get_meta::<Home>(uid, MetaKind::Home, "")
            .map(|r| r.value)
        {
            let mut changed = false;
            for section in &mut home.sections {
                for item in &mut section.items {
                    if item.uri == DAILY_PLAYLIST_URI && item.image != cover {
                        item.image = cover.to_string();
                        changed = true;
                    }
                }
            }
            if changed {
                self.cache
                    .patch_meta_preserving_age(uid, MetaKind::Home, "", &home, now_ms);
            }
        }

        if let Some(mut lib) = self
            .cache
            .get_meta::<Library>(uid, MetaKind::Library, "")
            .map(|r| r.value)
        {
            let mut changed = false;
            for item in &mut lib.items {
                if item.uri == DAILY_PLAYLIST_URI && item.image != cover {
                    item.image = cover.to_string();
                    changed = true;
                }
            }
            if changed {
                self.cache
                    .patch_meta_preserving_age(uid, MetaKind::Library, "", &lib, now_ms);
            }
        }
    }

    fn cache_daily_cover(&self, uid: &str, cover: &str) {
        if cover.is_empty() {
            return;
        }
        let meta_gen = self.cache.meta_gen();
        self.cache.put_meta(
            Some(meta_gen),
            uid,
            MetaKind::DailyCover,
            "",
            &cover.to_string(),
            now_epoch_ms(),
        );
        self.patch_daily_cover_in_cached_pages(uid, cover);
    }

    fn cached_daily_cover(&self, uid: &str) -> Option<String> {
        if let Some(rec) = self.cache.get_meta::<String>(uid, MetaKind::DailyCover, "")
            && rec.fresh && !rec.value.is_empty() {
                return Some(rec.value);
            }
        if let Some(rec) = self
            .cache
            .get_meta::<Collection>(uid, MetaKind::Playlist, DAILY_PLAYLIST_URI)
            && rec.fresh && !rec.value.header.image.is_empty() {
                return Some(rec.value.header.image);
            }
        None
    }

    fn daily_cover(&self, uid: &str, generation: u64) -> String {
        {
            let Ok(_session) = self.lock_session(generation) else { return String::new() };
            if let Some(cover) = self.cached_daily_cover(uid) {
                return cover;
            }
        }
        let meta_gen = self.cache.meta_gen();
        let res = self.singleflight.run(
            (uid.to_string(), MetaKind::DailyCover, String::new(), generation, meta_gen, 0),
            || {
                let res = self.request_for_session("/api/v3/discovery/recommend/songs", &HashMap::new(), false, generation)?;
                let cover = daily_cover_from_response(&res);
                let _session = self.lock_session(generation)?;
                if !cover.is_empty() {
                    let still_same_user = self
                        .profile
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|p| p.id == uid);
                    if still_same_user {
                        self.cache.put_meta(
                            Some(meta_gen),
                            uid,
                            MetaKind::DailyCover,
                            "",
                            &cover,
                            now_epoch_ms(),
                        );
                    }
                }
                Ok(CommandOutput::Colors(crate::music::model::CoverColor {
                    hex: cover,
                    palette: Vec::new(),
                }))
            },
        );
        match res {
            Ok(CommandOutput::Colors(c)) => c.hex,
            _ => String::new(),
        }
    }

    fn collection_key_for_playback(uri: &str) -> Option<(MetaKind, &str)> {
        if uri == LIKED_COLLECTION_URI {
            Some((MetaKind::LikedSongs, ""))
        } else if uri.starts_with("netease:playlist:") {
            Some((MetaKind::Playlist, uri))
        } else if uri.starts_with("netease:album:") {
            Some((MetaKind::Album, uri))
        } else if uri.starts_with("netease:artist:") {
            Some((MetaKind::Artist, uri))
        } else {
            None
        }
    }

    /// Returns cached tracks for `uri` from SQLite without hitting the network.
    pub(super) fn cached_collection_tracks(&self, uri: &str, generation: u64) -> Result<Option<Vec<Track>>, EngineError> {
        let _session = self.lock_session(generation)?;
        let Some((kind, key)) = Self::collection_key_for_playback(uri) else { return Ok(None) };
        let record = self.cache_scope().and_then(|scope| self.cache.get_meta::<Collection>(&scope, kind, key));
        let Some(rec) = record.filter(|rec| !rec.value.tracks.is_empty()) else { return Ok(None) };
        self.cache_tracks(&rec.value.tracks);
        Ok(Some(rec.value.tracks))
    }

    /// Returns tracks for playback from the same account as the initiating command.
    pub(super) fn collection_tracks_for_playback(&self, uri: &str, generation: u64) -> Result<Vec<Track>, EngineError> {
        let Some((kind, key)) = Self::collection_key_for_playback(uri) else { return Ok(Vec::new()) };
        let (collection, _) = self.query_collection(kind, key, false, generation)?;
        Ok(collection.tracks)
    }

    fn fetch_playlist_detail(&self, raw_id: &str, generation: u64) -> Result<Value, EngineError> {
        let mut params = HashMap::new();
        params.insert("id", json!(raw_id));
        params.insert("n", json!(PLAYLIST_PREVIEW_LIMIT));
        let res = self.request_for_session("/api/v6/playlist/detail", &params, false, generation)?;
        res.get("playlist")
            .cloned()
            .ok_or_else(|| EngineError::new(ErrorCode::NotFound, "歌单不存在或无权访问"))
    }

    fn fetch_user_playlist_page(&self, uid: &str, offset: usize, generation: u64) -> Result<Value, EngineError> {
        let mut params = HashMap::new();
        params.insert("uid", json!(uid));
        params.insert("limit", json!(200));
        params.insert("offset", json!(offset));
        self.request_for_session("/api/user/playlist", &params, false, generation)
    }

    fn liked_playlist_id(&self, uid: &str, generation: u64) -> Result<Option<String>, EngineError> {
        let meta_gen = self.cache.meta_gen();
        {
            let _session = self.lock_session(generation)?;
            let lock = self.liked_playlist_id.lock().unwrap();
            if let Some((cached_uid, pid)) = lock.as_ref()
                && cached_uid == uid {
                    return Ok(Some(pid.clone()));
                }
        }

        let mut offset = 0usize;
        while offset < 2000 {
            let res = self.fetch_user_playlist_page(uid, offset, generation)?;
            let arr = res.get("playlist").and_then(Value::as_array);
            let page_len = arr.map_or(0, Vec::len);

            if let Some(arr) = arr {
                for p in arr {
                    if is_own_liked_playlist(p, uid)
                        && let Some(id) = p.get("id").and_then(value_id_str) {
                            self.remember_liked_playlist_id(generation, meta_gen, uid, id.clone())?;
                            return Ok(Some(id));
                        }
                }
            }

            let more = res.get("more").and_then(Value::as_bool).unwrap_or(false);
            if !more || page_len < 200 {
                break;
            }
            offset += page_len;
        }

        Ok(None)
    }

    fn remember_liked_playlist_id(&self, generation: u64, meta_gen: u64, uid: &str, id: String) -> Result<(), EngineError> {
        let _session = self.lock_session(generation)?;
        if self.cache.meta_gen() == meta_gen && self.cache.scope().as_deref() == Some(uid) {
            *self.liked_playlist_id.lock().unwrap() = Some((uid.to_string(), id));
        }
        Ok(())
    }

    fn fetch_liked_songs_uncached(&self, uid: &str, generation: u64) -> Result<Collection, EngineError> {
        let profile = self.require_profile(generation)?;
        if profile.id != uid {
            return Err(Self::session_changed());
        }

        let mut playlist_result = None;
        if let Some(pid) = self.liked_playlist_id(uid, generation)? {
            match self.fetch_playlist_detail(&pid, generation) {
                Ok(p) => {
                    let parsed = parse_playlist_detail(&p);
                    let mut tracks = self.song_details_with_fallback(&parsed.track_ids, parsed.preview_tracks, generation, RequestLimits::default())?;
                    apply_added_at(&mut tracks, &parsed.track_added_at);
                    let cover = tracks
                        .first()
                        .map(|t| t.image.clone())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(parsed.image);
                    let total_count = parsed
                        .track_count
                        .map(|n| n.max(0.0).round() as usize)
                        .unwrap_or(tracks.len())
                        .max(tracks.len());
                    playlist_result = Some((tracks, cover, total_count));
                }
                Err(err) if err.code == ErrorCode::NotFound => {
                    let _session = self.lock_session(generation)?;
                    *self.liked_playlist_id.lock().unwrap() = None;
                }
                Err(err) => return Err(err),
            }
        }

        let (tracks, cover, total_count) = match playlist_result {
            Some(found) => found,
            None => {
                let ids = self.liked_ids_for(uid, generation)?;
                let tracks = self.song_details(&ids, generation)?;
                let cover = tracks.first().map(|t| t.image.clone()).unwrap_or_default();
                let total_count = ids.len().max(tracks.len());
                (tracks, cover, total_count)
            }
        };

        Ok(Collection {
            header: Header {
                uri: LIKED_COLLECTION_URI.to_string(),
                kind: "collection".to_string(),
                name: "我喜欢的音乐".to_string(),
                subtitle: profile.name,
                image: cover,
                description: format!("网易云音乐 · 共 {total_count} 首喜欢的音乐"),
            },
            total: total_count as f64,
            tracks,
            releases: Vec::new(),
        })
    }

    /// Queries the user's library playlists with cache + SWR.
    pub(super) fn query_library(&self, force: bool, generation: u64) -> Result<(Library, bool), EngineError> {
        if !force && let Some(rec) = self.read_account_cache::<Library>(generation, MetaKind::Library, "")? {
            return Ok((rec.value, !rec.fresh));
        }
        Ok((self.fetch_and_cache_library(false, generation)?, false))
    }

    fn fetch_and_cache_library(&self, emit_on_update: bool, generation: u64) -> Result<Library, EngineError> {
        let profile = self.require_profile(generation)?;
        let scope = profile.id.clone();
        let meta_gen = self.cache.meta_gen();
        let out = self
            .singleflight
            .run((scope.clone(), MetaKind::Library, String::new(), generation, meta_gen, 0), || {
                let lib = self.fetch_library_uncached(&profile, generation, meta_gen)?;
                let _session = self.lock_session(generation)?;
                let outcome =
                    self.cache
                        .put_meta(Some(meta_gen), &scope, MetaKind::Library, "", &lib, now_epoch_ms());
                if emit_on_update && outcome.changed() {
                    self.cache.emit_update(CacheEntryKind::Library, String::new());
                }
                Ok(CommandOutput::Library(lib))
            })?;
        match out {
            CommandOutput::Library(lib) => Ok(lib),
            _ => Err(EngineError::new(ErrorCode::Shape, "unexpected library output")),
        }
    }

    fn fetch_library_uncached(&self, profile: &NetEaseProfile, generation: u64, meta_gen: u64) -> Result<Library, EngineError> {

        let (daily_cover, playlists_res) = std::thread::scope(|scope| {
            let uid = profile.id.as_str();
            let daily_handle = scope.spawn(move || self.daily_cover(uid, generation));
            let playlists_res = (|| -> Result<(String, Vec<Item>), EngineError> {
                let mut playlist_items = Vec::new();
                let mut liked_cover = String::new();
                let mut offset = 0usize;

                while offset < 2000 {
                    let res = self.fetch_user_playlist_page(&profile.id, offset, generation)?;
                    let arr = res.get("playlist").and_then(Value::as_array);
                    let page_len = arr.map_or(0, Vec::len);

                    if let Some(arr) = arr {
                        for p in arr {
                            if is_own_liked_playlist(p, &profile.id) {
                                if let Some(id) = p.get("id").and_then(value_id_str) {
                                    self.remember_liked_playlist_id(generation, meta_gen, &profile.id, id)?;
                                }
                                if liked_cover.is_empty() {
                                    liked_cover = artwork_url(p.get("coverImgUrl").and_then(Value::as_str));
                                }
                                continue;
                            }
                            if let Some(id) = p.get("id").and_then(value_id_str) {
                                let name = p.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                                let count = p.get("trackCount").and_then(Value::as_i64).unwrap_or(0);
                                let owner = p
                                    .get("creator")
                                    .and_then(|c| c.get("nickname").and_then(Value::as_str))
                                    .unwrap_or("");
                                let image = artwork_url(p.get("coverImgUrl").and_then(Value::as_str));
                                playlist_items.push(Item {
                                    uri: format!("netease:playlist:{id}"),
                                    kind: "playlist".to_string(),
                                    name,
                                    subtitle: format!("{count} 首 · by {owner}"),
                                    image,
                                });
                            }
                        }
                    }

                    let more = res.get("more").and_then(Value::as_bool).unwrap_or(false);
                    if !more || page_len < 200 {
                        break;
                    }
                    offset += page_len;
                }

                Ok((liked_cover, playlist_items))
            })();
            let daily_cover = daily_handle.join().unwrap_or_default();
            (daily_cover, playlists_res)
        });
        let (liked_cover, playlist_items) = playlists_res?;

        let mut items = vec![
            Item {
                uri: LIKED_COLLECTION_URI.to_string(),
                kind: "collection".to_string(),
                name: "我喜欢的音乐".to_string(),
                subtitle: "心动精选".to_string(),
                image: liked_cover,
            },
            Item {
                uri: DAILY_PLAYLIST_URI.to_string(),
                kind: "playlist".to_string(),
                name: "每日推荐".to_string(),
                subtitle: "每天更新".to_string(),
                image: daily_cover,
            },
        ];
        items.extend(playlist_items);

        Ok(Library { items })
    }

    /// Queries the signed-in user profile (`Me`) with cache + SWR.
    pub(super) fn query_me(&self, force: bool, generation: u64) -> Result<(Me, bool), EngineError> {
        if !force && let Some(rec) = self.read_account_cache::<Me>(generation, MetaKind::Me, "")? {
            return Ok((rec.value, !rec.fresh));
        }
        Ok((self.fetch_and_cache_me(false, generation)?, false))
    }

    fn fetch_and_cache_me(&self, emit_on_update: bool, generation: u64) -> Result<Me, EngineError> {
        let (scope, meta_gen) = {
            let _session = self.lock_session(generation)?;
            (self.cache_scope().unwrap_or_default(), self.cache.meta_gen())
        };
        let out = self
            .singleflight
            .run((scope, MetaKind::Me, String::new(), generation, meta_gen, 0), || {
                let profile = self.refresh_profile_for_session(generation)?
                    .ok_or_else(|| EngineError::new(ErrorCode::SignedOut, "请先扫码登录网易云音乐"))?;
                let _session = self.lock_session(generation)?;
                let me = Me {
                    id: profile.id.clone(),
                    name: profile.name.clone(),
                    username: profile.name,
                    image: profile.avatar_url,
                };
                let outcome =
                    self.cache
                        .put_meta(Some(meta_gen), &me.id, MetaKind::Me, "", &me, now_epoch_ms());
                if emit_on_update && outcome.changed() {
                    self.cache.emit_update(CacheEntryKind::Me, String::new());
                }
                Ok(CommandOutput::Me(me))
            })?;
        match out {
            CommandOutput::Me(m) => Ok(m),
            _ => Err(EngineError::new(ErrorCode::Shape, "unexpected me output")),
        }
    }

    /// Queries lyrics for `id_or_uri` using the 30-day global SQLite cache + SWR.
    pub(super) fn query_lyrics(&self, id_or_uri: &str, force: bool, generation: u64) -> Result<(Lyrics, bool), EngineError> {
        let raw_id = valid_positive_id(id_or_uri.strip_prefix("netease:track:").unwrap_or(id_or_uri))?;
        let key = format!("netease:track:{raw_id}");
        if !force
            && let Some(rec) = self.cache.get_meta::<Lyrics>(GLOBAL_SCOPE, MetaKind::Lyrics, &key) {
                return Ok((rec.value, !rec.fresh));
            }
        let lyrics = self.fetch_and_cache_lyrics(&raw_id, &key, false, generation)?;
        Ok((lyrics, false))
    }

    fn fetch_and_cache_lyrics(
        &self,
        raw_id: &str,
        key: &str,
        emit_on_update: bool,
        generation: u64,
    ) -> Result<Lyrics, EngineError> {
        let meta_gen = self.cache.meta_gen();
        let out = self
            .singleflight
            .run((GLOBAL_SCOPE.to_string(), MetaKind::Lyrics, key.to_string(), generation, meta_gen, 0), || {
                let lyrics = self.fetch_lyrics_uncached(raw_id, generation)?;
                let _session = self.lock_session(generation)?;
                let outcome = self.cache.put_meta(
                    Some(meta_gen),
                    GLOBAL_SCOPE,
                    MetaKind::Lyrics,
                    key,
                    &lyrics,
                    now_epoch_ms(),
                );
                if emit_on_update && outcome.changed() {
                    self.cache.emit_update(CacheEntryKind::Lyrics, key.to_string());
                }
                Ok(CommandOutput::Lyrics(lyrics))
            })?;
        match out {
            CommandOutput::Lyrics(l) => Ok(l),
            _ => Err(EngineError::new(ErrorCode::Shape, "unexpected lyrics output")),
        }
    }

    fn fetch_lyrics_uncached(&self, raw_id: &str, generation: u64) -> Result<Lyrics, EngineError> {
        let mut params = HashMap::new();
        params.insert("id", json!(raw_id));
        params.insert("lv", json!(1));
        params.insert("tv", json!(-1));

        let res = self.request_for_session("/api/song/lyric", &params, false, generation)?;
        let no_lyrics = |response: &Value| {
            ["nolyric", "uncollected"].iter().any(|key| response.get(key).and_then(Value::as_bool) == Some(true))
        };
        if no_lyrics(&res) {
            return Ok(parse_lyrics(""));
        }
        let mut lrc = res
            .get("lrc")
            .and_then(|l| l.get("lyric"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        if lrc.trim().is_empty() {
            // Fallback to desktop lyric API
            let mut eapi_params = HashMap::new();
            eapi_params.insert("id", json!(raw_id));
            eapi_params.insert("cp", json!(false));
            eapi_params.insert("tv", json!(0));
            eapi_params.insert("lv", json!(0));
            eapi_params.insert("rv", json!(0));
            eapi_params.insert("kv", json!(0));
            eapi_params.insert("yv", json!(0));
            eapi_params.insert("ytv", json!(0));
            eapi_params.insert("yrv", json!(0));
            let desktop = self.request_for_session("/api/song/lyric/v1", &eapi_params, true, generation)?;
            if let Some(text) = desktop.get("lrc").and_then(|l| l.get("lyric")).and_then(Value::as_str) {
                lrc = text.to_string();
            } else if !no_lyrics(&desktop) {
                return Err(EngineError::new(ErrorCode::Shape, "网易云歌词响应缺少有效内容"));
            }
        }

        Ok(parse_lyrics(&lrc))
    }

    /// Revalidates a stale entry for the session that scheduled the work.
    pub(super) fn revalidate_entry(&self, kind: CacheEntryKind, key: Option<&str>, generation: u64) -> Result<(), EngineError> {
        {
            let _session = self.lock_session(generation)?;
            if matches!(kind, CacheEntryKind::Library | CacheEntryKind::Me | CacheEntryKind::LikedSongs)
                && !self.is_signed_in()
            {
                return Ok(());
            }
        }
        match kind {
            CacheEntryKind::Home => {
                if !self.read_account_cache::<Home>(generation, MetaKind::Home, "")?.is_some_and(|r| r.fresh) {
                    self.fetch_and_cache_home(true, generation)?;
                }
            }
            CacheEntryKind::Library => {
                if !self.read_account_cache::<Library>(generation, MetaKind::Library, "")?.is_some_and(|r| r.fresh) {
                    self.fetch_and_cache_library(true, generation)?;
                }
            }
            CacheEntryKind::Me => {
                if !self.read_account_cache::<Me>(generation, MetaKind::Me, "")?.is_some_and(|r| r.fresh) {
                    self.fetch_and_cache_me(true, generation)?;
                }
            }
            CacheEntryKind::Playlist | CacheEntryKind::Album | CacheEntryKind::Artist | CacheEntryKind::LikedSongs => {
                let meta_kind = MetaKind::from_entry_kind(kind);
                let normalized = Self::normalize_collection_key(meta_kind, key.unwrap_or_default())?;
                if !self.read_account_cache::<Collection>(generation, meta_kind, &normalized)?.is_some_and(|r| r.fresh) {
                    self.fetch_and_cache_collection(meta_kind, &normalized, true, generation)?;
                }
            }
            CacheEntryKind::Lyrics => {
                let raw = key.unwrap_or_default();
                let raw_id = valid_positive_id(raw.strip_prefix("netease:track:").unwrap_or(raw))?;
                let normalized = format!("netease:track:{raw_id}");
                if !self.cache.get_meta::<Lyrics>(GLOBAL_SCOPE, MetaKind::Lyrics, &normalized).is_some_and(|r| r.fresh) {
                    self.fetch_and_cache_lyrics(&raw_id, &normalized, true, generation)?;
                }
            }
        }
        Ok(())
    }

    /// Background refresh of Liked Songs after mutating the same session's library.
    pub(super) fn refresh_liked_songs_if_changed(&self, generation: u64) -> Result<(), EngineError> {
        self.fetch_and_cache_collection(MetaKind::LikedSongs, "", true, generation).map(|_| ())
    }

    pub(super) fn liked_revision(&self) -> u64 {
        *self.liked_revision.lock().unwrap()
    }
}

struct ParsedPlaylist<'a> {
    name: String,
    subtitle: String,
    image: String,
    description: String,
    preview_tracks: &'a [Value],
    track_ids: Vec<String>,
    track_added_at: Vec<String>,
    track_count: Option<f64>,
}

fn is_own_liked_playlist(p: &Value, uid: &str) -> bool {
    p.get("specialType").and_then(Value::as_i64) == Some(5)
        && p.get("creator")
            .and_then(|c| c.get("userId"))
            .and_then(value_id_str)
            .as_deref()
            == Some(uid)
}

fn apply_added_at(tracks: &mut [Track], added_at: &[String]) {
    for (track, ts) in tracks.iter_mut().zip(added_at.iter()) {
        if !ts.is_empty() {
            track.added_at = ts.clone();
        }
    }
}

fn epoch_ms_to_iso(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let secs = ms / 1000;
    let days = secs.div_euclid(86_400);
    let day_secs = secs.rem_euclid(86_400);
    let hour = day_secs / 3600;
    let minute = (day_secs % 3600) / 60;
    let second = day_secs % 60;
    // Howard Hinnant's civil_from_days algorithm (days since 1970-01-01).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn parse_playlist_detail(p: &Value) -> ParsedPlaylist<'_> {
    let name = p.get("name").and_then(Value::as_str).unwrap_or("歌单").to_string();
    let subtitle = p
        .get("creator")
        .and_then(|c| c.get("nickname").and_then(Value::as_str))
        .unwrap_or("网易云歌单")
        .to_string();
    let image = artwork_url(p.get("coverImgUrl").or_else(|| p.get("picUrl")).and_then(Value::as_str));
    let description = p.get("description").and_then(Value::as_str).unwrap_or("").to_string();
    let preview_tracks = p
        .get("tracks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let (track_ids, track_added_at): (Vec<String>, Vec<String>) = p
        .get("trackIds")
        .and_then(Value::as_array)
        .or_else(|| p.get("tracks").and_then(Value::as_array))
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let id = t.get("id").and_then(value_id_str)?;
                    let added = t
                        .get("at")
                        .and_then(Value::as_i64)
                        .map(epoch_ms_to_iso)
                        .unwrap_or_default();
                    Some((id, added))
                })
                .unzip()
        })
        .unwrap_or_default();
    let track_count = p.get("trackCount").and_then(Value::as_f64);

    ParsedPlaylist {
        name,
        subtitle,
        image,
        description,
        preview_tracks,
        track_ids,
        track_added_at,
        track_count,
    }
}

fn unavailable_track(id_str: &str) -> Track {
    Track {
        uri: format!("netease:track:{id_str}"),
        uid: id_str.to_string(),
        name: "歌曲暂不可用".to_string(),
        artists: String::new(),
        album: String::new(),
        album_uri: String::new(),
        image: String::new(),
        duration_ms: 0.0,
        explicit: false,
        playable: false,
        added_at: String::new(),
        release_date: String::new(),
    }
}

/// Compact each response before retaining it alongside other batches.
struct SongDetailBatch {
    tracks: Vec<(String, Track)>,
    playable: Vec<(String, bool)>,
}

impl SongDetailBatch {
    fn from_response(response: &Value) -> Self {
        let tracks = response["songs"].as_array().into_iter().flatten()
            .filter_map(|song| {
                let id = song.get("id").and_then(value_id_str)?;
                let track = track_from_json(&id, song, false);
                Some((id, track))
            })
            .collect();
        let playable = response["privileges"].as_array().into_iter().flatten()
            .filter_map(|privilege| {
                let id = privilege.get("id").and_then(value_id_str)?;
                let st = privilege.get("st").and_then(Value::as_i64).unwrap_or(0);
                let pl = privilege.get("pl").and_then(Value::as_i64).unwrap_or(0);
                Some((id, st >= 0 && pl > 0))
            })
            .collect();
        Self { tracks, playable }
    }
}

fn build_tracks_from_details(
    ids: &[String],
    mut songs_by_id: HashMap<String, Track>,
    playable_by_id: &HashMap<String, bool>,
    originals: &[Value],
) -> Vec<Track> {
    let fallback_by_id: HashMap<String, &Value> = originals
        .iter()
        .filter_map(|s| s.get("id").and_then(value_id_str).map(|id| (id, s)))
        .collect();

    let mut first_by_id = HashMap::<&str, usize>::with_capacity(ids.len());
    let mut tracks: Vec<Track> = Vec::with_capacity(ids.len());
    for (idx, raw_id) in ids.iter().enumerate() {
        if let Some(&first) = first_by_id.get(raw_id.as_str()) {
            let mut track = tracks[first].clone();
            track.uid = format!("{raw_id}#{idx}");
            tracks.push(track);
            continue;
        }
        first_by_id.insert(raw_id, idx);
        let track = if let Some(mut track) = songs_by_id.remove(raw_id) {
            if let Some(&playable) = playable_by_id.get(raw_id) {
                track.playable = playable;
            }
            track
        } else if let Some(s) = fallback_by_id.get(raw_id) {
            track_from_json(raw_id, s, true)
        } else {
            unavailable_track(raw_id)
        };
        tracks.push(track);
    }
    tracks
}

fn response_code(response: &Value) -> Result<i64, EngineError> {
    response.get("code").and_then(Value::as_i64)
        .ok_or_else(|| EngineError::new(ErrorCode::Shape, "网易云响应缺少有效的业务状态"))
}

fn song_cover_url(s: &Value) -> String {
    let album_obj = s.get("al").or_else(|| s.get("album"));
    artwork_url(album_obj.and_then(|a| a.get("picUrl").and_then(Value::as_str)))
}

fn daily_cover_from_response(res: &Value) -> String {
    res.get("data")
        .and_then(|d| d.get("dailySongs"))
        .and_then(Value::as_array)
        .and_then(|songs| {
            songs
                .iter()
                .map(song_cover_url)
                .find(|cover| !cover.is_empty())
        })
        .unwrap_or_default()
}

fn first_track_cover(tracks: &[Track]) -> String {
    tracks
        .iter()
        .find(|t| !t.image.is_empty())
        .map(|t| t.image.clone())
        .unwrap_or_default()
}

fn track_from_json(id_str: &str, s: &Value, force_unavailable: bool) -> Track {
    let name = s
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(if force_unavailable { "歌曲暂不可用" } else { "" })
        .to_string();

    let artists = s
        .get("ar")
        .or_else(|| s.get("artists"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a.get("name").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();

    let album_obj = s.get("al").or_else(|| s.get("album"));
    let album = album_obj
        .and_then(|a| a.get("name").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let album_id = album_obj
        .and_then(|a| a.get("id").and_then(value_id_str))
        .unwrap_or_default();
    let album_uri = if album_id.is_empty() {
        String::new()
    } else {
        format!("netease:album:{album_id}")
    };
    let image = artwork_url(album_obj.and_then(|a| a.get("picUrl").and_then(Value::as_str)));

    let duration_ms = s
        .get("dt")
        .or_else(|| s.get("duration"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    let playable = if force_unavailable {
        false
    } else if let Some(p) = s.get("privilege") {
        let st = p.get("st").and_then(Value::as_i64).unwrap_or(0);
        let pl = p.get("pl").and_then(Value::as_i64).unwrap_or(0);
        st >= 0 && pl > 0
    } else {
        let fee = s.get("fee").and_then(Value::as_i64).unwrap_or(0);
        fee != 1 && fee != 4
    };

    let release_date = s
        .get("publishTime")
        .or_else(|| album_obj.and_then(|a| a.get("publishTime")))
        .and_then(Value::as_i64)
        .map(epoch_ms_to_iso)
        .unwrap_or_default();

    Track {
        uri: format!("netease:track:{id_str}"),
        uid: id_str.to_string(),
        name,
        artists,
        album,
        album_uri,
        image,
        duration_ms,
        explicit: false,
        playable,
        added_at: String::new(),
        release_date,
    }
}

fn parse_lrc_timestamp_ms(tag: &str) -> Option<f64> {
    let (min_str, sec_part) = tag.split_once(':')?;
    let mins: f64 = min_str.trim().parse().ok()?;
    if mins < 0.0 || !mins.is_finite() {
        return None;
    }
    // Support both `[mm:ss.xx]` and NetEase legacy `[mm:ss:xx]`.
    let normalized_sec = if let Some((s, frac)) = sec_part.split_once(':') {
        format!("{s}.{frac}")
    } else {
        sec_part.to_string()
    };
    let secs: f64 = normalized_sec.trim().parse().ok()?;
    if secs < 0.0 || !secs.is_finite() {
        return None;
    }
    Some(mins * 60_000.0 + secs * 1000.0)
}

fn is_lrc_metadata_tag(tag: &str) -> bool {
    let Some((key, _)) = tag.split_once(':') else { return false };
    let key = key.trim();
    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphabetic())
}

fn parse_lyrics(lrc: &str) -> Lyrics {
    let mut timed_lines = Vec::new();
    let mut plain_lines = Vec::new();

    for raw_line in lrc.lines() {
        let mut rest = raw_line.trim();
        if rest.is_empty() {
            continue;
        }
        let mut timestamps = Vec::new();
        let mut metadata_only = false;
        while rest.starts_with('[') {
            let Some(close_idx) = rest.find(']') else { break };
            let tag = &rest[1..close_idx];
            if let Some(ms) = parse_lrc_timestamp_ms(tag) {
                timestamps.push(ms);
                rest = rest[close_idx + 1..].trim_start();
            } else if is_lrc_metadata_tag(tag) {
                metadata_only = true;
                rest = rest[close_idx + 1..].trim_start();
            } else {
                break;
            }
        }

        if !timestamps.is_empty() {
            let words = if rest.trim().is_empty() {
                "♪".to_string()
            } else {
                rest.trim().to_string()
            };
            for start_ms in timestamps {
                timed_lines.push(LyricLine {
                    start_ms,
                    words: words.clone(),
                });
            }
        } else if !metadata_only && !rest.trim().is_empty() {
            plain_lines.push(LyricLine {
                start_ms: 0.0,
                words: rest.trim().to_string(),
            });
        }
    }

    if !timed_lines.is_empty() {
        timed_lines.sort_by(|a, b| a.start_ms.partial_cmp(&b.start_ms).unwrap_or(std::cmp::Ordering::Equal));
        Lyrics {
            synced: true,
            lines: timed_lines,
            provider: "网易云音乐".to_string(),
        }
    } else {
        Lyrics {
            synced: false,
            lines: plain_lines,
            provider: "网易云音乐".to_string(),
        }
    }
}

fn audio_hint_from_url_or_mime(url: &str, mime_type: Option<&str>) -> Option<String> {
    let path = url.split(['?', '#']).next().unwrap_or("");
    if let Some(ext) = path.rsplit('.').next() {
        let ext = ext.to_ascii_lowercase();
        if matches!(ext.as_str(), "mp3" | "flac" | "ogg" | "m4a" | "aac" | "wav") {
            return Some(ext);
        }
    }
    match mime_type? {
        "audio/mpeg" | "audio/mp3" => Some("mp3".to_string()),
        "audio/flac" | "audio/x-flac" => Some("flac".to_string()),
        "audio/mp4" | "audio/x-m4a" | "audio/aac" => Some("m4a".to_string()),
        "audio/ogg" | "application/ogg" => Some("ogg".to_string()),
        "audio/wav" | "audio/x-wav" | "audio/wave" => Some("wav".to_string()),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StreamLookup {
    /// A playable full-track stream URL.
    Url(String),
    /// The track is restricted (e.g., VIP trial clip or copyright unavailable);
    /// querying additional quality tiers on the same endpoint is pointless.
    Unavailable,
    /// This quality tier or endpoint returned no URL, so a fallback tier or endpoint may be tried.
    TryFallback,
}

fn parse_player_url_response(res: &Value, id_num: u64) -> Result<StreamLookup, EngineError> {
    let code = response_code(res)?;
    if matches!(code, 405 | 429 | 460 | -460) {
        return Err(EngineError::new(ErrorCode::Internal, "网易云暂时限制了请求，请稍后再试"));
    }
    if code != 200 {
        return Err(EngineError::new(ErrorCode::Internal, format!("网易云音频地址请求失败（{code}）")));
    }

    let tracks = res.get("data").and_then(Value::as_array)
        .ok_or_else(|| EngineError::new(ErrorCode::Shape, "网易云响应缺少音频地址列表"))?;
    let Some(audio) = tracks.iter().find(|item| item.get("id").and_then(value_id_u64) == Some(id_num)) else {
        return Ok(StreamLookup::Unavailable);
    };

    if let Some(audio_code) = audio.get("code").and_then(Value::as_i64) {
        if matches!(audio_code, 405 | 429 | 460 | -460) {
            return Err(EngineError::new(ErrorCode::Internal, "网易云暂时限制了请求，请稍后再试"));
        }
        if audio_code >= 500 {
            return Err(EngineError::new(ErrorCode::Internal, "网易云音频服务暂时不可用"));
        }
        if audio_code != 200 {
            return Ok(StreamLookup::Unavailable);
        }
    }

    // freeTrialInfo present and not null indicates only a preview clip rather than complete track
    if let Some(trial) = audio.get("freeTrialInfo")
        && !trial.is_null() {
            return Ok(StreamLookup::Unavailable);
        }

    let raw_url = audio.get("url").and_then(Value::as_str).unwrap_or("");
    if raw_url.is_empty() {
        return Ok(StreamLookup::TryFallback);
    }

    let secure_url = if raw_url.starts_with("http://") {
        raw_url.replacen("http://", "https://", 1)
    } else {
        raw_url.to_string()
    };

    if !url::Url::parse(&secure_url).is_ok_and(|url| allowed_audio_url(&url)) {
        return Err(EngineError::new(ErrorCode::Shape, "网易云返回了无效的音频地址"));
    }

    let audio_type = audio
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if !audio_type.is_empty() && !matches!(audio_type.as_str(), "mp3" | "flac" | "ogg" | "m4a" | "aac" | "wav") {
        return Ok(StreamLookup::TryFallback);
    }

    Ok(StreamLookup::Url(secure_url))
}

impl NetEaseClient {
    fn query_player_url(
        &self,
        id_num: u64,
        level: &str,
        encode_type: &str,
        selection: AudioSelection,
        limits: RequestLimits<'_>,
    ) -> Result<StreamLookup, EngineError> {
        let mut params = HashMap::new();
        params.insert("ids", json!(format!("[{id_num}]")));
        params.insert("level", json!(level));
        params.insert("encodeType", json!(encode_type));

        let res = self.request_for_session_with_limits("/api/song/enhance/player/url/v1", &params, true, selection.generation, limits)?;
        parse_player_url_response(&res, id_num)
    }

    fn quality_tiers(quality: AudioQuality) -> &'static [(&'static str, &'static str)] {
        match quality {
            AudioQuality::Standard => &[("standard", "mp3")],
            AudioQuality::Exhigh => &[("exhigh", "mp3"), ("standard", "mp3")],
            AudioQuality::Lossless => &[("lossless", "flac"), ("exhigh", "mp3"), ("standard", "mp3")],
            AudioQuality::Hires => &[("hires", "flac"), ("lossless", "flac"), ("exhigh", "mp3"), ("standard", "mp3")],
        }
    }

    /// Returns the preferred audio streaming quality.
    pub fn quality(&self) -> AudioQuality {
        AudioQuality::from_u8(self.quality.load(Ordering::Relaxed))
    }

    /// Sets the preferred audio streaming quality, clearing cached stream URLs when changed.
    pub fn set_quality(&self, quality: AudioQuality) -> bool {
        let prev = self.quality.swap(quality.to_u8(), Ordering::AcqRel);
        if prev != quality.to_u8() {
            self.stream_cache.lock().unwrap().clear();
            true
        } else {
            false
        }
    }

    pub(super) fn audio_selection(&self) -> AudioSelection {
        self.audio_selection_for_session(self.auth_state().0)
    }

    pub(super) fn audio_selection_for_session(&self, generation: u64) -> AudioSelection {
        AudioSelection {
            generation,
            quality: self.quality(),
            clear_gen: self.cache.audio_clear_gen(),
        }
    }

    /// Invalidates the failed URL at the quality and session used to resolve it.
    pub(super) fn invalidate_stream_cache(&self, id_or_uri: &str, selection: AudioSelection) {
        let raw_id = id_or_uri.strip_prefix("netease:track:").unwrap_or(id_or_uri);
        if let Ok(id_num) = raw_id.parse::<u64>() {
            self.stream_cache.lock().unwrap().remove(&(selection.generation, id_num, selection.quality));
        }
    }

    /// Looks up a cached audio file at the requested quality.
    pub(super) fn lookup_cached_audio(&self, id_or_uri: &str, quality: AudioQuality) -> Option<crate::music::cache::CachedAudioFile> {
        let raw_id = id_or_uri.strip_prefix("netease:track:").unwrap_or(id_or_uri);
        raw_id.parse::<u64>().ok()?;
        self.cache.lookup_audio(raw_id, quality)
    }

    /// Returns whether `id_or_uri` already has a verified cached audio file on disk at the current quality.
    pub fn is_audio_cached(&self, id_or_uri: &str) -> bool {
        let raw_id = id_or_uri.strip_prefix("netease:track:").unwrap_or(id_or_uri);
        if raw_id.parse::<u64>().is_err() {
            return false;
        }
        self.cache.has_audio(raw_id, self.quality())
    }

    /// Removes any cached audio file on disk for `id_or_uri`.
    pub fn invalidate_audio_cache(&self, id_or_uri: &str) {
        let raw_id = id_or_uri.strip_prefix("netease:track:").unwrap_or(id_or_uri);
        if raw_id.parse::<u64>().is_ok() {
            self.cache.invalidate_audio(raw_id);
        }
    }

    fn open_audio_download(
        &self, url: &str, limits: RequestLimits<'_>,
    ) -> Result<(ureq::http::Response<ureq::Body>, super::http::RequestSlot), AudioHttpError> {
        let slot = self.download_slots.acquire(limits)?;
        let response = open_audio_response(&self.download_agent, url, UA, &format!("{SITE}/"), limits)?;
        Ok((response, slot))
    }

    /// Opens a progressive HTTP audio stream and writes a cache part when caching is enabled.
    pub(super) fn open_audio_stream_with_cache(
        &self,
        stream_url: &str,
        max_bytes: u64,
        cache_target: (&str, AudioSelection, &str),
        is_cancelled: CancelLoad,
        deadline: Instant,
        on_download_done: Option<Box<dyn FnOnce(DownloadOutcome) + Send>>,
    ) -> Result<ProgressiveAudioStream, AudioHttpError> {
        let limits = RequestLimits { deadline: Some(deadline), cancelled: Some(is_cancelled.as_ref()) };
        let (resp, slot) = self.open_audio_download(stream_url, limits)?;
        let download = AudioDownload {
            response: resp, url: stream_url, max_bytes, slot: Some(slot), cache_target: Some(cache_target),
        };
        self.spool_audio_response(download, is_cancelled, deadline, on_download_done)
    }

    /// Downloads from the authenticated room connection without using NetEase cookies or CDN resolution.
    pub(super) fn open_room_audio_stream(
        &self,
        room: &crate::room::RoomAudioRequest,
        max_bytes: u64,
        is_cancelled: CancelLoad,
        deadline: Instant,
    ) -> Result<ProgressiveAudioStream, EngineError> {
        let limits = RequestLimits { deadline: Some(deadline), cancelled: Some(is_cancelled.as_ref()) };
        let (url, response) = room.open_audio(limits.remaining(PLAY_START_TIMEOUT)?)?;
        // Room audio is spooled for playback. The peer's bytes are never persisted as a verified NetEase cache entry.
        let download = AudioDownload { response, url: &url, max_bytes, slot: None, cache_target: None };
        self.spool_audio_response(download, is_cancelled, deadline, None).map_err(AudioHttpError::into_engine_error)
    }

    fn spool_audio_response(
        &self,
        download: AudioDownload<'_>,
        is_cancelled: CancelLoad,
        deadline: Instant,
        on_download_done: Option<Box<dyn FnOnce(DownloadOutcome) + Send>>,
    ) -> Result<ProgressiveAudioStream, AudioHttpError> {
        let AudioDownload { response: resp, url: stream_url, max_bytes, slot, cache_target } = download;
        let limits = RequestLimits { deadline: Some(deadline), cancelled: Some(is_cancelled.as_ref()) };

        let total_len = resp
            .headers()
            .get(ureq::http::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        if let Some(len) = total_len
            && len > max_bytes {
                return Err(EngineError::new(
                    ErrorCode::Shape,
                    format!("音频文件过大（{len} 字节），超出限制"),
                ).into());
            }

        let mime_type = resp
            .headers()
            .get(ureq::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let hint = audio_hint_from_url_or_mime(stream_url, mime_type.as_deref());
        let playback_dir = self.cache.playback_dir()
            .unwrap_or_else(|| self.session_file.with_file_name("playback"));
        let cache = Arc::clone(&self.cache);
        let audio_limit = cache.audio_limit_bytes();
        let clear_gen = cache_target.map_or(0, |(_, selection, _)| selection.clear_gen);
        let disk_job = cache_target.and_then(|(track_uri, selection, actual_tier)| {
            let track_id = track_uri.strip_prefix("netease:track:").unwrap_or(track_uri);
            if track_id.parse::<u64>().is_err() || audio_limit == 0 || cache.audio_clear_gen() != clear_gen {
                return None;
            }
            if total_len.is_some_and(|len| len > audio_limit) {
                return None;
            }
            let part = cache.begin_audio_part(track_id, selection.quality, "play")?;
            let file = fs::OpenOptions::new().read(true).write(true).create_new(true).open(part.path()).ok()?;
            Some((file, (track_id.to_string(), selection.quality, actual_tier.to_string(), part)))
        });
        let (cache_file, disk_job) = match disk_job {
            Some((file, job)) => (Some(file), Some(job)),
            None => (None, None),
        };
        // Playback keeps the same open file across promotion or unlinking when
        // the cache quota changes. Only downloads without a part need a spool.
        let buffer = StreamBuffer::new(total_len, playback_dir, cache_file);
        let cancel = StreamCancelHandle { buffer: Arc::clone(&buffer), mime_type: mime_type.as_deref().map(Arc::from) };
        let bg_buffer = Arc::clone(&buffer);
        let mut body_reader = resp.into_body().into_reader();
        let url_hint = hint.clone();
        let mime_for_commit = mime_type.clone().unwrap_or_default();

        let cancelled_load = Arc::clone(&is_cancelled);
        std::thread::Builder::new()
            .name("netease-audio-dl".into())
            .spawn(move || {
                let _slot = slot;
                let mut chunk = vec![0u8; STREAM_CHUNK_BYTES];
                let mut read_total: u64 = 0;
                let mut sniffed_ext: Option<&'static str> = None;
                let mut disk_job = disk_job;
                let mut on_done = on_download_done;

                let cancelled = || cancelled_load() || bg_buffer.is_cancelled();
                let fits_cache = |received: u64| {
                    cache.audio_clear_gen() == clear_gen
                        && total_len.unwrap_or(0).max(received) <= cache.audio_limit_bytes()
                };
                let outcome = loop {
                    if cancelled() {
                        bg_buffer.cancel();
                        break DownloadOutcome::Cancelled;
                    }
                    if disk_job.is_some() && !fits_cache(read_total) {
                        disk_job = None;
                    }
                    let read = body_reader.read(&mut chunk);
                    if cancelled() {
                        bg_buffer.cancel();
                        break DownloadOutcome::Cancelled;
                    }
                    match read {
                        Ok(0) => {
                            if read_total == 0 {
                                break DownloadOutcome::Failed(EngineError::new(ErrorCode::Shape, "音频响应为空"));
                            }
                            if let Some(expected) = total_len
                                && read_total != expected {
                                    break DownloadOutcome::Failed(EngineError::new(ErrorCode::Internal, "音频下载不完整"));
                                }
                            bg_buffer.finish_eof();
                            break DownloadOutcome::Complete;
                        }
                        Ok(n) => {
                            read_total += n as u64;
                            if read_total > max_bytes {
                                break DownloadOutcome::Failed(EngineError::new(ErrorCode::Shape, "音频文件超出大小限制"));
                            }
                            if sniffed_ext.is_none() {
                                sniffed_ext = sniff_audio_ext(&chunk[..n]);
                            }
                            if disk_job.is_some() && !fits_cache(read_total) {
                                disk_job = None;
                            }
                            match bg_buffer.push_chunk(&chunk[..n]) {
                                Ok(true) => {}
                                Ok(false) => disk_job = None,
                                Err(err) => {
                                    break DownloadOutcome::Failed(EngineError::new(
                                        ErrorCode::Internal, format!("写入音频播放缓冲失败: {err}"),
                                    ));
                                }
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            let error = if e.kind() == io::ErrorKind::TimedOut {
                                timeout_error()
                            } else {
                                EngineError::new(ErrorCode::Internal, format!("读取音频数据失败: {e}"))
                            };
                            break DownloadOutcome::Failed(error);
                        }
                    }
                };

                if let DownloadOutcome::Failed(error) = &outcome {
                    bg_buffer.finish_error(error.clone());
                }
                if matches!(outcome, DownloadOutcome::Complete) && !cancelled() && fits_cache(read_total)
                    && let Some((track_id, requested_quality, actual_tier, part)) = disk_job.take() {
                        let part_path = part.path().to_path_buf();
                        let ext = sniffed_ext
                            .map(ToString::to_string)
                            .or(url_hint)
                            .unwrap_or_else(|| "mp3".to_string());
                        if validate_audio_part(&part_path, read_total, &ext)
                            && let Err(err) = cache.commit_audio_if(
                                part,
                                CommitAudioRequest {
                                    track_id,
                                    requested_quality,
                                    actual_tier,
                                    ext,
                                    mime_type: mime_for_commit,
                                    part_path,
                                    byte_len: read_total,
                                    clear_gen,
                                },
                                &cancelled,
                            )
                        {
                            log::warn!("failed to commit audio cache entry: {err}");
                        }
                    }
                drop(disk_job);

                if let Some(cb) = on_done.take() {
                    cb(outcome);
                }
            })
            .map_err(|e| EngineError::new(ErrorCode::Internal, format!("无法启动音频下载线程: {e}")))?;

        if let Err(err) = buffer.wait_prebuffer(STREAM_PREBUFFER_BYTES, limits) {
            cancel.cancel();
            return Err(err.into());
        }

        Ok(ProgressiveAudioStream {
            reader: ProgressiveStreamReader { buffer, pos: 0 },
            byte_len: total_len,
            hint,
            mime_type,
            cancel,
        })
    }

    /// Background single-slot pre-download of an upcoming track directly into the disk audio cache.
    pub(super) fn prefetch_track_audio(&self, track_uri: &str, selection: AudioSelection, cancel: &AtomicBool) {
        {
            let Ok(_session) = self.lock_session(selection.generation) else { return };
            if cancel.load(Ordering::Acquire) || !self.is_signed_in() {
                return;
            }
        }
        let raw_id = track_uri.strip_prefix("netease:track:").unwrap_or(track_uri);
        if raw_id.parse::<u64>().is_err() {
            return;
        }
        let limit = self.cache.audio_limit_bytes();
        if limit == 0 || self.cache.has_audio(raw_id, selection.quality) {
            return;
        }

        let cancelled = || cancel.load(Ordering::Acquire);
        let limits = RequestLimits { deadline: Some(Instant::now() + PLAY_START_TIMEOUT), cancelled: Some(&cancelled) };
        let resolved = match self.stream_url_with_tier(track_uri, selection, limits) {
            Ok(r) => r,
            Err(_) => return,
        };
        if cancel.load(Ordering::Acquire) {
            return;
        }
        let clear_gen = selection.clear_gen;
        if self.cache.audio_limit_bytes() == 0 || self.cache.audio_clear_gen() != clear_gen || self.cache.has_audio(raw_id, selection.quality) {
            return;
        }

        let Ok((resp, _slot)) = self.open_audio_download(&resolved.url, limits) else {
            return;
        };
        if self.cache.audio_clear_gen() != clear_gen {
            return;
        }

        let total_len = resp
            .headers()
            .get(ureq::http::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        let fits_cache = |received| {
            total_len.unwrap_or(0).max(received) <= self.cache.audio_limit_bytes().min(MAX_AUDIO_CACHE_DOWNLOAD_BYTES)
        };
        if !fits_cache(0) {
            return;
        }

        let mime_type = resp
            .headers()
            .get(ureq::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let url_hint = audio_hint_from_url_or_mime(&resolved.url, (!mime_type.is_empty()).then_some(mime_type.as_str()));

        let Some(part) = self.cache.begin_audio_part(raw_id, selection.quality, "pre") else {
            return;
        };
        let Ok(file) = fs::File::create(part.path()) else {
            return;
        };
        let mut writer = BufWriter::new(file);
        let mut body_reader = resp.into_body().into_reader();
        let mut chunk = vec![0u8; STREAM_CHUNK_BYTES];
        let mut read_total: u64 = 0;
        let mut sniffed_ext: Option<&'static str> = None;

        let cancelled = || cancel.load(Ordering::Acquire) || self.cache.audio_clear_gen() != clear_gen;
        loop {
            if cancelled() || !fits_cache(read_total) {
                return;
            }
            let read = body_reader.read(&mut chunk);
            if cancelled() {
                return;
            }
            match read {
                Ok(0) => {
                    if read_total == 0 || total_len.is_some_and(|exp| read_total != exp) {
                        return;
                    }
                    break;
                }
                Ok(n) => {
                    read_total += n as u64;
                    if !fits_cache(read_total) {
                        return;
                    }
                    if sniffed_ext.is_none() {
                        sniffed_ext = sniff_audio_ext(&chunk[..n]);
                    }
                    if writer.write_all(&chunk[..n]).is_err() {
                        return;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return,
            }
        }

        if cancelled() || !fits_cache(read_total) || writer.flush().is_err() {
            return;
        }
        drop(writer);
        let part_path = part.path().to_path_buf();
        let ext = sniffed_ext
            .map(ToString::to_string)
            .or(url_hint)
            .unwrap_or_else(|| "mp3".to_string());
        if !validate_audio_part(&part_path, read_total, &ext) {
            return;
        }
        let Ok(_session) = self.lock_session(selection.generation) else {
            return;
        };
        if let Err(err) = self.cache.commit_audio_if(
            part,
            CommitAudioRequest {
                track_id: raw_id.to_string(),
                requested_quality: selection.quality,
                actual_tier: resolved.tier,
                ext,
                mime_type,
                part_path,
                byte_len: read_total,
                clear_gen,
            },
            &|| cancel.load(Ordering::Acquire) || self.quality() != selection.quality,
        ) {
            log::warn!("failed to commit prefetched audio: {err}");
        }
    }

    #[cfg(test)]
    fn stream_url(&self, id_or_uri: &str) -> Result<String, EngineError> {
        self.stream_url_with_tier(id_or_uri, self.audio_selection(), RequestLimits::default()).map(|r| r.url)
    }

    /// Resolves and deduplicates URLs within a single account session and quality.
    pub(super) fn stream_url_with_tier(&self, id_or_uri: &str, selection: AudioSelection, limits: RequestLimits<'_>) -> Result<StreamResolution, EngineError> {
        limits.remaining(PLAY_START_TIMEOUT)?;
        let raw_id = id_or_uri.strip_prefix("netease:track:").unwrap_or(id_or_uri);
        let id_num = raw_id.parse::<u64>().map_err(|_| {
            EngineError::new(ErrorCode::NotFound, format!("无效的歌曲 ID: {raw_id}"))
        })?;
        let key = (selection.generation, id_num, selection.quality);
        let result = self.stream_inflight.run(key, || {
            {
                let _session = self.lock_session(selection.generation)?;
                let mut cache = self.stream_cache.lock().unwrap();
                cache.retain(|_, (_, at)| at.elapsed() < STREAM_TTL);
                if let Some((res, _)) = cache.get(&key) {
                    return Ok(res.clone());
                }
            }

            let result = self.resolve_stream_url_uncached(id_num, selection, limits)?;
            let _session = self.lock_session(selection.generation)?;
            let mut cache = self.stream_cache.lock().unwrap();
            if self.quality() == selection.quality {
                cache.insert(key, (result.clone(), Instant::now()));
            }
            Ok(result)
        })?;
        limits.remaining(PLAY_START_TIMEOUT)?;
        let _session = self.lock_session(selection.generation)?;
        Ok(result)
    }

    fn resolve_stream_url_uncached(
        &self, id_num: u64, selection: AudioSelection, limits: RequestLimits<'_>,
    ) -> Result<StreamResolution, EngineError> {
        for &(level, encode_type) in Self::quality_tiers(selection.quality) {
            match self.query_player_url(id_num, level, encode_type, selection, limits)? {
                StreamLookup::Url(url) => return Ok(StreamResolution { url, tier: level.to_string() }),
                StreamLookup::Unavailable => break,
                StreamLookup::TryFallback => {}
            }
        }
        Err(EngineError::new(ErrorCode::NotFound, "该歌曲暂无可用播放地址或需要黑胶 VIP"))
    }

    /// Adds or removes a track from Liked Songs and updates local caches consistently.
    pub(super) fn set_liked(&self, id_or_uri: &str, like: bool, generation: u64) -> Result<(), EngineError> {
        {
            let _session = self.lock_session(generation)?;
            if !self.is_signed_in() {
                return Err(EngineError::new(ErrorCode::SignedOut, "请先扫码登录网易云音乐"));
            }
        }
        let raw_id = valid_positive_id(id_or_uri.strip_prefix("netease:track:").unwrap_or(id_or_uri))?;
        let mut params = HashMap::new();
        params.insert("alg", json!("itembased"));
        params.insert("trackId", json!(raw_id));
        params.insert("like", json!(like.to_string()));
        params.insert("time", json!("3"));

        self.request_for_session("/api/radio/like", &params, true, generation)?;
        self.apply_liked_change(generation, &raw_id, like)
    }

    fn apply_liked_change(&self, generation: u64, raw_id: &str, like: bool) -> Result<(), EngineError> {
        let _session = self.lock_session(generation)?;
        let mut revision = self.liked_revision.lock().unwrap();
        *revision += 1;
        let Some(uid) = self.cache.scope().filter(|scope| scope != SIGNED_OUT_SCOPE) else {
            return Ok(());
        };
        let now_ms = now_epoch_ms();
        {
            let mut lock = self.liked_cache.lock().unwrap();
            if let Some(cached) = lock.as_mut().filter(|cached| cached.uid == uid) {
                if like {
                    if cached.id_set.insert(raw_id.to_string()) {
                        cached.ids.insert(0, raw_id.to_string());
                    }
                } else if cached.id_set.remove(raw_id) {
                    cached.ids.retain(|id| id != raw_id);
                }
            }
        }
        if let Some(mut ids) = self.cache.get_meta::<Vec<String>>(&uid, MetaKind::LikedIds, "").map(|record| record.value) {
            if like {
                if !ids.iter().any(|id| id == raw_id) {
                    ids.insert(0, raw_id.to_string());
                }
            } else {
                ids.retain(|id| id != raw_id);
            }
            self.cache.patch_meta_preserving_age(&uid, MetaKind::LikedIds, "", &ids, now_ms);
        }

        self.cache.mark_stale(&uid, MetaKind::LikedSongs, "");
        if !like {
            let target_uri = format!("netease:track:{raw_id}");
            if let Some(mut col) = self
                .cache
                .get_meta::<Collection>(&uid, MetaKind::LikedSongs, "")
                .map(|record| record.value)
            {
                let before = col.tracks.len();
                col.tracks.retain(|t| t.uri != target_uri);
                if col.tracks.len() != before {
                    col.total = (col.total - (before - col.tracks.len()) as f64).max(col.tracks.len() as f64);
                    self.cache.patch_meta_preserving_age(&uid, MetaKind::LikedSongs, "", &col, now_ms);
                }
            }
        }
        Ok(())
    }
}

fn validate_audio_part(path: &Path, length: u64, extension: &str) -> bool {
    let Ok(file) = fs::File::open(path) else { return false };
    rodio::Decoder::builder()
        .with_data(BufReader::new(file))
        .with_byte_len(length)
        .with_hint(extension)
        .build()
        .is_ok_and(|mut decoder| decoder.next().is_some())
}

fn sniff_audio_ext(chunk: &[u8]) -> Option<&'static str> {
    if chunk.starts_with(b"fLaC") {
        return Some("flac");
    }
    if chunk.starts_with(b"ID3") || (chunk.len() >= 2 && chunk[0] == 0xFF && (chunk[1] & 0xE0) == 0xE0) {
        return Some("mp3");
    }
    if chunk.starts_with(b"OggS") {
        return Some("ogg");
    }
    if chunk.len() >= 12 && &chunk[..4] == b"RIFF" && &chunk[8..12] == b"WAVE" {
        return Some("wav");
    }
    if chunk.len() >= 8 && &chunk[4..8] == b"ftyp" {
        return Some("m4a");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ureq::http::{HeaderMap, HeaderValue, header::SET_COOKIE};

    fn test_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("native crate lives under the repository root")
            .join("target/agents/tmp")
            .join(format!("nsh-music-netease-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn qr_confirmation_requires_credentials_and_accepts_multiple_cookie_headers() {
        let data = test_dir("qr");
        let client = NetEaseClient::new(&data);
        let confirmed = json!({ "code": 803, "profile": { "userId": "42", "nickname": "Fixture" } });
        let mut headers = HeaderMap::new();
        headers.append(SET_COOKIE, HeaderValue::from_static("NMTID=device; Path=/"));
        client.accept_response_cookies(&headers);

        assert_eq!(client.finish_qr_login(&confirmed).unwrap_err().code, ErrorCode::SignedOut);
        assert!(client.profile().is_none());

        headers.append(SET_COOKIE, HeaderValue::from_static("MUSIC_U=fixture; Path=/"));
        headers.append(SET_COOKIE, HeaderValue::from_static("__csrf=fixture; Path=/"));
        client.accept_response_cookies(&headers);
        assert_eq!(client.finish_qr_login(&confirmed), Ok(()));
        let restored = NetEaseClient::new(&data);
        assert!(restored.is_signed_in());
        assert_eq!(restored.profile().unwrap().id, "42");

        client.clear_session();
        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn set_cookie_handles_revocation_expiry_and_max_age_precedence() {
        let data = test_dir("cookie");

        for revoke in [
            "MUSIC_U=deleted; Max-Age=0; Path=/",
            "MUSIC_U=deleted; Max-Age=-1; Path=/",
            "MUSIC_U=; Path=/",
            "MUSIC_U=deleted; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Path=/",
            "MUSIC_U=still-set; Expires=Thursday, 01-Jan-70 00:00:00 GMT; Path=/",
        ] {
            let client = NetEaseClient::new(&data);
            client.save_cookie_str("MUSIC_U=synthetic-old-session; __csrf=abc");
            *client.profile.lock().unwrap() = Some(NetEaseProfile {
                id: "8".into(),
                name: "Fixture".into(),
                avatar_url: String::new(),
            });
            client.persist_session();
            assert!(client.is_signed_in());

            let mut headers = HeaderMap::new();
            headers.append(SET_COOKIE, HeaderValue::from_static(revoke));
            let res = client.accept_response_cookies_into(&headers, &client.cookies, Some(client.auth_state().0));
            assert_eq!(res.unwrap_err().code, ErrorCode::SignedOut);
            assert!(!client.is_signed_in());
            assert!(!data.join(crate::music::paths::SESSION_FILE).exists());
        }

        // Positive Max-Age overrides past Expires and persists the renewed cookie.
        let client = NetEaseClient::new(&data);
        client.save_cookie_str("MUSIC_U=synthetic-old");
        let mut headers = HeaderMap::new();
        headers.append(
            SET_COOKIE,
            HeaderValue::from_static("MUSIC_U=synthetic-renewed; Max-Age=3600; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Path=/"),
        );
        client.accept_response_cookies_into(&headers, &client.cookies, Some(client.auth_state().0)).unwrap();
        let restored = NetEaseClient::new(&data);
        assert_eq!(
            restored.cookies.lock().unwrap().get("MUSIC_U").map(String::as_str),
            Some("synthetic-renewed")
        );

        client.clear_session();
        let _ = fs::remove_dir_all(&data);
    }

    #[test]
    fn inconclusive_profile_and_like_responses_keep_the_existing_state() {
        let root = test_dir("inconclusive-profile");
        let mut client = NetEaseClient::new(&root);
        client.finish_qr_login(&json!({
            "cookie": "MUSIC_U=fixture",
            "profile": { "userId": "42", "nickname": "Fixture" },
        })).unwrap();
        client.cache.put_meta(None, "42", MetaKind::Home, "", &Home::default(), now_epoch_ms());
        client.agent = ureq::Agent::config_builder()
            .middleware(|request: ureq::http::Request<ureq::SendBody>, _: ureq::middleware::MiddlewareNext<'_>| {
                let (status, response) = match request.uri().path() {
                    "/api/nuser/account/get" => (200, r#"{"code":200,"profile":null}"#),
                    "/eapi/nuser/account/get" => (503, ""),
                    "/eapi/radio/like" => (200, "{}"),
                    path => panic!("unexpected request to {path}"),
                };
                Ok(ureq::http::Response::builder().status(status)
                    .body(ureq::Body::builder().data(response)).unwrap())
            })
            .build().into();

        let generation = client.auth_state().0;
        assert!(client.refresh_profile_for_session(generation).is_err());
        assert_eq!(client.auth_state(), (generation, true));
        assert!(client.session_file.exists());
        assert!(client.cache.get_meta::<Home>("42", MetaKind::Home, "").is_some());
        let revision = client.liked_revision();
        let error = client.set_liked("42", true, generation).unwrap_err();
        assert_eq!(error.code, ErrorCode::Shape);
        assert_eq!(client.liked_revision(), revision);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn incomplete_home_or_lyrics_cannot_replace_the_previous_cache() {
        let mut client = NetEaseClient::new_with_cache(Path::new(""), CacheStore::open_in_memory());
        client.agent = ureq::Agent::config_builder()
            .middleware(|request: ureq::http::Request<ureq::SendBody>, _: ureq::middleware::MiddlewareNext<'_>| {
                let (status, response) = match request.uri().path() {
                    "/api/personalized/playlist" => (200, r#"{"code":200,"result":[]}"#),
                    "/api/toplist/detail" => (503, ""),
                    "/api/song/lyric" => (200, r#"{"code":200,"lrc":{"lyric":""}}"#),
                    "/eapi/song/lyric/v1" => (503, ""),
                    path => panic!("unexpected request to {path}"),
                };
                Ok(ureq::http::Response::builder().status(status)
                    .body(ureq::Body::builder().data(response)).unwrap())
            })
            .build().into();
        let generation = client.auth_state().0;
        let fetched_at = now_epoch_ms() - 31 * 86_400_000;
        client.cache.put_meta(None, SIGNED_OUT_SCOPE, MetaKind::Home, "", &Home {
            greeting: "Last complete Home".into(), ..Home::default()
        }, fetched_at);
        client.cache.put_meta(None, GLOBAL_SCOPE, MetaKind::Lyrics, "netease:track:42", &parse_lyrics("Last complete lyrics"), fetched_at);

        let (home, _) = client.query_home(true, generation).unwrap();
        assert_eq!(home.greeting, "Last complete Home");
        assert!(client.query_lyrics("42", true, generation).is_err());
        let home = client.cache.get_meta::<Home>(SIGNED_OUT_SCOPE, MetaKind::Home, "").unwrap();
        let lyrics = client.cache.get_meta::<Lyrics>(GLOBAL_SCOPE, MetaKind::Lyrics, "netease:track:42").unwrap();
        assert_eq!((home.fetched_at, lyrics.fetched_at), (fetched_at, fetched_at));
        assert_eq!(lyrics.value.lines[0].words, "Last complete lyrics");
    }

    #[test]
    fn upstream_failure_stops_quality_fallback() {
        let mut client = NetEaseClient::new_with_cache(Path::new(""), CacheStore::open_in_memory());
        let calls = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&calls);
        client.agent = ureq::Agent::config_builder()
            .middleware(move |_: ureq::http::Request<ureq::SendBody>, _: ureq::middleware::MiddlewareNext<'_>| {
                count.fetch_add(1, Ordering::Relaxed);
                Ok(ureq::http::Response::builder().status(503)
                    .body(ureq::Body::builder().data("")).unwrap())
            })
            .build().into();
        client.set_quality(AudioQuality::Hires);
        let result = client.stream_url_with_tier("42", client.audio_selection(), RequestLimits::default());
        assert_eq!(result.unwrap_err().code, ErrorCode::Internal);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_blocked_qr_poll_leaves_commands_and_login_cancellation_responsive() {
        let mut client = NetEaseClient::new_with_cache(Path::new(""), CacheStore::open_in_memory());
        let (started, waiting) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let blocked = Mutex::new(blocked);
        client.agent = ureq::Agent::config_builder()
            .middleware(move |request: ureq::http::Request<ureq::SendBody>, _: ureq::middleware::MiddlewareNext<'_>| {
                let response = match request.uri().path() {
                    "/eapi/login/qrcode/unikey" => r#"{"code":200,"unikey":"fixture"}"#,
                    "/eapi/login/qrcode/client/login" => {
                        started.send(()).unwrap();
                        let _ = blocked.lock().unwrap().recv_timeout(Duration::from_secs(5));
                        r#"{"code":803,"cookie":"MUSIC_U=fixture","profile":{"userId":"42","nickname":"Fixture"}}"#
                    }
                    path => panic!("unexpected request to {path}"),
                };
                Ok(ureq::http::Response::new(ureq::Body::builder().data(response)))
            })
            .build().into();
        let client = Arc::new(client);
        let (session, mut state, runner) = crate::music::netease::session::start_with_client(Arc::clone(&client));
        session.sign_in();
        waiting.recv_timeout(Duration::from_secs(3)).unwrap();

        {
            let snapshot = state.borrow();
            let qr = qrcode::QrCode::new(format!("{SITE}/login?codekey=fixture").as_bytes()).unwrap();
            assert_eq!(snapshot.health.qr_text, qr.render::<qrcode::render::unicode::Dense1x2>().build());
            assert!(snapshot.health.qr_image.starts_with("data:image/svg+xml,"));
        }

        let mut pause = session.command(crate::music::command::Command::Pause);
        session.cancel_sign_in();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if state.has_changed().unwrap_or(false) && state.borrow_and_update().health.status == crate::music::model::HealthStatus::Ready {
                break;
            }
            assert!(Instant::now() < deadline, "QR HTTP blocked the session runner");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(state.borrow().health.qr_text.is_empty());
        assert!(pause.try_recv().unwrap().is_ok());
        release.send(()).unwrap();
        assert!(session.shutdown(Duration::from_secs(1)));
        runner.join().unwrap();
        assert!(!client.is_signed_in());
    }

    #[test]
    fn me_revalidation_and_force_fetch_ignore_the_recent_profile_snapshot() {
        let data = test_dir("me-revalidation");
        let mut client = NetEaseClient::new(&data);
        client.finish_qr_login(&json!({
            "cookie": "MUSIC_U=fixture",
            "profile": { "userId": "42", "nickname": "Cached" },
        })).unwrap();
        let generation = client.auth_state().0;
        client.cache.put_meta(None, "42", MetaKind::Me, "", &Me {
            id: "42".into(), name: "Cached".into(), ..Me::default()
        }, now_epoch_ms());

        let calls = Arc::new(AtomicUsize::new(0));
        let recorded = Arc::clone(&calls);
        client.agent = ureq::Agent::config_builder()
            .middleware(move |request: ureq::http::Request<ureq::SendBody>, _: ureq::middleware::MiddlewareNext<'_>| {
                assert_eq!(request.uri().path(), "/api/nuser/account/get");
                assert_eq!(request.headers()["cookie"], "MUSIC_U=fixture");
                let number = recorded.fetch_add(1, Ordering::Relaxed) + 1;
                let profile = json!({ "code": 200, "profile": { "userId": "42", "nickname": format!("Server {number}") } });
                Ok(ureq::http::Response::new(ureq::Body::builder().data(profile.to_string())))
            })
            .build().into();

        assert_eq!(client.query_me(false, generation).unwrap().0.name, "Cached");
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(client.query_me(true, generation).unwrap().0.name, "Server 1");
        client.cache.mark_stale("42", MetaKind::Me, "");
        let (stale, should_refresh) = client.query_me(false, generation).unwrap();
        assert!(should_refresh);
        assert_eq!(stale.name, "Server 1");
        client.revalidate_entry(CacheEntryKind::Me, None, generation).unwrap();
        assert_eq!(client.query_me(false, generation).unwrap().0.name, "Server 2");
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn displaced_session_cannot_apply_its_profile_or_cookies() {
        let data = test_dir("displaced-session");
        let mut client = NetEaseClient::new(&data);
        client.finish_qr_login(&json!({
            "cookie": "MUSIC_U=first",
            "profile": { "userId": "42", "nickname": "First" },
        })).unwrap();
        let old_generation = client.auth_state().0;
        let old_profile = client.profile().unwrap();
        client.cache.put_meta(None, "42", MetaKind::Home, "", &Home::default(), now_epoch_ms());

        client.clear_session();
        client.finish_qr_login(&json!({
            "cookie": "MUSIC_U=second",
            "profile": { "userId": "99", "nickname": "Second" },
        })).unwrap();

        client.cache.put_meta(None, "99", MetaKind::Home, "", &Home::default(), now_epoch_ms());
        client.cache.put_meta(None, "99", MetaKind::Library, "", &Library::default(), now_epoch_ms());
        client.cache.put_meta(None, "99", MetaKind::Me, "", &Me::default(), now_epoch_ms());
        client.agent = ureq::Agent::config_builder()
            .middleware(|_: ureq::http::Request<ureq::SendBody>, _: ureq::middleware::MiddlewareNext<'_>| {
                panic!("old session must not send an HTTP request");
            })
            .build().into();

        assert_eq!(client.query_home(false, old_generation).unwrap_err().code, ErrorCode::SignedOut);
        assert_eq!(client.query_library(false, old_generation).unwrap_err().code, ErrorCode::SignedOut);
        assert_eq!(client.query_me(false, old_generation).unwrap_err().code, ErrorCode::SignedOut);
        assert_eq!(client.fetch_playlist_uncached("netease:playlist:21", old_generation).unwrap_err().code, ErrorCode::SignedOut);
        assert_eq!(client.fetch_album_uncached("netease:album:21", old_generation).unwrap_err().code, ErrorCode::SignedOut);
        assert_eq!(client.fetch_artist_uncached("netease:artist:21", old_generation).unwrap_err().code, ErrorCode::SignedOut);
        assert!(client.refresh_liked_songs_if_changed(old_generation).is_err());

        let mut headers = HeaderMap::new();
        headers.append(SET_COOKIE, HeaderValue::from_static("MUSIC_U=old; Path=/"));
        assert!(client.accept_response_cookies_into(&headers, &client.cookies, Some(old_generation)).is_err());
        assert!(client.commit_profile(old_generation, Some(old_profile)).is_err());
        assert!(client.commit_profile(old_generation, None).is_err());
        assert_eq!(client.cache_scope().as_deref(), Some("99"));
        assert!(client.cache.get_meta::<Home>("42", MetaKind::Home, "").is_none());

        let stored: StoredSession = serde_json::from_slice(&fs::read(&client.session_file).unwrap()).unwrap();
        assert_eq!(stored.cookies.get("MUSIC_U").map(String::as_str), Some("second"));
        assert_eq!(stored.profile.unwrap().id, "99");
        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn liked_change_invalidates_older_refreshes_and_preserves_age() {
        let client = NetEaseClient::new_with_cache(Path::new(""), CacheStore::open_in_memory());
        // Keep the fixture in memory, including its synthetic credentials.
        let mut generation = client.auth_generation.lock().unwrap();
        client.replace_session_locked(
            &mut generation,
            HashMap::from([("MUSIC_U".into(), "fixture".into())]),
            Some(NetEaseProfile { id: "42".into(), name: "Fixture".into(), avatar_url: String::new() }),
        );
        let session = *generation;
        drop(generation);

        let mut collection = Collection::default();
        collection.tracks.push(Track { uri: "netease:track:777".into(), ..Track::default() });
        collection.total = 1.0;
        let fetched_at = now_epoch_ms() - 6 * 60_000;
        client.cache.put_meta(None, "42", MetaKind::LikedSongs, "", &collection, fetched_at);
        client.cache.put_meta(None, "42", MetaKind::LikedIds, "", &vec!["777"], fetched_at);
        assert_eq!(client.cached_track_liked("777"), (true, true));

        let previous_revision = *client.liked_revision.lock().unwrap();
        client.apply_liked_change(session, "777", false).unwrap();
        assert!(client.lock_likes(previous_revision).is_err());
        let ids = client.cache.get_meta::<Vec<String>>("42", MetaKind::LikedIds, "").unwrap();
        assert!(ids.value.is_empty());
        assert_eq!(ids.fetched_at, fetched_at);
        let patched = client.cache.get_meta::<Collection>("42", MetaKind::LikedSongs, "").unwrap();
        assert!(patched.value.tracks.is_empty());
        assert!(!patched.fresh);
    }

    #[test]
    fn stream_resolution_does_not_join_an_old_quality() {
        use std::sync::mpsc;

        let client = NetEaseClient::new_with_cache(Path::new(""), CacheStore::open_in_memory());
        let old = client.audio_selection();
        let (started, waiting) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (answer, received) = mpsc::channel();
        std::thread::scope(|scope| {
            let client = &client;
            scope.spawn(move || {
                client.stream_inflight.run((old.generation, 42, old.quality), || {
                    started.send(()).unwrap();
                    blocked.recv().unwrap();
                    Ok(StreamResolution { url: "old".into(), tier: old.quality.as_str().into() })
                }).unwrap();
            });
            waiting.recv_timeout(Duration::from_secs(2)).unwrap();
            client.set_quality(AudioQuality::Lossless);
            let next = client.audio_selection();
            client.stream_cache.lock().unwrap().insert(
                (next.generation, 42, next.quality),
                (StreamResolution { url: "new".into(), tier: "lossless".into() }, Instant::now()),
            );
            scope.spawn(move || {
                answer.send(client.stream_url_with_tier("42", next, RequestLimits::default())).unwrap();
            });
            let result = received.recv_timeout(Duration::from_secs(2));
            release.send(()).unwrap();
            assert_eq!(result.unwrap().unwrap().tier, "lossless");
        });
    }

    const TEST_AUDIO_BYTES: u64 = (STREAM_CHUNK_BYTES * 3) as u64;

    struct StagedAudioBody {
        advance: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
        ready: std::sync::mpsc::Sender<()>,
        sent: usize,
    }

    impl Read for StagedAudioBody {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() || self.sent as u64 == TEST_AUDIO_BYTES {
                return Ok(0);
            }
            let offset = self.sent % STREAM_CHUNK_BYTES;
            if offset == 0 && self.sent > 0 {
                let _ = self.ready.send(());
                self.advance.lock().unwrap().recv_timeout(Duration::from_secs(5))
                    .map_err(|_| io::Error::other("test did not release the next audio chunk"))?;
            }
            let count = buf.len().min(STREAM_CHUNK_BYTES - offset);
            let mut header = [0u8; 44];
            header[0..4].copy_from_slice(b"RIFF");
            header[4..8].copy_from_slice(&((TEST_AUDIO_BYTES - 8) as u32).to_le_bytes());
            header[8..40].copy_from_slice(b"WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x40\x1f\x00\x00\x80\x3e\x00\x00\x02\x00\x10\x00data");
            header[40..44].copy_from_slice(&((TEST_AUDIO_BYTES - 44) as u32).to_le_bytes());
            buf[..count].fill(1);
            for (index, byte) in buf[..count].iter_mut().enumerate() {
                if let Some(value) = header.get(self.sent + index) {
                    *byte = *value;
                }
            }
            self.sent += count;
            Ok(count)
        }
    }

    fn staged_audio(known_length: bool) -> (ureq::Agent, std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>) {
        let (advance, next_chunk) = std::sync::mpsc::channel();
        let chunks = Arc::new(Mutex::new(next_chunk));
        let (ready, waiting) = std::sync::mpsc::channel();
        let agent = ureq::Agent::config_builder()
            .middleware(move |_: ureq::http::Request<ureq::SendBody>, _: ureq::middleware::MiddlewareNext<'_>| {
                let mut response = ureq::http::Response::builder();
                if known_length {
                    response = response.header(ureq::http::header::CONTENT_LENGTH, TEST_AUDIO_BYTES);
                }
                let body = StagedAudioBody { advance: Arc::clone(&chunks), ready: ready.clone(), sent: 0 };
                Ok(response.body(ureq::Body::builder().reader(body)).unwrap())
            })
            .build().into();
        (agent, advance, waiting)
    }

    #[test]
    fn progressive_audio_parts_follow_the_live_quota_without_interrupting_playback() {
        use std::sync::mpsc;

        let total = TEST_AUDIO_BYTES;
        for (name, first_limit, next_limit, known_length) in [
            ("disabled", total, 0, true),
            ("lowered", total, (STREAM_CHUNK_BYTES * 2) as u64, true),
            ("raised", (STREAM_CHUNK_BYTES * 2) as u64, total, false),
        ] {
            let root = test_dir(name);
            let mut client = NetEaseClient::new(&root);
            client.cache.set_audio_limit_bytes(first_limit).unwrap();
            let (agent, advance, _) = staged_audio(known_length);
            client.download_agent = agent;

            let selection = client.audio_selection();
            let (done, complete) = mpsc::channel();
            let mut stream = client.open_audio_stream_with_cache(
                "https://m701.music.126.net/fixture.wav",
                total,
                ("42", selection, "exhigh"),
                Arc::new(|| false),
                Instant::now() + PLAY_START_TIMEOUT,
                Some(Box::new(move |outcome| { let _ = done.send(matches!(outcome, DownloadOutcome::Complete)); })),
            ).unwrap();

            let audio_dir = root.join("cache/audio");
            assert!(fs::read_dir(&audio_dir).unwrap().next().is_some());
            assert!(matches!(
                &stream.reader.buffer.inner.lock().unwrap().data,
                Some(StreamStorage::CacheFile(_))
            ));
            client.cache.set_audio_limit_bytes(next_limit).unwrap();
            advance.send(()).unwrap();
            let mut received = vec![0; STREAM_CHUNK_BYTES * 2];
            stream.reader.read_exact(&mut received).unwrap();
            assert_eq!(&received[..4], b"RIFF");
            assert!(received[44..].iter().all(|byte| *byte == 1));
            assert_eq!(fs::read_dir(&audio_dir).unwrap().next().is_some(), next_limit >= total);

            advance.send(()).unwrap();
            assert_eq!(stream.reader.read_to_end(&mut received).unwrap(), STREAM_CHUNK_BYTES);
            assert!(complete.recv_timeout(Duration::from_secs(2)).unwrap());
            assert_eq!(client.cache.has_audio("42", selection.quality), next_limit >= total);
            stream.reader.seek(SeekFrom::Start(0)).unwrap();
            let mut signature = [0; 4];
            stream.reader.read_exact(&mut signature).unwrap();
            assert_eq!(&signature, b"RIFF");
            drop(client);
            let _ = fs::remove_dir_all(root);
        }
    }

    #[test]
    fn stalled_audio_reports_timeout_after_initial_playable_bytes() {
        struct InterruptedBody {
            first: bool,
            advance: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
        }

        impl Read for InterruptedBody {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.first {
                    self.first = false;
                    buf.fill(1);
                    return Ok(buf.len());
                }
                let _ = self.advance.lock().unwrap().recv_timeout(Duration::from_secs(5));
                Err(io::Error::new(io::ErrorKind::TimedOut, "fixture timed out"))
            }
        }

        let mut client = NetEaseClient::new_with_cache(Path::new(""), CacheStore::open_in_memory());
        let (advance, next) = std::sync::mpsc::channel();
        let next = Arc::new(Mutex::new(next));
        client.download_agent = ureq::Agent::config_builder()
            .middleware(move |_: ureq::http::Request<ureq::SendBody>, _: ureq::middleware::MiddlewareNext<'_>| {
                let body = InterruptedBody { first: true, advance: Arc::clone(&next) };
                Ok(ureq::http::Response::new(ureq::Body::builder().reader(body)))
            })
            .build().into();
        let (done, finished) = std::sync::mpsc::channel();
        let mut stream = client.open_audio_stream_with_cache(
            "https://m701.music.126.net/test.mp3",
            TEST_AUDIO_BYTES,
            ("42", client.audio_selection(), "exhigh"),
            Arc::new(|| false),
            Instant::now() + PLAY_START_TIMEOUT,
            Some(Box::new(move |outcome| { let _ = done.send(outcome); })),
        ).unwrap();

        advance.send(()).unwrap();
        let outcome = finished.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(outcome, DownloadOutcome::Failed(error) if error.code == ErrorCode::Timeout));
        assert_eq!(stream.cancel.download_error().unwrap().code, ErrorCode::Timeout);
        assert!(stream.reader.read_to_end(&mut Vec::new()).is_err());
    }

    #[test]
    fn prefetch_releases_its_part_when_the_live_quota_drops() {
        let root = test_dir("prefetch-quota");
        let mut client = NetEaseClient::new(&root);
        client.finish_qr_login(&json!({
            "cookie": "MUSIC_U=fixture",
            "profile": { "userId": "42", "nickname": "Fixture" },
        })).unwrap();
        let (agent, advance, waiting) = staged_audio(true);
        client.download_agent = agent;
        let selection = client.audio_selection();
        client.stream_cache.lock().unwrap().insert(
            (selection.generation, 42, selection.quality),
            (StreamResolution { url: "https://m701.music.126.net/fixture.wav".into(), tier: "exhigh".into() }, Instant::now()),
        );

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let client = &client;
            scope.spawn(move || {
                client.prefetch_track_audio("42", selection, &AtomicBool::new(false));
                let _ = done.send(());
            });
            waiting.recv_timeout(Duration::from_secs(2)).unwrap();
            let audio_dir = root.join("cache/audio");
            assert!(fs::read_dir(&audio_dir).unwrap().next().is_some());
            client.cache.set_audio_limit_bytes((STREAM_CHUNK_BYTES * 2) as u64).unwrap();
            advance.send(()).unwrap();
            finished.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(fs::read_dir(&audio_dir).unwrap().next().is_none());
        });
        drop(client);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn stream_cache_hits_and_clears_with_session() {
        let data = test_dir("stream-cache");
        let client = NetEaseClient::new(&data);

        // Prepopulate stream cache
        let fake_url = "https://m701.music.126.net/fixture.mp3".to_string();
        client.stream_cache.lock().unwrap().insert(
            (client.auth_state().0, 123456, client.quality()),
            (
                StreamResolution {
                    url: fake_url.clone(),
                    tier: "exhigh".to_string(),
                },
                Instant::now(),
            ),
        );

        // Stream url hits cache directly without hitting network
        assert_eq!(client.stream_url("netease:track:123456").unwrap(), fake_url);

        // Invalidating single track removes only that entry
        client.invalidate_stream_cache("netease:track:123456", client.audio_selection());
        assert!(client.stream_cache.lock().unwrap().is_empty());

        // Clearing session clears the stream cache
        client.stream_cache.lock().unwrap().insert(
            (client.auth_state().0, 123456, client.quality()),
            (
                StreamResolution {
                    url: fake_url,
                    tier: "exhigh".to_string(),
                },
                Instant::now(),
            ),
        );
        client.clear_session();
        assert!(client.stream_cache.lock().unwrap().is_empty());

        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn quality_tiers_and_cache_invalidation() {
        assert_eq!(NetEaseClient::quality_tiers(AudioQuality::Standard), &[("standard", "mp3")]);
        assert_eq!(NetEaseClient::quality_tiers(AudioQuality::Exhigh), &[("exhigh", "mp3"), ("standard", "mp3")]);
        assert_eq!(
            NetEaseClient::quality_tiers(AudioQuality::Lossless),
            &[("lossless", "flac"), ("exhigh", "mp3"), ("standard", "mp3")]
        );
        assert_eq!(
            NetEaseClient::quality_tiers(AudioQuality::Hires),
            &[("hires", "flac"), ("lossless", "flac"), ("exhigh", "mp3"), ("standard", "mp3")]
        );

        let data = test_dir("quality");
        let client = NetEaseClient::new(&data);

        assert_eq!(client.quality(), AudioQuality::Exhigh);
        assert!(!client.set_quality(AudioQuality::Exhigh));

        client.stream_cache.lock().unwrap().insert(
            (client.auth_state().0, 42, client.quality()),
            (
                StreamResolution {
                    url: "https://m701.music.126.net/a.mp3".into(),
                    tier: "exhigh".into(),
                },
                Instant::now(),
            ),
        );
        assert!(client.set_quality(AudioQuality::Lossless));
        assert_eq!(client.quality(), AudioQuality::Lossless);
        assert!(client.stream_cache.lock().unwrap().is_empty());

        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn player_url_response_distinguishes_vip_restriction_fallback_and_risk_control() {
        let trial_res = json!({
            "code": 200,
            "data": [{
                "id": 1001,
                "code": 200,
                "url": "http://m701.music.126.net/trial.mp3",
                "freeTrialInfo": { "start": 0, "end": 30 }
            }]
        });
        assert_eq!(parse_player_url_response(&trial_res, 1001), Ok(StreamLookup::Unavailable));

        let no_copyright_res = json!({
            "code": 200,
            "data": [{ "id": 1001, "code": 404, "url": null }]
        });
        assert_eq!(parse_player_url_response(&no_copyright_res, 1001), Ok(StreamLookup::Unavailable));

        let empty_tier_res = json!({
            "code": 200,
            "data": [{ "id": 1001, "code": 200, "url": "" }]
        });
        assert_eq!(parse_player_url_response(&empty_tier_res, 1001), Ok(StreamLookup::TryFallback));

        let unexpected_host_res = json!({
            "code": 200,
            "data": [{ "id": 1001, "code": 200, "url": "https://evil.example/music.126.net/a.mp3" }]
        });
        assert_eq!(parse_player_url_response(&unexpected_host_res, 1001).unwrap_err().code, ErrorCode::Shape);

        let unsupported_type_res = json!({
            "code": 200,
            "data": [{ "id": 1001, "code": 200, "url": "https://m701.music.126.net/a.ncm", "type": "ncm" }]
        });
        assert_eq!(parse_player_url_response(&unsupported_type_res, 1001), Ok(StreamLookup::TryFallback));

        let risk_res = json!({
            "code": 200,
            "data": [{ "id": 1001, "code": -460, "url": null }]
        });
        assert_eq!(
            parse_player_url_response(&risk_res, 1001),
            Err(EngineError::new(ErrorCode::Internal, "网易云暂时限制了请求，请稍后再试"))
        );

        let ok_res = json!({
            "code": 200,
            "data": [{
                "id": "1001",
                "code": 200,
                "url": "http://m701.music.126.net/full.mp3",
                "freeTrialInfo": null,
                "type": "mp3"
            }]
        });
        assert_eq!(
            parse_player_url_response(&ok_res, 1001),
            Ok(StreamLookup::Url("https://m701.music.126.net/full.mp3".to_string()))
        );
    }

    #[test]
    fn artwork_url_preserves_query_and_only_rewrites_cdn_hosts() {
        assert_eq!(
            artwork_url(Some("http://p1.music.126.net/cover.jpg")),
            "https://p1.music.126.net/cover.jpg?param=300y300"
        );
        assert_eq!(
            artwork_url(Some("https://p12.music.126.net/cover.jpg?quality=90&param=800y800#cover")),
            "https://p12.music.126.net/cover.jpg?quality=90&param=300y300#cover"
        );
        assert_eq!(
            artwork_url(Some("https://images.example/cover.jpg?param=200y200")),
            "https://images.example/cover.jpg?param=200y200"
        );
        assert_eq!(
            artwork_url(Some("https://p1.music.126.net:8443/cover.jpg")),
            "https://p1.music.126.net:8443/cover.jpg"
        );
    }

    #[test]
    fn lyrics_parser_handles_multi_timestamps_colon_ms_and_plain_text() {
        let multi = parse_lyrics("[ti:Test]\n[00:10.00][01:02:50]Chorus\n[00:05.50]Verse");
        assert!(multi.synced);
        assert_eq!(multi.lines.len(), 3);
        assert_eq!(multi.lines[0].start_ms, 5500.0);
        assert_eq!(multi.lines[1].start_ms, 10_000.0);
        assert_eq!(multi.lines[1].words, "Chorus");
        assert_eq!(multi.lines[2].start_ms, 62_500.0);
        assert_eq!(multi.lines[2].words, "Chorus");

        let plain = parse_lyrics("First line\nSecond line");
        assert!(!plain.synced);
        assert_eq!(plain.lines.len(), 2);
        assert_eq!(plain.lines[0].words, "First line");
    }

    #[test]
    fn track_from_json_avoids_zero_album_uri_and_uses_embedded_privilege() {
        let raw = json!({
            "name": "Local",
            "ar": [{ "name": "Artist" }],
            "al": { "id": 0, "name": "" },
            "dt": 120000,
            "publishTime": 1_704_067_200_000_i64,
            "fee": 1,
            "privilege": { "st": 0, "pl": 320000 }
        });
        let track = track_from_json("99", &raw, false);
        assert!(track.album_uri.is_empty());
        assert!(track.playable);
        assert_eq!(track.release_date, "2024-01-01T00:00:00Z");
        assert!(track.added_at.is_empty());
    }

    #[test]
    fn parse_playlist_detail_keeps_all_track_ids_beyond_1000_in_order() {
        let track_ids: Vec<Value> = (1..=1250)
            .rev()
            .map(|id| json!({ "id": id, "at": 1_704_067_200_000_i64 + id * 1000 }))
            .collect();
        let playlist = json!({
            "name": "我喜欢的音乐",
            "creator": { "nickname": "Tester" },
            "coverImgUrl": "http://p1.music.126.net/liked.jpg",
            "trackCount": 1250,
            "tracks": [],
            "trackIds": track_ids,
        });
        let parsed = parse_playlist_detail(&playlist);
        assert_eq!(parsed.track_ids.len(), 1250);
        assert_eq!(parsed.track_ids.first().map(String::as_str), Some("1250"));
        assert_eq!(parsed.track_ids.last().map(String::as_str), Some("1"));
        assert_eq!(parsed.track_added_at.last().map(String::as_str), Some("2024-01-01T00:00:01Z"));
        assert_eq!(parsed.track_count, Some(1250.0));
    }

    #[test]
    fn build_tracks_preserves_order_placeholders_and_unique_duplicate_uids() {
        let ids = vec!["10".to_string(), "20".to_string(), "30".to_string(), "10".to_string()];
        let batch = SongDetailBatch::from_response(&json!({
            "songs": [{ "id": 10, "name": "Newest", "ar": [{ "name": "A" }],
                        "al": { "id": 1, "name": "Al" }, "dt": 1000, "fee": 1 }],
            "privileges": [{ "id": 10, "st": 0, "pl": 320000 }],
        }));
        let originals = vec![json!({ "id": 20, "name": "Fallback", "ar": [{ "name": "B" }], "al": { "id": 2, "name": "Al2" }, "dt": 2000 })];

        let tracks = build_tracks_from_details(
            &ids,
            batch.tracks.into_iter().collect(),
            &batch.playable.into_iter().collect(),
            &originals,
        );
        assert_eq!(tracks.len(), 4);
        assert_eq!(tracks[0].name, "Newest");
        assert_eq!(tracks[0].uid, "10");
        assert!(tracks[0].playable);
        assert_eq!(tracks[1].name, "Fallback");
        assert!(!tracks[1].playable);
        assert_eq!(tracks[2].name, "歌曲暂不可用");
        assert!(!tracks[2].playable);
        assert_eq!(tracks[3].name, "Newest");
        assert_eq!(tracks[3].uid, "10#3");
    }

    #[test]
    fn own_liked_playlist_check_requires_special_type_5_and_owner() {
        let own = json!({ "id": 100, "specialType": 5, "creator": { "userId": 42 } });
        let other = json!({ "id": 101, "specialType": 5, "creator": { "userId": 99 } });
        let normal = json!({ "id": 102, "specialType": 0, "creator": { "userId": 42 } });

        assert!(is_own_liked_playlist(&own, "42"));
        assert!(!is_own_liked_playlist(&other, "42"));
        assert!(!is_own_liked_playlist(&normal, "42"));
    }

    #[test]
    fn progressive_stream_reader_streams_seeks_and_cancels() {
        let directory = test_dir("progressive-reader");
        let buffer = StreamBuffer::new(Some(10), directory.clone(), None);
        let mut reader = ProgressiveStreamReader {
            buffer: Arc::clone(&buffer),
            pos: 0,
        };
        let writer_buf = Arc::clone(&buffer);
        let handle = std::thread::spawn(move || {
            writer_buf.push_chunk(b"01234").unwrap();
            std::thread::sleep(Duration::from_millis(20));
            writer_buf.push_chunk(b"56789").unwrap();
            writer_buf.finish_eof();
        });

        buffer.wait_prebuffer(4, RequestLimits::default()).unwrap();
        let mut first = [0u8; 4];
        assert_eq!(reader.read(&mut first).unwrap(), 4);
        assert_eq!(&first, b"0123");

        // Seek near the end using Content-Length even if the second chunk is still arriving.
        assert_eq!(reader.seek(SeekFrom::End(-3)).unwrap(), 7);
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).unwrap();
        assert_eq!(&tail, b"789");
        handle.join().unwrap();

        // Cancellation unblocks a waiting reader immediately with EOF.
        let stalled = StreamBuffer::new(None, directory.clone(), None);
        let mut stalled_reader = ProgressiveStreamReader {
            buffer: Arc::clone(&stalled),
            pos: 0,
        };
        let cancel_handle = StreamCancelHandle { buffer: Arc::clone(&stalled), mime_type: None };
        let killer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            cancel_handle.cancel();
        });
        let mut buf = [0u8; 8];
        assert_eq!(stalled_reader.read(&mut buf).unwrap(), 0);
        killer.join().unwrap();
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn failed_cache_write_falls_back_to_the_playback_spool() {
        let root = tempfile::tempdir().unwrap();
        let cache_path = root.path().join("audio.part");
        fs::write(&cache_path, []).unwrap();
        let readonly = fs::File::open(cache_path).unwrap();
        let buffer = StreamBuffer::new(Some(5), root.path().join("playback"), Some(readonly));
        assert!(!buffer.push_chunk(b"audio").unwrap());
        buffer.finish_eof();

        let mut reader = ProgressiveStreamReader { buffer, pos: 0 };
        let mut received = Vec::new();
        reader.read_to_end(&mut received).unwrap();
        assert_eq!(received, b"audio");
    }

    #[test]
    fn large_progressive_stream_spills_to_disk_and_can_seek_back() {
        let root = test_dir("large-progressive-reader");
        let directory = tempfile::tempdir_in(&root).unwrap();
        let spool_dir = directory.path().join("playback");
        let buffer = StreamBuffer::new(None, spool_dir.clone(), None);
        let mut reader = ProgressiveStreamReader { buffer: Arc::clone(&buffer), pos: 0 };
        let chunk = [0x22; STREAM_CHUNK_BYTES];
        let mut first_chunk = chunk;
        first_chunk[0] = 0x11;
        buffer.push_chunk(&first_chunk).unwrap();
        for _ in 1..STREAM_MEMORY_BYTES / STREAM_CHUNK_BYTES {
            buffer.push_chunk(&chunk).unwrap();
        }
        assert!(matches!(
            &buffer.inner.lock().unwrap().data,
            Some(StreamStorage::Spool(spool)) if !spool.is_rolled()
        ));
        assert!(!spool_dir.exists());

        let disk_bytes = 32 * 1024 * 1024;
        buffer.push_chunk(&[0x33; STREAM_CHUNK_BYTES]).unwrap();
        assert!(matches!(
            &buffer.inner.lock().unwrap().data,
            Some(StreamStorage::Spool(spool)) if spool.is_rolled()
        ));
        reader.seek(SeekFrom::Start((STREAM_MEMORY_BYTES - 1) as u64)).unwrap();
        let mut boundary = [0; 2];
        reader.read_exact(&mut boundary).unwrap();
        assert_eq!(boundary, [0x22, 0x33]);

        for _ in 1..disk_bytes / STREAM_CHUNK_BYTES {
            buffer.push_chunk(&chunk).unwrap();
        }
        buffer.finish_eof();
        assert_eq!(reader.seek(SeekFrom::End(-1)).unwrap(), (STREAM_MEMORY_BYTES + disk_bytes - 1) as u64);
        let mut byte = [0];
        reader.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [0x22]);
        reader.seek(SeekFrom::Start(0)).unwrap();
        reader.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [0x11]);

        buffer.cancel();
        assert!(buffer.inner.lock().unwrap().data.is_none());
        assert_eq!(reader.read(&mut byte).unwrap(), 0);
        drop(directory);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn track_and_liked_caches_resolve_without_network() {
        let data = test_dir("track-cache");
        let client = NetEaseClient::new(&data);
        client.finish_qr_login(&json!({
            "cookie": "MUSIC_U=fixture",
            "profile": { "userId": "42", "nickname": "Fixture" },
        })).unwrap();

        let track = Track {
            uri: "netease:track:777".to_string(),
            name: "Cached Song".to_string(),
            playable: true,
            ..Track::default()
        };
        client.cache_tracks(std::slice::from_ref(&track));
        assert_eq!(client.cached_track("netease:track:777").map(|t| t.name), Some("Cached Song".to_string()));
        assert_eq!(client.cached_track("777").map(|t| t.name), Some("Cached Song".to_string()));

        // Initially liked_cache is missing -> returns (false, true) without hitting network
        assert_eq!(client.cached_track_liked("netease:track:777"), (false, true));

        let mut id_set = HashSet::new();
        id_set.insert("777".to_string());
        *client.liked_cache.lock().unwrap() = Some(LikedCache {
            uid: "42".to_string(),
            ids: vec!["777".to_string()],
            id_set,
            fetched_at_ms: now_epoch_ms(),
            at: Instant::now(),
        });
        assert_eq!(client.cached_track_liked("netease:track:777"), (true, false));

        let _ = fs::remove_dir_all(&data);
    }

    #[test]
    fn daily_cover_helpers_select_first_non_empty_normalized_artwork() {
        let res = json!({
            "data": {
                "dailySongs": [
                    { "id": 1, "al": { "picUrl": "" } },
                    { "id": 2, "al": { "picUrl": "http://p1.music.126.net/abc/123.jpg" } },
                    { "id": 3, "al": { "picUrl": "https://p2.music.126.net/def/456.jpg" } }
                ]
            }
        });
        assert_eq!(
            daily_cover_from_response(&res),
            "https://p1.music.126.net/abc/123.jpg?param=300y300"
        );
        assert_eq!(daily_cover_from_response(&json!({ "data": {} })), "");

        let tracks = vec![
            Track {
                uri: "netease:track:1".to_string(),
                image: String::new(),
                ..Track::default()
            },
            Track {
                uri: "netease:track:2".to_string(),
                image: "https://p1.music.126.net/abc/123.jpg?param=300y300".to_string(),
                ..Track::default()
            },
        ];
        assert_eq!(
            first_track_cover(&tracks),
            "https://p1.music.126.net/abc/123.jpg?param=300y300"
        );
        assert_eq!(first_track_cover(&[]), "");
    }

    #[test]
    fn daily_cover_cache_scopes_by_uid_falls_back_to_collection_and_clears() {
        let data = test_dir("daily-cache");
        let client = NetEaseClient::new(&data);
        client.save_cookie_str("MUSIC_U=fixture");
        *client.profile.lock().unwrap() = Some(NetEaseProfile {
            id: "42".into(),
            name: "Tester".into(),
            avatar_url: String::new(),
        });
        client.cache.set_scope(Some("42".into()));

        assert_eq!(client.cached_daily_cover("42"), None);

        client.cache_daily_cover("42", "https://p1.music.126.net/daily/cover.jpg?param=600y600");
        assert_eq!(
            client.cached_daily_cover("42"),
            Some("https://p1.music.126.net/daily/cover.jpg?param=600y600".to_string())
        );
        assert_eq!(client.cached_daily_cover("99"), None);

        client.clear_session();
        assert_eq!(client.cached_daily_cover("42"), None);

        // Falls back to fresh collection cache["netease:playlist:daily"] when daily_cover is empty.
        let daily_collection = Collection {
            header: Header {
                uri: DAILY_PLAYLIST_URI.to_string(),
                kind: "playlist".to_string(),
                name: "每日推荐".to_string(),
                subtitle: "网易云音乐".to_string(),
                image: "https://p2.music.126.net/daily/from-collection.jpg?param=600y600".to_string(),
                description: String::new(),
            },
            tracks: Vec::new(),
            releases: Vec::new(),
            total: 0.0,
        };
        client.cache.put_meta(
            None,
            "42",
            MetaKind::Playlist,
            DAILY_PLAYLIST_URI,
            &daily_collection,
            now_epoch_ms(),
        );
        assert_eq!(
            client.cached_daily_cover("42"),
            Some("https://p2.music.126.net/daily/from-collection.jpg?param=600y600".to_string())
        );

        let _ = fs::remove_dir_all(&data);
    }

    #[test]
    fn sniff_audio_ext_identifies_containers() {
        assert_eq!(sniff_audio_ext(b"fLaC\x00\x00\x00\x22"), Some("flac"));
        assert_eq!(sniff_audio_ext(b"ID3\x04\x00\x00"), Some("mp3"));
        assert_eq!(sniff_audio_ext(&[0xFF, 0xFB, 0x90, 0x00]), Some("mp3"));
        assert_eq!(sniff_audio_ext(b"OggS\x00\x02"), Some("ogg"));
        assert_eq!(sniff_audio_ext(b"RIFF\x24\x00\x00\x00WAVEfmt "), Some("wav"));
        assert_eq!(sniff_audio_ext(b"\x00\x00\x00\x18ftypM4A "), Some("m4a"));
        assert_eq!(sniff_audio_ext(b"unknown"), None);
    }
}
