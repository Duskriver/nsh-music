// Cache data layer tests: synchronous SQLite/Demo peeks, graded SWR updates,
// forced refetch, DemoBackend account/global isolation, audio quota, and
// legacy Storage key cleanup.

import "../../tests/fixtures/demo-host";
import { signal, Storage } from "nsh";
import { expect, test } from "nsh/test";
import { DemoBackend } from "../backend/demo";
import { isDemo } from "../state/engine";
import type { CacheEntryKind } from "../backend/types";
import { lyricsQuery } from "./queries";
import {
  cacheRevision,
  cleanupLegacyCacheStorage,
  dispatchCacheUpdate,
  formatCacheBytes,
  nativeQuery,
  type QuerySource,
} from "./cache";

function tick(ms = 0) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function until(condition: () => boolean, timeout = 2000) {
  const end = Date.now() + timeout;
  while (!condition()) {
    if (Date.now() > end) throw new Error("timed out");
    await tick(5);
  }
}

test("cache tests use the in-memory backend", () => {
  expect(isDemo).toBe(true);
});

test("fresh synchronous peek skips both fetcher and revalidate", async () => {
  let peeks = 0;
  let fetches = 0;
  let revalidates = 0;
  const source = signal<QuerySource | null>({ key: "home", epoch: 0 });

  const query = nativeQuery<{ greeting: string }>({
    source,
    peek: () => {
      peeks += 1;
      return { data: { greeting: "cached-fresh" }, fresh: true };
    },
    target: () => ({ kind: "home", key: "" }),
    fetcher: async () => {
      fetches += 1;
      return { greeting: "network" };
    },
    revalidator: {
      revalidate: async () => {
        revalidates += 1;
      },
    },
  });

  expect(query.data()).toEqual({ greeting: "cached-fresh" });
  expect(query.loading()).toBe(false);
  expect(query.data()).toEqual({ greeting: "cached-fresh" });
  await tick(20);
  expect(peeks).toBe(1);
  expect(fetches).toBe(0);
  expect(revalidates).toBe(0);
});

test("stale peek shows at once, revalidates once, and updates silently on CacheUpdate", async () => {
  let current = { greeting: "stale-value" };
  let fresh = false;
  let fetches = 0;
  const revalidates: Array<{ kind: CacheEntryKind; key: string | null }> = [];
  const source = signal<QuerySource | null>({ key: "home", epoch: 0 });

  const query = nativeQuery<{ greeting: string }>({
    source,
    peek: () => ({ data: current, fresh }),
    target: () => ({ kind: "home", key: "" }),
    fetcher: async () => {
      fetches += 1;
      return { greeting: "foreground" };
    },
    revalidator: {
      revalidate: async (kind, key = null) => {
        revalidates.push({ kind, key });
      },
    },
  });

  expect(query.data()).toEqual({ greeting: "stale-value" });
  expect(query.loading()).toBe(false);
  await until(() => revalidates.length === 1);
  expect(revalidates[0]).toEqual({ kind: "home", key: null });
  expect(fetches).toBe(0);

  // Push updated value via CacheUpdate; no skeleton flash or foreground fetch.
  current = { greeting: "revalidated-value" };
  fresh = true;
  dispatchCacheUpdate({ kind: "home", key: "" });
  expect(query.data()).toEqual({ greeting: "revalidated-value" });
  expect(query.loading()).toBe(false);
  await tick(20);
  expect(fetches).toBe(0);
  expect(revalidates.length).toBe(1);
});

test("cache miss fetches cleanly and manual refetch passes force=true", async () => {
  let cached: { greeting: string } | null = null;
  let peeks = 0;
  const calls: Array<{ key: string; force: boolean }> = [];
  const source = signal<QuerySource | null>({ key: "home", epoch: 0 });

  const query = nativeQuery<{ greeting: string }>({
    source,
    peek: () => {
      peeks += 1;
      return cached ? { data: cached, fresh: true } : null;
    },
    target: () => ({ kind: "home", key: "" }),
    revision: (kind, key) => cacheRevision(kind, key),
    fetcher: async (key, force) => {
      await tick(10);
      calls.push({ key, force });
      cached = { greeting: force ? "forced-fresh" : "loaded-once" };
      return cached;
    },
    revalidator: { revalidate: async () => {} },
  });

  expect(query.data()).toBeUndefined();
  expect(query.loading()).toBe(true);
  await until(() => query.data()?.greeting === "loaded-once");
  expect(peeks).toBe(1);
  expect(calls).toEqual([{ key: "home", force: false }]);

  query.refetch();
  await until(() => query.data()?.greeting === "forced-fresh");
  expect(calls).toEqual([
    { key: "home", force: false },
    { key: "home", force: true },
  ]);
});

test("lyrics retry calls the underlying resource without recursing", () => {
  const query = lyricsQuery(() => "");
  query.refetch();
  expect(query.state()).toBe("unresolved");
});

test("DemoBackend isolates per-account metadata on signOut while preserving global lyrics & audio", async () => {
  const demo = new DemoBackend({ signedIn: true, readyAfter: 0, latency: 0 });
  try {
    await until(() => demo.health().status === "ready");
    await demo.home();
    await demo.playlist("netease:playlist:harborwalk");
    await demo.lyrics("netease:track:paperlanterns1");
    await demo.playContext("netease:album:paperlanterns", null);

    expect(demo.peekCollection("netease:playlist:harborwalk")?.data.header.name).toBe("Harbor Walk");
    expect(demo.peekLyrics("netease:track:paperlanterns1")?.data.lines.length).toBeGreaterThan(0);
    expect(demo.cacheStats().audioCount).toBe(1);
    expect(demo.cacheStats().audioBytes).toBeGreaterThan(0);

    // Signing out forgets Ada's pages, but preserves global lyrics and audio cache.
    await demo.signOut();
    expect(demo.peekCollection("netease:playlist:harborwalk")).toBeNull();
    expect(demo.peekLyrics("netease:track:paperlanterns1")).not.toBeNull();
    expect(demo.cacheStats().audioCount).toBe(1);

    // Setting audio limit to 0 clears disk audio cache immediately and blocks recording.
    await demo.setAudioCacheLimit(0);
    expect(demo.cacheStats().audioCount).toBe(0);
    expect(demo.cacheStats().audioLimitBytes).toBe(0);

    await demo.clearMetadataCache();
    expect(demo.cacheStats().metaCount).toBe(0);
    expect(demo.peekLyrics("netease:track:paperlanterns1")).toBeNull();
  } finally {
    demo.dispose();
  }
});

test("cleanupLegacyCacheStorage deletes old Storage cache keys and leaves preferences intact", async () => {
  await Storage.setItem("cache:v1:demo-ada:home", "{\"savedAt\":1,\"v\":{}}");
  await Storage.setItem("cacheLimitMiB", "4");
  await Storage.setItem("session:account", "demo-ada");
  await Storage.setItem("ui:appearance", "dark");

  await cleanupLegacyCacheStorage();

  expect(await Storage.getItem("cache:v1:demo-ada:home")).toBeNull();
  expect(await Storage.getItem("cacheLimitMiB")).toBeNull();
  expect(await Storage.getItem("session:account")).toBeNull();
  expect(await Storage.getItem("ui:appearance")).toBe("dark");
  expect(formatCacheBytes(1024 * 1024 * 1024)).toBe("1.00 GB");
});
