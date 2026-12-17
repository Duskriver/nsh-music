//! Unified SQLite metadata/lyrics cache and disk audio cache for `nsh-music`.
//!
//! - Account-scoped page metadata (`home`, `library`, `me`, playlists, albums,
//!   artists, liked songs, liked IDs, daily cover) is strictly partitioned by
//!   `scope` (`<uid>` or `"signed-out"`) and cleared on sign-out.
//! - Lyrics and downloaded audio tracks are global across accounts, retained on
//!   sign-out, and governed by LRU eviction.
//! - Audio tracks are streamed to unique `.part` files and atomically promoted
//!   to `<track_id>_<quality>.<ext>` only after full completeness checks.

use std::{
    collections::{HashMap, HashSet},
    fs,
    hash::Hash,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::{broadcast, watch};

use super::model::{AudioQuality, CacheEntryKind, CacheStats, CacheUpdate, EngineError, ErrorCode};

/// SQLite schema version stored in `PRAGMA user_version`.
pub const SCHEMA_VERSION: i32 = 1;
/// Built-in metadata and lyrics cache budget (24 MiB on Android, 64 MiB on desktop).
#[cfg(target_os = "android")]
pub const META_CACHE_LIMIT_BYTES: u64 = 24 * 1024 * 1024;
/// Built-in metadata and lyrics cache budget (64 MiB).
#[cfg(not(target_os = "android"))]
pub const META_CACHE_LIMIT_BYTES: u64 = 64 * 1024 * 1024;
/// Default user-configurable audio disk cache budget (256 MiB).
#[cfg(target_os = "android")]
pub const DEFAULT_AUDIO_CACHE_LIMIT_BYTES: u64 = 256 * 1024 * 1024;
/// Default user-configurable audio disk cache budget (512 MiB).
#[cfg(not(target_os = "android"))]
pub const DEFAULT_AUDIO_CACHE_LIMIT_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum user-configurable audio disk cache budget (8 GiB).
pub const MAX_AUDIO_CACHE_LIMIT_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// Cache scope used while signed out.
pub const SIGNED_OUT_SCOPE: &str = "signed-out";
/// Global cache scope shared across accounts (lyrics).
pub const GLOBAL_SCOPE: &str = "";
/// Canonical URI of daily recommended songs.
pub const DAILY_PLAYLIST_URI: &str = "netease:playlist:daily";
/// Canonical URI of Liked Songs.
pub const LIKED_COLLECTION_URI: &str = "netease:collection:tracks";

const AUDIO_LIMIT_SETTING_KEY: &str = "audio_limit_bytes";
const TOUCH_INTERVAL_MS: i64 = 60_000;

const TTL_HOME_MS: i64 = 5 * 60_000;
const TTL_PLAYLIST_MS: i64 = 10 * 60_000;
const TTL_LIBRARY_MS: i64 = 10 * 60_000;
const TTL_ME_MS: i64 = 10 * 60_000;
const TTL_LIKED_MS: i64 = 5 * 60_000;
const TTL_ALBUM_ARTIST_MS: i64 = 24 * 3_600_000;
const TTL_LYRICS_MS: i64 = 30 * 24 * 3_600_000;

/// Kind of metadata or lyrics entry stored in SQLite `entries`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetaKind {
    Home,
    Library,
    Me,
    Playlist,
    Album,
    Artist,
    LikedSongs,
    Lyrics,
    LikedIds,
    DailyCover,
}

impl MetaKind {
    /// Stable SQLite key name.
    pub fn as_str(self) -> &'static str {
        match self {
            MetaKind::Home => "home",
            MetaKind::Library => "library",
            MetaKind::Me => "me",
            MetaKind::Playlist => "playlist",
            MetaKind::Album => "album",
            MetaKind::Artist => "artist",
            MetaKind::LikedSongs => "liked_songs",
            MetaKind::Lyrics => "lyrics",
            MetaKind::LikedIds => "liked_ids",
            MetaKind::DailyCover => "daily_cover",
        }
    }

    /// Maps a public TSX `CacheEntryKind` to its storage kind.
    pub fn from_entry_kind(kind: CacheEntryKind) -> Self {
        match kind {
            CacheEntryKind::Home => MetaKind::Home,
            CacheEntryKind::Library => MetaKind::Library,
            CacheEntryKind::Me => MetaKind::Me,
            CacheEntryKind::Playlist => MetaKind::Playlist,
            CacheEntryKind::Album => MetaKind::Album,
            CacheEntryKind::Artist => MetaKind::Artist,
            CacheEntryKind::LikedSongs => MetaKind::LikedSongs,
            CacheEntryKind::Lyrics => MetaKind::Lyrics,
        }
    }

    /// Maps back to a public `CacheEntryKind` when externally observable.
    pub fn to_entry_kind(self) -> Option<CacheEntryKind> {
        match self {
            MetaKind::Home => Some(CacheEntryKind::Home),
            MetaKind::Library => Some(CacheEntryKind::Library),
            MetaKind::Me => Some(CacheEntryKind::Me),
            MetaKind::Playlist => Some(CacheEntryKind::Playlist),
            MetaKind::Album => Some(CacheEntryKind::Album),
            MetaKind::Artist => Some(CacheEntryKind::Artist),
            MetaKind::LikedSongs => Some(CacheEntryKind::LikedSongs),
            MetaKind::Lyrics => Some(CacheEntryKind::Lyrics),
            MetaKind::LikedIds | MetaKind::DailyCover => None,
        }
    }

    /// Whether this entry is shared globally across accounts.
    pub fn is_global(self) -> bool {
        matches!(self, MetaKind::Lyrics)
    }

    /// Whether an entry fetched at `fetched_at_ms` is still fresh at `now_ms`.
    pub fn is_fresh(self, item_key: &str, fetched_at_ms: i64, now_ms: i64) -> bool {
        if fetched_at_ms <= 0 || now_ms < fetched_at_ms {
            return false;
        }
        let age = now_ms - fetched_at_ms;
        match self {
            MetaKind::Home | MetaKind::LikedSongs | MetaKind::LikedIds => age < TTL_HOME_MS.min(TTL_LIKED_MS),
            MetaKind::Library | MetaKind::Me => age < TTL_LIBRARY_MS.min(TTL_ME_MS),
            MetaKind::Playlist => {
                if item_key == DAILY_PLAYLIST_URI {
                    beijing_daily_cycle(fetched_at_ms) == beijing_daily_cycle(now_ms)
                } else {
                    age < TTL_PLAYLIST_MS
                }
            }
            MetaKind::DailyCover => beijing_daily_cycle(fetched_at_ms) == beijing_daily_cycle(now_ms),
            MetaKind::Album | MetaKind::Artist => age < TTL_ALBUM_ARTIST_MS,
            MetaKind::Lyrics => age < TTL_LYRICS_MS,
        }
    }
}

/// Returns the Beijing (UTC+8) 06:00 daily cycle index for `epoch_ms`.
/// Shifting UTC by +2 hours aligns 06:00 CST (22:00 UTC previous day) to midnight.
pub fn beijing_daily_cycle(epoch_ms: i64) -> i64 {
    (epoch_ms + 2 * 3_600_000).div_euclid(86_400_000)
}

/// Current Unix epoch time in milliseconds.
pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn fnv1a_64(bytes: &[u8]) -> i64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash as i64
}

/// Outcome of writing metadata to the cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaWriteOutcome {
    /// Brand new entry inserted into the cache.
    Inserted,
    /// Existing entry's payload changed and was updated.
    Updated,
    /// Payload bytes matched what was already stored; only timestamps updated.
    Unchanged,
    /// Write was skipped (stale generation or exceeded budget).
    Discarded,
}

impl MetaWriteOutcome {
    /// Whether bytes were persisted or updated (not discarded or unchanged).
    pub fn changed(self) -> bool {
        matches!(self, MetaWriteOutcome::Inserted | MetaWriteOutcome::Updated)
    }
}

/// A decoded metadata entry loaded from SQLite.
#[derive(Debug, Clone)]
pub struct MetaRecord<T> {
    pub value: T,
    pub fetched_at: i64,
    pub fresh: bool,
}

/// Metadata for a cached audio file verified on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedAudioFile {
    pub track_id: String,
    pub requested_quality: AudioQuality,
    pub actual_tier: String,
    pub ext: String,
    pub mime_type: String,
    pub path: PathBuf,
    pub byte_len: u64,
}

/// Request to atomically promote a downloaded `.part` file into the audio cache.
pub struct CommitAudioRequest {
    pub track_id: String,
    pub requested_quality: AudioQuality,
    pub actual_tier: String,
    pub ext: String,
    pub mime_type: String,
    pub part_path: PathBuf,
    pub byte_len: u64,
    pub clear_gen: u64,
}

/// RAII guard for an in-progress `.part` download file.
/// Removes the `.part` file and unregisters it from `active_parts` if dropped without disarming.
pub struct PartGuard {
    cache: Arc<CacheStore>,
    file_name: String,
    path: PathBuf,
    armed: bool,
}

impl PartGuard {
    /// Returns the filesystem path of the temporary `.part` file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Disarms automatic deletion on drop and removes the entry from `active_parts`.
    pub fn disarm(mut self) -> PathBuf {
        self.armed = false;
        self.cache.active_parts.lock().unwrap().remove(&self.file_name);
        self.path.clone()
    }
}

impl Drop for PartGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
            self.cache.active_parts.lock().unwrap().remove(&self.file_name);
        }
    }
}

/// Unified SQLite metadata/lyrics cache and disk audio file store.
pub struct CacheStore {
    conn: Mutex<Connection>,
    audio_dir: PathBuf,
    audio_disk_enabled: bool,
    current_scope: RwLock<Option<String>>,
    meta_gen: AtomicU64,
    audio_clear_gen: AtomicU64,
    audio_limit_bytes: AtomicU64,
    part_seq: AtomicU64,
    active_parts: Mutex<HashSet<String>>,
    stats_tx: watch::Sender<CacheStats>,
    updates_tx: broadcast::Sender<CacheUpdate>,
}

impl CacheStore {
    /// Opens (or creates/recovers) the SQLite cache database under `cache_dir`.
    pub fn open(cache_dir: &Path) -> Arc<Self> {
        let audio_dir = cache_dir.join("audio");
        let db_path = cache_dir.join("cache.db");

        let (conn, audio_disk_enabled) = match Self::init_disk_db(cache_dir, &audio_dir, &db_path) {
            Ok(conn) => (conn, true),
            Err(err) => {
                log::warn!("nsh-music: disk cache unavailable ({err}); falling back to in-memory cache");
                let mem = Connection::open_in_memory().expect("in-memory sqlite opens");
                Self::apply_schema(&mem, false, &audio_dir).expect("in-memory schema initializes");
                (mem, false)
            }
        };

        let limit = Self::read_audio_limit(&conn);
        let stats = Self::query_stats(&conn, limit);
        let (stats_tx, _) = watch::channel(stats);
        let (updates_tx, _) = broadcast::channel(128);

        let store = Arc::new(CacheStore {
            conn: Mutex::new(conn),
            audio_dir,
            audio_disk_enabled,
            current_scope: RwLock::new(None),
            meta_gen: AtomicU64::new(1),
            audio_clear_gen: AtomicU64::new(1),
            audio_limit_bytes: AtomicU64::new(limit),
            part_seq: AtomicU64::new(1),
            active_parts: Mutex::new(HashSet::new()),
            stats_tx,
            updates_tx,
        });

        if store.audio_disk_enabled {
            let cleaner = Arc::clone(&store);
            let _ = std::thread::Builder::new()
                .name("nsh-music-cache-gc".into())
                .spawn(move || cleaner.maintain_audio_cache());
        }

        store
    }

    /// Creates an isolated in-memory cache store (used in demo/unit tests).
    pub fn open_in_memory() -> Arc<Self> {
        let conn = Connection::open_in_memory().expect("in-memory sqlite opens");
        let dummy_audio = PathBuf::new();
        Self::apply_schema(&conn, false, &dummy_audio).expect("in-memory schema initializes");
        let limit = Self::read_audio_limit(&conn);
        let stats = Self::query_stats(&conn, limit);
        let (stats_tx, _) = watch::channel(stats);
        let (updates_tx, _) = broadcast::channel(128);
        Arc::new(CacheStore {
            conn: Mutex::new(conn),
            audio_dir: dummy_audio,
            audio_disk_enabled: false,
            current_scope: RwLock::new(Some("demo".to_string())),
            meta_gen: AtomicU64::new(1),
            audio_clear_gen: AtomicU64::new(1),
            audio_limit_bytes: AtomicU64::new(limit),
            part_seq: AtomicU64::new(1),
            active_parts: Mutex::new(HashSet::new()),
            stats_tx,
            updates_tx,
        })
    }

    fn init_disk_db(cache_dir: &Path, audio_dir: &Path, db_path: &Path) -> Result<Connection, String> {
        fs::create_dir_all(cache_dir).map_err(|e| format!("create cache dir: {e}"))?;
        fs::create_dir_all(audio_dir).map_err(|e| format!("create audio dir: {e}"))?;

        match Self::open_and_verify(db_path, audio_dir) {
            Ok(conn) => Ok(conn),
            Err(first_err) => {
                log::warn!("nsh-music: cache database corrupted ({first_err}); rebuilding");
                Self::remove_db_files(db_path);
                let _ = fs::remove_dir_all(audio_dir);
                fs::create_dir_all(audio_dir).map_err(|e| format!("recreate audio dir: {e}"))?;
                Self::open_and_verify(db_path, audio_dir).map_err(|e| format!("reopen db: {e}"))
            }
        }
    }

    fn remove_db_files(db_path: &Path) {
        let _ = fs::remove_file(db_path);
        let mut wal = db_path.as_os_str().to_os_string();
        wal.push("-wal");
        let _ = fs::remove_file(PathBuf::from(wal));
        let mut shm = db_path.as_os_str().to_os_string();
        shm.push("-shm");
        let _ = fs::remove_file(PathBuf::from(shm));
    }

    fn open_and_verify(db_path: &Path, audio_dir: &Path) -> rusqlite::Result<Connection> {
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA temp_store = MEMORY;",
        )?;
        #[cfg(target_os = "android")]
        conn.execute_batch(
            "PRAGMA cache_size = -2000;
             PRAGMA journal_size_limit = 4194304;",
        )?;
        let check: String = conn.query_row("PRAGMA quick_check(1);", [], |row| row.get(0))?;
        if !check.eq_ignore_ascii_case("ok") {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                Some(format!("quick_check failed: {check}")),
            ));
        }
        Self::apply_schema(&conn, true, audio_dir)?;
        Ok(conn)
    }

    fn apply_schema(conn: &Connection, has_disk_audio: bool, audio_dir: &Path) -> rusqlite::Result<()> {
        let version: i32 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
        if version != SCHEMA_VERSION {
            if version != 0 && has_disk_audio {
                let _ = fs::remove_dir_all(audio_dir);
                let _ = fs::create_dir_all(audio_dir);
            }
            conn.execute_batch(
                "DROP TABLE IF EXISTS entries;
                 DROP TABLE IF EXISTS audio_entries;
                 DROP TABLE IF EXISTS settings;",
            )?;
        }

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS entries (
                scope            TEXT NOT NULL,
                kind             TEXT NOT NULL,
                item_key         TEXT NOT NULL,
                payload          BLOB NOT NULL,
                payload_hash     INTEGER NOT NULL,
                byte_len         INTEGER NOT NULL,
                fetched_at       INTEGER NOT NULL,
                last_accessed_at INTEGER NOT NULL,
                PRIMARY KEY (scope, kind, item_key)
            );
            CREATE INDEX IF NOT EXISTS idx_entries_lru ON entries (last_accessed_at);
            CREATE INDEX IF NOT EXISTS idx_entries_scope ON entries (scope);

            CREATE TABLE IF NOT EXISTS audio_entries (
                track_id          TEXT PRIMARY KEY,
                requested_quality TEXT NOT NULL,
                actual_tier       TEXT NOT NULL,
                ext               TEXT NOT NULL,
                mime_type         TEXT NOT NULL,
                file_name         TEXT NOT NULL,
                byte_len          INTEGER NOT NULL,
                created_at        INTEGER NOT NULL,
                last_accessed_at  INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_audio_lru ON audio_entries (last_accessed_at);

            CREATE TABLE IF NOT EXISTS settings (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );",
        )?;

        // Keep old LRC rows available offline, but let their next read fetch
        // word timestamps without waiting for the 30-day TTL or wiping audio.
        if conn.execute("INSERT OR IGNORE INTO settings VALUES ('lyrics.yrc', '1')", [])? != 0 {
            conn.execute("UPDATE entries SET fetched_at = 0 WHERE kind = 'lyrics'", [])?;
        }

        if version != SCHEMA_VERSION {
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        Ok(())
    }

    fn read_audio_limit(conn: &Connection) -> u64 {
        let raw: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![AUDIO_LIMIT_SETTING_KEY],
                |row| row.get(0),
            )
            .optional()
            .unwrap_or(None);
        match raw.and_then(|s| s.parse::<u64>().ok()) {
            Some(v) => v.min(MAX_AUDIO_CACHE_LIMIT_BYTES),
            None => DEFAULT_AUDIO_CACHE_LIMIT_BYTES,
        }
    }

    fn query_stats(conn: &Connection, audio_limit_bytes: u64) -> CacheStats {
        let (meta_count, meta_bytes): (i64, i64) = conn
            .prepare_cached("SELECT COUNT(*), COALESCE(SUM(byte_len), 0) FROM entries")
            .and_then(|mut s| s.query_row([], |row| Ok((row.get(0)?, row.get(1)?))))
            .unwrap_or((0, 0));
        let (audio_count, audio_bytes): (i64, i64) = conn
            .prepare_cached("SELECT COUNT(*), COALESCE(SUM(byte_len), 0) FROM audio_entries")
            .and_then(|mut s| s.query_row([], |row| Ok((row.get(0)?, row.get(1)?))))
            .unwrap_or((0, 0));

        CacheStats {
            audio_bytes: audio_bytes.max(0) as f64,
            audio_count: audio_count.max(0) as f64,
            audio_limit_bytes: audio_limit_bytes as f64,
            meta_bytes: meta_bytes.max(0) as f64,
            meta_count: meta_count.max(0) as f64,
            meta_limit_bytes: META_CACHE_LIMIT_BYTES as f64,
        }
    }

    fn publish_stats(&self, conn: &Connection) {
        let limit = self.audio_limit_bytes.load(Ordering::Acquire);
        let next = Self::query_stats(conn, limit);
        self.stats_tx.send_if_modified(|cur| {
            if *cur == next {
                false
            } else {
                *cur = next;
                true
            }
        });
    }

    /// Returns a snapshot of current cache usage and configured limits.
    pub fn stats(&self) -> CacheStats {
        self.stats_tx.borrow().clone()
    }

    /// Subscribes to live `CacheStats` updates.
    pub fn subscribe_stats(&self) -> watch::Receiver<CacheStats> {
        self.stats_tx.subscribe()
    }

    /// Subscribes to background cache refresh notifications.
    pub fn subscribe_updates(&self) -> broadcast::Receiver<CacheUpdate> {
        self.updates_tx.subscribe()
    }

    /// Emits a `CacheUpdate` event to subscribed TSX handles.
    pub fn emit_update(&self, kind: CacheEntryKind, key: impl Into<String>) {
        let _ = self.updates_tx.send(CacheUpdate { kind, key: key.into() });
    }

    /// Updates the active account cache scope (`Some("<uid>")`, `Some("signed-out")`, or `None` while resolving).
    pub fn set_scope(&self, scope: Option<String>) {
        *self.current_scope.write().unwrap() = scope;
    }

    /// Returns the active account cache scope if known.
    pub fn scope(&self) -> Option<String> {
        self.current_scope.read().unwrap().clone()
    }

    /// Current metadata generation counter (incremented on clears).
    pub fn meta_gen(&self) -> u64 {
        self.meta_gen.load(Ordering::Acquire)
    }

    /// Current audio clear generation counter (incremented on clear or limit=0).
    pub fn audio_clear_gen(&self) -> u64 {
        self.audio_clear_gen.load(Ordering::Acquire)
    }

    /// Configured audio disk cache limit in bytes (`0` disables audio caching).
    pub fn audio_limit_bytes(&self) -> u64 {
        self.audio_limit_bytes.load(Ordering::Acquire)
    }

    fn effective_scope(scope: &str, kind: MetaKind) -> &str {
        if kind.is_global() { GLOBAL_SCOPE } else { scope }
    }

    /// Reads and deserializes a cached entry for `scope`, updating `last_accessed_at` when stale.
    pub fn get_meta<T: DeserializeOwned>(
        &self,
        scope: &str,
        kind: MetaKind,
        item_key: &str,
    ) -> Option<MetaRecord<T>> {
        self.get_meta_at(scope, kind, item_key, now_epoch_ms())
    }

    /// Reads and deserializes a cached entry evaluated against `now_ms`.
    pub fn get_meta_at<T: DeserializeOwned>(
        &self,
        scope: &str,
        kind: MetaKind,
        item_key: &str,
        now_ms: i64,
    ) -> Option<MetaRecord<T>> {
        let eff_scope = Self::effective_scope(scope, kind);
        let row: Option<(Vec<u8>, i64, i64)> = {
            let conn = self.conn.lock().unwrap();
            let res: Option<(Vec<u8>, i64, i64)> = conn
                .prepare_cached(
                    "SELECT payload, fetched_at, last_accessed_at
                     FROM entries
                     WHERE scope = ?1 AND kind = ?2 AND item_key = ?3",
                )
                .and_then(|mut stmt| {
                    stmt.query_row(params![eff_scope, kind.as_str(), item_key], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })
                    .optional()
                })
                .ok()
                .flatten();
            if let Some((_, _, last_accessed)) = res
                && now_ms.saturating_sub(last_accessed) >= TOUCH_INTERVAL_MS
                && let Ok(mut stmt) = conn.prepare_cached(
                    "UPDATE entries SET last_accessed_at = ?1
                     WHERE scope = ?2 AND kind = ?3 AND item_key = ?4",
                )
            {
                let _ = stmt.execute(params![now_ms, eff_scope, kind.as_str(), item_key]);
            }
            res
        };

        let (payload, fetched_at, _) = row?;
        match serde_json::from_slice::<T>(&payload) {
            Ok(value) => Some(MetaRecord {
                value,
                fetched_at,
                fresh: kind.is_fresh(item_key, fetched_at, now_ms),
            }),
            Err(_) => {
                // Self-heal corrupted JSON row.
                let conn = self.conn.lock().unwrap();
                let _ = conn.execute(
                    "DELETE FROM entries WHERE scope = ?1 AND kind = ?2 AND item_key = ?3",
                    params![eff_scope, kind.as_str(), item_key],
                );
                self.publish_stats(&conn);
                None
            }
        }
    }

    /// Synchronously peeks a cached entry using the active `current_scope`.
    pub fn peek_current<T: DeserializeOwned>(&self, kind: MetaKind, item_key: &str) -> Option<(T, bool)> {
        let scope = if kind.is_global() {
            GLOBAL_SCOPE.to_string()
        } else {
            self.scope()?
        };
        let meta_gen = self.meta_gen();
        let record = self.get_meta::<T>(&scope, kind, item_key)?;
        if self.meta_gen() != meta_gen || (!kind.is_global() && self.scope().as_deref() != Some(&scope)) {
            return None;
        }
        Some((record.value, record.fresh))
    }

    /// Writes `value` to SQLite if `expected_gen` still matches (when provided),
    /// returning whether bytes changed.
    pub fn put_meta<T: Serialize>(
        &self,
        expected_gen: Option<u64>,
        scope: &str,
        kind: MetaKind,
        item_key: &str,
        value: &T,
        now_ms: i64,
    ) -> MetaWriteOutcome {
        let Ok(payload) = serde_json::to_vec(value) else {
            return MetaWriteOutcome::Discarded;
        };
        let eff_scope = Self::effective_scope(scope, kind);
        let key_bytes = (eff_scope.len() + kind.as_str().len() + item_key.len()) as u64;
        let byte_len = payload.len() as u64 + key_bytes;

        let conn = self.conn.lock().unwrap();
        if let Some(meta_gen) = expected_gen {
            if self.meta_gen.load(Ordering::Acquire) != meta_gen {
                return MetaWriteOutcome::Discarded;
            }
            if !kind.is_global() && self.scope().as_deref() != Some(scope) {
                return MetaWriteOutcome::Discarded;
            }
        }

        if byte_len > META_CACHE_LIMIT_BYTES {
            let deleted = conn
                .execute(
                    "DELETE FROM entries WHERE scope = ?1 AND kind = ?2 AND item_key = ?3",
                    params![eff_scope, kind.as_str(), item_key],
                )
                .unwrap_or(0);
            if deleted > 0 {
                self.publish_stats(&conn);
            }
            return MetaWriteOutcome::Discarded;
        }

        let payload_hash = fnv1a_64(&payload);
        // Only materialize the existing payload blob when the 64-bit hash matches.
        let existing: Option<(i64, Option<Vec<u8>>)> = conn
            .prepare_cached(
                "SELECT payload_hash, CASE WHEN payload_hash = ?4 THEN payload ELSE NULL END
                 FROM entries
                 WHERE scope = ?1 AND kind = ?2 AND item_key = ?3",
            )
            .and_then(|mut stmt| {
                stmt.query_row(params![eff_scope, kind.as_str(), item_key, payload_hash], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()
            })
            .unwrap_or(None);

        let was_present = existing.is_some();
        if let Some((old_hash, Some(old_payload))) = existing
            && old_hash == payload_hash
            && old_payload == payload
        {
            if let Ok(mut stmt) = conn.prepare_cached(
                "UPDATE entries SET fetched_at = ?1, last_accessed_at = ?2
                 WHERE scope = ?3 AND kind = ?4 AND item_key = ?5",
            ) {
                let _ = stmt.execute(params![now_ms, now_ms, eff_scope, kind.as_str(), item_key]);
            }
            return MetaWriteOutcome::Unchanged;
        }

        let upsert = conn
            .prepare_cached(
                "INSERT INTO entries (scope, kind, item_key, payload, payload_hash, byte_len, fetched_at, last_accessed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(scope, kind, item_key) DO UPDATE SET
                   payload = excluded.payload,
                   payload_hash = excluded.payload_hash,
                   byte_len = excluded.byte_len,
                   fetched_at = excluded.fetched_at,
                   last_accessed_at = excluded.last_accessed_at",
            )
            .and_then(|mut stmt| {
                stmt.execute(params![
                    eff_scope,
                    kind.as_str(),
                    item_key,
                    payload,
                    payload_hash,
                    byte_len as i64,
                    now_ms,
                    now_ms
                ])
            });
        if upsert.is_err() {
            return MetaWriteOutcome::Discarded;
        }

        Self::evict_meta_locked(&conn, META_CACHE_LIMIT_BYTES, (eff_scope, kind.as_str(), item_key));
        self.publish_stats(&conn);
        if was_present {
            MetaWriteOutcome::Updated
        } else {
            MetaWriteOutcome::Inserted
        }
    }

    /// Patches an existing cached metadata entry in place (preserving its original `fetched_at`)
    /// and returns true if its payload changed.
    pub fn patch_meta_preserving_age<T: Serialize>(
        &self,
        scope: &str,
        kind: MetaKind,
        item_key: &str,
        value: &T,
        now_ms: i64,
    ) -> bool {
        let Ok(payload) = serde_json::to_vec(value) else {
            return false;
        };
        let eff_scope = Self::effective_scope(scope, kind);
        let key_bytes = (eff_scope.len() + kind.as_str().len() + item_key.len()) as u64;
        let byte_len = payload.len() as u64 + key_bytes;
        if byte_len > META_CACHE_LIMIT_BYTES {
            return false;
        }

        let payload_hash = fnv1a_64(&payload);
        let conn = self.conn.lock().unwrap();
        let existing: Option<(i64, Option<Vec<u8>>)> = conn
            .prepare_cached(
                "SELECT payload_hash, CASE WHEN payload_hash = ?4 THEN payload ELSE NULL END
                 FROM entries
                 WHERE scope = ?1 AND kind = ?2 AND item_key = ?3",
            )
            .and_then(|mut stmt| {
                stmt.query_row(params![eff_scope, kind.as_str(), item_key, payload_hash], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()
            })
            .unwrap_or(None);

        let Some((old_hash, old_payload)) = existing else {
            return false;
        };
        if old_hash == payload_hash && old_payload.as_deref() == Some(payload.as_slice()) {
            return false;
        }

        let updated = conn
            .prepare_cached(
                "UPDATE entries
                 SET payload = ?1, payload_hash = ?2, byte_len = ?3, last_accessed_at = ?4
                 WHERE scope = ?5 AND kind = ?6 AND item_key = ?7",
            )
            .and_then(|mut stmt| {
                stmt.execute(params![
                    payload,
                    payload_hash,
                    byte_len as i64,
                    now_ms,
                    eff_scope,
                    kind.as_str(),
                    item_key
                ])
            })
            .unwrap_or(0);
        if updated > 0 {
            Self::evict_meta_locked(&conn, META_CACHE_LIMIT_BYTES, (eff_scope, kind.as_str(), item_key));
            self.publish_stats(&conn);
            if let Some(entry_kind) = kind.to_entry_kind() {
                self.emit_update(entry_kind, item_key.to_string());
            }
            true
        } else {
            false
        }
    }

    /// Marks an entry stale (`fetched_at = 0`) while keeping its cached payload visible.
    pub fn mark_stale(&self, scope: &str, kind: MetaKind, item_key: &str) {
        let eff_scope = Self::effective_scope(scope, kind);
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute(
            "UPDATE entries SET fetched_at = 0 WHERE scope = ?1 AND kind = ?2 AND item_key = ?3",
            params![eff_scope, kind.as_str(), item_key],
        );
    }

    fn evict_meta_locked(conn: &Connection, budget: u64, protect: (&str, &str, &str)) {
        let mut total: i64 = conn
            .query_row("SELECT COALESCE(SUM(byte_len), 0) FROM entries", [], |r| r.get(0))
            .unwrap_or(0);
        if total as u64 <= budget {
            return;
        }
        let mut stmt = match conn.prepare(
            "SELECT scope, kind, item_key, byte_len FROM entries ORDER BY last_accessed_at ASC",
        ) {
            Ok(s) => s,
            Err(_) => return,
        };
        let rows: Vec<(String, String, String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .collect();

        for (s, k, ik, len) in rows {
            if total as u64 <= budget {
                break;
            }
            if (s.as_str(), k.as_str(), ik.as_str()) == protect {
                continue;
            }
            if conn
                .execute(
                    "DELETE FROM entries WHERE scope = ?1 AND kind = ?2 AND item_key = ?3",
                    params![s, k, ik],
                )
                .is_ok()
            {
                total = (total - len).max(0);
            }
        }
    }

    /// Deletes all account-scoped metadata entries for `scope`, keeping global lyrics and audio.
    pub fn clear_scope(&self, scope: &str) {
        self.meta_gen.fetch_add(1, Ordering::AcqRel);
        if scope == GLOBAL_SCOPE {
            return;
        }
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute("DELETE FROM entries WHERE scope = ?1", params![scope]);
        self.publish_stats(&conn);
    }

    /// Deletes all page metadata and lyrics entries across all scopes, keeping audio cache intact.
    pub fn clear_metadata_and_lyrics(&self) {
        self.meta_gen.fetch_add(1, Ordering::AcqRel);
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute("DELETE FROM entries", []);
        self.publish_stats(&conn);
    }

    // ---- Audio Disk Cache -----------------------------------------------------

    /// Scratch space for seekable playback, independent of the saved audio cache.
    pub(super) fn playback_dir(&self) -> Option<PathBuf> {
        self.audio_dir.parent().map(|root| root.join("playback"))
    }

    /// Allocates a unique `.part` path for an audio download, or `None` if audio caching is disabled.
    pub fn begin_audio_part(
        self: &Arc<Self>,
        track_id: &str,
        quality: AudioQuality,
        tag: &str,
    ) -> Option<PartGuard> {
        if !self.audio_disk_enabled || self.audio_limit_bytes() == 0 {
            return None;
        }
        if fs::create_dir_all(&self.audio_dir).is_err() {
            return None;
        }
        let seq = self.part_seq.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let file_name = format!("{track_id}_{}_{tag}_{pid}_{seq}.part", quality.as_str());
        let path = self.audio_dir.join(&file_name);
        self.active_parts.lock().unwrap().insert(file_name.clone());
        Some(PartGuard {
            cache: Arc::clone(self),
            file_name,
            path,
            armed: true,
        })
    }

    /// Returns whether an audio track at `quality` is currently cached on disk without touching LRU.
    pub fn has_audio(&self, track_id: &str, quality: AudioQuality) -> bool {
        if !self.audio_disk_enabled || self.audio_limit_bytes() == 0 {
            return false;
        }
        let row: Option<(String, i64)> = {
            let conn = self.conn.lock().unwrap();
            conn.prepare_cached(
                "SELECT file_name, byte_len FROM audio_entries
                 WHERE track_id = ?1 AND requested_quality = ?2",
            )
            .and_then(|mut stmt| {
                stmt.query_row(params![track_id, quality.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()
            })
            .ok()
            .flatten()
        };
        let Some((file_name, expected_len)) = row else {
            return false;
        };
        if expected_len <= 0 {
            return false;
        }
        let path = self.audio_dir.join(file_name);
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == expected_len as u64)
    }

    /// Looks up a cached audio file for `(track_id, quality)`, verifying file integrity on disk
    /// and updating `last_accessed_at` on hit.
    pub fn lookup_audio(&self, track_id: &str, quality: AudioQuality) -> Option<CachedAudioFile> {
        if !self.audio_disk_enabled || self.audio_limit_bytes() == 0 {
            return None;
        }
        let now_ms = now_epoch_ms();
        let row: Option<(String, String, String, String, i64, i64)> = {
            let conn = self.conn.lock().unwrap();
            conn.prepare_cached(
                "SELECT actual_tier, ext, mime_type, file_name, byte_len, last_accessed_at
                 FROM audio_entries
                 WHERE track_id = ?1 AND requested_quality = ?2",
            )
            .and_then(|mut stmt| {
                stmt.query_row(params![track_id, quality.as_str()], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
                })
                .optional()
            })
            .ok()
            .flatten()
        };
        let (actual_tier, ext, mime_type, file_name, expected_len, last_accessed) = row?;
        let path = self.audio_dir.join(&file_name);
        let valid = expected_len > 0
            && fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == expected_len as u64);

        if !valid {
            let _ = fs::remove_file(&path);
            let conn = self.conn.lock().unwrap();
            let _ = conn.execute("DELETE FROM audio_entries WHERE track_id = ?1", params![track_id]);
            self.publish_stats(&conn);
            return None;
        }

        if now_ms.saturating_sub(last_accessed) >= TOUCH_INTERVAL_MS {
            let conn = self.conn.lock().unwrap();
            let _ = conn.execute(
                "UPDATE audio_entries SET last_accessed_at = ?1 WHERE track_id = ?2",
                params![now_ms, track_id],
            );
        }

        Some(CachedAudioFile {
            track_id: track_id.to_string(),
            requested_quality: quality,
            actual_tier,
            ext,
            mime_type,
            path,
            byte_len: expected_len as u64,
        })
    }

    /// Removes any cached audio entry for `track_id` (e.g. if decoding failed).
    pub fn invalidate_audio(&self, track_id: &str) {
        let conn = self.conn.lock().unwrap();
        let old_file: Option<String> = conn
            .query_row(
                "SELECT file_name FROM audio_entries WHERE track_id = ?1",
                params![track_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        let _ = conn.execute("DELETE FROM audio_entries WHERE track_id = ?1", params![track_id]);
        if let Some(name) = old_file {
            let _ = fs::remove_file(self.audio_dir.join(name));
        }
        self.publish_stats(&conn);
    }

    /// Atomically commits a verified `.part` download to the audio cache and evicts LRU entries if needed.
    #[cfg(test)]
    pub fn commit_audio(&self, part: PartGuard, req: CommitAudioRequest) -> Result<(), String> {
        self.commit_audio_if(part, req, &|| false)
    }

    /// Commits a completed part only while the download still owns it.
    pub fn commit_audio_if(
        &self,
        part: PartGuard,
        req: CommitAudioRequest,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        if !self.audio_disk_enabled {
            return Ok(());
        }
        if req.byte_len == 0 {
            return Ok(());
        }

        let conn = self.conn.lock().unwrap();
        let limit = self.audio_limit_bytes.load(Ordering::Acquire);
        if is_cancelled() || req.clear_gen != self.audio_clear_gen() || limit == 0 || req.byte_len > limit {
            return Ok(());
        }

        let actual_len = fs::metadata(&req.part_path)
            .map_err(|e| format!("stat part file: {e}"))?
            .len();
        if actual_len != req.byte_len {
            return Err(format!(
                "part size mismatch: expected {}, got {actual_len}",
                req.byte_len
            ));
        }

        let ext = sanitize_audio_ext(&req.ext);
        let target_name = format!("{}_{}.{}", req.track_id, req.requested_quality.as_str(), ext);
        let target_path = self.audio_dir.join(&target_name);

        let previous_name: Option<String> = conn
            .query_row(
                "SELECT file_name FROM audio_entries WHERE track_id = ?1",
                params![req.track_id],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);

        let part_path = part.disarm();
        if target_path.exists() {
            let _ = fs::remove_file(&target_path);
        }
        if let Err(err) = fs::rename(&part_path, &target_path) {
            let _ = fs::remove_file(&part_path);
            return Err(format!("rename audio cache file: {err}"));
        }

        let now_ms = now_epoch_ms();
        let db_res = conn.execute(
            "INSERT INTO audio_entries (
                track_id, requested_quality, actual_tier, ext, mime_type,
                file_name, byte_len, created_at, last_accessed_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(track_id) DO UPDATE SET
                requested_quality = excluded.requested_quality,
                actual_tier = excluded.actual_tier,
                ext = excluded.ext,
                mime_type = excluded.mime_type,
                file_name = excluded.file_name,
                byte_len = excluded.byte_len,
                created_at = excluded.created_at,
                last_accessed_at = excluded.last_accessed_at",
            params![
                req.track_id,
                req.requested_quality.as_str(),
                req.actual_tier,
                ext,
                req.mime_type,
                target_name,
                req.byte_len as i64,
                now_ms,
                now_ms
            ],
        );

        if let Err(err) = db_res {
            let _ = fs::remove_file(&target_path);
            return Err(format!("insert audio entry: {err}"));
        }

        if let Some(prev) = previous_name
            && prev != target_name
        {
            let _ = fs::remove_file(self.audio_dir.join(prev));
        }

        self.evict_audio_locked(&conn, limit, Some(&req.track_id));
        self.publish_stats(&conn);
        Ok(())
    }

    fn evict_audio_locked(&self, conn: &Connection, limit: u64, protect_track_id: Option<&str>) {
        let mut total: i64 = conn
            .query_row("SELECT COALESCE(SUM(byte_len), 0) FROM audio_entries", [], |r| r.get(0))
            .unwrap_or(0);
        if total as u64 <= limit {
            return;
        }
        let mut stmt = match conn.prepare(
            "SELECT track_id, file_name, byte_len FROM audio_entries ORDER BY last_accessed_at ASC",
        ) {
            Ok(s) => s,
            Err(_) => return,
        };
        let rows: Vec<(String, String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .collect();

        for (track_id, file_name, byte_len) in rows {
            if total as u64 <= limit {
                break;
            }
            if protect_track_id == Some(track_id.as_str()) {
                continue;
            }
            if conn
                .execute("DELETE FROM audio_entries WHERE track_id = ?1", params![track_id])
                .is_ok()
            {
                let _ = fs::remove_file(self.audio_dir.join(file_name));
                total = (total - byte_len).max(0);
            }
        }
    }

    /// Sets and persists the audio disk cache limit in bytes (`0..=8 GiB`), evicting LRU files as needed.
    pub fn set_audio_limit_bytes(&self, bytes: u64) -> Result<(), EngineError> {
        let clamped = bytes.min(MAX_AUDIO_CACHE_LIMIT_BYTES);
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![AUDIO_LIMIT_SETTING_KEY, clamped.to_string()],
        )
        .map_err(|err| EngineError::new(ErrorCode::Internal, format!("无法保存音频缓存上限：{err}")))?;
        self.audio_limit_bytes.store(clamped, Ordering::Release);
        if clamped == 0 {
            self.clear_audio_locked(&conn);
        } else {
            self.evict_audio_locked(&conn, clamped, None);
            self.publish_stats(&conn);
        }
        Ok(())
    }

    /// Clears all cached audio files and SQLite audio index entries.
    pub fn clear_audio(&self) {
        let conn = self.conn.lock().unwrap();
        self.clear_audio_locked(&conn);
    }

    fn clear_audio_locked(&self, conn: &Connection) {
        self.audio_clear_gen.fetch_add(1, Ordering::AcqRel);
        let _ = conn.execute("DELETE FROM audio_entries", []);
        if self.audio_disk_enabled {
            let active = self.active_parts.lock().unwrap();
            if let Ok(read_dir) = fs::read_dir(&self.audio_dir) {
                for entry in read_dir.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if active.contains(&name) {
                        continue;
                    }
                    let path = entry.path();
                    if path.is_file() {
                        let _ = fs::remove_file(path);
                    }
                }
            }
        }
        self.publish_stats(conn);
    }

    fn maintain_audio_cache(&self) {
        if !self.audio_disk_enabled {
            return;
        }
        let conn = self.conn.lock().unwrap();
        // An upgrade can lower the default without changing a saved preference.
        self.evict_audio_locked(&conn, self.audio_limit_bytes(), None);
        self.publish_stats(&conn);
        let known: HashSet<String> = {
            let mut stmt = match conn.prepare("SELECT file_name FROM audio_entries") {
                Ok(s) => s,
                Err(_) => return,
            };
            stmt.query_map([], |r| r.get::<_, String>(0))
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .collect()
        };

        // Prevent a download from registering a part while the directory is scanned.
        let active = self.active_parts.lock().unwrap();
        let Ok(read_dir) = fs::read_dir(&self.audio_dir) else {
            return;
        };
        for entry in read_dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if active.contains(&name) || known.contains(&name) {
                continue;
            }
            let path = entry.path();
            if path.is_file() {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn sanitize_audio_ext(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "flac" => "flac",
        "ogg" => "ogg",
        "m4a" => "m4a",
        "aac" => "aac",
        "wav" => "wav",
        _ => "mp3",
    }
}

type InflightEntry<V> = Arc<(Mutex<Option<Result<V, EngineError>>>, Condvar)>;
type InflightMap<K, V> = Mutex<HashMap<K, InflightEntry<V>>>;

/// Deduplicates concurrent operations sharing the same key.
pub struct Singleflight<K, V> {
    inflight: InflightMap<K, V>,
}

impl<K, V> Default for Singleflight<K, V> {
    fn default() -> Self {
        Self {
            inflight: Mutex::new(HashMap::new()),
        }
    }
}

impl<K: Eq + Hash + Clone, V: Clone> Singleflight<K, V> {
    /// Creates an empty singleflight coordinator.
    pub fn new() -> Self {
        Singleflight {
            inflight: Mutex::new(HashMap::new()),
        }
    }

    /// Joins an active call for `key`, or runs `work` once and broadcasts its result to all waiters.
    pub fn run(&self, key: K, work: impl FnOnce() -> Result<V, EngineError>) -> Result<V, EngineError> {
        let entry = {
            let mut map = self.inflight.lock().unwrap();
            if let Some(existing) = map.get(&key) {
                let existing = Arc::clone(existing);
                drop(map);
                let mut guard = existing.0.lock().unwrap();
                while guard.is_none() {
                    guard = existing.1.wait(guard).unwrap();
                }
                return guard
                    .as_ref()
                    .expect("singleflight entry resolved")
                    .clone();
            }
            let created = Arc::new((Mutex::new(None), Condvar::new()));
            map.insert(key.clone(), Arc::clone(&created));
            created
        };

        struct Guard<'a, K: Eq + Hash, V> {
            map: &'a InflightMap<K, V>,
            key: K,
            entry: InflightEntry<V>,
            completed: bool,
        }

        impl<K: Eq + Hash, V> Drop for Guard<'_, K, V> {
            fn drop(&mut self) {
                self.map.lock().unwrap().remove(&self.key);
                if !self.completed {
                    *self.entry.0.lock().unwrap() = Some(Err(EngineError::new(
                        ErrorCode::Internal,
                        "请求意外中断",
                    )));
                    self.entry.1.notify_all();
                }
            }
        }

        let mut guard = Guard {
            map: &self.inflight,
            key,
            entry: Arc::clone(&entry),
            completed: false,
        };

        let result = work();
        *entry.0.lock().unwrap() = Some(result.clone());
        entry.1.notify_all();
        guard.completed = true;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::model::{Home, LyricLine, Lyrics, Section};

    fn test_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("native crate lives under the repository root")
            .join("target/agents/tmp")
            .join(format!("nsh-music-cache-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn previous_lyrics_are_readable_and_revalidated_once() {
        let dir = tempfile::tempdir().unwrap();
        let read = |store: &CacheStore| {
            store.get_meta_at::<Lyrics>(GLOBAL_SCOPE, MetaKind::Lyrics, "song", 1100).unwrap()
        };
        {
            let store = CacheStore::open(dir.path());
            let old = serde_json::json!({"synced": true, "lines": [{"startMs": 50, "words": "旧歌词"}]});
            store.put_meta(None, GLOBAL_SCOPE, MetaKind::Lyrics, "song", &old, 1000);
            store.conn.lock().unwrap().execute("DELETE FROM settings WHERE key='lyrics.yrc'", []).unwrap();
        }
        {
            let store = CacheStore::open(dir.path());
            let cached = read(&store);
            assert!(!cached.fresh);
            assert_eq!(cached.value.lines[0].words, "旧歌词");
            assert!(cached.value.lines[0].syllables.is_empty());
            store.put_meta(None, GLOBAL_SCOPE, MetaKind::Lyrics, "song", &cached.value, 1000);
        }
        assert!(read(&CacheStore::open(dir.path())).fresh);
    }

    #[test]
    fn metadata_persists_isolates_accounts_and_preserves_lyrics_on_sign_out() {
        let dir = test_dir("isolation");
        {
            let store = CacheStore::open(&dir);
            store.set_scope(Some("user-a".into()));
            let home_a = Home {
                greeting: "Hi A".into(),
                sections: vec![Section::default()],
            };
            assert_eq!(
                store.put_meta(None, "user-a", MetaKind::Home, "", &home_a, 1_000_000),
                MetaWriteOutcome::Inserted
            );
            // Same bytes written again -> Unchanged
            assert_eq!(
                store.put_meta(None, "user-a", MetaKind::Home, "", &home_a, 1_001_000),
                MetaWriteOutcome::Unchanged
            );

            let lyrics = Lyrics {
                synced: true,
                lines: vec![LyricLine {
                    start_ms: 1000.0,
                    words: "Line".into(),
                    syllables: vec![],
                }],
                provider: "NetEase".into(),
            };
            assert_eq!(
                store.put_meta(None, "user-a", MetaKind::Lyrics, "netease:track:99", &lyrics, 1_000_000),
                MetaWriteOutcome::Inserted
            );

            // Different scope cannot see user-a's Home, but CAN see global lyrics.
            assert!(store.get_meta::<Home>("user-b", MetaKind::Home, "").is_none());
            assert_eq!(
                store
                    .get_meta::<Lyrics>("user-b", MetaKind::Lyrics, "netease:track:99")
                    .map(|r| r.value),
                Some(lyrics.clone())
            );

            // Clearing user-a clears Home, keeps global lyrics.
            store.clear_scope("user-a");
            assert!(store.get_meta::<Home>("user-a", MetaKind::Home, "").is_none());
            assert!(
                store
                    .get_meta::<Lyrics>("user-b", MetaKind::Lyrics, "netease:track:99")
                    .is_some()
            );
        }

        // Reopen DB from disk: lyrics persist across restarts.
        {
            let reopened = CacheStore::open(&dir);
            assert!(
                reopened
                    .get_meta::<Lyrics>("signed-out", MetaKind::Lyrics, "netease:track:99")
                    .is_some()
            );
            reopened.clear_metadata_and_lyrics();
            assert_eq!(reopened.stats().meta_count, 0.0);
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn graded_ttl_and_beijing_six_am_boundary() {
        // 2026-11-29T05:59:59+08:00 == 2026-11-28T21:59:59Z
        // Days from 1970-01-01 to 2026-11-28: compute via Unix timestamp
        // 2026-11-28 00:00:00 UTC = 1795651200? Let's verify using exact arithmetic:
        // Days since 1970-01-01 to 2026-01-01:
        // 56 years (1970..2026), leap years in 1970..2026: 1972..2024 => (2024-1972)/4 + 1 = 14 leap years
        // 56 * 365 + 14 = 20454 days.
        // 2026 (non-leap) days before Nov 28:
        // Jan 31 + Feb 28 + Mar 31 + Apr 30 + May 31 + Jun 30 + Jul 31 + Aug 31 + Sep 30 + Oct 31 + 27 = 331 days.
        // Total days to 2026-11-28 = 20785 days.
        let nov28_utc_ms = 20_785_i64 * 86_400_000;
        let cst_05_59 = nov28_utc_ms + 21 * 3_600_000 + 59 * 60_000 + 59_000;
        let cst_06_00 = cst_05_59 + 1_000;
        let cst_05_00 = cst_05_59 - 59 * 60_000 - 59_000;

        assert!(MetaKind::Playlist.is_fresh(DAILY_PLAYLIST_URI, cst_05_00, cst_05_59));
        assert!(!MetaKind::Playlist.is_fresh(DAILY_PLAYLIST_URI, cst_05_59, cst_06_00));
        assert!(MetaKind::Playlist.is_fresh(DAILY_PLAYLIST_URI, cst_06_00, cst_06_00 + 3_600_000));

        assert!(MetaKind::Home.is_fresh("", 1_000_000, 1_000_000 + 4 * 60_000));
        assert!(!MetaKind::Home.is_fresh("", 1_000_000, 1_000_000 + 5 * 60_000));
        assert!(MetaKind::Album.is_fresh("netease:album:1", 1_000_000, 1_000_000 + 23 * 3_600_000));
        assert!(!MetaKind::Album.is_fresh("netease:album:1", 1_000_000, 1_000_000 + 24 * 3_600_000));
        assert!(MetaKind::Lyrics.is_fresh("netease:track:1", 1_000_000, 1_000_000 + 29 * 86_400_000));
        assert!(!MetaKind::Lyrics.is_fresh("netease:track:1", 1_000_000, 1_000_000 + 30 * 86_400_000));
    }

    #[test]
    fn audio_cache_full_lifecycle() {
        let dir = test_dir("audio-full");
        let store = CacheStore::open(&dir);
        store.set_audio_limit_bytes(100).unwrap();

        // Commit track 1 (60 bytes)
        let part1 = store.begin_audio_part("1", AudioQuality::Exhigh, "dl").unwrap();
        let path1 = part1.path().to_path_buf();
        fs::write(&path1, vec![1u8; 60]).unwrap();
        store
            .commit_audio(
                part1,
                CommitAudioRequest {
                    track_id: "1".into(),
                    requested_quality: AudioQuality::Exhigh,
                    actual_tier: "exhigh".into(),
                    ext: "mp3".into(),
                    mime_type: "audio/mpeg".into(),
                    part_path: path1,
                    byte_len: 60,
                    clear_gen: store.audio_clear_gen(),
                },
            )
            .unwrap();
        assert!(store.has_audio("1", AudioQuality::Exhigh));
        assert!(!store.has_audio("1", AudioQuality::Lossless));

        // Sleep 2ms so timestamps differ and commit track 2 (60 bytes) -> evicts track 1
        std::thread::sleep(std::time::Duration::from_millis(2));
        let part2 = store.begin_audio_part("2", AudioQuality::Lossless, "dl").unwrap();
        let path2 = part2.path().to_path_buf();
        fs::write(&path2, vec![2u8; 60]).unwrap();
        store
            .commit_audio(
                part2,
                CommitAudioRequest {
                    track_id: "2".into(),
                    requested_quality: AudioQuality::Lossless,
                    actual_tier: "lossless".into(),
                    ext: "flac".into(),
                    mime_type: "audio/flac".into(),
                    part_path: path2,
                    byte_len: 60,
                    clear_gen: store.audio_clear_gen(),
                },
            )
            .unwrap();

        assert!(!store.has_audio("1", AudioQuality::Exhigh));
        assert!(store.has_audio("2", AudioQuality::Lossless));
        assert!(!dir.join("audio/1_exhigh.mp3").exists());
        assert!(dir.join("audio/2_lossless.flac").exists());
        assert_eq!(store.stats().audio_count, 1.0);
        assert_eq!(store.stats().audio_bytes, 60.0);

        // Switching track 2 quality replaces the old file
        let part2_std = store.begin_audio_part("2", AudioQuality::Standard, "dl").unwrap();
        let path2_std = part2_std.path().to_path_buf();
        fs::write(&path2_std, vec![3u8; 40]).unwrap();
        store
            .commit_audio(
                part2_std,
                CommitAudioRequest {
                    track_id: "2".into(),
                    requested_quality: AudioQuality::Standard,
                    actual_tier: "standard".into(),
                    ext: "mp3".into(),
                    mime_type: "audio/mpeg".into(),
                    part_path: path2_std,
                    byte_len: 40,
                    clear_gen: store.audio_clear_gen(),
                },
            )
            .unwrap();
        assert!(!dir.join("audio/2_lossless.flac").exists());
        assert!(dir.join("audio/2_standard.mp3").exists());
        assert_eq!(store.stats().audio_count, 1.0);
        assert_eq!(store.stats().audio_bytes, 40.0);

        // Clear gen invalidates an in-flight part
        let gen_before = store.audio_clear_gen();
        let part_stale = store.begin_audio_part("3", AudioQuality::Standard, "dl").unwrap();
        let path_stale = part_stale.path().to_path_buf();
        fs::write(&path_stale, vec![4u8; 30]).unwrap();
        store.clear_audio();
        assert_eq!(store.stats().audio_count, 0.0);
        store
            .commit_audio(
                part_stale,
                CommitAudioRequest {
                    track_id: "3".into(),
                    requested_quality: AudioQuality::Standard,
                    actual_tier: "standard".into(),
                    ext: "mp3".into(),
                    mime_type: "audio/mpeg".into(),
                    part_path: path_stale.clone(),
                    byte_len: 30,
                    clear_gen: gen_before,
                },
            )
            .unwrap();
        assert!(!store.has_audio("3", AudioQuality::Standard));
        assert!(!path_stale.exists());

        // Setting limit to 0 disables audio caching
        store.set_audio_limit_bytes(0).unwrap();
        assert!(store.begin_audio_part("4", AudioQuality::Standard, "dl").is_none());

        drop(store);
        // Corrupt DB auto-recovers on open
        fs::write(dir.join("cache.db"), b"not a sqlite database").unwrap();
        let recovered = CacheStore::open(&dir);
        assert_eq!(recovered.stats().audio_count, 0.0);
        assert_eq!(recovered.stats().meta_count, 0.0);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn startup_applies_the_default_limit_to_an_existing_audio_cache() {
        let dir = test_dir("default-audio-limit");
        let store = CacheStore::open(&dir);
        let track_size = DEFAULT_AUDIO_CACHE_LIMIT_BYTES;
        store.set_audio_limit_bytes(2 * track_size).unwrap();

        for id in ["11", "22"] {
            let quality = AudioQuality::default();
            let part = store.begin_audio_part(id, quality, "test").unwrap();
            let part_path = part.path().to_path_buf();
            fs::File::create(&part_path).unwrap().set_len(track_size).unwrap();
            store.commit_audio(
                part,
                CommitAudioRequest {
                    track_id: id.into(),
                    requested_quality: quality,
                    actual_tier: "standard".into(),
                    ext: "mp3".into(),
                    mime_type: "audio/mpeg".into(),
                    part_path,
                    byte_len: track_size,
                    clear_gen: store.audio_clear_gen(),
                },
            ).unwrap();
        }

        let reopened = CacheStore::open(&dir);
        reopened.maintain_audio_cache();
        assert_eq!(reopened.stats().audio_bytes, (2 * track_size) as f64);

        // Simulate an existing cache from an installation using the old default.
        {
            let conn = reopened.conn.lock().unwrap();
            conn.execute("DELETE FROM settings WHERE key = ?1", [AUDIO_LIMIT_SETTING_KEY]).unwrap();
            conn.execute("UPDATE audio_entries SET last_accessed_at = 0 WHERE track_id = '11'", []).unwrap();
        }
        let upgraded = CacheStore::open(&dir);
        upgraded.maintain_audio_cache();
        assert_eq!(upgraded.stats().audio_bytes, track_size as f64);
        assert!(!upgraded.has_audio("11", AudioQuality::default()));
        assert!(upgraded.has_audio("22", AudioQuality::default()));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn meta_gen_prevents_stale_writes_and_patch_preserves_age() {
        let dir = test_dir("meta-gen");
        let store = CacheStore::open(&dir);
        store.set_scope(Some("u1".into()));

        let gen1 = store.meta_gen();
        let h1 = Home {
            greeting: "First".into(),
            sections: vec![],
        };
        assert_eq!(
            store.put_meta(Some(gen1), "u1", MetaKind::Home, "", &h1, 10_000),
            MetaWriteOutcome::Inserted
        );

        // Clearing scope bumps meta_gen so in-flight writes captured before clear are discarded.
        store.clear_scope("u1");
        assert_eq!(
            store.put_meta(Some(gen1), "u1", MetaKind::Home, "", &h1, 12_000),
            MetaWriteOutcome::Discarded
        );

        let gen2 = store.meta_gen();
        assert_eq!(
            store.put_meta(Some(gen2), "u1", MetaKind::Home, "", &h1, 20_000),
            MetaWriteOutcome::Inserted
        );
        let h2 = Home {
            greeting: "Patched".into(),
            sections: vec![],
        };
        assert!(store.patch_meta_preserving_age("u1", MetaKind::Home, "", &h2, 50_000));
        let rec = store.get_meta_at::<Home>("u1", MetaKind::Home, "", 50_000).unwrap();
        assert_eq!(rec.value.greeting, "Patched");
        assert_eq!(rec.fetched_at, 20_000);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn singleflight_coalesces_concurrent_calls() {
        let sf = Arc::new(Singleflight::<String, i32>::new());
        let calls = Arc::new(AtomicU64::new(0));
        let mut handles = Vec::new();
        for _ in 0..6 {
            let sf = Arc::clone(&sf);
            let calls = Arc::clone(&calls);
            handles.push(std::thread::spawn(move || {
                sf.run("same-key".into(), || {
                    calls.fetch_add(1, Ordering::AcqRel);
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    Ok(42)
                })
            }));
        }
        for h in handles {
            assert_eq!(h.join().unwrap(), Ok(42));
        }
        assert_eq!(calls.load(Ordering::Acquire), 1);
    }
}
