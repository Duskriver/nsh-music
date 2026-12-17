import { expect, test } from "nsh/test";
import { desktop } from "./demo";

const more = "role:button[More playback options]";

async function nowPlaying() {
  const app = await desktop();
  await app.waitFor("Good evening, Ada");
  await app.press("role:button[Paper Lanterns]");
  await app.waitFor("role:button[Slow River, The Quiet Fields]");
  await app.press("role:button[Slow River, The Quiet Fields]");
  await app.waitFor("id:player >> role:button[Pause]");
  await app.press("id:player >> role:button[Lyrics]");
  await app.waitFor("id:lyric-now");
  await app.press(more);
  return app;
}

test("player actions offer sharing and let the user opt into an awake display", async () => {
  const app = await nowPlaying();
  await app.waitFor("role:menuitem[Share song]");
  expect(app.shows("role:menuitem[Create lyric poster]")).toBe(true);
  await app.press("role:menuitemcheckbox[Keep screen on during lyrics]");
  await app.waitFor(more);
  await app.press("role:button[Hide lyrics]");
  await app.waitFor("role:button[Show lyrics]");
});

test("player panels open independently and close without closing Now Playing", async () => {
  const app = await nowPlaying();
  for (const [label, id] of [["Floating lyrics", "floating-lyrics"], ["Mini player", "mini-player"]]) {
    const option = `role:menuitemcheckbox[${label}]`;
    await app.waitFor(option);
    await app.press(option);
    const panel = app.window(id);
    await app.waitUntil(() => !!panel.state()?.visible);
    await app.wait(300);
    await app.press(more);
    await app.waitFor(option);
    expect(app.accessibility(option)?.checked).toBe("true");
    await app.press(option);
    await app.waitUntil(() => panel.state() === null);
    await app.wait(300);
    await app.waitFor(more);
    if (id === "floating-lyrics") await app.press(more);
  }
}, 60_000);
