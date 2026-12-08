// The mobile Library tab: a full-screen page of the user's playlists,
// albums and artists. Tapping an entry pushes its CollectionPage onto the
// Library stack so Back returns here instead of jumping back to Explore.

import { computed, List, signal, Text, untracked, View } from "nsh";
import { t } from "../i18n";
import type { Item } from "../backend/types";
import { pageEnd, phoneLayout } from "../components/layout";
import { fallbackIcon } from "../components/library/cards";
import { PHONE_LIBRARY_COVER, PHONE_LIBRARY_ROW } from "../components/library/phone-metrics";
import { AppPage } from "../components/page";
import { ActionButton, Cover, focusRing, Pressable, SegmentedControl, terminal } from "../components/ui/controls";
import { EmptyState, ErrorState, LibrarySkeleton, Reveal } from "../components/ui/feedback";
import { createListWave, enter, listItemEntrance, type ListWave, onMobileScrollEnd, onMobileScrollStart, WAVE } from "../components/ui/motion";
import { PlayingBars } from "../components/ui/playing";
import { libraryQuery } from "../data/queries";
import { currentRoute, open, rootOpens } from "../state/nav";
import { isCurrentContext, isPlayingContext } from "../state/player";
import { signedIn, signIn } from "../state/session";

const ROW_HEIGHT = 64;
type Filter = "all" | "playlist" | "album" | "artist";

const filterOptions = (): { value: Filter; label: string }[] => [
  { value: "all", label: t("library.all") },
  { value: "playlist", label: t("search.playlists") },
  { value: "album", label: t("search.albums") },
  { value: "artist", label: t("search.artists") },
];

function Heading(props: { entrance?: boolean }) {
  const style = untracked(() => (props.entrance && !terminal ? enter("fadeInUp") : undefined));
  return (
    <Text role="header" class="px-4 pb-3 pt-1 text-2xl font-extrabold text-foreground" style={style}>
      {t("nav.yourLibrary")}
    </Text>
  );
}

function LibraryItemRow(props: { item: Item | undefined; index: number; wave: ListWave }) {
  const entrance = untracked(() =>
    listItemEntrance({
      wave: props.wave,
      key: () => props.item?.uri ?? "",
      index: () => props.index,
      axis: "translateY",
      turns: WAVE.rows,
    }),
  );
  const uri = () => props.item?.uri ?? "";
  const kind = () => props.item?.kind ?? "";
  const featured = () => phoneLayout() && kind() === "collection";
  const current = computed(() => isCurrentContext(uri()));
  const playingHere = computed(() => isPlayingContext(uri()));
  return (
    <Pressable
      accessibilityLabel={props.item?.name ?? ""}
      onPress={() => {
        if (uri()) open({ name: "collection", uri: uri() });
      }}
      style={entrance.style}
      class={`${phoneLayout() ? "h-[68px] px-4" : "h-16 px-3"} ${featured() ? "bg-accent/50" : ""} flex-row items-center gap-3.5 rounded-(--radius-card) active:bg-muted ${focusRing}`}
    >
      <View style={entrance.cover}>
        <Cover
          src={props.item?.image ?? ""}
          size={phoneLayout() ? PHONE_LIBRARY_COVER : 48}
          round={kind() === "artist"}
          liked={kind() === "collection"}
          cardRadius={featured()}
          fallback={fallbackIcon(kind())}
        />
      </View>
      <View class="min-w-0 flex-1 gap-0.5" style={entrance.text}>
        <Text class={`line-clamp-1 text-base ${featured() ? "font-bold" : "font-semibold"} ${current() ? "text-primary" : "text-foreground"}`}>
          {props.item?.name ?? ""}
        </Text>
        <If when={!!props.item?.subtitle}>
          <Text class="line-clamp-1 text-xs text-muted-foreground">{props.item?.subtitle ?? ""}</Text>
        </If>
      </View>
      <If when={current()}>
        <PlayingBars playing={playingHere()} size={14} />
      </If>
    </Pressable>
  );
}

export function LibraryPage() {
  const library = libraryQuery();
  const filter = signal<Filter>("all");
  return (
    <AppPage root title={t("nav.yourLibrary")} testID="page-library" shown={() => currentRoute().name === "library"}>
      <If
        when={signedIn() !== false}
        else={
          <View class="flex-1 px-4 pt-2">
            <If when={!phoneLayout()}><Heading entrance /></If>
            <View class="mt-2 gap-3 rounded-(--radius-panel) border border-border bg-card p-5">
              <Text class="text-base font-bold text-foreground">{t("account.signedOutTitle")}</Text>
              <Text class="text-sm text-muted-foreground">{t("account.signedOutBody")}</Text>
              <View class="flex-row pt-1">
                <ActionButton label={t("account.logIn")} variant="primary" onPress={signIn} />
              </View>
            </View>
          </View>
        }
      >
        <If when={phoneLayout()}>
          <View class="shrink-0 px-4 pb-3 pt-2">
            <SegmentedControl label={t("library.filter")} value={filter()} options={filterOptions()} presentation="pills" onChange={filter.set} />
          </View>
        </If>
        <Reveal
          data={library.data()}
          placeholder={
            <View class={`flex-1 gap-3 ${phoneLayout() ? "" : "px-2"} ${pageEnd()}`}>
              <If when={!phoneLayout()}><Heading entrance /></If>
              <If when={library.error()} else={<LibrarySkeleton compact={false} rows={8} phone={phoneLayout()} />}>
                <ErrorState message={t("library.error")} onRetry={library.refetch} />
              </If>
            </View>
          }
          class="flex-1"
        >
          {(lib, instant) => {
            const items = computed(() => {
              const all = lib().items;
              if (!phoneLayout()) return all;
              const selected = filter();
              const matching = all.filter((item) => item.kind !== "collection" && (selected === "all" || item.kind === selected));
              return selected === "all" || selected === "playlist"
                ? [...all.filter((item) => item.kind === "collection"), ...matching]
                : matching;
            });
            const wave = createListWave({
              isTop: () => currentRoute().name === "library",
              reenter: rootOpens,
              afterReveal: !instant,
            });
            return (
              <List
                each={items()}
                keyExtractor={(item) => item.uri}
                estimatedItemSize={phoneLayout() ? PHONE_LIBRARY_ROW : ROW_HEIGHT}
                onScrollDragStart={() => {
                  wave.cancel();
                  onMobileScrollStart();
                }}
                onScrollDragEnd={() => onMobileScrollEnd(180)}
                onScrollEnd={() => onMobileScrollEnd()}
                onViewableItemsChange={(info) => wave.onViewableItemsChange(info)}
                class="flex-1"
                contentClass={phoneLayout() ? "" : "px-2"}
                header={phoneLayout() ? undefined : () => <Heading entrance={instant} />}
                empty={phoneLayout() ? () => <EmptyState title={t("library.empty")} /> : undefined}
                footer={() => <View class={pageEnd()} />}
              >
                {(item, index) => <LibraryItemRow item={item()} index={index()} wave={wave} />}
              </List>
            );
          }}
        </Reveal>
      </If>
    </AppPage>
  );
}
