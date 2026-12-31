import { expect, open, test } from "nsh/test";
import { desktop, LAUNCHED } from "./demo";

test("browser playback uses the demo without a native engine", async () => {
  const app = await open("../App.tsx", {
    platform: "web", width: 1280, height: 800,
    storage: { ...LAUNCHED, "ui:locale": "en" },
  });
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Search]");
  await app.type("label:Search music", "kites");
  await app.submit("label:Search music");
  await app.waitFor("role:button[Kites, The Quiet Fields]");
  await app.press("role:button[Kites, The Quiet Fields]");
  await app.waitFor("id:player >> role:button[Pause]");
  await app.press("id:player >> role:button[Pause]");
  await app.waitFor("id:player >> role:button[Play]");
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
