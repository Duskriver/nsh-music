import { mkdir, readdir, unlink, writeFile } from "fs/promises";
import { Clipboard } from "nsh";
import * as desktop from "nsh/desktop";
import { homedir } from "os";
import { Share } from "nsh-extra";
import { lineAt, positionAt } from "../../backend/types";
import { loadLyrics } from "../../data/queries";
import { t } from "../../i18n";
import { announce } from "../../state/feedback";
import { currentTrackUri, player, trackArtist, trackTitle } from "../../state/player";
import { lyricPoster, songUrl } from "./share-content";

export async function shareSong() {
  const title = trackTitle();
  const text = [title, trackArtist()].filter(Boolean).join(" · ");
  const url = songUrl(currentTrackUri());
  if (await Share.available()) {
    await Share.show({ title, text, url });
    return;
  }
  const result = await Clipboard.writeText([text, url].filter(Boolean).join("\n"));
  announce(t(result === "failed" ? "player.actions.unavailable" : "player.actions.copied"));
}

export async function createPoster() {
  const uri = currentTrackUri();
  const title = trackTitle();
  const artist = trackArtist();
  const at = positionAt(player(), Date.now());
  const lyrics = await loadLyrics(uri, false);
  const words = lyrics.lines[lyrics.synced ? lineAt(lyrics, at) : 0]?.words;
  if (!words || words === "♪") return announce(t("player.actions.noLine"));
  const svg = lyricPoster(words, title, artist);
  // pickSavePath is present on newer NSH desktop hosts. The 0.9.0
  // release has the macOS share sheet and no native save dialog yet.
  const { pickSavePath } = desktop as typeof desktop & {
    pickSavePath?: (options: { fileName: string }) => Promise<string | null>;
  };
  if (desktop.isAvailable && pickSavePath) {
    const path = await pickSavePath({ fileName: "nsh-music.svg" });
    if (!path) return;
    await writeFile(path, svg);
    return announce(t("player.actions.saved"));
  }
  if (desktop.isAvailable && !(await Share.available())) {
    const path = `${homedir()}/nsh-music-${Date.now()}.svg`;
    await writeFile(path, svg);
    return announce(`${t("player.actions.saved")} · ${path}`);
  }
  // A recipient may read the file after the chooser closes. Prune old
  // exports on the next share, leaving recent files alone.
  const dir = "${dataDir}/lyric-posters";
  await mkdir(dir, { recursive: true });
  const now = Date.now();
  for (const name of await readdir(dir)) {
    if (/^\d+\.svg$/.test(name) && now - parseInt(name, 10) > 86400000) {
      await unlink(`${dir}/${name}`).catch(() => {});
    }
  }
  const file = `${dir}/${now}.svg`;
  await writeFile(file, svg);
  await Share.show({ title, files: [file] });
}
