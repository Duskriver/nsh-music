import { Text, View } from "nsh";
import { currentWindow, Window } from "nsh/desktop";
import { lyricsQuery } from "../../data/queries";
import { t } from "../../i18n";
import { currentTrackUri, trackTitle } from "../../state/player";
import { IconButton } from "../ui/controls";
import { lyricClock, SungLine } from "./lyrics";
import { NowPlayingSummary, TransportControls } from "./parts";

function FloatingLyrics() {
  const query = lyricsQuery(currentTrackUri);
  const lyrics = () => {
    const entry = query();
    return entry?.uri === currentTrackUri() ? entry.lyrics : undefined;
  };
  const clock = lyricClock(lyrics);
  const line = () => lyrics()?.lines[clock.current()];
  const caption = () => {
    if (line()) return line()?.words;
    if (query.state() === "errored") return t("player.lyrics.error");
    if (lyrics()?.lines.length === 0) return t("player.lyrics.empty");
    return lyrics()?.synced === false ? lyrics()?.lines[0]?.words : trackTitle();
  };
  const style = "text-center text-xl font-semibold leading-normal line-clamp-2";
  return (
    <View class="min-w-0 flex-1 justify-center px-2" desktop={{ windowDrag: true }}>
      <If when={line()?.syllables?.length} else={<Text class={`${style} text-foreground`}>{caption()}</Text>}>
        <SungLine line={line()!} sung={clock.sung()} class={style} />
      </If>
    </View>
  );
}

function Panel(props: { lyrics: boolean }) {
  const win = currentWindow();
  return (
    <View class="flex-1 flex-row items-center gap-2 bg-background px-3" desktop={{ windowDrag: true }}>
      <If when={props.lyrics} else={(
        <>
          <NowPlayingSummary mini cover={44} />
          <TransportControls minimal quiet />
        </>
      )}>
        <FloatingLyrics />
      </If>
      <IconButton name="close" label={t("nav.closeWindow")} size={16} onPress={() => win.close()} />
    </View>
  );
}

export type PanelId = "floating-lyrics" | "mini-player";

export function togglePanel(id: PanelId) {
  const panel = Window.get(id);
  if (panel) return panel.close();
  const lyrics = id === "floating-lyrics";
  Window.open(() => <Panel lyrics={lyrics} />, {
    id,
    title: t(lyrics ? "player.actions.float" : "player.actions.mini"),
    kind: "panel", level: "floating", frame: "none", restoreBounds: true, closeOnEscape: true,
    defaultSize: lyrics ? { width: 600, height: 88 } : { width: 440, height: 76 },
    minSize: { width: lyrics ? 280 : 360, height: 72 },
  });
}
