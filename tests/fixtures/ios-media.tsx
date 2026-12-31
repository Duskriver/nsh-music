import { MediaSession, mount, Text, platform } from "nsh";
import { iosMediaSession } from "../../src/platform/media";

mount(() => {
  const controls = iosMediaSession(MediaSession, { play() {}, pause() {} });
  const track = { title: "Song", artist: "Artist", album: "Album", artwork: "", durationMs: 1000, playing: true, positionMs: 0 };
  controls.update(track);
  const first = [platform.os, MediaSession.metadata?.title, MediaSession.playbackState];
  controls.update({ ...track, playing: false });
  const pause = MediaSession.playbackState;
  controls.clear();
  return <Text>{[...first, pause, MediaSession.playbackState, String(MediaSession.metadata)].join(" ")}</Text>;
});
