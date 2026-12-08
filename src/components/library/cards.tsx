// Cards: playlists, albums, artists and tracks as tiles, in rows that
// scroll sideways or in a wrapping grid.

import { computed, List, signal, Text, untracked, View } from "nsh";
import { type Item, opens } from "../../backend/types";
import { open } from "../../state/nav";
import { isCurrentTrack, isPlaying, isPlayingContext, playItem, toggleCollection } from "../../state/player";
import { ready } from "../../state/session";
import { phoneLayout } from "../layout";
import { Cover, focusRing, keyRing, PlayButton, Pressable, SectionTitle, terminal } from "../ui/controls";
import { createListKeys, KEYS_VIEWABILITY, type ListGroup, type ListKeys } from "../ui/list-keys";
import type { IconName } from "../ui/icons";
import { listItemEntrance, type ListWave, onMobileScrollEnd, onMobileScrollStart, WAVE } from "../ui/motion";
import { PlayingBars } from "../ui/playing";
import { PHONE_CARD_GAP, PHONE_CARD_STEP, PHONE_CARD_WIDTH } from "./phone-metrics";

/** The glyph an item shows while it has no image. */
export function fallbackIcon(kind: string): IconName {
  if (kind === "artist") return "user";
  if (kind === "album") return "disc";
  if (kind === "collection") return "heartFilled";
  return "music";
}

/** Opens an item's page, or plays it when it has none (a track). */
export function activate(item: Item): void {
  if (opens(item)) open({ name: "collection", uri: item.uri });
  else playItem(item);
}

// The play button over a card's cover, in golden proportion: the cover
// (the card less its 10pt padding each side; 124pt in a 144pt card) is φ³
// times the button, and the button φ² times its inset from the cover's
// corner (29 and 11 in a 144pt card).
const PHI = (1 + Math.sqrt(5)) / 2;
/** A card's width where nothing sizes it (a row), pt. */
export const CARD_WIDTH = 144;
const playSize = (card: number) => Math.round((card - 2 * 10) / PHI ** 3);
const playInset = (card: number) => Math.round(playSize(card) / PHI ** 2);

/** One card: picture, name, and what it is. With its row's `wave`, it rises
 * in after the cards before it (`index`) each time the page is entered, and
 * on its own when it is scrolled into view. On hover it shows its play
 * button. */
export function Card(props: {
  item: Item;
  index?: number;
  wave?: ListWave;
  /** About how wide it is drawn, pt: what its play button is sized by. */
  width?: number;
  /** Stretched by its container (a grid's cell) rather than `width` wide. */
  fill?: boolean;
  /** Its row's (or grid's) keyboard: the card is no stop of Tab then, and
   * shows the keyboard's highlight. */
  keys?: ListKeys;
}) {
  const width = () => phoneLayout() ? PHONE_CARD_WIDTH : props.width ?? CARD_WIDTH;
  const playing = computed(() => phoneLayout() && props.item.kind === "track"
    ? isCurrentTrack(props.item.uri) && isPlaying()
    : isPlayingContext(props.item.uri));
  const keyed = computed(() => props.keys?.isActive(() => props.index ?? 0) ?? false);
  const play = () => (opens(props.item) ? toggleCollection(props.item.uri) : playItem(props.item));
  // Made once, here: inside the Button's style it would be made (and
  // played) again whenever the Button's props re-run. Its cover flips open
  // (one of four ways) and its words rise, each a little after the card
  // starts to rise, on timelines of their own.
  const entrance = untracked(() =>
    listItemEntrance({
      wave: props.wave,
      key: () => props.item?.uri ?? "",
      index: () => props.index ?? 0,
      axis: "translateY",
      turns: WAVE.cards,
      coverTurn: "any",
    }),
  );
  return (
    <Pressable
      focusable={!props.keys}
      accessibilityLabel={`${props.item.name}, ${props.item.subtitle}`}
      onPress={() => {
        props.keys?.pressed(props.index ?? 0);
        activate(props.item);
      }}
      style={
        terminal || (props.fill && !phoneLayout())
          ? entrance.style
          : entrance.style
            ? { ...entrance.style, width: width() }
            : { width: width() }
      }
      class={`${
        terminal
          ? "px-1 focus:bg-muted"
          : phoneLayout()
            ? `shrink-0 gap-2 rounded-(--radius-card) active:opacity-75 ${focusRing}`
            : `group shrink-0 gap-2 rounded-(--radius-card) p-2.5 transition-colors duration-200 ease-out hover:bg-row-hover active:scale-[0.98] motion-reduce:transition-none motion-reduce:active:scale-100 ${focusRing}`
      } ${keyed() ? keyRing : ""}`}
    >
      <View class="relative">
        {/* Layered on hover, and steady: the card doesn't move; a wash comes
            in, the cover grows a hair (1%), the play button rises over it. */}
        <View class={phoneLayout() ? "" : "transition duration-300 ease-out group-hover:scale-[1.01] motion-reduce:transition-none motion-reduce:group-hover:scale-100"}>
          <View style={entrance.cover}>
            <Cover
              src={props.item.image}
              round={props.item.kind === "artist"}
              liked={props.item.kind === "collection"}
              fallback={fallbackIcon(props.item.kind)}
              cardRadius={phoneLayout()}
              class="shadow-md"
            />
          </View>
        </View>
        <If when={phoneLayout() && playing()}>
          <View accessibilityElementsHidden class="pointer-events-none absolute bottom-2 right-2 size-7 items-center justify-center rounded-full bg-player shadow-sm">
            <PlayingBars playing size={14} />
          </View>
        </If>
        <If when={!terminal && !phoneLayout()}>
          <View
            style={{ right: playInset(width()), bottom: playInset(width()) }}
            class={`absolute transition duration-200 ease-out group-hover:translate-y-0 group-hover:scale-100 group-hover:opacity-100 motion-reduce:transition-none ${
              playing() ? "translate-y-0 scale-100 opacity-100" : "translate-y-3 scale-75 opacity-0"
            }`}
          >
            <PlayButton focusable={!props.keys} playing={playing()} size={playSize(width())} disabled={!ready()} onPress={play} />
          </View>
        </If>
      </View>
      <View class={terminal ? "flex-row gap-1" : "gap-1"} style={entrance.text}>
        <Text class={`line-clamp-1 text-sm font-semibold text-foreground ${terminal ? "min-w-0 flex-1" : ""}`}>{props.item.name}</Text>
        <Text class={terminal ? "line-clamp-1 max-w-[40%] text-muted-foreground" : "line-clamp-2 text-xs text-muted-foreground"}>{props.item.subtitle}</Text>
      </View>
    </Pressable>
  );
}

/** A titled row of cards that scrolls sideways (a list in a terminal).
 * With the page's `wave`, its cards come in as a wave of their own, `delay`
 * ms after the page's, each time the page is entered; cards scrolled to
 * come in on their own. */
export function CardRow(props: {
  title: string;
  items: Item[];
  /** Whether the enclosing vertical list is near enough to show this shelf. */
  nearViewport?: boolean;
  class?: string;
  wave?: ListWave;
  delay?: number;
  /** The region's lists it is one of, at `order`: Up and Down go on to the
   * lists above and below. */
  group?: ListGroup;
  order?: number;
}) {
  const wave = untracked(() => props.wave?.child(props.delay ?? 0));
  // One stop of Tab (or of its group's); Left and Right move along it,
  // Return opens the card.
  const keys = createListKeys({
    count: () => props.items.length,
    axis: terminal ? "vertical" : "horizontal",
    group: props.group,
    order: () => props.order ?? 0,
    activate: (i) => {
      const item = props.items[i];
      if (item) activate(item);
    },
  });
  return (
    <View class={`gap-2 ${props.class ?? ""}`}>
      <If when={phoneLayout()} else={<SectionTitle class="px-3">{props.title}</SectionTitle>}>
        <View class="px-4"><SectionTitle>{props.title}</SectionTitle></View>
      </If>
      <If
        when={!terminal}
        else={
          <View ref={keys.ref} focusable={keys.focusable()} onFocus={keys.onFocus} onBlur={keys.onBlur}>
            <Each of={props.items} key={(i) => i.uri}>
              {(item, index) => <Card item={item()} index={index()} wave={wave} keys={keys} />}
            </Each>
          </View>
        }
      >
        {/* Virtualized: only the cards near the view exist, recycled as the
            row scrolls (a row can hold dozens, each with its cover). The row
            is as tall as a card with two lines under it, plus room for the
            hover lift. */}
        <List
          horizontal
          each={props.items}
          keyExtractor={(i) => i.uri}
          estimatedItemSize={phoneLayout() ? PHONE_CARD_WIDTH : CARD_WIDTH}
          // Each snap aligns a card with its shelf's gutter.
          snapToInterval={phoneLayout() ? PHONE_CARD_STEP : CARD_WIDTH}
          snapToAlignment="start"
          decelerationRate="fast"
          scrollbar={false}
          // The row runs out to the page's edges and insets its cards by the
          // page's gutter (12pt), so a snapped card stops 12pt in, never
          // flush against or cut by the edge, and the first lines up with
          // the title.
          class={phoneLayout() ? "h-[216px]" : "-mx-3 h-[216px]"}
          contentClass={phoneLayout() ? "gap-3 px-4 pt-1" : "px-3 pt-1"}
          ref={keys.ref}
          focusable={keys.focusable()}
          onFocus={keys.onFocus}
          onBlur={keys.onBlur}
          onScrollDragStart={() => {
            wave?.cancel();
            onMobileScrollStart();
          }}
          onScrollDragEnd={() => onMobileScrollEnd(180)}
          onScrollEnd={() => onMobileScrollEnd()}
          onViewableItemsChange={(info) => {
            keys.onViewableItemsChange(info);
            wave?.onViewableItemsChange(info);
          }}
          viewabilityConfig={KEYS_VIEWABILITY}
        >
          {(item, index) => (
            <If when={props.nearViewport === false ? undefined : item()} else={<View style={{ width: phoneLayout() ? PHONE_CARD_WIDTH : CARD_WIDTH }} />}>
              {(it) => <Card item={it()} index={index()} wave={wave} keys={keys} />}
            </If>
          )}
        </List>
      </If>
    </View>
  );
}

/** Cards that wrap into a grid (an artist's releases); with the page's
 * `wave` they come in as a wave of their own, like a row's. */
export function CardGrid(props: {
  items: Item[];
  wave?: ListWave;
  delay?: number;
  group?: ListGroup;
  order?: number;
  /** Brings the grid into view as it takes the focus (a list's footer). */
  reveal?: () => void;
}) {
  const wave = untracked(() => props.wave?.child(props.delay ?? 0));
  // As many columns as fit at a card's width, widened to share the row out
  // so no room is left at its end. The grid lays the columns out: cards
  // given widths that add up to the row wrap the last one early once
  // layout rounds them to the screen's pixels. The width a card gets is
  // still worked out here, for its play button.
  const room = signal(0);
  const cardWidth = () => {
    const w = room();
    return w > 0 ? w / Math.max(1, Math.floor(w / CARD_WIDTH)) : CARD_WIDTH;
  };
  // One stop of Tab (or of its group's); the arrows move across and down
  // the grid, Return opens the card.
  const keys = createListKeys({
    count: () => props.items.length,
    axis: "horizontal",
    columns: () => terminal ? 1 : Math.max(1, phoneLayout() ? Math.floor((room() + PHONE_CARD_GAP) / PHONE_CARD_STEP) : Math.floor(room() / CARD_WIDTH)),
    group: props.group,
    order: () => props.order ?? 0,
    reveal: () => props.reveal?.(),
    activate: (i) => {
      const item = props.items[i];
      if (item) activate(item);
    },
  });
  return (
    <View
      class={terminal ? "" : phoneLayout() ? "grid gap-3" : "grid"}
      style={terminal ? undefined : { gridTemplateColumns: phoneLayout() ? `repeat(auto-fill, ${PHONE_CARD_WIDTH}px)` : `repeat(auto-fill, minmax(${CARD_WIDTH}px, 1fr))` }}
      onLayout={(e) => room.set(e.bounds.size.width)}
      ref={keys.ref}
      focusable={keys.focusable()}
      onFocus={keys.onFocus}
      onBlur={keys.onBlur}
    >
      <Each of={props.items} key={(i) => i.uri}>
        {(item, index) => (
          <Card item={item()} index={index()} wave={wave} keys={keys} width={terminal ? undefined : cardWidth()} fill={!terminal} />
        )}
      </Each>
    </View>
  );
}
