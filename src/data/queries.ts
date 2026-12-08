// The app's queries: backed synchronously by Rust SQLite (or `DemoBackend`'s
// in-memory store), with stale-while-revalidate refreshes pushed over
// `CacheUpdate` and new epochs reloading cleanly on auth transitions.

import { type Accessor, computed, resource, type Resource, signal } from "nsh";
import {
  cacheRevision,
  type CachedQuery,
  nativeQuery,
  onCacheEntryUpdated,
  onMetadataCleared,
} from "./cache";
import {
  type CacheEntryKind,
  type Collection,
  type Home,
  type Item,
  kindOf,
  type Library,
  type Lyrics,
  type Me,
} from "../backend/types";
import { backend } from "../state/engine";
import { cacheAccount, dataEpoch } from "../state/session";

const DAILY_URI = "netease:playlist:daily";
const likedEpoch = signal(0);
const dailyCover = signal<{ account: string; image: string } | null>(null);

function syncDailyCover(account: string | null, image: string | undefined): void {
  if (!account || !image || account !== cacheAccount()) return;
  const cur = dailyCover();
  if (cur?.account === account && cur.image === image) return;
  dailyCover.set({ account, image });
}

function patchItemsDailyCover(items: Item[], image: string): Item[] | null {
  let changed = false;
  const next = items.map((item) => {
    if (item.uri !== DAILY_URI || item.image === image) return item;
    changed = true;
    return { ...item, image };
  });
  return changed ? next : null;
}

function withDailyCoverLibrary(lib: Library | undefined): Library | undefined {
  if (!lib) return lib;
  const account = cacheAccount();
  const override = dailyCover();
  if (!account || override?.account !== account || !override.image) return lib;
  const items = patchItemsDailyCover(lib.items, override.image);
  return items ? { ...lib, items } : lib;
}

function withDailyCoverHome(home: Home | undefined): Home | undefined {
  if (!home) return home;
  const account = cacheAccount();
  const override = dailyCover();
  if (!account || override?.account !== account || !override.image) return home;
  let changed = false;
  const sections = home.sections.map((section) => {
    const items = patchItemsDailyCover(section.items, override.image);
    if (!items) return section;
    changed = true;
    return { ...section, items };
  });
  return changed ? { ...home, sections } : home;
}

/** Triggers a refresh of Liked Songs queries after liking or unliking a track. */
export function invalidateLikedSongs(): void {
  likedEpoch.update((n) => n + 1);
}

/** Clears ephemeral query state (e.g. daily playlist cover override) on sign-out. */
export function resetSessionQueryState(): void {
  dailyCover.set(null);
}

function scoped(key: () => string | null, extraEpoch?: (key: string) => number) {
  return () => {
    const account = cacheAccount();
    const k = key();
    if (account === null || k === null) return null;
    return { key: k, epoch: dataEpoch() + (extraEpoch ? extraEpoch(k) : 0) };
  };
}

function collectionTarget(uri: string): { kind: CacheEntryKind; key: string } {
  switch (kindOf(uri)) {
    case "album":
      return { kind: "album", key: uri };
    case "artist":
      return { kind: "artist", key: uri };
    case "collection":
      return { kind: "likedSongs", key: "" };
    default:
      return { kind: "playlist", key: uri };
  }
}

/** The home page. */
export function homeQuery(): CachedQuery<Home> {
  const query = nativeQuery<Home>({
    source: scoped(() => "home"),
    peek: () => backend.peekHome(),
    target: () => ({ kind: "home", key: "" }),
    fetcher: async (_key, force) => {
      const account = cacheAccount();
      const home = await backend.home(force);
      for (const section of home.sections) {
        const daily = section.items.find((item) => item.uri === DAILY_URI);
        if (daily?.image) {
          syncDailyCover(account, daily.image);
          break;
        }
      }
      return home;
    },
  });
  return {
    ...query,
    data: () => withDailyCoverHome(query.data()),
  };
}

/** A playlist, album, artist or Liked Songs by URI. */
export function collectionQuery(uri: () => string | null): CachedQuery<Collection> {
  return nativeQuery<Collection>({
    source: scoped(uri, (k) => (kindOf(k) === "collection" ? likedEpoch() : 0)),
    peek: (key) => backend.peekCollection(key),
    target: collectionTarget,
    fetcher: async (key, force) => {
      const account = cacheAccount();
      switch (kindOf(key)) {
        case "album":
          return backend.album(key, force);
        case "artist":
          return backend.artist(key, force);
        case "collection":
          return backend.likedSongs(force);
        default: {
          const collection = await backend.playlist(key, force);
          if (key === DAILY_URI) syncDailyCover(account, collection.header.image);
          return collection;
        }
      }
    },
  });
}

/** The signed-in user's library (nothing while signed out). */
export function libraryQuery(): CachedQuery<Library> {
  const query = nativeQuery<Library>({
    source: scoped(() => (backend.signedIn() === true ? "library" : null)),
    peek: () => backend.peekLibrary(),
    target: () => ({ kind: "library", key: "" }),
    fetcher: async (_key, force) => {
      const account = cacheAccount();
      const lib = await backend.library(force);
      const daily = lib.items.find((item) => item.uri === DAILY_URI);
      syncDailyCover(account, daily?.image);
      return lib;
    },
  });
  return {
    ...query,
    data: () => withDailyCoverLibrary(query.data()),
  };
}

/** The signed-in user (nothing while signed out). */
export function meQuery(): CachedQuery<Me> {
  return nativeQuery<Me>({
    source: scoped(() => (backend.signedIn() === true ? "me" : null)),
    peek: () => backend.peekMe(),
    target: () => ({ kind: "me", key: "" }),
    fetcher: (_key, force) => backend.me(force),
  });
}

const EMPTY_COLORS: string[] = [];
const coverColorsMemo = new Map<string, string[]>();
const COVER_COLORS_KEPT = 64;

function rememberCoverColors(src: string, palette: string[]): string[] {
  coverColorsMemo.delete(src);
  coverColorsMemo.set(src, palette);
  while (coverColorsMemo.size > COVER_COLORS_KEPT) {
    coverColorsMemo.delete(coverColorsMemo.keys().next().value as string);
  }
  return palette;
}

/** A cover's colours (`#rrggbb`), most telling first, or [] while they
 * are not known or the cover has none. */
export function coverColorsQuery(image: () => string): Accessor<string[]> {
  const src = computed(() => image() || null);
  const colors = resource(src, async (url) => {
    const cached = coverColorsMemo.get(url);
    if (cached) return rememberCoverColors(url, cached);
    const palette = await backend.coverColors(url).catch(() => EMPTY_COLORS);
    return rememberCoverColors(url, palette.length ? palette : EMPTY_COLORS);
  });
  return computed(() => {
    const url = src();
    if (!url) return EMPTY_COLORS;
    return colors() ?? coverColorsMemo.get(url) ?? EMPTY_COLORS;
  });
}

/** A cover's leading colour, or "" (see `coverColorsQuery`). */
export function coverColorQuery(image: () => string): Accessor<string> {
  const colors = coverColorsQuery(image);
  return () => colors()[0] ?? "";
}

/** Short-lived in-memory LRU over SQLite's 30-day lyrics table so rapid track
 * scrubbing stays instant while updates invalidate cleanly. */
const lyricsMemo = new Map<string, Lyrics>();
const LYRICS_KEPT = 30;

function rememberLyrics(uri: string, lyrics: Lyrics): void {
  lyricsMemo.delete(uri);
  lyricsMemo.set(uri, lyrics);
  while (lyricsMemo.size > LYRICS_KEPT) {
    lyricsMemo.delete(lyricsMemo.keys().next().value as string);
  }
}

onCacheEntryUpdated((update) => {
  if (update.kind === "lyrics" && update.key) {
    lyricsMemo.delete(update.key);
  }
});

onMetadataCleared(() => {
  lyricsMemo.clear();
  dailyCover.set(null);
});

async function loadLyrics(uri: string, force: boolean): Promise<Lyrics> {
  if (!force) {
    const known = lyricsMemo.get(uri);
    if (known) {
      rememberLyrics(uri, known);
      const peek = backend.peekLyrics(uri);
      if (peek && !peek.fresh) {
        void backend.revalidate("lyrics", uri).catch(() => {});
      }
      return known;
    }
    const peek = backend.peekLyrics(uri);
    if (peek) {
      rememberLyrics(uri, peek.data);
      if (!peek.fresh) {
        void backend.revalidate("lyrics", uri).catch(() => {});
      }
      return peek.data;
    }
  }
  const lyrics = await backend.lyrics(uri, force);
  rememberLyrics(uri, lyrics);
  return lyrics;
}

/** A track's lyrics, with the URI they are of: keeps the last track's value
 * while loading the next, peeks SQLite synchronously on hit, and refreshes on
 * `CacheUpdate` or manual `refetch()`. */
export function lyricsQuery(trackUri: () => string): Resource<{ uri: string; lyrics: Lyrics }> {
  let forceLyricsUri: string | null = null;
  const res = resource(
    () => {
      const uri = trackUri();
      if (!uri) return null;
      return { uri, epoch: dataEpoch(), rev: cacheRevision("lyrics", uri)() };
    },
    async (s) => {
      const force = forceLyricsUri === s.uri;
      forceLyricsUri = null;
      return { uri: s.uri, lyrics: await loadLyrics(s.uri, force) };
    },
  );
  const refetch = res.refetch;
  return Object.assign(res, {
    refetch: () => {
      const uri = trackUri();
      if (uri) {
        forceLyricsUri = uri;
        lyricsMemo.delete(uri);
      }
      refetch();
    },
  });
}
