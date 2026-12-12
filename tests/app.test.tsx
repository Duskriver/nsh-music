import { expect, open, test } from "nsh/test";
import { desktop, LAUNCHED } from "./demo";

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

test("the first launch shows the disclaimer once", async () => {
  const app = await desktop({}, {});
  await app.waitFor("nsh-music is an unofficial client for NetEase Cloud Music.");
  expect(app.shows("Welcome to nsh-music")).toBe(true);
  await app.press("role:button[Start listening]");
  await app.waitFor("nsh-music is an unofficial client for NetEase Cloud Music.", { state: "gone" });
  expect(app.storage()["firstRun:done"]).toBe("1");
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

test("? shows the keyboard shortcuts", async () => {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  await app.keyboard.press("shift+/");
  await app.waitFor("id:shortcuts");
  expect(app.texts()).toContain("Keyboard Shortcuts");
  expect(app.texts()).toContain("Go to the sidebar");
  await app.keyboard.press("enter");
  expect(app.shows("id:shortcuts")).toBe(true);
  await app.keyboard.press("tab");
  await app.keyboard.press("enter");
  await app.waitUntil(() => !app.shows("id:shortcuts"));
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
  expect(app.accessibility("role:adjustable[Audio cache limit]")?.description).toBe("0 B used · 0.5 GB limit");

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
