// The app's flows on the demo backend (`host.params.backend: "demo"`), with
// the steps a user takes: navigation, playback, signing out,
// the phone's drawer and the keyboard.
import { expect, open, test } from "nsh/test";
import { collection } from "../src/backend/fixtures";
import { sortTracks } from "../src/components/library/track-sort";

/** What a launch after the first one has in its storage. */
const LAUNCHED = { "firstRun:done": "1" };

function desktop(params: Record<string, string | number | boolean> = {}, storage: Record<string, string> = LAUNCHED) {
  return open("../App.tsx", {
    platform: "linux",
    width: 1280,
    height: 800,
    storage,
    host: { params: { backend: "demo", ...params } },
  });
}

function phone(params: Record<string, string | number | boolean> = {}) {
  return open("../App.tsx", {
    platform: "web",
    width: 390,
    height: 844,
    storage: LAUNCHED,
    safeArea: { top: 47, right: 0, bottom: 34, left: 0 },
    host: { params: { backend: "demo", ...params } },
  });
}

test("Back, Forward and the library move through the stack", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  expect(app.enabled("role:button[Go back]")).toBe(false);
  expect(app.enabled("role:button[Go forward]")).toBe(false);

  await app.press("role:button[Morning Static]");
  await app.waitFor("Soft starts for slow mornings.");
  // Opening the same page again does not push it twice.
  await app.press("role:button[Morning Static]");
  await app.press("role:button[Late Trains]");
  await app.waitFor("For the last ride home.");

  await app.press("role:button[Go back]");
  await app.waitFor("Soft starts for slow mornings.");
  await app.press("role:button[Go back]");
  await app.waitFor("Good evening, Ada");
  expect(app.enabled("role:button[Go back]")).toBe(false);

  await app.press("role:button[Go forward]");
  await app.waitFor("Soft starts for slow mornings.");
  await app.press("role:button[Go forward]");
  await app.waitFor("For the last ride home.");
  expect(app.enabled("role:button[Go forward]")).toBe(false);

  // A root (Search) replaces the stack, and clears Forward. On a desktop
  // the header's Search opens a field; the return key opens the page.
  await app.press("role:button[Search]");
  await app.type("label:Search music", "kites");
  await app.submit("label:Search music");
  await app.waitFor("role:button[Kites, The Quiet Fields]");
  expect(app.enabled("role:button[Go back]")).toBe(false);
  expect(app.enabled("role:button[Go forward]")).toBe(false);
});

test("the stack keeps the last few pages, so visiting many doesn't hold them all", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  for (const page of ["Morning Static", "Late Trains", "Harbor Walk", "Liked Songs", "Paper Lanterns", "Neon Orchard"]) {
    await app.press(`role:button[${page}]`);
    await app.wait(100);
  }
  await app.waitFor("Neon Orchard");
  // Past the push's slide, the oldest are let go: four pages over Home.
  await app.wait(800);
  for (const page of ["Paper Lanterns", "Liked Songs", "Harbor Walk"]) {
    await app.press("role:button[Go back]");
    await app.waitFor(`id:page-${page === "Liked Songs" ? "netease:collection:tracks" : page === "Paper Lanterns" ? "netease:album:paperlanterns" : "netease:playlist:harborwalk"}`);
  }
  await app.press("role:button[Go back]");
  await app.waitFor("Good evening, Ada");
  expect(app.enabled("role:button[Go back]")).toBe(false);
});

test("a collection's track plays, and the player bar shows it", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Paper Lanterns]");
  await app.waitFor("role:button[Slow River, The Quiet Fields]");
  await app.press("role:button[Slow River, The Quiet Fields]");
  await app.waitFor("id:player >> role:button[Pause]");
  expect(app.texts()).toContain("Slow River");

  // The position moves on between the player's messages.
  await app.wait(1500);
  expect(app.texts().some((t) => t === "0:01" || t === "0:02")).toBe(true);

  await app.press("id:player >> role:button[Pause]");
  await app.waitFor("id:player >> role:button[Play]");
});

test("signing out forgets the account's cache and goes back to Home", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Harbor Walk]");
  await app.waitFor("Salt air and long coats.");
  expect(Object.keys(app.storage()).some((k) => k.startsWith("cache:"))).toBe(false);

  // Log out asks first; cancelling keeps the account.
  const asked: (string | null | undefined)[] = [];
  app.onDialog((dialog) => {
    asked.push(dialog.title);
    return "Cancel";
  });
  await app.press("role:button[User menu: Ada]");
  await app.press("role:menuitem[Log out]");
  await app.waitUntil(() => asked.length === 1);
  expect(asked).toEqual(["Log out of NetEase Cloud Music?"]);
  await app.wait(300);
  expect(app.shows("role:button[User menu: Ada]")).toBe(true);

  app.onDialog(() => "Log out");
  await app.press("role:button[User menu: Ada]");
  await app.press("role:menuitem[Log out]");
  await app.waitFor("role:button[Log in] >> nth=0");
  await app.waitFor("Good evening, there");
  expect(app.enabled("role:button[Go back]")).toBe(false);
  expect(app.enabled("role:button[Go forward]")).toBe(false);
  expect(Object.keys(app.storage()).some((k) => k.startsWith("cache:"))).toBe(false);

  // Another account signs in: it sees its own home, not the last one's.
  await app.press("role:button[Log in] >> nth=0");
  await app.waitFor("Good evening, Sam");
  expect(app.texts()).not.toContain("Good evening, Ada");
});

test("signed out, playing asks to log in", async () => {
  const app = await desktop({ signedIn: false });
  await app.waitFor("role:button[Log in] >> nth=0");
  await app.press("role:button[Neon Orchard, 2023 · Mira Vale]");
  await app.waitFor("role:button[Orchard, Mira Vale]");
  await app.press("role:button[Orchard, Mira Vale]");
  await app.waitFor("请扫码登录网易云音乐以播放歌曲");
});

test("Liked Songs offers login and loads after signing in", async () => {
  const app = await phone({ signedIn: false });
  await app.press("role:tab[Liked]");
  await app.waitFor("Log in to view this page.");
  await app.press("role:alert >> role:button[Log in]");
  await app.waitFor("Liked Songs");
  expect(app.texts()).not.toContain("Log in to view this page.");
});

test("space plays and pauses, but types in the search field", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Paper Lanterns]");
  await app.waitFor("role:button[Kites, The Quiet Fields]");
  await app.press("role:button[Kites, The Quiet Fields]");
  await app.waitFor("id:player >> role:button[Pause]");

  await app.press("role:button[Search]");
  await app.type("label:Search music", "glass bees");
  expect(app.value("label:Search music")).toBe("glass bees");
  expect(app.shows("id:player >> role:button[Pause]")).toBe(true);
  await app.submit("label:Search music");
  await app.waitFor("role:button[Glass Bees, Mira Vale]");
});

test("the first launch shows the disclaimer once", async () => {
  const app = await desktop({}, {});
  await app.waitFor("nsh-music is an unofficial client for NetEase Cloud Music.");
  expect(app.shows("Welcome to nsh-music")).toBe(true);
  await app.press("role:button[Start listening]");
  await app.waitFor("nsh-music is an unofficial client for NetEase Cloud Music.", { state: "gone" });
  expect(app.storage()["firstRun:done"]).toBe("1");
});

test("on a phone, the library drawer has the whole sidebar", async () => {
  const app = await phone();
  await app.waitFor("Good evening, Ada");
  await app.press("role:tab[Library]");
  await app.waitFor("role:button[User menu: Ada]");
  expect(app.shows("Late Trains")).toBe(true);

  await app.press("role:button[Late Trains]");
  await app.waitFor("For the last ride home.");
  // The drawer closed, and the page has Back.
  expect(app.shows("role:button[User menu: Ada]")).toBe(false);
  await app.press("role:button[Go back]");
  await app.waitFor("Good evening, Ada");
});

test("the sidebar folds away and comes back", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  expect(app.texts()).toContain("Liked Songs");
  await app.press("role:button[Collapse sidebar]");
  await app.waitFor("role:button[Expand sidebar]");
  expect(app.texts()).not.toContain("Liked Songs");
  // The account comes up to the header, with its menu.
  await app.press("role:button[User menu: Ada]");
  await app.waitFor("role:menuitem[Log out]");
  await app.press("role:button[Expand sidebar]");
  await app.waitFor("Liked Songs");
});

test("the lyrics follow the song, play from a line, and say when there are none", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Paper Lanterns]");
  await app.waitFor("role:button[Slow River, The Quiet Fields]");
  await app.press("role:button[Slow River, The Quiet Fields]");
  await app.waitFor("id:player >> role:button[Pause]");

  // The bar's Lyrics opens Now Playing on them.
  await app.press("id:player >> role:button[Lyrics]");
  await app.waitFor("id:lyrics >> role:button[Paper boats along the river]");
  expect(app.texts()).toContain("Lyrics provided by Demo");

  // A line pressed plays from it (the demo's lines are 4 s apart), and is
  // the line sung now.
  await app.press("id:lyrics >> role:button[Carry me across the harbor]");
  await app.waitFor("0:28");
  expect(app.shows("id:lyric-now >> text:Carry me across the harbor")).toBe(true);
  // The next starts on time.
  await app.wait(4200);
  expect(app.shows("id:lyric-now >> text:I will never be the same")).toBe(true);

  // Hidden, they stay hidden until shown again.
  await app.press("role:button[Hide lyrics]");
  await app.waitFor("role:button[Show lyrics]");
  expect(app.shows("id:lyrics")).toBe(false);
  await app.press("role:button[Show lyrics]");

  // Low Harbor's songs have none.
  await app.press("role:button[Close Now Playing]");
  await app.press("role:button[Go back]");
  await app.press("role:button[Salt Lines, 2019 · Low Harbor]");
  await app.waitFor("role:button[Breakwater, Low Harbor]");
  await app.press("role:button[Breakwater, Low Harbor]");
  await app.waitFor("id:player >> role:button[Pause]");
  await app.press("id:player >> role:button[Lyrics]");
  await app.waitFor("No lyrics for this song.");
});

test("narrow, a song with no lyrics keeps its cover in their place", async () => {
  // Covers come with the rich demo; the plain one has none to show.
  const app = await desktop({ demo: "rich" });
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Salt Lines, 2019 · Low Harbor]");
  await app.waitFor("role:button[Breakwater, Low Harbor]");
  await app.press("role:button[Breakwater, Low Harbor]");
  await app.waitFor("id:player >> role:button[Pause]");
  await app.press("id:player >> role:button[Lyrics]");
  await app.waitFor("No lyrics for this song.");
  // Wide, the cover is beside the lyrics already: not twice.
  expect(app.shows("id:lyrics-cover")).toBe(false);
  await app.setViewport(600, 900);
  await app.waitFor("id:lyrics-cover");
  expect(app.texts()).toContain("No lyrics for this song.");
});

test("? shows the keyboard shortcuts", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  await app.keyboard.press("shift+/");
  await app.waitFor("id:shortcuts");
  expect(app.texts()).toContain("Keyboard Shortcuts");
  expect(app.texts()).toContain("Go to the sidebar");
});

test("Ctrl and the arrows move between regions; the arrows and Return work inside them", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  // The sidebar: Home, then on down into the library, whose first entry is
  // Liked Songs.
  await app.keyboard.press("ctrl+left");
  await app.keyboard.press("down");
  await app.keyboard.press("enter");
  await app.waitFor("role:header[Liked Songs]");
  // The page: its play button first, then down into its tracks; Return
  // plays the first.
  await app.keyboard.press("ctrl+right");
  await app.keyboard.press("down");
  await app.keyboard.press("enter");
  await app.waitFor("id:player >> role:button[Pause]");
});

test("the music light switches to Current, and Random picks another for each track", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Paper Lanterns]");
  await app.press("role:button[Slow River, The Quiet Fields]");
  await app.waitFor("id:player >> role:button[Pause]");

  // Current is last on the menu: scrolled to first.
  await app.press("id:player >> role:button[Light: Dots]");
  await app.scroll("role:menuitemradio[01 Dots]", 224);
  await app.press("role:menuitemradio[14 Current]");
  await app.waitFor("id:player >> role:button[Light: Current]");
  expect(app.storage()["visual:effect"]).toBe("current");

  // Opened again, the menu starts at the effect in use: Current is there
  // without a scroll.
  await app.press("id:player >> role:button[Light: Current]");
  await app.press("role:menuitemradio[14 Current]");
  await app.waitFor("id:player >> role:button[Light: Current]");

  // Random picks another effect at once, and says which.
  const shown = () => ["Spectrum", "Ribbons", "Bars", "Aurora", "Wave", "Halo", "Mountains", "Mesh", "Particles", "Strings", "Orb", "Dots", "Grid", "Current"]
    .find((name) => app.shows(`id:player >> role:button[Light: Random (${name})]`));
  await app.press("id:player >> role:button[Light: Current]");
  await app.press("role:menuitemradio[Random]");
  await app.waitUntil(() => shown() !== undefined);
  const first = shown();
  expect(first).not.toBe("Current");
  expect(app.storage()["visual:effect"]).toBe("random");

  // The next track brings another.
  await app.press("id:player >> role:button[Next]");
  await app.waitUntil(() => shown() !== undefined && shown() !== first);
});

test("the music light unmounts in the background and returns with the window", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  expect(app.count("id:music-light")).toBe(0);
  await app.press("role:button[Paper Lanterns]");
  await app.press("role:button[Slow River, The Quiet Fields]");
  await app.waitFor("id:player >> role:button[Pause]");
  await app.waitFor("id:music-light");
  await app.setLifecycle("background");
  expect(app.count("id:music-light")).toBe(0);
  await app.setLifecycle("inactive");
  await app.waitFor("id:music-light");

  await app.press("id:player >> role:button[Lyrics]");
  await app.waitFor("role:button[Close Now Playing]");
  await app.waitFor("id:music-light");
  await app.setLifecycle("background");
  expect(app.count("id:music-light")).toBe(0);
  await app.setLifecycle("active");
  await app.waitFor("role:button[Close Now Playing]");
  await app.waitFor("id:music-light");
});

test("audio quality switches and persists", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  await app.waitFor("id:player >> role:button[Audio quality: High]");

  await app.press("id:player >> role:button[Audio quality: High]");
  await app.press("role:menuitemradio[SQ Lossless FLAC]");
  await app.waitFor("id:player >> role:button[Audio quality: Lossless]");
  expect(app.storage()["player:quality"]).toBe("lossless");

  // Reopening with saved storage restores the selected quality.
  const reopened = await desktop({}, { ...LAUNCHED, "player:quality": "hires" });
  await reopened.waitFor("id:player >> role:button[Audio quality: Hi-Res]");
});

test("play mode cycles between Repeat all, Repeat one and Shuffle and persists", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Paper Lanterns]");
  await app.waitFor("role:button[Slow River, The Quiet Fields]");
  await app.press("role:button[Slow River, The Quiet Fields]");
  await app.waitFor("id:player >> role:button[Pause]");
  await app.waitFor("id:player >> role:button[Play mode: Repeat all]");

  await app.press("id:player >> role:button[Play mode: Repeat all]");
  await app.waitFor("id:player >> role:button[Play mode: Repeat one]");
  expect(app.storage()["player:playMode"]).toBe("repeatOne");

  await app.press("id:player >> role:button[Play mode: Repeat one]");
  await app.waitFor("id:player >> role:button[Play mode: Shuffle]");
  expect(app.storage()["player:playMode"]).toBe("shuffle");

  await app.press("id:player >> role:button[Play mode: Shuffle]");
  await app.waitFor("id:player >> role:button[Play mode: Repeat all]");
  expect(app.storage()["player:playMode"]).toBe("repeatAll");

  // Reopening with saved storage restores the selected play mode.
  const reopened = await desktop({}, { ...LAUNCHED, "player:playMode": "shuffle" });
  await reopened.waitFor("id:player >> role:button[Play mode: Shuffle]");
});

test("a playlist's tracks can be sorted by date added, newest first", async () => {
  const uri = "netease:playlist:morningstatic";
  const tracks = collection(uri)?.tracks ?? [];
  expect(tracks.length).toBeGreaterThan(2);
  const first = tracks[0];
  const newest = sortTracks(tracks, "added")[0];
  // The demo's dates are shuffled against the playlist's order.
  expect(newest.uri).not.toBe(first.uri);

  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Morning Static]");
  await app.waitFor(`role:button[${first.name}, ${first.artists}]`);
  const before = app.texts();
  expect(before.indexOf(first.name)).toBeLessThan(before.indexOf(newest.name));

  await app.press("role:button[Sort tracks: Custom order]");
  await app.waitFor("role:menuitemcheckbox[Recently added]");
  await app.press("role:menuitemcheckbox[Recently added]");
  await app.waitFor("role:button[Sort tracks: Recently added, descending]");
  const after = app.texts();
  expect(after.indexOf(newest.name)).toBeLessThan(after.indexOf(first.name));
});

test("a playlist can be sorted by title and shown compact", async () => {
  const tracks = collection("netease:playlist:morningstatic")?.tracks ?? [];
  const alphabetical = sortTracks(tracks, "title");
  expect(alphabetical[0].uri).not.toBe(tracks[0].uri);

  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Morning Static]");
  await app.waitFor(`role:button[${tracks[0].name}, ${tracks[0].artists}]`);

  await app.press("role:button[Sort tracks: Custom order]");
  await app.press("role:menuitemcheckbox[Title]");
  await app.waitFor("role:button[Sort tracks: Title, ascending]");
  const texts = app.texts();
  expect(texts.indexOf(alphabetical[0].name)).toBeLessThan(texts.indexOf(tracks[0].name));

  // Compact keeps every row, with the sort kept.
  await app.press("role:button[Sort tracks: Title, ascending]");
  await app.press("role:menuitemcheckbox[Compact]");
  await app.waitFor(`role:button[${alphabetical[0].name}, ${alphabetical[0].artists}]`);
  expect(app.shows("role:button[Sort tracks: Title, ascending]")).toBe(true);
});

test("choosing the sort in use again runs it the other way", async () => {
  const tracks = collection("netease:playlist:morningstatic")?.tracks ?? [];
  const up = sortTracks(tracks, "title");
  const down = sortTracks(tracks, "title", true);
  expect(down[0].uri).not.toBe(up[0].uri);

  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Morning Static]");
  await app.waitFor(`role:button[${tracks[0].name}, ${tracks[0].artists}]`);

  await app.press("role:button[Sort tracks: Custom order]");
  await app.press("role:menuitemcheckbox[Title]");
  await app.waitFor("role:button[Sort tracks: Title, ascending]");
  const first = app.texts();
  expect(first.indexOf(up[0].name)).toBeLessThan(first.indexOf(down[0].name));

  await app.press("role:button[Sort tracks: Title, ascending]");
  // The entry in use carries its direction.
  await app.press("role:menuitemcheckbox[Title, ascending]");
  await app.waitFor("role:button[Sort tracks: Title, descending]");
  const second = app.texts();
  expect(second.indexOf(down[0].name)).toBeLessThan(second.indexOf(up[0].name));
});

test("settings opens from the user menu and shortcut, and updates preferences", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");

  // Open Settings from the account menu.
  await app.press("role:button[User menu: Ada]");
  await app.press("role:menuitem[Settings]");
  await app.waitFor("id:page-settings");
  expect(app.shows("role:header[Settings]")).toBe(true);

  // Audio quality & play mode sync with the player bar and persist.
  await app.press("role:radio[Lossless (FLAC)]");
  await app.waitFor("id:player >> role:button[Audio quality: Lossless]");
  expect(app.storage()["player:quality"]).toBe("lossless");

  await app.press("role:radio[Shuffle]");
  await app.waitFor("id:player >> role:button[Play mode: Shuffle]");
  expect(app.storage()["player:playMode"]).toBe("shuffle");

  // Appearance, lyrics default, and playlist density persist.
  await app.press("role:switch[Show lyrics by default]");
  await app.waitUntil(() => app.storage()["lyrics:shown"] === "1");

  await app.press("role:radio[Light]");
  await app.waitUntil(() => app.storage()["ui:appearance"] === "light");

  await app.press("role:radio[Compact]");
  await app.waitUntil(() => app.storage()["ui:trackView"] === "compact");

  // Play a track first so the audio disk cache is populated for Settings Storage controls.
  await app.press("role:button[Go back]");
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Paper Lanterns]");
  await app.waitFor("role:button[Slow River, The Quiet Fields]");
  await app.press("role:button[Slow River, The Quiet Fields]");
  await app.waitFor("id:player >> role:button[Pause]");
  await app.keyboard.press("mod+,");
  await app.waitFor("id:page-settings");

  // Clear audio empties cached audio tracks, and Clear data empties pages & lyrics cache.
  await app.waitFor("role:button[Clear audio]");
  expect(app.enabled("role:button[Clear audio]")).toBe(true);
  await app.press("role:button[Clear audio]");
  await app.waitFor("Audio cache is empty.");
  expect(app.enabled("role:button[Clear audio]")).toBe(false);

  await app.waitFor("role:button[Clear data]");
  expect(app.enabled("role:button[Clear data]")).toBe(true);
  await app.press("role:button[Clear data]");
  await app.waitFor("No cached pages or lyrics.");
  expect(app.enabled("role:button[Clear data]")).toBe(false);
  expect(Object.keys(app.storage()).some((k) => k.startsWith("cache:") || k === "cacheLimitMiB")).toBe(false);

  // Go back returns to Paper Lanterns; mod+, opens Settings again.
  await app.press("role:button[Go back]");
  await app.waitFor("role:button[Slow River, The Quiet Fields]");
  await app.keyboard.press("mod+,");
  await app.waitFor("id:page-settings");
});

test("language switches between Chinese and English and persists", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");

  await app.keyboard.press("mod+,");
  await app.waitFor("id:page-settings");

  // Switching to Chinese updates Settings and the sidebar live.
  await app.press("role:radio[简体中文]");
  await app.waitFor("role:header[设置]");
  expect(app.shows("role:header[播放]")).toBe(true);
  expect(app.shows("role:header[外观]")).toBe(true);
  expect(app.shows("首页")).toBe(true);
  expect(app.storage()["ui:locale"]).toBe("zh-CN");

  // Switching back to English restores English immediately.
  await app.press("role:radio[English]");
  await app.waitFor("role:header[Settings]");
  expect(app.shows("role:header[PLAYBACK]")).toBe(true);
  expect(app.storage()["ui:locale"]).toBe("en");

  // Starting with system locale zh-CN picks locales/zh.yml automatically.
  const zhApp = await open("../App.tsx", {
    platform: "linux",
    width: 1280,
    height: 800,
    locale: "zh-CN",
    storage: LAUNCHED,
    host: { params: { backend: "demo" } },
  });
  await zhApp.waitFor("首页");
  await zhApp.press("role:button[用户菜单：Ada]");
  await zhApp.waitFor("role:menuitem[设置]");
});

test("scrolling a long sorted playlist recycles rows and keeps playback working", async () => {
  const app = await open("../App.tsx", {
    platform: "linux",
    width: 1280,
    height: 800,
    locale: "en",
    storage: LAUNCHED,
    host: { params: { backend: "demo", demo: "rich" } },
  });
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Morning Static]");
  await app.waitFor("Soft starts for slow mornings.");

  await app.press("role:button[Sort tracks: Custom order]");
  await app.press("role:menuitemcheckbox[Title]");
  await app.waitFor("role:button[Sort tracks: Title, ascending]");

  for (let i = 0; i < 6; i++) await app.scroll("Soft starts for slow mornings.", 400);
  await app.waitFor("role:button[Slow River, The Quiet Fields]");
  for (let i = 0; i < 6; i++) await app.scroll("Soft starts for slow mornings.", -400);

  await app.waitFor("role:button[Afterglow, Mira Vale]");
  await app.press("role:button[Afterglow, Mira Vale]");
  await app.waitFor("id:player >> role:button[Pause]");
});

test("Home restores a shelf's horizontal offset and loads distant cards on scroll", async () => {
  const app = await desktop({ demo: "rich" });
  await app.waitFor("Good evening, Ada");

  const card = "role:button[Quiet Machines, Playlist · Demo] >> nth=0";
  await app.waitFor(card);
  const initialX = app.layout(card)!.x;
  await app.scroll(card, 288);
  await app.wait(600);
  const scrolledX = app.layout(card)!.x;
  expect(scrolledX).toBeLessThan(initialX - 100);
  await app.press(card);
  await app.waitFor("A long playlist, for scrolling.");
  await app.wait(650);
  await app.press("role:button[Go back]");
  await app.waitFor(card);
  await app.wait(600);
  expect(Math.abs(app.layout(card)!.x - scrolledX)).toBeLessThan(2);

  for (let i = 0; i < 4; i++) await app.scroll("id:page-home", 550);
  const artist = "role:button[The Velvet Letters, Artist] >> nth=0";
  await app.waitFor(artist);
  await app.press(artist);
  await app.waitFor("id:page-netease:artist:artist0");
});

test("switching between two sidebar playlists stays consistent after motion settles", async () => {
  const app = await desktop({ demo: "rich" });
  await app.waitFor("Good evening, Ada");
  // Push A, wait past the 400ms settle timer so the page returns to slide, then push B.
  await app.press("role:button[Morning Static]");
  await app.waitFor("Soft starts for slow mornings.");
  await app.wait(500);

  await app.press("role:button[Late Trains]");
  await app.waitFor("For the last ride home.");
  await app.wait(500);

  // Switch B -> A via sidebar (pops B back to kept A), then immediately scroll
  // and switch A -> B again.
  await app.press("role:button[Morning Static]");
  await app.waitFor("Soft starts for slow mornings.");
  const row = "role:button[Ropes, Low Harbor]";
  const initialY = app.layout(row)!.y;
  await app.scroll("Soft starts for slow mornings.", 300);
  await app.wait(500);
  const scrolledY = app.layout(row)!.y;
  expect(scrolledY).toBeLessThan(initialY - 100);

  await app.press("role:button[Late Trains]");
  await app.waitFor("For the last ride home.");
  await app.scroll("For the last ride home.", 400);
  await app.scroll("For the last ride home.", -400);
  await app.wait(650);

  // Back restores the same track at the same vertical offset.
  await app.press("role:button[Go back]");
  await app.waitFor(row);
  expect(Math.abs(app.layout(row)!.y - scrolledY)).toBeLessThan(2);
  await app.press(row);
  await app.waitFor("id:player >> role:button[Pause]");
});
