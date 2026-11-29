// `DemoBackend`: a `Backend` with fictional music and pretend playback, for
// the platforms without the engine (the web, phones) and for tests. The
// position moves on from `at` as a real player's does; a track that ends
// goes on to the next one.

import { type Accessor, signal } from "nsh";
import * as fixtures from "./fixtures";
import {
  type AudioQuality,
  type Backend,
  backendError,
  type CacheEntryKind,
  type CacheStats,
  type CacheUpdate,
  type CachedValue,
  type Collection,
  DEFAULT_AUDIO_CACHE_LIMIT_BYTES,
  EMPTY_CACHE_STATS,
  EMPTY_PLAYER,
  type Health,
  type Home,
  type Library,
  type Lyrics,
  type Me,
  META_CACHE_LIMIT_BYTES,
  type PlayerState,
  type PlayMode,
  type SearchResults,
  type Track,
} from "./types";

/** How the demo starts. */
export interface DemoOptions {
  /** Signed in at the start (default true). */
  signedIn?: boolean;
  /** Milliseconds until the player is ready (default 30). */
  readyAfter?: number;
  /** Milliseconds each data call takes (default 0). */
  latency?: number;
}

/** The accounts sign-ins go through in turn, so a second sign-in is
 * another account. */
const ACCOUNTS: Me[] = [
  { id: "demo-ada", name: "Ada", image: "" },
  { id: "demo-sam", name: "Sam", image: "" },
];

interface DemoMetaEntry {
  scope: string;
  kind: CacheEntryKind;
  key: string;
  json: string;
  data: unknown;
  bytes: number;
  fresh: boolean;
  lastAccess: number;
}

interface DemoAudioEntry {
  trackId: string;
  quality: AudioQuality;
  bytes: number;
  lastAccess: number;
}

const SIGNED_OUT_SCOPE = "signed-out";
const GLOBAL_SCOPE = "";

export class DemoBackend implements Backend {
  readonly kind = "demo" as const;
  readonly player: Accessor<PlayerState>;
  readonly health: Accessor<Health>;
  readonly signedIn: Accessor<boolean | null>;
  readonly cacheStats: Accessor<CacheStats>;

  #player = signal<PlayerState>({ ...EMPTY_PLAYER });
  #health = signal<Health>({ status: "starting", error: null });
  #signedIn = signal<boolean | null>(null);
  #cacheStats = signal<CacheStats>({ ...EMPTY_CACHE_STATS });
  #auth = new Set<() => void>();
  #cacheUpdates = new Set<(update: CacheUpdate) => void>();
  #options: Required<DemoOptions>;
  #account = 0;
  #queue: Track[] = [];
  #index = 0;
  #shuffleHistory: number[] = [];
  #timers = new Set<ReturnType<typeof setTimeout>>();
  #ending: ReturnType<typeof setTimeout> | undefined;
  #metaCache = new Map<string, DemoMetaEntry>();
  #audioCache = new Map<string, DemoAudioEntry>();
  #audioLimitBytes = DEFAULT_AUDIO_CACHE_LIMIT_BYTES;
  #accessSeq = 0;

  constructor(options: DemoOptions = {}) {
    this.#options = { signedIn: true, readyAfter: 30, latency: 0, ...options };
    this.player = () => this.#player();
    this.health = () => this.#health();
    this.signedIn = () => this.#signedIn();
    this.cacheStats = () => this.#cacheStats();
    this.#later(this.#options.readyAfter, () => {
      this.#signedIn.set(this.#options.signedIn);
      this.#health.set({ status: "ready", error: null });
    });
  }

  onAuth(listener: () => void): () => void {
    this.#auth.add(listener);
    return () => this.#auth.delete(listener);
  }

  onCacheUpdate(listener: (update: CacheUpdate) => void): () => void {
    this.#cacheUpdates.add(listener);
    return () => this.#cacheUpdates.delete(listener);
  }

  dispose(): void {
    for (const t of this.#timers) clearTimeout(t);
    this.#timers.clear();
    if (this.#ending) clearTimeout(this.#ending);
    this.#auth.clear();
    this.#cacheUpdates.clear();
  }

  // ---- Synchronous cache peeks ----

  peekHome(): CachedValue<Home> | null {
    return this.#peekMeta<Home>("home", "");
  }

  peekCollection(uri: string): CachedValue<Collection> | null {
    const kind = collectionKindFor(uri);
    if (!kind) return null;
    const key = kind === "likedSongs" ? "" : uri;
    return this.#peekMeta<Collection>(kind, key);
  }

  peekLibrary(): CachedValue<Library> | null {
    return this.#peekMeta<Library>("library", "");
  }

  peekMe(): CachedValue<Me> | null {
    return this.#peekMeta<Me>("me", "");
  }

  peekLyrics(trackUri: string): CachedValue<Lyrics> | null {
    return this.#peekMeta<Lyrics>("lyrics", trackUri);
  }

  // ---- Data ----

  home(force = false): Promise<Home> {
    return this.#cachedData(
      "home",
      "",
      () => fixtures.homeFor(this.#signedIn() ? ACCOUNTS[this.#account].name : "there"),
      false,
      force,
    );
  }

  search(query: string): Promise<SearchResults> {
    return this.#data(() => fixtures.search(query), false);
  }

  playlist(uri: string, force = false): Promise<Collection> {
    return this.#collection("playlist", uri, false, force);
  }

  album(uri: string, force = false): Promise<Collection> {
    return this.#collection("album", uri, false, force);
  }

  artist(uri: string, force = false): Promise<Collection> {
    return this.#collection("artist", uri, false, force);
  }

  likedSongs(force = false): Promise<Collection> {
    return this.#collection("likedSongs", fixtures.LIKED_URI, true, force);
  }

  library(force = false): Promise<Library> {
    return this.#cachedData("library", "", () => fixtures.library(), true, force);
  }

  /** Fixtures have no images; the backdrops fall back to the theme. */
  async coverColors(_imageUrl: string): Promise<string[]> {
    return [];
  }

  lyrics(trackUri: string, force = false): Promise<Lyrics> {
    return this.#cachedData("lyrics", trackUri, () => fixtures.lyrics(trackUri), false, force);
  }

  me(force = false): Promise<Me> {
    return this.#cachedData("me", "", () => ({ ...ACCOUNTS[this.#account] }), true, force);
  }

  // ---- Cache management ----

  revalidate(kind: CacheEntryKind, key?: string | null): Promise<void> {
    return this.#data(() => {
      const targetKey = normalizeCacheKey(kind, key ?? "");
      const scope = this.#scopeFor(kind);
      if (scope === null) return;
      const freshData = this.#produceData(kind, targetKey);
      const changed = this.#putMeta(scope, kind, targetKey, freshData, true);
      if (changed) {
        const update = { kind, key: targetKey };
        for (const listener of this.#cacheUpdates) listener(update);
      }
    }, false);
  }

  async clearAudioCache(): Promise<void> {
    this.#audioCache.clear();
    this.#syncCacheStats();
  }

  async clearMetadataCache(): Promise<void> {
    this.#metaCache.clear();
    this.#syncCacheStats();
  }

  async setAudioCacheLimit(limitBytes: number): Promise<void> {
    this.#audioLimitBytes = Math.max(0, Math.round(limitBytes));
    if (this.#audioLimitBytes === 0) {
      this.#audioCache.clear();
    } else {
      this.#evictAudioToLimit();
    }
    this.#syncCacheStats();
  }

  #collection(kind: CacheEntryKind, uri: string, signedInOnly = false, force = false): Promise<Collection> {
    const key = kind === "likedSongs" ? "" : uri;
    return this.#cachedData(
      kind,
      key,
      () => {
        const target = kind === "likedSongs" ? fixtures.LIKED_URI : uri;
        const found = fixtures.collection(target);
        if (!found) throw backendError("E_NOT_FOUND", `no demo collection ${uri}`);
        return found;
      },
      signedInOnly,
      force,
    );
  }

  #cachedData<T>(
    kind: CacheEntryKind,
    key: string,
    make: () => T,
    signedInOnly: boolean,
    force: boolean,
  ): Promise<T> {
    if (!force && (!signedInOnly || this.#signedIn() === true)) {
      const hit = this.#peekMeta<T>(kind, key);
      if (hit) return Promise.resolve(hit.data);
    }
    return this.#data(() => {
      const value = make();
      const scope = this.#scopeFor(kind);
      if (scope !== null) this.#putMeta(scope, kind, key, value, true);
      return value;
    }, signedInOnly);
  }

  #scopeFor(kind: CacheEntryKind): string | null {
    if (kind === "lyrics") return GLOBAL_SCOPE;
    const signed = this.#signedIn();
    if (signed === null) return null;
    return signed ? ACCOUNTS[this.#account].id : SIGNED_OUT_SCOPE;
  }

  #peekMeta<T>(kind: CacheEntryKind, key: string): CachedValue<T> | null {
    const scope = this.#scopeFor(kind);
    if (scope === null) return null;
    const entry = this.#metaCache.get(`${scope}\0${kind}\0${key}`);
    if (!entry) return null;
    entry.lastAccess = ++this.#accessSeq;
    return { data: structuredCloneData(entry.data) as T, fresh: entry.fresh };
  }

  #putMeta(scope: string, kind: CacheEntryKind, key: string, data: unknown, fresh: boolean): boolean {
    const cloned = structuredCloneData(data);
    const json = JSON.stringify(cloned);
    const bytes = json.length;
    if (bytes > META_CACHE_LIMIT_BYTES) return false;
    const mapKey = `${scope}\0${kind}\0${key}`;
    const prev = this.#metaCache.get(mapKey);
    const changed = prev !== undefined && prev.json !== json;
    this.#metaCache.set(mapKey, {
      scope,
      kind,
      key,
      json,
      data: cloned,
      bytes,
      fresh,
      lastAccess: ++this.#accessSeq,
    });
    this.#evictMetaToLimit(mapKey);
    this.#syncCacheStats();
    return changed;
  }

  #evictMetaToLimit(protectKey?: string): void {
    let total = 0;
    for (const e of this.#metaCache.values()) total += e.bytes;
    if (total <= META_CACHE_LIMIT_BYTES) return;
    const sorted = [...this.#metaCache.entries()].sort((a, b) => a[1].lastAccess - b[1].lastAccess);
    for (const [k, entry] of sorted) {
      if (total <= META_CACHE_LIMIT_BYTES) break;
      if (k === protectKey) continue;
      this.#metaCache.delete(k);
      total -= entry.bytes;
    }
  }

  #recordAudioTrack(track: Track, quality: AudioQuality): void {
    if (this.#audioLimitBytes <= 0) return;
    const trackId = track.uri.replace(/^netease:track:/, "");
    const bytes = Math.max(256 * 1024, Math.round((track.durationMs || 180_000) * 32));
    if (bytes > this.#audioLimitBytes) return;
    this.#audioCache.set(trackId, {
      trackId,
      quality,
      bytes,
      lastAccess: ++this.#accessSeq,
    });
    this.#evictAudioToLimit(trackId);
    this.#syncCacheStats();
  }

  #evictAudioToLimit(protectTrackId?: string): void {
    let total = 0;
    for (const e of this.#audioCache.values()) total += e.bytes;
    if (total <= this.#audioLimitBytes) return;
    const sorted = [...this.#audioCache.entries()].sort((a, b) => a[1].lastAccess - b[1].lastAccess);
    for (const [id, entry] of sorted) {
      if (total <= this.#audioLimitBytes) break;
      if (id === protectTrackId) continue;
      this.#audioCache.delete(id);
      total -= entry.bytes;
    }
  }

  #syncCacheStats(): void {
    let audioBytes = 0;
    for (const a of this.#audioCache.values()) audioBytes += a.bytes;
    let metaBytes = 0;
    for (const m of this.#metaCache.values()) metaBytes += m.bytes;
    this.#cacheStats.set({
      audioBytes,
      audioCount: this.#audioCache.size,
      audioLimitBytes: this.#audioLimitBytes,
      metaBytes,
      metaCount: this.#metaCache.size,
      metaLimitBytes: META_CACHE_LIMIT_BYTES,
    });
  }

  #produceData(kind: CacheEntryKind, key: string): unknown {
    switch (kind) {
      case "home":
        return fixtures.homeFor(this.#signedIn() ? ACCOUNTS[this.#account].name : "there");
      case "library":
        return fixtures.library();
      case "me":
        return { ...ACCOUNTS[this.#account] };
      case "lyrics":
        return fixtures.lyrics(key);
      case "likedSongs": {
        const col = fixtures.collection(fixtures.LIKED_URI);
        if (!col) throw backendError("E_NOT_FOUND", "no demo liked songs");
        return col;
      }
      case "playlist":
      case "album":
      case "artist": {
        const col = fixtures.collection(key);
        if (!col) throw backendError("E_NOT_FOUND", `no demo collection ${key}`);
        return col;
      }
    }
  }

  /** Marks an account-scoped entry stale (test helper / internal mutation hook). */
  markEntryStaleForTest(kind: CacheEntryKind, key = ""): void {
    const scope = this.#scopeFor(kind);
    if (scope === null) return;
    const entry = this.#metaCache.get(`${scope}\0${kind}\0${normalizeCacheKey(kind, key)}`);
    if (entry) entry.fresh = false;
  }

  #data<T>(make: () => T, signedInOnly: boolean): Promise<T> {
    return new Promise((resolve, reject) => {
      this.#later(this.#options.latency, () => {
        if (signedInOnly && this.#signedIn() !== true) {
          reject(backendError("E_SIGNED_OUT", "no account is signed in"));
          return;
        }
        try {
          resolve(make());
        } catch (error) {
          reject(error);
        }
      });
    });
  }

  // ---- Controls ----

  async toggle(): Promise<void> {
    return this.#player().playing ? this.pause() : this.play();
  }

  async play(): Promise<void> {
    this.#ready();
    if (!this.#player().title) throw backendError("E_NOTHING_LOADED", "nothing to play");
    this.#update({ playing: true });
  }

  async pause(): Promise<void> {
    this.#ready();
    this.#update({ playing: false });
  }

  async next(): Promise<void> {
    this.#ready();
    this.#advance(1);
  }

  async previous(): Promise<void> {
    this.#ready();
    if (this.#position() > 3000) this.#update({ positionMs: 0 });
    else this.#advance(-1);
  }

  async seek(ms: number): Promise<void> {
    this.#ready();
    this.#update({ positionMs: Math.max(0, Math.min(ms, this.#player().durationMs)) });
  }

  async setVolume(volume: number): Promise<void> {
    this.#ready();
    this.#update({ volume: Math.max(0, Math.min(1, volume)) });
  }

  async setPlayMode(mode: PlayMode): Promise<void> {
    this.#ready();
    if (mode !== "shuffle") this.#shuffleHistory = [];
    this.#update({ playMode: mode });
  }

  async setQuality(quality: AudioQuality): Promise<void> {
    this.#ready();
    this.#update({ quality });
  }

  async setLiked(on: boolean): Promise<void> {
    this.#ready();
    if (!this.#player().trackUri) throw backendError("E_NOTHING_LOADED", "nothing to like");
    this.#update({ liked: on });
  }

  async setMuted(on: boolean): Promise<void> {
    this.#ready();
    this.#update({ muted: on });
  }

  async playContext(uri: string, trackUri: string | null): Promise<void> {
    this.#ready();
    const found = fixtures.collection(uri);
    if (!found || found.tracks.length === 0) throw backendError("E_NOT_FOUND", `no demo collection ${uri}`);
    this.#queue = found.tracks;
    this.#shuffleHistory = [];
    const at = trackUri ? found.tracks.findIndex((t) => t.uri === trackUri) : -1;
    this.#index = Math.max(0, at);
    this.#load(uri, {});
  }

  async playTrack(uri: string): Promise<void> {
    this.#ready();
    const track = findTrack(uri);
    if (!track) throw backendError("E_NOT_FOUND", `no demo track ${uri}`);
    this.#queue = [track];
    this.#shuffleHistory = [];
    this.#index = 0;
    this.#load("", {});
  }

  // ---- The account ----

  async signIn(): Promise<void> {
    if (this.#signedIn() === true) return;
    this.#health.set({ status: "signingIn", error: null });
    this.#later(400, () => {
      if (this.#health().status !== "signingIn") return;
      this.#signedIn.set(true);
      this.#health.set({ status: "ready", error: null });
      for (const listener of this.#auth) listener();
    });
  }

  async cancelSignIn(): Promise<void> {
    if (this.#health().status === "signingIn") this.#health.set({ status: "ready", error: null });
  }

  async signOut(): Promise<void> {
    if (this.#ending) clearTimeout(this.#ending);
    const outgoingScope = this.#signedIn() === true ? ACCOUNTS[this.#account].id : null;
    if (outgoingScope) {
      for (const [mapKey, entry] of this.#metaCache.entries()) {
        if (entry.scope === outgoingScope) this.#metaCache.delete(mapKey);
      }
    }
    this.#account = (this.#account + 1) % ACCOUNTS.length;
    this.#queue = [];
    this.#shuffleHistory = [];
    this.#signedIn.set(false);
    this.#player.set({ ...EMPTY_PLAYER, at: Date.now() });
    this.#syncCacheStats();
  }

  async retry(): Promise<void> {
    this.#health.set({ status: "ready", error: null });
  }

  #ready(): void {
    if (this.#health().status !== "ready") throw backendError("E_NOT_READY", "the player is starting");
    if (this.#signedIn() !== true) throw backendError("E_SIGNED_OUT", "no account is signed in");
  }

  /** The position now. */
  #position(): number {
    const p = this.#player();
    return p.playing ? Math.min(p.durationMs, p.positionMs + (Date.now() - p.at)) : p.positionMs;
  }

  /** Sets fields, sampling the position anew, and schedules the track's end. */
  #update(change: Partial<PlayerState>): void {
    const now = Date.now();
    const position = change.positionMs ?? this.#position();
    this.#player.set({ ...this.#player(), positionMs: position, ...change, at: now });
    this.#schedule();
  }

  #schedule(): void {
    if (this.#ending) clearTimeout(this.#ending);
    this.#ending = undefined;
    const p = this.#player();
    if (!p.playing || p.durationMs <= 0) return;
    const left = Math.max(0, p.durationMs - this.#position());
    this.#ending = setTimeout(() => this.#ended(), left);
  }

  #ended(): void {
    const p = this.#player();
    if (p.playMode === "repeatOne") this.#update({ positionMs: 0 });
    else this.#advance(1);
  }

  #advance(step: number): void {
    const len = this.#queue.length;
    if (len === 0) return;
    const mode = this.#player().playMode;
    if (mode === "shuffle" && len > 1) {
      if (step > 0) {
        if (this.#shuffleHistory.length >= 64) this.#shuffleHistory.shift();
        this.#shuffleHistory.push(this.#index);
        this.#index = (this.#index + 1 + Math.floor(Math.random() * (len - 1))) % len;
      } else {
        const prev = this.#shuffleHistory.pop();
        this.#index = prev !== undefined && prev < len && prev !== this.#index ? prev : (this.#index + step + len) % len;
      }
    } else {
      this.#index = (this.#index + step + len) % len;
    }
    this.#load(this.#player().contextUri, {});
  }

  #load(contextUri: string, change: Partial<PlayerState>): void {
    const track = this.#queue[this.#index];
    const nextQuality = change.quality ?? this.#player().quality;
    this.#recordAudioTrack(track, nextQuality);
    this.#update({
      title: track.name,
      artist: track.artists,
      album: track.album,
      artwork: track.image,
      trackUri: track.uri,
      contextUri,
      playing: true,
      positionMs: 0,
      durationMs: track.durationMs,
      liked: fixtures.collection(fixtures.LIKED_URI)?.tracks.some((t) => t.uri === track.uri) ?? false,
      canNext: this.#queue.length > 1,
      canPrevious: true,
      ...change,
    });
  }

  #later(ms: number, run: () => void): void {
    const timer = setTimeout(() => {
      this.#timers.delete(timer);
      run();
    }, ms);
    this.#timers.add(timer);
  }
}

function findTrack(uri: string): Track | undefined {
  for (const uriOf of [fixtures.LIKED_URI, "netease:album:paperlanterns", "netease:album:neonorchard", "netease:album:saltlines"]) {
    const found = fixtures.collection(uriOf)?.tracks.find((t) => t.uri === uri);
    if (found) return found;
  }
  return undefined;
}

function collectionKindFor(uri: string): CacheEntryKind | null {
  if (uri === fixtures.LIKED_URI) return "likedSongs";
  if (uri.startsWith("netease:playlist:")) return "playlist";
  if (uri.startsWith("netease:album:")) return "album";
  if (uri.startsWith("netease:artist:")) return "artist";
  return null;
}

function normalizeCacheKey(kind: CacheEntryKind, key: string): string {
  if (kind === "home" || kind === "library" || kind === "me" || kind === "likedSongs") return "";
  return key;
}

function structuredCloneData<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}
