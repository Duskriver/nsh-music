// A collection's page: a playlist, album, artist or Liked Songs, with its
// header, a play button and its tracks in a virtualized, recycling list.
// Each opened collection is a page of its own in the stack, with its own
// list and scroll position.

import { computed, List, type ListRef, reduceMotion, Text, untracked, View } from "nsh";
import { t } from "../i18n";
import { type Collection, kindOf } from "../backend/types";
import { AppPage } from "../components/page";
import { layout, pageEnd, phoneLayout, playerOverlap, wideTracks } from "../components/layout";
import { CardGrid } from "../components/library/cards";
import { PHONE_HERO_SIZE, phoneTrackHeight } from "../components/library/phone-metrics";
import { sortTracks, trackReversed, trackSort, trackView } from "../components/library/track-sort";
import { TrackSortMenu } from "../components/library/track-sort-menu";
import { TrackHeader, TrackRow } from "../components/library/tracks";
import {
  ActionButton,
  Cover,
  IconButton,
  keyRing,
  PlayButton,
  SectionTitle,
  terminal,
} from "../components/ui/controls";
import { AFTER_REVEAL, createListWave, enterOn, type ListWave, onMobileScrollEnd, onMobileScrollStart } from "../components/ui/motion";
import { createListGroup, createListKeys, KEYS_VIEWABILITY, type ListGroup } from "../components/ui/list-keys";
import { currentRoute, rootOpens, sidebarOpens } from "../state/nav";
import {
  EmptyState,
  ErrorState,
  CollectionSkeleton,
  Reveal,
} from "../components/ui/feedback";
import { collectionQuery } from "../data/queries";
import { isCurrentTrack, isPlayingContext, playFrom, toggleCollection } from "../state/player";
import { ready, signedIn, signIn } from "../state/session";

function kindLabel(kind: string): string {
  switch (kind) {
    case "album":
      return t("collection.kind.album");
    case "artist":
      return t("collection.kind.artist");
    case "collection":
      return t("collection.kind.collection");
    default:
      return t("collection.kind.playlist");
  }
}

const canSort = (kind: string) => kind === "playlist" || kind === "collection";

function Header(props: { uri: string; data: Collection; entrance: boolean; wave: ListWave; group: ListGroup; reveal: () => void }) {
  // Its layers come in one after another: at once when the page shows
  // straight away (cached) or is re-entered from the sidebar, else as the
  // skeleton gives way. Made once.
  const start = untracked(() => (props.entrance ? 0 : AFTER_REVEAL));
  const intro = (preset: "zoomIn" | "fadeInUp", delay = 0) =>
    untracked(() => (terminal ? undefined : enterOn(preset, props.wave, delay, start + delay)));
  const coverIn = intro("zoomIn");
  // The words, each line on its own beat: the kind, then the name, then the
  // quieter lines under it.
  const kindIn = intro("fadeInUp", 70);
  const nameIn = intro("fadeInUp", 150);
  const restIn = intro("fadeInUp", 250);
  const playIn = intro("zoomIn", 330);
  const header = () => props.data.header;
  const canPlay = () => ready() && props.data.tracks.length > 0;
  if (untracked(phoneLayout)) {
    const playing = () => isPlayingContext(props.uri);
    const playable = computed(() => props.data.tracks.filter((track) => track.playable));
    const shuffle = () => {
      const candidates = playable();
      const different = candidates.filter((track) => !isCurrentTrack(track.uri));
      const pool = different.length ? different : candidates;
      const track = pool[Math.floor(Math.random() * pool.length)];
      if (track) playFrom(props.uri, track.uri, track, "shuffle");
    };
    return (
      <View class="gap-4 pb-3 pt-1">
        <View class="items-center gap-3 px-4" selectable>
          <View testID="collection-cover" style={coverIn}>
            <Cover src={header().image} size={PHONE_HERO_SIZE} round={header().kind === "artist"} liked={header().kind === "collection"} cardRadius class="shadow-lg" />
          </View>
          <View class="w-full items-center gap-1">
            <Text class="text-center text-xs font-semibold text-muted-foreground" style={kindIn}>{kindLabel(header().kind)}</Text>
            <Text role="header" class="line-clamp-2 text-center text-2xl font-extrabold text-foreground" style={nameIn}>{header().name}</Text>
            <View class="items-center gap-1" style={restIn}>
              <Text class="text-center text-xs text-muted-foreground">{header().subtitle}</Text>
              <If when={header().description}>
                <Text class="text-center text-sm text-muted-foreground">{header().description}</Text>
              </If>
            </View>
          </View>
        </View>
        <View class="flex-row items-center gap-2 px-4" style={playIn}>
          <ActionButton
            label={playing() ? t("player.pause") : t("player.play")}
            icon={playing() ? "pause" : "play"}
            variant="primary"
            size="large"
            fill
            disabled={!canPlay()}
            onPress={() => toggleCollection(props.uri)}
          />
          <IconButton name="shuffle" label={t("collection.shufflePlay")} touchSize={48} disabled={!canPlay() || !playable().length} onPress={shuffle} />
          <If when={canSort(header().kind)}><TrackSortMenu /></If>
        </View>
      </View>
    );
  }
  const phone = () => layout() !== "desktop";
  // The play button is the first line of the page's region: Down goes on to
  // the tracks, Return plays (or pauses).
  const keys = createListKeys({
    count: () => 1,
    axis: "horizontal",
    group: props.group,
    order: () => 0,
    activate: () => canPlay() && toggleCollection(props.uri),
    reveal: props.reveal,
  });
  const play = (size: number) => (
    <View
      ref={keys.ref}
      focusable={keys.focusable()}
      onFocus={keys.onFocus}
      onBlur={keys.onBlur}
      class={`rounded-full ${keys.isActive(0) ? keyRing : ""}`}
    >
      <PlayButton
        focusable={false}
        playing={isPlayingContext(props.uri)}
        size={size}
        disabled={!canPlay()}
        onPress={() => toggleCollection(props.uri)}
      />
    </View>
  );
  return (
    <View
      class={
        terminal
          ? "flex-row items-center gap-2 px-2"
          : phone()
            ? "items-center gap-3 px-6 pb-4 pt-1"
            : // Desktop: the header's picture (96pt) is centred over the rows'
              // covers: a row puts its cover's centre 78pt in (12 + 12 inset,
              // 24 number, 12 gap, half of 36), so the header starts 30pt in.
              "flex-row items-end gap-4 pl-[30px] pr-6 pb-4 pt-1"
      }
    >
      <View style={coverIn} class={phone() ? "w-full max-w-40" : ""}>
        <Cover
          src={header().image}
          round={header().kind === "artist"}
          liked={header().kind === "collection"}
          class={phone() ? "w-full shadow-xl" : "w-24 shadow-xl"}
        />
      </View>
      {/* The words as one block centred on the picture: kind, name, and a
          quiet third line (secondary: small and muted). */}
      <View class="min-w-0 flex-1 gap-1 self-stretch justify-center" selectable={!terminal}>
        <View style={kindIn}>
          <Text class="text-xs font-semibold uppercase tracking-wider text-muted-foreground">
            {kindLabel(header().kind)}
          </Text>
        </View>
        <View style={nameIn}>
          <Text role="header" class={`line-clamp-1 font-extrabold text-foreground ${phone() ? "text-2xl" : "text-3xl"}`}>
            {header().name}
          </Text>
        </View>
        <View class="gap-1" style={restIn}>
          <If when={header().description}>
            <Text class="line-clamp-1 text-sm text-muted-foreground">{header().description}</Text>
          </If>
          <Text class="text-xs text-muted-foreground">{header().subtitle}</Text>
        </View>
      </View>
      <View class="shrink-0" style={playIn}>
        {play(phone() ? 48 : 44)}
      </View>
    </View>
  );
}

function Tracks(props: { uri: string; data: Collection; instant: boolean }) {
  const artist = computed(() => props.data.header.kind === "artist");
  const album = computed(() => props.data.header.kind === "album");
  // A playlist and Liked Songs can be sorted and shown compact; an album
  // and an artist's page keep their own order and look.
  const sortable = computed(() => canSort(props.data.header.kind));
  // The tracks in the chosen order; memoized so List reads never re-sort on scroll.
  const tracks = computed(() => (sortable() ? sortTracks(props.data.tracks, trackSort(), trackReversed()) : props.data.tracks));
  const compact = computed(() => sortable() && trackView() === "compact" && !terminal);
  // A row's height, which the list's estimate and the keyboard's scroll use.
  const rowSize = computed(() => terminal ? 16 : phoneLayout() ? phoneTrackHeight(compact()) : compact() ? 36 : 48);
  const showAlbum = computed(() => wideTracks() && !artist());
  // The rows wave in, top to bottom, when this page opens (not when it is
  // gone back to): at once when cached, as the skeleton fades when they
  // loaded. Rows scrolled to come in on their own.
  const wave = untracked(() =>
    createListWave({
      isTop: () => {
        const route = currentRoute();
        return route.name === "collection" && route.uri === props.uri;
      },
      // Liked Songs is a root on the phone, and sidebar switches re-enter
      // collections already kept in the stack; going back with Back does not.
      reenter: () => rootOpens() + sidebarOpens(),
      afterReveal: !props.instant,
    }),
  );
  const play = (index: number) => {
    const track = tracks()[index];
    if (track && ready()) playFrom(props.uri, track.uri, track);
  };
  // The list is one stop of Tab; the arrows move through its rows, Return
  // plays one. The keyboard starts at the playing track when it is here.
  const group = createListGroup({
    region: "main",
    when: () => {
      const route = currentRoute();
      return route.name === "collection" && route.uri === props.uri;
    },
  });
  // The header and the releases are the list's own header and footer: it
  // scrolls to them as they take the focus.
  let list: ListRef | null = null;
  const toTop = () => list?.scrollToOffset({ offset: 0, animated: !reduceMotion() });
  const toEnd = () => list?.scrollToEnd({ animated: !reduceMotion() });
  const keys = createListKeys({
    count: () => tracks().length,
    group,
    order: () => 1,
    activate: play,
    // The player floats over the bottom of the page.
    cover: { inset: playerOverlap, itemSize: rowSize },
    start: () => tracks().findIndex((t) => isCurrentTrack(t.uri)),
  });
  return (
    <List
      each={tracks()}
      keyExtractor={(t) => t.uid + t.uri}
      estimatedItemSize={rowSize()}
      ref={(n: ListRef) => {
        list = n;
        keys.ref(n);
      }}
      focusable={keys.focusable()}
      onFocus={keys.onFocus}
      onBlur={keys.onBlur}
      onScrollDragStart={() => {
        wave.cancel();
        onMobileScrollStart();
      }}
      onScrollDragEnd={() => onMobileScrollEnd(180)}
      onScrollEnd={() => onMobileScrollEnd()}
      onViewableItemsChange={(info) => {
        keys.onViewableItemsChange(info);
        wave.onViewableItemsChange(info);
      }}
      viewabilityConfig={KEYS_VIEWABILITY}
      header={() => (
        <View>
          <Header uri={props.uri} data={props.data} entrance={props.instant} wave={wave} group={group} reveal={toTop} />
          <If when={sortable() && !phoneLayout()}>
            <TrackSortMenu />
          </If>
          <TrackHeader showAlbum={showAlbum()} />
        </View>
      )}
      footer={() => (
        <View class={pageEnd()}>
          <If when={props.data.releases.length > 0}>
            <View class={phoneLayout() ? "gap-2 px-4 pt-8" : "gap-2 px-3 pt-8"}>
              <SectionTitle class={phoneLayout() ? undefined : "px-3"}>{t("collection.discography")}</SectionTitle>
              <CardGrid items={props.data.releases} wave={wave} group={group} order={2} reveal={toEnd} />
            </View>
          </If>
        </View>
      )}
      empty={() => <EmptyState title={t("collection.empty")} />}
      class="flex-1"
    >
      {(row, index) => (
        <TrackRow
          track={row()}
          number={index()}
          showAlbum={showAlbum()}
          albumOrder={album()}
          secondary={artist() ? "album" : "artists"}
          compact={compact()}
          disabled={!ready()}
          wave={wave}
          keys={keys}
          onPress={() => play(index())}
        />
      )}
    </List>
  );
}

export function CollectionPage(props: { uri: string }) {
  const needsLogin = () =>
    signedIn() === false && (kindOf(props.uri) === "collection" || props.uri === "netease:playlist:daily");
  const query = collectionQuery(() => (needsLogin() ? null : props.uri));
  const title = () => query.data()?.header.name ?? "";
  const body = () => (
    <Reveal
      data={query.data()}
      placeholder={
        <If when={needsLogin() || query.error()} else={<CollectionSkeleton phone={layout() !== "desktop"} kind={kindOf(props.uri)} compact={canSort(kindOf(props.uri)) && trackView() === "compact"} />}>
          <ErrorState
            message={needsLogin() ? t("collection.loginRequired") : t("collection.error")}
            actionLabel={needsLogin() ? t("account.logIn") : t("account.retry")}
            onRetry={() => (needsLogin() ? signIn() : query.refetch())}
          />
        </If>
      }
      class="flex-1"
    >
      {(data, instant) => <Tracks uri={props.uri} data={data()} instant={instant} />}
    </Reveal>
  );
  return (
    <AppPage
      title={title()}
      testID={`page-${props.uri}`}
      shown={() => {
        const route = currentRoute();
        return route.name === "collection" && route.uri === props.uri;
      }}
    >
      {body()}
    </AppPage>
  );
}
