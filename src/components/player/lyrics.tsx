// The lyrics in Now Playing: the song's lines, the one sung now bright and
// kept in view as the song moves on, the ones sung already faded. Pressing a
// line plays from it. Lyrics with no times show as plain words, all alike.
// With none, the cover can keep their place (`cover`).

import { cleanup, computed, effect, lifecycle, linkedSignal, List, type ListRef, reduceMotion, signal, Text, untracked, View } from "nsh";
import * as Native from "nsh-music/native";
import { announce } from "../../state/feedback";
import { lyricsShown, nowPlayingOpen } from "../../state/overlays";
import { t } from "../../i18n";
import { lineAt, type LyricLine, type Lyrics, positionAt } from "../../backend/types";
import { lyricsQuery } from "../../data/queries";
import { controlsEnabled, currentTrackUri, isPlaying, player, seek, trackArtwork } from "../../state/player";
import { Cover, focusRing, keyRing, Pressable, terminal } from "../ui/controls";
import { ErrorState, Spinner } from "../ui/feedback";
import { createListGroup, createListKeys, KEYS_VIEWABILITY } from "../ui/list-keys";
import { enter } from "../ui/motion";

/** How long the lyrics leave the scroll alone after the user scrolls them. */
const HOLD_MS = 4000;
/** How long the scroll events after the lyrics' own scroll are theirs. */
const OWN_SCROLL_MS = 900;
/** Where the line sung now sits: a little above the middle. */
const VIEW_POSITION = 0.4;

/** A quiet sentence in the lyrics' place. */
function Note(props: { text: string }) {
  return (
    <View class="flex-1 items-center justify-center px-6">
      <Text class="text-center text-lg font-bold text-muted-foreground">{props.text}</Text>
    </View>
  );
}

/** The largest a cover in the lyrics' place grows. */
const COVER_MAX = 320;
/** Below this there is no room for a cover: the note alone. */
const COVER_MIN = 96;
/** Room the note under the cover takes, with its gap and margins. */
const CAPTION = 60;

/** No lyrics to show: the cover of what plays in their place, as large as
 * the room allows, the note quietly under it; the note alone without a
 * cover, without room for one, or in a terminal. */
function NoLyrics(props: { text: string; cover?: boolean }) {
  const room = signal({ width: 0, height: 0 });
  const size = () => {
    const { width, height } = room();
    const fitted = Math.floor(Math.min(COVER_MAX, width - 16, height - CAPTION));
    return fitted < COVER_MIN ? 0 : fitted;
  };
  const shown = () => !!props.cover && !terminal && !!trackArtwork() && size() > 0;
  return (
    <View class="flex-1" onLayout={(e) => room.set({ width: e.bounds.size.width, height: e.bounds.size.height })}>
      <If when={shown()} else={<Note text={props.text} />}>
        <View class="flex-1 items-center justify-center gap-4 px-6" testID="lyrics-cover" style={enter("zoomIn", 60)}>
          <Cover src={trackArtwork()} size={size()} class="rounded-2xl shadow-xl" />
          <Text class="text-center text-sm font-semibold text-muted-foreground">{props.text}</Text>
        </View>
      </If>
    </View>
  );
}

/** The lyrics of what plays, in every state: none while nothing
 * plays, a spinner while they load, Retry when they don't, a note when the
 * song has none. `large`: a wide window's size. `cover`: the cover in the
 * lyrics' place when there are none (where it shows nowhere else). */
export function LyricsView(props: { large?: boolean; cover?: boolean; compact?: boolean }) {
  const track = currentTrackUri;
  const query = lyricsQuery(track);
  // Only the lyrics of this track: the query keeps the last track's while it
  // loads the next.
  const lyrics = (): Lyrics | undefined => {
    const loaded = query();
    return loaded && loaded.uri === track() ? loaded.lyrics : undefined;
  };
  const failed = () => lyrics() === undefined && query.state() === "errored";
  return (
    <View class="min-h-0 flex-1" testID="lyrics">
      <If when={track()} else={<NoLyrics text={t("player.lyrics.idle")} cover={props.cover} />}>
        <If
          when={lyrics()}
          else={
            <If
              when={failed()}
              else={
                <View class="flex-1 items-center justify-center">
                  <Spinner label={t("player.lyrics.loading")} />
                </View>
              }
            >
              <View class="flex-1 justify-center">
                <ErrorState message={t("player.lyrics.error")} onRetry={query.refetch} />
              </View>
            </If>
          }
        >
          {(l) => (
            <If when={l().lines.length > 0} else={<NoLyrics text={t("player.lyrics.empty")} cover={props.cover} />}>
              <LyricLines lyrics={l()} large={props.large} compact={props.compact} />
            </If>
          )}
        </If>
      </If>
    </View>
  );
}

export const keepLyricsAwake = signal(false);

function watchDisplay() {
  effect(() => {
    if (!keepLyricsAwake() || !nowPlayingOpen() || !lyricsShown() || !isPlaying() || lifecycle() !== "active") return;
    let cancelled = false;
    let release: (() => void) | undefined;
    const failed = () => {
      keepLyricsAwake.set(false);
      announce(t("player.actions.unavailable"));
    };
    void (async () => {
      if (Native.Version.api() < 5) return failed();
      const guard = await Native.LyricsDisplay.acquire();
      if (cancelled) guard.dispose();
      else release = () => guard.dispose();
    })().catch(() => { if (!cancelled) failed(); });
    cleanup(() => {
      cancelled = true;
      try { release?.(); } catch { failed(); }
    });
  });
}

export function lyricClock(read: () => Lyrics | undefined) {
  const timingKey = computed(() => {
    const p = player();
    return `${p.trackUri}|${p.positionMs}|${p.at}|${p.playing}|${Boolean(p.buffering)}|${p.durationMs}`;
  });
  // Reset on new lyrics or a seek. Between those changes, a timer advances
  // the sample only at the next line or syllable, never on a display frame.
  const sample = linkedSignal(() => {
    timingKey();
    read();
    return Date.now();
  });
  const frame = computed(() => {
    const lyrics = read();
    timingKey();
    const p = untracked(player);
    const at = positionAt(p, sample());
    const index = lyrics ? lineAt(lyrics, at) : -1;
    let length = 0;
    let next = lyrics?.lines[index + 1]?.startMs ?? Infinity;
    for (const part of lyrics?.lines[index]?.syllables ?? []) {
      if (part.startMs > at) {
        next = Math.min(next, part.startMs);
        break;
      }
      length += part.text.length;
    }
    const running = lyrics?.synced && p.playing && !p.buffering && Number.isFinite(next)
      && (!p.durationMs || next <= p.durationMs);
    return { index, length, delay: running ? Math.max(16, next - at + 5) : null };
  });
  effect(() => {
    const { delay } = frame();
    if (delay === null) return;
    const timer = setTimeout(() => sample.set(Date.now()), delay);
    cleanup(() => clearTimeout(timer));
  });
  return { current: computed(() => frame().index), sung: computed(() => frame().length) };
}

export function SungLine(props: { line: LyricLine; sung: number; class: string }) {
  return (
    <Text class={props.class}>
      <Text class="text-primary">{props.line.words.slice(0, props.sung)}</Text>
      <Text class="text-muted-foreground">{props.line.words.slice(props.sung)}</Text>
    </Text>
  );
}

function LyricLines(props: { lyrics: Lyrics; large?: boolean; compact?: boolean }) {
  watchDisplay();
  const { current, sung } = lyricClock(() => props.lyrics);

  // The line sung now stays in view, gliding there as it changes; new
  // lyrics start there at once. Scrolled by hand, they stay where the user
  // put them for a while.
  let list: ListRef | undefined;
  const mounted = signal(false);
  let shown: Lyrics | null = null;
  let heldUntil = 0;
  let ownUntil = 0;
  effect(() => {
    const index = current();
    const lyrics = props.lyrics;
    if (!mounted() || !list) return;
    const fresh = lyrics !== shown;
    shown = lyrics;
    if (!fresh && Date.now() < heldUntil) return;
    ownUntil = Date.now() + OWN_SCROLL_MS;
    list.scrollToIndex({ index: Math.max(0, index), animated: !terminal && !fresh && !untracked(reduceMotion), viewPosition: VIEW_POSITION });
  });
  const hold = () => {
    if (Date.now() > ownUntil) heldUntil = Date.now() + HOLD_MS;
  };
  const canSeek = () => props.lyrics.synced && controlsEnabled();
  const seekLine = (index: number) => {
    const line = props.lyrics.lines[index];
    if (line && canSeek()) seek(line.startMs);
  };
  const keys = terminal ? createListKeys({
    count: () => props.lyrics.lines.length,
    group: createListGroup({ region: "main" }),
    start: current,
    activate: seekLine,
  }) : undefined;

  // Read, not shouted: a size a little over the title's line, semibold.
  const size = () => (props.large ? "text-xl" : "text-lg");
  const tone = (index: number) => {
    if (!props.lyrics.synced) return "text-foreground";
    const now = current();
    if (props.compact) return index === now ? "text-foreground font-bold" : "text-muted-foreground";
    if (index === now) return "text-foreground";
    // The line sung now stands out: the rest step well back, the lines
    // still to come less than the ones sung already.
    return index < now ? "text-foreground opacity-25 hover:opacity-60" : "text-foreground opacity-40 hover:opacity-80";
  };
  return (
    <List
      each={props.lyrics.lines}
      keyExtractor={(_, index) => String(index)}
      estimatedItemSize={terminal ? 16 : props.compact ? 44 : props.large ? 40 : 36}
      ref={(node) => {
        list = node;
        keys?.ref(node);
        mounted.set(true);
      }}
      focusable={keys?.focusable()}
      onFocus={keys?.onFocus}
      onBlur={keys?.onBlur}
      viewabilityConfig={keys ? KEYS_VIEWABILITY : undefined}
      onViewableItemsChange={keys?.onViewableItemsChange}
      onScroll={hold}
      onScrollDragStart={() => (heldUntil = Date.now() + HOLD_MS)}
      scrollEventThrottle={100}
      scrollbar={false}
      class="flex-1"
      contentClass="px-3"
      header={terminal ? undefined : () => <View class={props.compact ? "h-4" : "h-16"} />}
      footer={() => (
        <View class={terminal ? "px-1" : props.compact ? "gap-2 px-3 pb-24 pt-4" : "gap-2 px-3 pb-40 pt-8"}>
          <If when={props.lyrics.provider}>
            <Text class="text-xs text-muted-foreground">{t("player.lyrics.providedBy", { provider: props.lyrics.provider })}</Text>
          </If>
        </View>
      )}
    >
      {(line, index) => (
        <Pressable
          focusable={!keys}
          accessibilityLabel={line()?.words ?? ""}
          selected={props.lyrics.synced && index() === current()}
          testID={props.lyrics.synced && index() === current() ? "lyric-now" : undefined}
          disabled={!canSeek()}
          onPress={() => {
            keys?.pressed(index());
            seekLine(index());
          }}
          class={terminal ? `px-1 selected:bg-secondary ${keys?.isActive(index()) ? keyRing : ""}` : `${props.compact ? "min-h-11 justify-center active:bg-foreground/10 " : ""}rounded-(--radius) px-3 py-1.5 transition duration-200 ease-out hover:bg-foreground/5 disabled:hover:bg-transparent motion-reduce:transition-none ${focusRing}`}
        >
          <If when={!terminal && current() === index() && !!line()?.syllables?.length}
            else={(
              <Text class={`font-semibold leading-normal tracking-tight transition duration-300 ease-out motion-reduce:transition-none ${size()} ${tone(index())}`}>
                {line()?.words ?? ""}
              </Text>
            )}>
            <SungLine line={line()} sung={sung()} class={`font-semibold leading-normal tracking-tight ${size()}`} />
          </If>
        </Pressable>
      )}
    </List>
  );
}
