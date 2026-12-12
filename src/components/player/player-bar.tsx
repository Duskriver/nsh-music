// The player as each shell shows it: the desktop's bar, the phone's mini
// player and the terminal's status rows. All are made of `parts.tsx`.

import { signal, Text, token, View, windowSize } from "nsh";
import { Toolbar } from "nsh/base";
import { t } from "../../i18n";
import { nowPlayingOpen, openLyrics, setShortcutsOpen } from "../../state/overlays";
import { canNext, controlsEnabled, hasTrack, isPlaying, next, positionFill, toggle, trackArtist, trackArtwork, trackTitle } from "../../state/player";
import { ready } from "../../state/session";
import { roomEnabled } from "../../state/room";
import { IconButton, PlayButton } from "../ui/controls";
import { DevicePicker } from "../room/device-picker";
import { coverColorsQuery } from "../../data/queries";
import { alpha, tint, vivid } from "../../state/tint";
import { lightEffect } from "../../state/visual";
import { LightMenu } from "./light-menu";
import { QualityMenu } from "./quality-menu";
import { PlayerGlass } from "../ui/toolbar-fx";
import { Region } from "../ui/regions";
import { barSize } from "../layout";
import { enter, listScrolling } from "../ui/motion";
import { LikeButton, NowPlayingSummary, SeekBar, TransportControls, VolumeControl } from "./parts";

/** The desktop's bar: what plays, the transport over the position, the
 * volume, in a flat pill floating over the pages; it rises in. */
export function PlayerBar() {
  // The light takes the cover's color (the theme's primary until it is known).
  const colors = coverColorsQuery(trackArtwork);
  // Too narrow for the play mode button beside the rest.
  const tiny = () => windowSize().width < 560;
  const stacked = () => barSize() === "stacked";
  return (
    <View style={enter("fadeInUp", 120)}>
    <View class={`shadow-xl ${stacked() ? "rounded-[36px]" : "rounded-full"}`}>
    {/* One stop of Tab, Left and Right between its buttons (the position
        and the volume are stops of their own). */}
    <Region.Provider value={{ name: "player" }}>
    <Toolbar accessibilityLabel={t("player.toolbar")}>
    <PlayerGlass
      effect={lightEffect()}
      colors={colors()}
      hasTrack={hasTrack()}
      playing={isPlaying()}
      testID="player"
      radius={stacked() ? 36 : undefined}
      // The toolbar around it lays it out in a row: it takes the row's width.
      class={stacked() ? "flex-1 gap-2 rounded-[36px] px-3.5 pb-2.5 pt-3.5" : "h-18 flex-1 flex-row items-center justify-between gap-4 rounded-full pl-3.5 pr-5"}
    >
      <If
        when={barSize() === "full"}
        else={
          <If
            when={stacked()}
            else={
              // Compact (a middle width): one row, left and right: what plays
              // and Like take the room on the left; the transport and the
              // light's menu sit on the right. No position or volume (Now
              // Playing has both).
              <>
                <View class="min-w-0 flex-1 flex-row items-center gap-2">
                  <NowPlayingSummary openable round cover={44} />
                  <LikeButton />
                </View>
                <TransportControls quiet />
                <DevicePicker />
                <LightMenu placement="top" />
              </>
            }
          >
          {/* Stacked (a narrow window): taller, in two rows, so nothing
              runs out of the pill. Above, what plays (its words centred
              between the cover and Like); below, the transport, centred,
              the light's menu at the end. No volume or position. */}
          <>
            <View class="h-11 flex-row items-center gap-2">
              <NowPlayingSummary openable round center cover={44} />
              <LikeButton />
            </View>
            <View class="h-10 flex-row items-center">
              <View class="w-9"><DevicePicker /></View>
              <View class="min-w-0 flex-1 items-center">
                <TransportControls quiet minimal={tiny()} />
              </View>
              <View class="w-9 items-end">
                <LightMenu placement="top" />
              </View>
            </View>
          </>
          </If>
        }
      >
        <View class={`${roomEnabled() ? "w-[28%]" : "w-1/4"} min-w-0 flex-row items-center gap-2`}>
          {/* A smaller round cover, concentric with the pill: 14pt from its
              edge on every side (72 = 44 + 2 × 14). */}
          <NowPlayingSummary openable round cover={44} />
          <LikeButton />
          <DevicePicker />
        </View>
        <View class="max-w-180 flex-1 items-center gap-1">
          <TransportControls quiet />
          <SeekBar inline quiet />
        </View>
        <View class="w-1/4 flex-row items-center justify-end gap-1 pr-2">
          {/* The lyrics (in Now Playing); the volume always shows its slider
              here, balancing what plays on the left; the light's menu at the
              very end. */}
          <IconButton name="microphone" label={t("player.lyrics.label")} hint disabled={!hasTrack()} onPress={openLyrics} />
          <QualityMenu placement="top" />
          <VolumeControl quiet />
          <LightMenu placement="top" />
        </View>
      </If>
    </PlayerGlass>
    </Toolbar>
    </Region.Provider>
    </View>
    </View>
  );
}

export const MINI_PLAYER_HEIGHT = 62;
export const MINI_PLAYER_GAP = 8;

/** The phone's floating track summary and two independent transport buttons. */
export const miniPlayerShown = () => hasTrack() || roomEnabled();

export function MiniPlayer() {
  return <If when={miniPlayerShown()}><MiniPlayerCard /></If>;
}

function MiniPlayerCard() {
  const colors = coverColorsQuery(trackArtwork);
  const barWidth = signal(0);
  const entrance = enter("fadeInUp");
  return (
    <View
      class="shrink-0 rounded-(--radius-mini-player) shadow-lg"
      style={{
        ...entrance,
        marginBottom: MINI_PLAYER_GAP,
        marginLeft: "calc(env(safe-area-inset-left) + 8px)",
        marginRight: "calc(env(safe-area-inset-right) + 8px)",
      }}
      onLayout={(e) => barWidth.set(e.bounds.size.width)}
    >
      <View class="overflow-hidden rounded-(--radius-mini-player)" style={{ height: MINI_PLAYER_HEIGHT }}>
        <PlayerGlass
          effect={lightEffect()}
          colors={colors()}
          hasTrack={hasTrack()}
          playing={isPlaying() && !nowPlayingOpen() && !listScrolling()}
          radius={Number(token("radius-mini-player"))}
          testID="mini-player"
          class="flex-1 flex-row items-center gap-1 pl-2 pr-1.5"
        >
          <NowPlayingSummary openable mini cover={42} />
          <DevicePicker />
          <PlayButton quiet playing={isPlaying()} size={44} disabled={!hasTrack() || !ready()} onPress={toggle} />
          <IconButton
            name="skipForward"
            label={t("player.next")}
            size={18}
            touchSize={44}
            disabled={!controlsEnabled() || !canNext()}
            onPress={next}
          />
          <View class="pointer-events-none absolute inset-x-0 bottom-0 h-0.5 overflow-hidden bg-foreground/10">
            <View
              class="absolute inset-0"
              style={{
                backgroundColor: alpha(vivid(colors()[0] ?? "") ?? tint(), 0.8),
                opacity: barWidth() > 0 ? 1 : 0,
                translate: positionFill.mul(barWidth()).sub(barWidth()),
              }}
            />
          </View>
        </PlayerGlass>
      </View>
    </View>
  );
}

/** The terminal's player: one title row and two rows of controls. */
export function TerminalPlayer() {
  // Below 56 columns the title can shrink, but the transport labels would wrap.
  const narrow = () => windowSize().width < 56 * 8;
  return (
    <View class="shrink-0 border-t border-border bg-player" testID="player">
      <Toolbar class="min-w-0 items-center px-2" accessibilityLabel={t("player.toolbar")}>
        <Text class="min-w-0 flex-1 line-clamp-1 font-bold text-foreground">
          {trackTitle() ? [trackTitle(), trackArtist()].filter(Boolean).join(" · ") : t("player.nothingPlaying")}
        </Text>
        <LikeButton />
        <If when={narrow()}><DevicePicker /></If>
        <IconButton name="microphone" label={t("player.lyrics.label")} disabled={!hasTrack()} onPress={openLyrics} />
        <IconButton name="info" label={t("dialogs.shortcuts.title")} short="?" onPress={() => setShortcutsOpen(true)} />
      </Toolbar>
      <Region.Provider value={{ name: "player" }}>
        <Toolbar class="items-center" accessibilityLabel={t("player.playback")}>
          <TransportControls />
          <View class="flex-1" />
          <If when={!narrow()}><DevicePicker /></If>
          <QualityMenu placement="top" />
        </Toolbar>
      </Region.Provider>
      <View class="flex-row items-center gap-2 px-2">
        <View class="min-w-0 flex-1">
          <SeekBar inline />
        </View>
        <VolumeControl />
      </View>
    </View>
  );
}
