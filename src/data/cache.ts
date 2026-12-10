// Client cache facade over the native SQLite + disk audio store (and
// `DemoBackend`'s in-memory equivalent): synchronous peeks eliminate skeleton
// flashes on cached pages, stale entries revalidate silently in background via
// `CacheUpdate` notifications, and `Storage` holds no cached pages.

import { type Accessor, computed, resource, type Signal, signal, Storage, untracked } from "nsh";
import type { Backend, CacheEntryKind, CacheStats, CacheUpdate, CachedValue } from "../backend/types";
import { backend } from "../state/engine";

export const GIB = 1024 * 1024 * 1024;
export const MIB = 1024 * 1024;
export const KIB = 1024;

export const AUDIO_CACHE_DEFAULT_GIB = 0.5;
export const AUDIO_CACHE_MAX_GIB = 8;
export const AUDIO_CACHE_STEP_GIB = 0.5;
export const META_CACHE_LIMIT_BYTES = 64 * MIB;

const updateSignals = new Map<string, Signal<number>>();
const updateHooks = new Set<(update: CacheUpdate) => void>();
const metadataClearHooks = new Set<() => void>();

function normalizeUpdateKey(kind: CacheEntryKind, key: string): string {
  if (kind === "home" || kind === "library" || kind === "me" || kind === "likedSongs") return "";
  return key;
}

function updateMapKey(kind: CacheEntryKind, key: string): string {
  return `${kind}\0${normalizeUpdateKey(kind, key)}`;
}

/** Reactive revision counter bumped whenever `backend` reports an updated entry for `(kind, key)`. */
export function cacheRevision(kind: CacheEntryKind, key = ""): Accessor<number> {
  const k = updateMapKey(kind, key);
  let sig = updateSignals.get(k);
  if (!sig) {
    sig = signal(0);
    updateSignals.set(k, sig);
  }
  return () => sig();
}

/** Dispatches a `CacheUpdate` notification to any subscribers (exported for tests). */
export function dispatchCacheUpdate(update: CacheUpdate): void {
  const normalized: CacheUpdate = {
    kind: update.kind,
    key: normalizeUpdateKey(update.kind, update.key),
  };
  for (const hook of updateHooks) hook(normalized);
  updateSignals.get(updateMapKey(normalized.kind, normalized.key))?.update((v) => v + 1);
}

backend.onCacheUpdate(dispatchCacheUpdate);

/** Registers a hook invoked before revision signals bump on `CacheUpdate`. */
export function onCacheEntryUpdated(hook: (update: CacheUpdate) => void): () => void {
  updateHooks.add(hook);
  return () => updateHooks.delete(hook);
}

/** Registers a hook invoked after `clearMetadataCache()` empties metadata/lyrics. */
export function onMetadataCleared(hook: () => void): () => void {
  metadataClearHooks.add(hook);
  return () => metadataClearHooks.delete(hook);
}

/** Live usage and configured limits of the disk/SQLite cache (tracked). */
export const cacheStats = (): CacheStats => backend.cacheStats();

/** Total cached audio bytes on disk (tracked). */
export const audioCacheBytes = (): number => backend.cacheStats().audioBytes;

/** Number of cached audio tracks on disk (tracked). */
export const audioCacheCount = (): number => backend.cacheStats().audioCount;

/** Configured audio cache limit in GiB, snapped to 0.5 GiB steps (tracked). */
export const audioCacheLimitGiB = (): number => {
  const gib = backend.cacheStats().audioLimitBytes / GIB;
  return Math.max(0, Math.min(AUDIO_CACHE_MAX_GIB, Math.round(gib / AUDIO_CACHE_STEP_GIB) * AUDIO_CACHE_STEP_GIB));
};

/** Total bytes used by cached pages and lyrics in SQLite (tracked). */
export const metaCacheBytes = (): number => backend.cacheStats().metaBytes;

/** Number of cached page metadata and lyrics entries in SQLite (tracked). */
export const metaCacheCount = (): number => backend.cacheStats().metaCount;

/** Deletes all cached audio files on disk. */
export const clearAudioCache = (): Promise<void> => backend.clearAudioCache();

/** Deletes all cached pages and lyrics in SQLite and in-memory mirrors. */
export async function clearMetadataCache(): Promise<void> {
  await backend.clearMetadataCache();
  for (const hook of metadataClearHooks) hook();
}

/** Updates and persists the audio disk cache limit in GiB (`0` disables audio caching and clears cached audio). */
export function setAudioCacheLimitGiB(gib: number): Promise<void> {
  const snapped = Math.max(0, Math.min(AUDIO_CACHE_MAX_GIB, Math.round(gib / AUDIO_CACHE_STEP_GIB) * AUDIO_CACHE_STEP_GIB));
  return backend.setAudioCacheLimit(snapped * GIB);
}

/** Formats a byte count cleanly for storage UI (`B`, `KB`, `MB`, `GB`). */
export function formatCacheBytes(bytes: number): string {
  const safe = Number.isFinite(bytes) && bytes > 0 ? bytes : 0;
  if (safe < KIB) return `${Math.round(safe)} B`;
  if (safe < MIB) return `${(safe / KIB).toFixed(1)} KB`;
  if (safe < GIB) return `${(safe / MIB).toFixed(1)} MB`;
  return `${(safe / GIB).toFixed(2)} GB`;
}

/** Removes obsolete NSH `Storage` cache keys left over from earlier versions. */
export async function cleanupLegacyCacheStorage(): Promise<void> {
  try {
    const keys = await Storage.keys();
    const stale = keys.filter(
      (k) => k.startsWith("cache:") || k === "cacheLimitMiB" || k === "session:account",
    );
    await Promise.all(stale.map((k) => Storage.removeItem(k).catch(() => {})));
  } catch {
    // Best-effort cleanup only.
  }
}

/** Source passed into `nativeQuery`. */
export interface QuerySource {
  key: string;
  epoch: number;
}

/** The state of a cache-backed query. */
export interface CachedQuery<T> {
  /** The value for the current source: loaded result or synchronous SQLite peek. */
  data: Accessor<T | undefined>;
  /** Loading with nothing cached to show yet. */
  loading: Accessor<boolean>;
  /** Re-fetching behind a value that is already shown. */
  refreshing: Accessor<boolean>;
  /** Error from the last foreground fetch when any. */
  error: Accessor<unknown>;
  /** Forces a fresh foreground fetch from the backend. */
  refetch(): void;
}

/** Options to create a cache-backed query over SQLite / `DemoBackend`. */
export interface NativeQueryOptions<T> {
  source: () => QuerySource | null;
  peek: (key: string) => CachedValue<T> | null;
  fetcher: (key: string, force: boolean) => Promise<T>;
  target: (key: string) => { kind: CacheEntryKind; key: string };
  revalidator?: Pick<Backend, "revalidate">;
  revision?: (kind: CacheEntryKind, key: string) => Accessor<number>;
}

/** A synchronous-peek + background-SWR query backed by Rust/Demo cache. */
export function nativeQuery<T>(options: NativeQueryOptions<T>): CachedQuery<T> {
  const { source, peek, fetcher, target } = options;
  const revalidator = options.revalidator ?? backend;
  const revOf = options.revision ?? cacheRevision;
  let forceNextKey: string | null = null;
  const current = computed(() => {
    const s = source();
    if (!s) return null;
    const ek = target(s.key);
    const rev = revOf(ek.kind, ek.key)();
    let cached: CachedValue<T> | null | undefined;
    return {
      key: s.key,
      epoch: s.epoch,
      rev,
      peek: () => {
        if (cached === undefined) cached = untracked(() => peek(s.key));
        return cached;
      },
    };
  });

  const loaded = resource(current, async (s) => {
    const force = forceNextKey === s.key;
    forceNextKey = null;
    if (!force) {
      const hit = s.peek();
      if (hit) {
        if (!hit.fresh) {
          const ek = target(s.key);
          void revalidator.revalidate(ek.kind, ek.key || null).catch((error) => {
            console.warn("nsh-music: background revalidate failed:", String(error));
          });
        }
        return { key: s.key, epoch: s.epoch, rev: s.rev, v: hit.data };
      }
    }
    const v = await fetcher(s.key, force);
    return { key: s.key, epoch: s.epoch, rev: s.rev, v };
  });

  const data = (): T | undefined => {
    const s = current();
    if (!s) return undefined;
    const fresh = loaded();
    if (fresh && fresh.key === s.key && fresh.epoch === s.epoch && fresh.rev === s.rev) {
      return fresh.v;
    }
    return s.peek()?.data;
  };

  const busy = () => {
    const state = loaded.state();
    return state === "pending" || state === "refreshing";
  };

  return {
    data,
    loading: () => source() !== null && data() === undefined && (busy() || loaded.state() === "unresolved"),
    refreshing: () => data() !== undefined && busy(),
    error: () => (loaded.state() === "errored" ? loaded.error() : undefined),
    refetch: () => {
      const cur = untracked(source);
      if (cur) forceNextKey = cur.key;
      loaded.refetch();
    },
  };
}
