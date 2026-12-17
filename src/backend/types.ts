// The one contract between the UI and whatever plays the music: the native
// engine (`EngineBackend`, desktops and the terminal) or the demo
// (`DemoBackend`, the web, phones and tests). Pages never see either; they go
// through the stores in `src/state`, which hold one `Backend`.

import type { Accessor } from "nsh";

// ---- The player and the session ----------------------------------------

/** How playback advances through the queue. */
export type PlayMode = "repeatAll" | "repeatOne" | "shuffle";

/** Preferred audio streaming quality. */
export type AudioQuality = "standard" | "exhigh" | "lossless" | "hires";

/** Where the session is. */
export type HealthStatus = "starting" | "ready" | "signingIn" | "failed";

/** A failure the backend reports: a stable `code` to branch on, a `message`
 * for logs (never shown to the user as it is). */
export interface BackendError {
  code: string;
  message: string;
}

/** The session's state. */
export interface Health {
  status: HealthStatus;
  /** Why it failed, while `status` is `"failed"`. */
  error: BackendError | null;
  /** The QR code data URL (when signing in). */
  qrImage?: string;
  /** The QR code drawn with terminal half-block characters. */
  qrText?: string;
  /** Status prompt or instruction for user during sign-in. */
  prompt?: string;
}

/** The player's state: one object per change. */
export interface PlayerState {
  /** The track's title; empty when nothing is loaded. */
  title: string;
  artist: string;
  album: string;
  /** The track's artwork URL. */
  artwork: string;
  /** `netease:track:…`. */
  trackUri: string;
  /** What plays: `netease:playlist:…`, `netease:album:…`,
   * `netease:collection:tracks`; empty when unknown. */
  contextUri: string;
  playing: boolean;
  /** Whether playback is loading or buffering audio before samples advance. */
  buffering?: boolean;
  /** The position when the state was sampled. */
  positionMs: number;
  durationMs: number;
  /** When the state was sampled (epoch ms): the UI moves the position on
   * from here while playing. */
  at: number;
  playMode: PlayMode;
  quality: AudioQuality;
  /** 0 to 1. */
  volume: number;
  muted: boolean;
  liked: boolean;
  canNext: boolean;
  canPrevious: boolean;
}

/** The state before the backend reports any. */
export const EMPTY_PLAYER: PlayerState = {
  title: "",
  artist: "",
  album: "",
  artwork: "",
  trackUri: "",
  contextUri: "",
  playing: false,
  buffering: false,
  positionMs: 0,
  durationMs: 0,
  at: 0,
  playMode: "repeatAll",
  quality: "exhigh",
  volume: 1,
  muted: false,
  liked: false,
  canNext: false,
  canPrevious: false,
};

// ---- Data ----------------------------------------------------------------

/** What an item is. */
export type ItemKind = "playlist" | "album" | "artist" | "show" | "collection" | "track";

/** A playlist, album, artist, show, Liked Songs or a track shown as a card. */
export interface Item {
  uri: string;
  kind: ItemKind | string;
  name: string;
  subtitle: string;
  image: string;
}

/** A track in a list. */
export interface Track {
  uri: string;
  uid: string;
  name: string;
  artists: string;
  album: string;
  albumUri: string;
  image: string;
  durationMs: number;
  explicit: boolean;
  playable: boolean;
  /** When the track was added to the playlist (ISO-8601), or empty when not
   * a playlist entry or unknown. */
  addedAt?: string;
  /** The album's release date (ISO-8601), or empty when unknown. */
  releaseDate?: string;
}

/** The header of a collection's page. */
export interface CollectionHeader {
  uri: string;
  kind: ItemKind | string;
  name: string;
  subtitle: string;
  image: string;
  description: string;
}

/** A playlist, album, artist or Liked Songs: header, tracks and (an
 * artist's) releases. */
export interface Collection {
  header: CollectionHeader;
  tracks: Track[];
  releases: Item[];
  total: number;
}

/** A titled row of cards. */
export interface Section {
  title: string;
  items: Item[];
}

export interface Home {
  greeting: string;
  sections: Section[];
}

export interface SearchResults {
  tracks: Track[];
  artists: Item[];
  albums: Item[];
  playlists: Item[];
}

export interface Library {
  items: Item[];
}

/** The signed-in user. */
export interface Me {
  /** The account's stable id (keys its cache). */
  id: string;
  name: string;
  image: string;
}

/** One line of lyrics. */
export interface LyricLine {
  /** When it starts, ms into the track (0 when the lyrics are not timed). */
  startMs: number;
  /** Its words ("♪" for an instrumental break). */
  words: string;
  /** Absolute starts from YRC. Missing for plain text and standard LRC. */
  syllables?: { startMs: number; durationMs: number; text: string }[];
}

/** A track's lyrics: no lines when there are none. */
export interface Lyrics {
  /** Whether each line has its time (else they are plain words). */
  synced: boolean;
  lines: LyricLine[];
  /** Who provides them, shown under them; may be empty. */
  provider: string;
}

/** The line of `lyrics` sung at `ms`: the last that started by then, or -1
 * before the first (and always for plain words). */
export function lineAt(lyrics: Lyrics, ms: number): number {
  if (!lyrics.synced) return -1;
  let lo = 0;
  let hi = lyrics.lines.length - 1;
  let found = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (lyrics.lines[mid].startMs <= ms) {
      found = mid;
      lo = mid + 1;
    } else hi = mid - 1;
  }
  return found;
}

// ---- Cache ---------------------------------------------------------------

export const GIB = 1024 * 1024 * 1024;
export const DEFAULT_AUDIO_CACHE_LIMIT_BYTES = 0.5 * GIB;
export const META_CACHE_LIMIT_BYTES = 64 * 1024 * 1024;

export type CacheEntryKind =
  | "home"
  | "library"
  | "me"
  | "playlist"
  | "album"
  | "artist"
  | "likedSongs"
  | "lyrics";

export interface CacheStats {
  audioBytes: number;
  audioCount: number;
  audioLimitBytes: number;
  metaBytes: number;
  metaCount: number;
  metaLimitBytes: number;
}

export const EMPTY_CACHE_STATS: CacheStats = {
  audioBytes: 0,
  audioCount: 0,
  audioLimitBytes: DEFAULT_AUDIO_CACHE_LIMIT_BYTES,
  metaBytes: 0,
  metaCount: 0,
  metaLimitBytes: META_CACHE_LIMIT_BYTES,
};

export interface CacheUpdate {
  kind: CacheEntryKind;
  key: string;
}

export interface CachedValue<T> {
  data: T;
  fresh: boolean;
}

// ---- The contract --------------------------------------------------------

/** What plays the music. Every method that does something returns a
 * promise that rejects with an `Error` whose message is `"E_CODE: text"`
 * (`errorOf` parses it). */
export interface Backend {
  /** Which implementation this is. */
  readonly kind: "engine" | "demo";

  // State, reactive.
  readonly player: Accessor<PlayerState>;
  readonly health: Accessor<Health>;
  /** Whether an account is signed in; null while unknown. */
  readonly signedIn: Accessor<boolean | null>;
  /** Usage and configured limits of the disk/SQLite cache. */
  readonly cacheStats: Accessor<CacheStats>;
  /** Calls `listener` when the session gets a new token (data that failed
   * may load now). Returns a function that stops listening. */
  onAuth(listener: () => void): () => void;
  /** Calls `listener` when a background revalidation saves updated data. */
  onCacheUpdate(listener: (update: CacheUpdate) => void): () => void;

  // Synchronous cache peeks.
  peekHome(): CachedValue<Home> | null;
  peekCollection(uri: string): CachedValue<Collection> | null;
  peekLibrary(): CachedValue<Library> | null;
  peekMe(): CachedValue<Me> | null;
  peekLyrics(trackUri: string): CachedValue<Lyrics> | null;

  // Data.
  home(force?: boolean): Promise<Home>;
  search(query: string): Promise<SearchResults>;
  playlist(uri: string, force?: boolean): Promise<Collection>;
  album(uri: string, force?: boolean): Promise<Collection>;
  artist(uri: string, force?: boolean): Promise<Collection>;
  likedSongs(force?: boolean): Promise<Collection>;
  library(force?: boolean): Promise<Library>;
  me(force?: boolean): Promise<Me>;
  /** A cover image's colours (`#rrggbb`), most telling first; empty when
   * unknown. */
  coverColors(imageUrl: string): Promise<string[]>;
  /** A track's lyrics by URI (no lines when it has none). */
  lyrics(trackUri: string, force?: boolean): Promise<Lyrics>;

  // Cache management.
  revalidate(kind: CacheEntryKind, key?: string | null): Promise<void>;
  clearAudioCache(): Promise<void>;
  clearMetadataCache(): Promise<void>;
  setAudioCacheLimit(limitBytes: number): Promise<void>;

  // Controls: each sets a target state.
  toggle(): Promise<void>;
  play(): Promise<void>;
  pause(): Promise<void>;
  next(): Promise<void>;
  previous(): Promise<void>;
  seek(ms: number): Promise<void>;
  setVolume(volume: number): Promise<void>;
  setPlayMode(mode: PlayMode): Promise<void>;
  setQuality(quality: AudioQuality): Promise<void>;
  setLiked(on: boolean): Promise<void>;
  setMuted(on: boolean): Promise<void>;
  /** Plays a collection, from `trackUri` when given. */
  playContext(uri: string, trackUri: string | null): Promise<void>;
  /** Plays one track. */
  playTrack(uri: string): Promise<void>;

  // The account and the session.
  signIn(): Promise<void>;
  cancelSignIn(): Promise<void>;
  signOut(): Promise<void>;
  /** Starts the session again after it failed. */
  retry(): Promise<void>;

  /** Stops listening to the engine (a hot update replaces this object). */
  dispose(): void;
}

/** The `{ code, message }` of a rejection (`"E_CODE: text"`); `E_UNKNOWN`
 * for anything else. */
export function errorOf(error: unknown): BackendError {
  const text = error instanceof Error ? error.message : String(error);
  const match = /^(E_[A-Z0-9_]+):\s*([\s\S]*)$/.exec(text);
  if (match) return { code: match[1], message: match[2] };
  return { code: "E_UNKNOWN", message: text };
}

/** An `Error` in the backend's form, for implementations to reject with. */
export function backendError(code: string, message: string): Error {
  return new Error(`${code}: ${message}`);
}

// ---- Helpers on the models -----------------------------------------------

/** What a `netease:<kind>:<id>` URI names. */
export function kindOf(uri: string): string {
  return uri.split(":")[1] ?? "";
}

/** Whether an item has a page (a track has none: it plays). */
export function opens(item: Item): boolean {
  return item.kind === "playlist" || item.kind === "album" || item.kind === "artist" || item.kind === "collection";
}

/** Where `p` is at the time `t`: moved on from when it was sampled while it
 * plays, never past its end. */
export function positionAt(p: PlayerState, t: number): number {
  const elapsed = p.playing && !p.buffering ? Math.max(0, t - p.at) : 0;
  const position = p.positionMs + elapsed;
  return p.durationMs > 0 ? Math.min(position, p.durationMs) : position;
}

/** `m:ss` (or `h:mm:ss`) of a duration in milliseconds. */
export function clock(ms: number): string {
  const seconds = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds / 60) % 60);
  const s = seconds % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
}
