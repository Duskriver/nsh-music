// Now Playing: the cover large, what plays and the full transport, in a
// full-screen sheet over the app (Escape, back and the down chevron close it).
// With the lyrics on, they take the cover's place (narrow) or the room
// beside it (wide).

import { cleanup, createMotion, effect, platform, safeArea, safeAreaInsets, signal, View, windowSize } from "nsh";
import { Toolbar } from "nsh/base";
import { t } from "../../i18n";
import { coverColorsQuery } from "../../data/queries";
import { selectionHaptic } from "../../platform/haptics";
import { lyricsShown, nowPlayingOpen, setLyricsShown, setNowPlayingOpen } from "../../state/overlays";
import { hasTrack, isPlaying, trackArtwork, trackTitle } from "../../state/player";
import { lightEffect } from "../../state/visual";
import { phoneLayout } from "../layout";
import { PlayerActions } from "./actions";
import { LightMenu } from "./light-menu";
import { QualityMenu } from "./quality-menu";
import { LyricsView } from "./lyrics";
import { Cover, IconButton } from "../ui/controls";
import { AppSheet, SheetHandle } from "../ui/overlays";
import { titleBarArea } from "../ui/title-bar";
import { MusicLight } from "../ui/toolbar-fx";
import { animateLayoutOn, enter } from "../ui/motion";
import { LikeButton, NEW_COVER, NowPlayingSummary, PlayModeButton, SeekBar, TransportControls, VolumeControl } from "./parts";

function NowPlayingContent() {
  // A new track's cover settles in, as in the bar.
  const coverIn = createMotion();
  let shown = trackArtwork();
  effect(() => {
    const now = trackArtwork();
    if (now !== shown) void coverIn.play(NEW_COVER);
    shown = now;
  });
  cleanup(() => coverIn.stop());

  // The same colour as the desktop's player: the cover's.
  const colors = coverColorsQuery(trackArtwork);

  // Responsive: the cover takes what room the window leaves. Tall, it sits
  // above the rest; wide and short, beside it; with too little room for
  // either, it gives way and the words and controls stay.
  const usableSize = () => {
    const { width, height } = windowSize();
    if (platform.os !== "android") return { width, height };
    const { top, right, bottom, left } = safeArea();
    return { width: width - left - right, height: height - top - bottom };
  };
  const side = () => usableSize().width >= 640 && usableSize().height < 560;
  const coverSize = () => {
    const { width, height } = usableSize();
    // Room the top row, the words, the position, the controls and the gaps
    // take (stacked), or the top row and the margins (beside).
    const size = side() ? Math.min(height - 120, width * 0.38) : Math.min(width - 48, height - 400);
    const fitted = Math.min(320, Math.floor(size));
    return fitted < 96 ? 0 : fitted;
  };
  // The lyrics beside the cover and the controls, when there is room for
  // both; else the lyrics alone above the controls.
  const lyricsBeside = () => usableSize().width >= 880;
  const lyricsCover = () => {
    const fitted = Math.min(300, Math.floor(usableSize().height - 420));
    return fitted < 96 ? 0 : fitted;
  };
  // Rearranging (above / beside / no cover / the lyrics), it glides there.
  animateLayoutOn(() => `${side()}|${coverSize() > 0}|${lyricsShown()}|${lyricsBeside()}`);
  const cover = (size: number = coverSize()) => (
    <View style={coverIn.style}>
      <Cover src={trackArtwork()} size={size} class="rounded-2xl shadow-xl" />
    </View>
  );
  const details = () => (
    <>
      <View class="flex-row items-center gap-4" style={enter("fadeInUp", 140)}>
        <NowPlayingSummary large cover={0} />
        <LikeButton size={24} />
      </View>
      <View style={enter("fadeInUp", 200)}>
        <SeekBar quiet />
      </View>
      <View class="items-center" style={enter("fadeInUp", 260)}>
        <TransportControls large quiet />
      </View>
    </>
  );

  // Without the lyrics: the cover above the rest, or beside it.
  const coverLayout = () => (
    <If
      when={side()}
      else={
        <View class="min-h-0 flex-1 items-center justify-center gap-6 px-6 pb-8">
          {/* Opening, in layers: the cover grows in, then the words, the
              position and the controls rise one after another. */}
          <If when={coverSize() > 0}>
            <View style={enter("zoomIn", 60)}>{cover()}</View>
          </If>
          {/* The light leads here: the controls are quiet (thin, faint). */}
          <View class="w-full max-w-160 gap-6">{details()}</View>
        </View>
      }
    >
      {/* Wide and short: the cover beside the rest. */}
      <View class="min-h-0 flex-1 flex-row items-center justify-center gap-8 px-8 pb-6">
        <View style={enter("zoomIn", 60)}>{cover()}</View>
        <View class="min-w-0 max-w-140 flex-1 gap-5">{details()}</View>
      </View>
    </If>
  );

  return (
    <View class="flex-1 bg-sidebar pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)] pr-[env(safe-area-inset-right)]">
      {/* The music's light rises from the bottom of the page. */}
      <MusicLight effect={lightEffect()} colors={colors()} hasTrack={hasTrack()} playing={isPlaying()} reach={windowSize().height * 0.45} />
      {/* The top row starts under the window controls (the band the
          system's title bar had, which drags the window), its close button
          under the traffic lights' left end: clear of them, hover
          included, without a band of its own above it. */}
      <View
        class="z-10 flex-row items-center justify-between px-3"
        desktop={{ windowDrag: true }}
        style={{ paddingTop: titleBarArea().height > 0 ? titleBarArea().height : 16 }}
      >
        <IconButton name="chevronDown" label={t("player.closeNowPlaying")} short={t("nav.back")} size={24} onPress={() => setNowPlayingOpen(false)} />
        {/* The corner: the lyrics, the volume (always open here, nothing to
            reveal) and the light. */}
        <View class="flex-row items-center gap-1">
          <IconButton
            name="microphone"
            label={lyricsShown() ? t("player.lyrics.hide") : t("player.lyrics.show")}
            short={t("player.lyrics.label")}
            size={22}
            pressed={lyricsShown()}
            tinted
            hint
            onPress={() => setLyricsShown(!lyricsShown())}
          />
          <QualityMenu placement="bottom" />
          <If when={usableSize().width >= 520}>
            <VolumeControl quiet />
          </If>
          <LightMenu placement="bottom" size={22} />
          <PlayerActions />
        </View>
      </View>
      <If when={lyricsShown()} else={coverLayout()}>
        <If
          when={lyricsBeside()}
          else={
            // Narrow: the lyrics take the cover's place, over the controls;
            // a song with none keeps its cover there.
            <View class="min-h-0 flex-1 items-center gap-4 px-6 pb-8">
              <View class="min-h-0 w-full max-w-160 flex-1" style={enter("fadeInUp", 60)}>
                <LyricsView cover />
              </View>
              <View class="w-full max-w-160 gap-6">{details()}</View>
            </View>
          }
        >
          {/* Wide: the cover and the controls on the left, the lyrics on
              the right. */}
          <View class="min-h-0 flex-1 flex-row items-center justify-center gap-12 px-10 pb-8">
            <View class="w-90 shrink-0 items-center gap-6">
              <If when={lyricsCover() > 0}>
                <View style={enter("zoomIn", 60)}>{cover(lyricsCover())}</View>
              </If>
              <View class="w-full gap-6">{details()}</View>
            </View>
            <View class="h-full min-w-0 max-w-120 flex-1" style={enter("fadeInUp", 120)}>
              <LyricsView large />
            </View>
          </View>
        </If>
      </If>
    </View>
  );
}

function PhoneArtwork() {
  const size = signal(0);
  const coverIn = createMotion();
  let shown = trackArtwork();
  effect(() => {
    const artwork = trackArtwork();
    if (artwork !== shown) void coverIn.play(NEW_COVER);
    shown = artwork;
  });
  cleanup(() => coverIn.stop());
  return (
    <View
      class="min-h-0 min-w-0 flex-1 items-center justify-center"
      onLayout={({ bounds }) => size.set(Math.floor(Math.min(bounds.size.width, bounds.size.height, 360)))}
    >
      <If when={size() >= 80}>
        <View style={enter("zoomIn")}>
          <View style={coverIn.style}>
            <Cover src={trackArtwork()} size={size()} class="rounded-(--radius-panel) shadow-lg" />
          </View>
        </View>
      </If>
    </View>
  );
}

function PhoneNowPlaying() {
  const insets = safeAreaInsets();
  const colors = coverColorsQuery(trackArtwork);
  const wide = () => {
    const { width, height } = windowSize();
    const { top, right, bottom, left } = insets();
    return width - left - right >= 520 && height - top - bottom < 560;
  };
  animateLayoutOn(() => `${lyricsShown()}|${wide()}`);
  return (
    <View
      testID="phone-now-playing"
      class="flex-1 bg-sidebar"
      style={{ paddingTop: insets().top, paddingBottom: insets().bottom, paddingLeft: insets().left, paddingRight: insets().right }}
    >
      <MusicLight effect={lightEffect()} colors={colors()} hasTrack={hasTrack()} playing={isPlaying()} reach={windowSize().height * 0.4} strength={0.5} />
      <SheetHandle />
      <View class="shrink-0 flex-row items-center gap-2 px-3">
        <IconButton name="chevronDown" label={t("player.closeNowPlaying")} size={22} onPress={() => setNowPlayingOpen(false)} />
        <If when={lyricsShown()}>
          <NowPlayingSummary cover={36} />
          <LikeButton size={20} />
        </If>
        <If when={!lyricsShown()}><View class="flex-1" /></If>
        <PlayerActions />
      </View>
      <View class={`min-h-0 flex-1 px-6 pb-2 ${wide() ? "flex-row items-stretch gap-6" : "items-center gap-2"}`}>
        <View class={wide() ? "min-h-0 min-w-0 flex-1" : "min-h-0 w-full max-w-120 flex-1"}>
          <If when={lyricsShown()} else={<PhoneArtwork />}>
            <View class="min-h-0 flex-1" style={enter("fadeInUp")}>
              <LyricsView compact />
            </View>
          </If>
        </View>
        <View class={wide() ? "min-w-0 max-w-96 flex-1 justify-center gap-1" : "w-full max-w-96 shrink-0 gap-1"}>
          <If when={!lyricsShown()}>
            <View class="min-h-11 flex-row items-center gap-2" style={enter("fadeInUp")}>
              <NowPlayingSummary phoneTitle cover={0} />
              <LikeButton size={22} />
            </View>
          </If>
          <SeekBar quiet />
          <View class="items-center">
            <TransportControls phone large minimal quiet />
          </View>
          <Toolbar class="mt-1 items-center justify-around" accessibilityLabel={t("player.toolbar")}>
            <PlayModeButton size={22} />
            <IconButton
              name="microphone"
              label={lyricsShown() ? t("player.lyrics.hide") : t("player.lyrics.show")}
              size={22}
              pressed={lyricsShown()}
              tinted
              onPress={() => { selectionHaptic(); setLyricsShown(!lyricsShown()); }}
            />
            <QualityMenu placement="top" />
            <LightMenu placement="top" size={22} />
          </Toolbar>
        </View>
      </View>
    </View>
  );
}

/** Now Playing, open while the overlay store says so. */
export function NowPlayingSheet() {
  return (
    <AppSheet
      open={nowPlayingOpen()}
      onOpenChange={setNowPlayingOpen}
      side="bottom"
      full
      closeOnSwipe
      testID="now-playing"
      accessibilityLabel={phoneLayout() ? (trackTitle() || t("player.nothingPlaying")) : undefined}
    >
      <If when={phoneLayout()} else={<NowPlayingContent />}>
        <PhoneNowPlaying />
      </If>
    </AppSheet>
  );
}
