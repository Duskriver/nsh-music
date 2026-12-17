import { expect, test } from "nsh/test";
import { lyricPoster, songUrl } from "./share-content";

test("song links contain only public numeric IDs", () => {
  expect(songUrl("netease:track:12345")).toBe("https://music.163.com/song?id=12345");
  expect(songUrl("netease:track:42?token=abc")).toBeUndefined();
  expect(songUrl("demo:track:abc")).toBeUndefined();
});

test("lyric posters treat all metadata as plain text and bound very long lines", () => {
  const svg = lyricPoster("星空 & <sky>" + "雨".repeat(300), "<script>", "A & B");
  expect(svg).toContain("星空 &amp; &lt;sky&gt;");
  expect(svg).toContain("&lt;script&gt;");
  expect(svg).toContain("A &amp; B");
  expect(svg).toContain("…");
  expect(svg.includes("<script>")).toBe(false);
  expect(svg.includes("雨".repeat(20))).toBe(false);
});
