import { expect, open, test } from "nsh/test";
import { collection } from "../src/backend/fixtures";
import { LAUNCHED } from "./demo";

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

test("the phone's Library offers login and keeps Liked Songs available", async () => {
  const app = await phone({ signedIn: false });
  await app.press("role:tab[Library]");
  await app.waitFor("Your playlists live here");
  await app.press("id:page-library >> role:button[Log in] >> nth=0");
  await app.waitFor("role:button[Liked Songs]");
  await app.press("role:button[Liked Songs]");
  await app.waitFor("role:header[Liked Songs]");
});

test("on a phone, the library tab opens a full-screen page and returns to it on Back", async () => {
  const app = await phone();
  await app.waitFor("role:header[Explore]");
  await app.press("role:tab[Library]");
  const liked = "role:button[Liked Songs]";
  const playlist = "role:button[Late Trains]";
  await app.waitFor(playlist);
  expect(app.accessibility("role:tab[Library]")?.selected).toBe(true);
  expect(app.layout(liked)?.height).toBe(68);
  expect(app.layout(liked)!.y).toBeLessThan(app.layout(playlist)!.y);

  await app.press("role:radio[Albums]");
  await app.waitFor("role:button[Paper Lanterns]");
  expect(app.shows(liked)).toBe(false);
  expect(app.shows(playlist)).toBe(false);
  await app.press("role:radio[Artists]");
  await app.waitFor("role:button[Low Harbor]");
  expect(app.shows("role:button[Paper Lanterns]")).toBe(false);
  await app.press("role:radio[Playlists]");
  await app.waitFor(liked);
  expect(app.layout("role:radio[Playlists]")!.height).toBeGreaterThanOrEqual(44);
  await app.press(playlist);
  await app.waitFor("For the last ride home.");
  // Pushing a playlist from Library keeps the Library tab selected and Back returns to Library.
  expect(app.accessibility("role:tab[Library]")?.selected).toBe(true);
  await app.press("role:button[Go back]");
  await app.waitFor("Late Trains");
  expect(app.accessibility("role:tab[Library]")?.selected).toBe(true);
});

test("the compact web account opens a full-width drawer and Settings has a back header", async () => {
  const app = await phone();
  const account = "role:button[User menu: Ada]";
  await app.waitFor(account);
  const avatar = app.layout(account)!;
  expect(avatar.width).toBe(44);
  expect(avatar.height).toBe(44);
  await app.press(account);
  const settings = "role:menuitem[Settings]";
  await app.waitFor(settings);
  const row = app.layout(settings)!;
  expect(row.width).toBeGreaterThan(350);
  expect(row.height).toBeGreaterThanOrEqual(48);
  const logout = app.layout("role:menuitem[Log out…]")!;
  expect(logout.width).toBe(row.width);
  expect(logout.height).toBeGreaterThanOrEqual(48);
  await app.press(settings);
  await app.waitFor("role:header[Settings]");
  const standard = app.layout("role:radio[Standard (128k)]")!;
  const high = app.layout("role:radio[High (320k)]")!;
  const lossless = app.layout("role:radio[Lossless (FLAC)]")!;
  const hires = app.layout("role:radio[Hi-Res (FLAC)]")!;
  expect(standard.y).toBe(high.y);
  expect(lossless.y).toBe(hires.y);
  expect(lossless.y).toBeGreaterThan(standard.y);
  expect(standard.x).toBe(lossless.x);
  expect(high.x).toBe(hires.x);
  expect(standard.width).toBe(high.width);
  expect(standard.height).toBeGreaterThanOrEqual(44);
  expect(app.shows("role:button[Keyboard shortcuts]")).toBe(false);
  await app.press("role:radio[Lossless (FLAC)]");
  await app.waitUntil(() => app.storage()["player:quality"] === "lossless");
  await app.press("role:button[Go back]");
  await app.waitFor("role:header[Explore]");
});

test("mobile shelves and track rows share their gutter and a collection can shuffle", async () => {
  const app = await phone();
  const first = "role:button[Morning Static, Playlist · Demo]";
  const second = "role:button[Late Trains, Playlist · Demo]";
  await app.waitFor(first);
  expect(app.layout(first)?.width).toBe(148);
  expect(app.layout(first)?.x).toBe(app.layout("role:header[Made for you]")?.x);
  expect(app.layout(second)!.x - app.layout(first)!.x).toBe(160);

  await app.press(first);
  const playlist = "id:page-netease:playlist:morningstatic";
  await app.waitFor(`${playlist} >> id:collection-cover`);
  expect(app.layout(`${playlist} >> id:collection-cover`)?.width).toBe(184);
  expect(app.layout(`${playlist} >> role:button[Shuffle play]`)?.height).toBe(48);
  expect(app.shows(`${playlist} >> text:TITLE`)).toBe(false);
  const firstTrack = collection("netease:playlist:morningstatic")!.tracks[0];
  const track = `${playlist} >> role:button[${firstTrack.name}, ${firstTrack.artists}]`;
  await app.waitFor(track);
  expect(app.layout(track)?.height).toBe(60);
  const sort = `${playlist} >> role:button[Sort tracks: Custom order]`;
  expect(app.layout(sort)?.height).toBe(44);
  await app.press(sort);
  const compact = "role:menuitemcheckbox[Compact]";
  await app.press(compact);
  await app.waitUntil(() => !app.shows(compact));
  await app.waitUntil(() => app.layout(track)?.height === 48);
  await app.press(`${playlist} >> role:button[Shuffle play]`);
  await app.waitFor("id:mini-player >> role:button[Pause]");
  await app.waitUntil(() => app.storage()["player:playMode"] === "shuffle");
  await app.press(`${playlist} >> role:button[Pause]`);
  await app.waitFor("id:mini-player >> role:button[Play]");
});

test("mobile search clears the text and results from its 44pt clear button", async () => {
  const app = await phone();
  await app.press("role:tab[Search]");
  const input = "label:Search music";
  await app.type(input, "kites");
  const row = "role:button[Kites, The Quiet Fields]";
  await app.waitFor(row);
  expect(app.layout(row)?.height).toBe(60);
  expect(app.shows("text:TITLE")).toBe(false);
  const clear = "role:button[Clear search]";
  const hit = app.layout(clear)!;
  expect(hit.width).toBe(44);
  expect(hit.height).toBe(44);
  await app.press(clear);
  expect(app.value(input)).toBe("");
  expect(app.shows(clear)).toBe(false);
  expect(app.shows(row)).toBe(false);
});

test("Mobile web tabs stay inside the safe area", async () => {
  const app = await open("../App.tsx", {
    platform: "web",
    width: 390,
    height: 780,
    storage: LAUNCHED,
    safeArea: { top: 24, right: 32, bottom: 32, left: 24 },
    host: { params: { backend: "demo" } },
  });
  const explore = "role:tab[Explore]";
  const library = "role:tab[Library]";
  expect(app.accessibility(explore)?.selected).toBe(true);
  expect(app.layout(explore)!.x).toBeGreaterThanOrEqual(24);
  const last = app.layout(library)!;
  expect(last.x + last.width).toBeLessThanOrEqual(390 - 32);
  expect(last.y + last.height).toBeLessThanOrEqual(780 - 32);
});

test("Android native tabs switch between Explore, Search and Library and follow Back", async () => {
  const app = await open("../App.tsx", {
    platform: "android",
    width: 390,
    height: 780,
    storage: LAUNCHED,
    safeArea: { top: 24, right: 32, bottom: 32, left: 24 },
    host: { params: { backend: "demo" } },
  });
  const bar = "id:phone-tabs";
  const props = () => app.nativeProps(bar)!.props as {
    items: { title: string; svg: string }[];
    selectedIndex: number;
  };
  expect(app.nativeProps(bar)?.name).toBe("nsh/tab-bar");
  expect(props().items.map((item) => item.title)).toEqual(["Explore", "Search", "Library"]);
  expect(props().items.every((item) => item.svg.startsWith("<svg"))).toBe(true);
  expect(props().selectedIndex).toBe(0);
  await app.nativeEvent(bar, "change", 1);
  await app.waitFor("label:Search music");
  expect(props().selectedIndex).toBe(1);
  await app.nativeEvent(bar, "change", 2);
  expect(props().selectedIndex).toBe(2);
  await app.waitFor("Late Trains");
  await app.press("role:button[Late Trains]");
  await app.waitFor("For the last ride home.");
  await app.back();
  await app.waitFor("Late Trains");
  expect(props().selectedIndex).toBe(2);
  // Pressing back at a non-Explore tab root returns to Explore.
  await app.back();
  expect(props().selectedIndex).toBe(0);
});

test("Android mini player keeps track and transport presses separate", async () => {
  const app = await open("../App.tsx", {
    platform: "android",
    width: 390,
    height: 780,
    storage: LAUNCHED,
    safeArea: { top: 24, right: 0, bottom: 24, left: 0 },
    host: { params: { backend: "demo" } },
  });
  await app.waitFor("role:header[Explore]");
  await app.press("role:button[Paper Lanterns, 2021 · The Quiet Fields]");
  await app.waitFor("role:button[Slow River, The Quiet Fields]");
  await app.press("role:button[Slow River, The Quiet Fields]");

  const mini = "id:mini-player";
  await app.waitFor(`${mini} >> role:button[Open Now Playing: Slow River]`);
  expect(app.layout(mini)?.height).toBe(62);
  for (const button of ["Pause", "Next"]) {
    const bounds = app.layout(`${mini} >> role:button[${button}]`)!;
    expect(bounds.width).toBe(44);
    expect(bounds.height).toBe(44);
  }
  await app.press(`${mini} >> role:button[Pause]`);
  await app.waitFor(`${mini} >> role:button[Play]`);
  expect(app.shows("id:phone-now-playing")).toBe(false);
  await app.press(`${mini} >> role:button[Next]`);
  await app.waitFor(`${mini} >> role:button[Open Now Playing: Window Seat]`);
  await app.press(`${mini} >> role:button[Open Now Playing: Window Seat]`);

  const sheet = "id:phone-now-playing";
  await app.waitFor(`${sheet} >> role:button[Close Now Playing]`);
  const close = app.layout(`${sheet} >> role:button[Close Now Playing]`)!;
  const lyrics = app.layout(`${sheet} >> role:button[Show lyrics]`)!;
  expect(close.y).toBeGreaterThanOrEqual(24);
  expect(lyrics.y + lyrics.height).toBeLessThanOrEqual(780 - 24);
  await app.press(`${sheet} >> role:button[Show lyrics]`);
  await app.waitFor("id:lyrics");
  await app.press(`${sheet} >> role:button[Hide lyrics]`);
  await app.waitFor("id:lyrics", { state: "gone" });
  await app.press(`${sheet} >> role:button[Audio quality: High]`);
  await app.press("role:menuitemradio[SQ Lossless FLAC]");
  await app.waitFor(`${sheet} >> role:button[Audio quality: Lossless]`);
  await app.back();
  await app.waitFor(sheet, { state: "gone" });
});

test("the phone player exposes sharing without desktop panels", async () => {
  const app = await open("../App.tsx", {
    platform: "android", width: 390, height: 780,
    storage: { ...LAUNCHED, "ui:locale": "en" },
    host: { params: { backend: "demo" } },
  });
  await app.waitFor("role:header[Explore]");
  await app.press("role:button[Paper Lanterns, 2021 · The Quiet Fields]");
  await app.waitFor("role:button[Slow River, The Quiet Fields]");
  await app.press("role:button[Slow River, The Quiet Fields]");
  const mini = "id:mini-player >> role:button[Open Now Playing: Slow River]";
  await app.waitFor(mini);
  await app.press(mini);
  const more = "role:button[More playback options]";
  await app.waitFor(more);
  await app.press(more);
  await app.waitFor("role:menuitem[Share song]");
  expect(app.shows("role:menuitemcheckbox[Mini player]")).toBe(false);
  expect(app.shows("role:menuitem[Create lyric poster]")).toBe(true);
  await app.back();
});

test("iOS system media session publishes a track, pauses and releases metadata", async () => {
  const app = await open("./fixtures/ios-media.tsx", { platform: "ios" });
  await app.waitFor("ios Song playing paused none null");
});
