import { expect, open, test } from "nsh/test";
import { collection } from "../src/backend/fixtures";
import { sortTracks } from "../src/components/library/track-sort";
import { desktop, LAUNCHED } from "./demo";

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
