// `EngineBackend`: the `Backend` over the native engine (`nsh-music/native`'s
// `MusicEngine` class). This is the only file that calls the engine, so a change
// to the engine's API changes only this file.
//
// `new MusicEngine()` is a cheap handle onto the one engine of the process (Rust
// starts it the first time), so a hot update of the TSX reuses the
// native session. Each `EngineBackend` owns one handle; the previous one is
// disposed when a hot update makes a new one.

import { type Accessor, signal } from "nsh";
import { MusicEngine, type Health as NativeHealth, type Player as NativePlayer } from "nsh-music/native";
import {
  type AudioQuality,
  type Backend,
  backendError,
  type CacheEntryKind,
  type CacheStats,
  type CacheUpdate,
  type CachedValue,
  type Collection,
  EMPTY_CACHE_STATS,
  EMPTY_PLAYER,
  errorOf,
  type Health,
  type Home,
  type Library,
  type Lyrics,
  type Me,
  type PlayerState,
  type PlayMode,
  type SearchResults,
} from "./types";

const SLOT_KEY = "__nshMusicEngine";

/** The engine backend. The one a previous version of the TSX made (a hot
 * update) stops listening first. */
export function engineBackend(): EngineBackend {
  const g = globalThis as unknown as Record<string, EngineBackend | undefined>;
  g[SLOT_KEY]?.dispose();
  const backend = new EngineBackend(new MusicEngine());
  g[SLOT_KEY] = backend;
  return backend;
}

function health(native: NativeHealth | null | undefined): Health {
  return {
    status: native?.status ?? "starting",
    error: native?.error ? { code: native.error.code, message: native.error.message } : null,
    qrImage: native?.qrImage ?? "",
    qrText: native?.qrText ?? "",
    prompt: native?.prompt ?? "",
  };
}

/** The `netease:` URI of what plays, from the native context path
 * (`/playlist/<id>`, `/collection/tracks`). */
function contextUriOf(href: string): string {
  if (/\/collection\/tracks/.test(href)) return "netease:collection:tracks";
  const match = /\/(playlist|album|artist)\/([A-Za-z0-9]+)/.exec(href);
  return match ? `netease:${match[1]}:${match[2]}` : "";
}

function player(native: NativePlayer | null | undefined): PlayerState {
  if (!native) return { ...EMPTY_PLAYER, at: Date.now() };
  return {
    title: native.title,
    artist: native.artist,
    album: native.album,
    artwork: native.artwork,
    trackUri: native.trackUri,
    contextUri: contextUriOf(native.contextHref),
    playing: native.playing,
    buffering: native.buffering,
    positionMs: native.positionMs,
    durationMs: native.durationMs,
    at: native.at || Date.now(),
    playMode: native.playMode,
    quality: native.quality,
    volume: native.volume,
    muted: native.muted,
    liked: native.liked,
    canNext: native.canNext,
    canPrevious: native.canPrevious,
  };
}

/** Runs an engine call; any rejection leaves in the `"E_CODE: text"` form. */
async function call<T>(run: () => Promise<T>): Promise<T> {
  try {
    return await run();
  } catch (error) {
    const { code, message } = errorOf(error);
    throw backendError(code, message);
  }
}

function normalizeLyrics(l: Lyrics): Lyrics {
  return {
    synced: l.synced,
    provider: l.provider,
    lines: l.lines.map((line) => ({ startMs: line.startMs, words: line.words, syllables: line.syllables })),
  };
}

export class EngineBackend implements Backend {
  readonly kind = "engine" as const;
  readonly player: Accessor<PlayerState>;
  readonly health: Accessor<Health>;
  readonly signedIn: Accessor<boolean | null>;
  readonly cacheStats: Accessor<CacheStats>;

  #engine: MusicEngine;
  #stops: (() => void)[] = [];
  #player = signal<PlayerState>(EMPTY_PLAYER);
  #health = signal<Health>({ status: "starting", error: null });
  #signedIn = signal<boolean | null>(null);
  #cacheStats = signal<CacheStats>(EMPTY_CACHE_STATS);
  #disposed = false;

  constructor(engine: MusicEngine) {
    this.#engine = engine;
    this.#player.set(player(engine.player));
    this.#health.set(health(engine.health));
    this.#signedIn.set(engine.signedIn ?? null);
    this.#cacheStats.set(engine.cacheStats);
    this.player = () => this.#player();
    this.health = () => this.#health();
    this.signedIn = () => this.#signedIn();
    this.cacheStats = () => this.#cacheStats();
    // Each listener gets the current value on the next turn, then changes.
    this.#stops.push(
      engine.onPlayer((p) => this.#player.set(player(p))),
      engine.onHealth((h) => this.#health.set(health(h))),
      engine.onSignedIn((v) => this.#signedIn.set(v)),
      engine.onCacheStats((s) => this.#cacheStats.set(s)),
    );
  }

  onAuth(listener: () => void): () => void {
    const stop = this.#engine.onAuth(listener);
    this.#stops.push(stop);
    return stop;
  }

  onCacheUpdate(listener: (update: CacheUpdate) => void): () => void {
    const stop = this.#engine.onCacheUpdate(listener);
    this.#stops.push(stop);
    return stop;
  }

  dispose(): void {
    if (this.#disposed) return;
    this.#disposed = true;
    for (const stop of this.#stops.splice(0)) stop();
    this.#engine.dispose();
  }

  // ---- Synchronous cache peeks ----

  peekHome(): CachedValue<Home> | null {
    return this.#engine.peekHome();
  }

  peekCollection(uri: string): CachedValue<Collection> | null {
    return this.#engine.peekCollection(uri);
  }

  peekLibrary(): CachedValue<Library> | null {
    return this.#engine.peekLibrary();
  }

  peekMe(): CachedValue<Me> | null {
    const hit = this.#engine.peekMe();
    if (!hit) return null;
    return { data: { id: hit.data.id, name: hit.data.name, image: hit.data.image }, fresh: hit.fresh };
  }

  peekLyrics(trackUri: string): CachedValue<Lyrics> | null {
    const hit = this.#engine.peekLyrics(trackUri);
    if (!hit) return null;
    return { data: normalizeLyrics(hit.data), fresh: hit.fresh };
  }

  // ---- Data ----

  home(force?: boolean): Promise<Home> {
    return call(() => this.#engine.home(force ?? false));
  }

  search(query: string): Promise<SearchResults> {
    return call(() => this.#engine.search(query));
  }

  playlist(uri: string, force?: boolean): Promise<Collection> {
    return call(() => this.#engine.playlist(uri, force ?? false));
  }

  album(uri: string, force?: boolean): Promise<Collection> {
    return call(() => this.#engine.album(uri, force ?? false));
  }

  artist(uri: string, force?: boolean): Promise<Collection> {
    return call(() => this.#engine.artist(uri, force ?? false));
  }

  likedSongs(force?: boolean): Promise<Collection> {
    return call(() => this.#engine.likedSongs(force ?? false));
  }

  library(force?: boolean): Promise<Library> {
    return call(() => this.#engine.library(force ?? false));
  }

  async coverColors(imageUrl: string): Promise<string[]> {
    if (!imageUrl) return [];
    const color = await call(() => this.#engine.colors(imageUrl));
    return color.palette.length ? color.palette : color.hex ? [color.hex] : [];
  }

  async lyrics(trackUri: string, force?: boolean): Promise<Lyrics> {
    const l = await call(() => this.#engine.lyrics(trackUri, force ?? false));
    return normalizeLyrics(l);
  }

  async me(force?: boolean): Promise<Me> {
    const me = await call(() => this.#engine.me(force ?? false));
    return { id: me.id, name: me.name, image: me.image };
  }

  // ---- Cache management ----

  revalidate(kind: CacheEntryKind, key?: string | null): Promise<void> {
    return call(() => this.#engine.revalidate(kind, key ?? null));
  }

  clearAudioCache(): Promise<void> {
    return call(() => this.#engine.clearAudioCache());
  }

  clearMetadataCache(): Promise<void> {
    return call(() => this.#engine.clearMetadataCache());
  }

  setAudioCacheLimit(limitBytes: number): Promise<void> {
    return call(() => this.#engine.setAudioCacheLimit(limitBytes));
  }

  // ---- Controls ----

  toggle(): Promise<void> {
    return call(() => this.#engine.toggle());
  }

  play(): Promise<void> {
    return call(() => this.#engine.play());
  }

  pause(): Promise<void> {
    return call(() => this.#engine.pause());
  }

  next(): Promise<void> {
    return call(() => this.#engine.next());
  }

  previous(): Promise<void> {
    return call(() => this.#engine.previous());
  }

  seek(ms: number): Promise<void> {
    return call(() => this.#engine.seek(ms));
  }

  setVolume(volume: number): Promise<void> {
    return call(() => this.#engine.setVolume(volume));
  }

  setPlayMode(mode: PlayMode): Promise<void> {
    return call(() => this.#engine.setPlayMode(mode));
  }

  setQuality(quality: AudioQuality): Promise<void> {
    return call(() => this.#engine.setQuality(quality));
  }

  setLiked(on: boolean): Promise<void> {
    return call(() => this.#engine.setLiked(on));
  }

  setMuted(on: boolean): Promise<void> {
    return call(() => this.#engine.setMuted(on));
  }

  playContext(uri: string, trackUri: string | null): Promise<void> {
    return call(() => this.#engine.playContext(uri, trackUri));
  }

  playTrack(uri: string): Promise<void> {
    return call(() => this.#engine.playTrack(uri));
  }

  // ---- The account and the session ----

  async signIn(): Promise<void> {
    this.#engine.signIn();
  }

  async cancelSignIn(): Promise<void> {
    this.#engine.cancelSignIn();
  }

  async signOut(): Promise<void> {
    this.#engine.signOut();
  }

  async retry(): Promise<void> {
    this.#engine.retry();
  }
}
