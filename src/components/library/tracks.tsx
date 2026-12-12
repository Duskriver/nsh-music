// Track lists: the header row and one track's row. A row is used in a
// recycling `List`, so it reads its track where it is used and keeps no
// state of its own.

import { computed, Text, untracked, View } from "nsh";
import { t } from "../../i18n";
import { clock, type Track } from "../../backend/types";
import { isCurrentTrack, isPlaying } from "../../state/player";
import { PHONE_TRACK_COVER, phoneLayout, phoneTrackHeightClass } from "../layout";
import { Cover, Digits, LAYER, focusRing, keyRing, Pressable, terminal } from "../ui/controls";
import type { ListKeys } from "../ui/list-keys";
import { PlayingBars } from "../ui/playing";
import { Icon } from "../ui/icons";
import { listItemEntrance, type ListWave, WAVE } from "../ui/motion";

/** The header row above a track list. */
export function TrackHeader(props: { showAlbum: boolean }) {
  if (terminal) return <View class="hidden" />;
  return (
    <If when={!phoneLayout()}>
      <View class="flex-row items-center">
      <View class="mx-3 mb-1 h-8 min-w-0 flex-1 flex-row items-center gap-3 border-b border-border/60 px-3">
        {/* The number column has no heading; "Title" starts where the covers
            do, so the cover column and the title share one left edge. It
            spans the row's cover and its gap (48 pt) and the title's share,
            so the shares match the row's and "Album" is over the albums. */}
        <View class="w-6" />
        <Text class="flex-1 text-[11px] font-medium uppercase tracking-wider text-muted-foreground" style={{ flexBasis: 48 }}>
          {t("collection.trackHeader.title")}
        </Text>
        <If when={props.showAlbum}>
          <Text class="flex-1 text-[11px] font-medium uppercase tracking-wider text-muted-foreground">{t("collection.trackHeader.album")}</Text>
        </If>
        <View class="w-12 items-end">
          <Icon name="clock" size={14} color="muted-foreground" />
        </View>
      </View>
      </View>
    </If>
  );
}

/** One track: its number (or a mark while it is the one loaded), cover,
 * title and artists, album and length. */
export function TrackRow(props: {
  track: Track | undefined;
  number: number;
  showAlbum: boolean;
  /** Album tracks use their sequence number in place of the artwork on phones. */
  albumOrder?: boolean;
  /** What the second line says: the artists (default), or the album where
   * every row has the same artist (an artist's page), which would only
   * repeat down the list. */
  secondary?: "artists" | "album";
  disabled?: boolean;
  /** A shorter row. On desktop it drops the cover and puts artists beside the title. */
  compact?: boolean;
  /** The list's wave: the row comes in with it each time the page is
   * entered, and on its own when it is scrolled into view. */
  wave?: ListWave;
  /** Its list's keyboard: the row is no stop of Tab then, and shows the
   * list's highlight. */
  keys?: ListKeys;
  onPress: () => void;
}) {
  // The row slides in from the right, its cover flips open and its words
  // slide in after it, each on a timeline of its own, once per track per
  // entry. Made here, once, and bound as plain values: the row
  // re-reads its style whenever any of its props changes (`selected` follows
  // every player update), and a motion made in that binding would play
  // again each time.
  const entrance = untracked(() =>
    listItemEntrance({
      wave: props.wave,
      key: () => (props.track ? props.track.uid + props.track.uri : ""),
      index: () => props.number,
      axis: "translateX",
      turns: WAVE.rows,
    }),
  );
  const current = computed(() => isCurrentTrack(props.track?.uri ?? ""));
  const playing = computed(() => current() && isPlaying());
  const label = () => (props.track ? `${props.track.name}, ${props.track.artists}` : "");
  const keyed = computed(() => props.keys?.isActive(() => props.number) ?? false);
  const unplayable = computed(() => !!props.track && !props.track.playable);
  const explicit = computed(() => !!props.track?.explicit && !terminal);
  const inline = () => terminal || (!phoneLayout() && props.compact);
  const column = () => inline() ? "min-w-0 flex-1" : "";
  const playback = (
    <Pressable
      focusable={!props.keys}
      accessibilityLabel={label()}
      selected={current()}
      disabled={props.disabled ?? false}
      onPress={() => {
        props.keys?.pressed(props.number);
        props.onPress();
      }}
      class={`min-w-0 flex-1 ${
        terminal
          ? "flex-row gap-2 px-1 focus:bg-muted selected:bg-muted"
          : `group ${phoneLayout() ? `${phoneTrackHeightClass(!!props.compact)} px-4` : `mx-3 ${props.compact ? "h-9" : "h-12"} px-3 hover:bg-row-hover`} flex-row items-center gap-3 rounded-(--radius) transition-colors duration-150 ease-out active:bg-muted selected:bg-row-hover disabled:opacity-50 motion-reduce:transition-none ${focusRing}`
      } ${keyed() ? keyRing : ""}`}
      classList={{ "opacity-45": unplayable() }}
    >
      <If when={!phoneLayout()}>
        <View class="w-6 items-end">
          <If
            when={current()}
            else={
              <View class="relative items-end justify-center">
                <Text class={`text-xs tabular-nums text-muted-foreground ${LAYER} group-hover:opacity-0 group-hover:-translate-y-1`}>
                  {props.number + 1}
                </Text>
                <If when={!terminal}>
                  <View class={`absolute right-0 opacity-0 scale-50 ${LAYER} group-hover:opacity-100 group-hover:scale-100 group-active:scale-90`}>
                    <Icon name="play" size={12} color="foreground" />
                  </View>
                </If>
              </View>
            }
          >
            <PlayingBars playing={playing()} />
          </If>
        </View>
      </If>
      <If when={phoneLayout() && props.albumOrder}>
        <View class="w-6 items-center">
          <If
            when={current()}
            else={<Text class="text-center text-xs tabular-nums text-muted-foreground">{props.number + 1}</Text>}
          >
            <PlayingBars playing={playing()} size={12} />
          </If>
        </View>
      </If>
      <If when={phoneLayout() ? !props.albumOrder : !props.compact}>
        <View style={entrance.cover}>
          <Cover src={props.track?.image ?? ""} size={phoneLayout() ? (props.compact ? 36 : PHONE_TRACK_COVER) : 36} fallback="music" class={phoneLayout() ? "" : "rounded-sm"} />
        </View>
      </If>
      <View class={inline() ? "min-w-0 flex-1 flex-row items-center gap-3" : "min-w-0 flex-1 gap-0.5"} style={entrance.text}>
        <Text class={`line-clamp-1 text-sm ${phoneLayout() && current() ? "text-primary" : "text-foreground"} ${column()} ${current() ? "font-semibold" : "font-medium"}`}>{props.track?.name ?? ""}</Text>
        <View class={`flex-row items-center gap-1.5 ${column()}`}>
          <If when={explicit()}>
            <Text accessibilityLabel={t("collection.explicit")} class="rounded-sm bg-muted-foreground px-1 text-[9px] font-bold text-background">
              E
            </Text>
          </If>
          <Text class="line-clamp-1 flex-1 text-xs text-muted-foreground">
            {/* Never an empty second line: the album where asked, else (or when
                the album is unknown, as for an artist's top tracks) the artists. */}
            {(props.secondary === "album" && props.track?.album ? props.track.album : props.track?.artists || props.track?.album) ?? ""}
          </Text>
        </View>
      </View>
      <If when={props.showAlbum}>
        <Text class="line-clamp-1 min-w-0 flex-1 text-xs text-muted-foreground">{props.track?.album ?? ""}</Text>
      </If>
      <If when={phoneLayout() && !props.albumOrder && current()}>
        <PlayingBars playing={playing()} size={12} />
      </If>
      <Digits class="w-12 text-right text-xs text-muted-foreground">{props.track ? clock(props.track.durationMs) : ""}</Digits>
    </Pressable>
  );
  return (
    <View class="flex-row items-center" style={entrance.style}>
      {playback}
    </View>
  );
}
