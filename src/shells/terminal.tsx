// The terminal's shell: a library panel or drawer, a page, and the player
// above NSH's status line.

import { cleanup, effect, keymap, Text, View, windowSize } from "nsh";
import { t } from "../i18n";
import { Sidebar } from "../components/library/sidebar";
import { LyricsView } from "../components/player/lyrics";
import { TerminalPlayer } from "../components/player/player-bar";
import { IconButton } from "../components/ui/controls";
import { Region } from "../components/ui/regions";
import { drawerOpen, nowPlayingOpen, setDrawerOpen, setNowPlayingOpen } from "../state/overlays";
import { player } from "../state/player";
import { MainStack } from "./main";

export function TerminalShell() {
  const wide = () => windowSize().width >= 640; // 80 columns at the default scale.
  const libraryShown = () => !wide() && drawerOpen();
  const lyricsShown = () => nowPlayingOpen();
  const pageShown = () => !libraryShown() && !lyricsShown();
  effect(() => {
    if (wide()) setDrawerOpen(false);
  });
  effect(() => {
    if (pageShown()) return;
    cleanup(keymap.bind("escape", () => {
      if (lyricsShown()) setNowPlayingOpen(false);
      else setDrawerOpen(false);
    }));
  });
  return (
    <View class="flex-1">
      <View class="min-h-0 flex-1 flex-row gap-1">
        <If when={wide() && !lyricsShown()}>
          <View class="w-1/4 min-w-0 max-w-64 border-r border-border">
            <Sidebar />
          </View>
        </If>
        <View class={pageShown() ? "min-h-0 min-w-0 flex-1" : "hidden"}>
          <If when={!wide()}>
            <Region.Provider value={{ name: "sidebar", when: pageShown }}>
              <View class="flex-row border-b border-border">
                <IconButton name="library" label={t("nav.library")} onPress={() => setDrawerOpen(true)} />
              </View>
            </Region.Provider>
          </If>
          <MainStack class="min-w-0 overflow-hidden" />
        </View>
        <If when={libraryShown() && !lyricsShown()}>
          <View class="min-h-0 flex-1" testID="drawer">
            <TerminalPanelHeader title={t("nav.library")} onClose={() => setDrawerOpen(false)} />
            <Sidebar />
          </View>
        </If>
        <If when={lyricsShown()}>
          <View class="min-h-0 flex-1" testID="now-playing">
            <TerminalPanelHeader title={player().title || t("player.lyrics.label")} onClose={() => setNowPlayingOpen(false)} />
            <LyricsView />
          </View>
        </If>
      </View>
      <TerminalPlayer />
      {/* NSH's tooltips and toasts share the last cell row. */}
      <View class="h-4 shrink-0" />
    </View>
  );
}

function TerminalPanelHeader(props: { title: string; onClose: () => void }) {
  return (
    <View class="flex-row items-center border-b border-border px-2">
      <Text role="header" class="min-w-0 flex-1 line-clamp-1 font-bold text-foreground">{props.title}</Text>
      <IconButton name="close" label={t("account.close")} onPress={props.onClose} />
    </View>
  );
}
