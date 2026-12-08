// Home: the greeting, then the sections of the day.

import { List, signal, Text, untracked, View } from "nsh";
import { t } from "../i18n";
import { layout, pageEnd, phoneLayout, phonePageHeader, playerOverlap } from "../components/layout";
import { homeQuery } from "../data/queries";
import { CardRow } from "../components/library/cards";
import { CardsSkeleton, ErrorState, Reveal } from "../components/ui/feedback";
import { terminal } from "../components/ui/controls";
import { createListWave, enter, onMobileScrollEnd, onMobileScrollStart, waveDelay } from "../components/ui/motion";
import { createListGroup, KEYS_VIEWABILITY } from "../components/ui/list-keys";
import { currentRoute, rootOpens } from "../state/nav";
import { AppPage } from "../components/page";

/** The greeting. It rises in only when made with `entrance` (the page
 * opening): made again as the list's header, it just shows. */
function Greeting(props: { text: string; entrance?: boolean }) {
  const style = untracked(() => (props.entrance && !terminal ? enter("fadeInUp") : undefined));
  return (
    <Text
      role="header"
      class={phoneLayout() ? "px-4 pt-2 text-2xl font-extrabold text-foreground" : layout() === "desktop" ? "px-3 text-4xl font-extrabold text-foreground" : "px-3 text-2xl font-extrabold text-foreground"}
      style={style}
    >
      {props.text}
    </Text>
  );
}

export function HomePage() {
  const home = homeQuery();
  return (
    <AppPage root title={phoneLayout() ? t("nav.explore") : t("home.title")} testID="page-home" shown={() => currentRoute().name === "home"}>
      {/* Virtualized both ways: the sections down the page are a list, and
          each section's cards a list across, so only what is near the view
          exists. */}
      <Reveal
        data={home.data()}
        placeholder={
          <View class={terminal ? "gap-1" : `gap-8 ${phoneLayout() ? "" : "px-3"} ${pageEnd()}`}>
            <If when={!phonePageHeader()}><Greeting text={t("home.title")} entrance /></If>
            <If when={home.error()} else={<CardsSkeleton />}>
              <ErrorState message={t("home.error")} onRetry={home.refetch} />
            </If>
          </View>
        }
        class="flex-1"
      >
        {(data, instant) => {
          // When Home opens (not when it is gone back to; again when it is
          // chosen again from the sidebar or its tab), each section's
          // cards come in as a wave, each section a little after the one above; cards scrolled
          // to come in on their own.
          const wave = createListWave({ isTop: () => currentRoute().name === "home", reenter: rootOpens, afterReveal: !instant });
          // The outer list keeps extra shelves mounted. Fill the visible ones
          // and one neighbour on either side before they scroll into view.
          const visibleShelves = signal<number[]>([]);
          const nearViewport = (index: number) => {
            const visible = visibleShelves();
            return terminal || !visible.length || visible.some((i) => Math.abs(i - index) <= 1);
          };
          // The rows of cards are one region: one stop of Tab, Left and
          // Right along a row, Up and Down from row to row.
          const group = createListGroup({
            count: () => data().sections.length,
            region: "main",
            when: () => currentRoute().name === "home",
            // A section is about 270pt; the player floats over the bottom.
            cover: { inset: playerOverlap, itemSize: 270 },
          });
          return (
          <List
            ref={group.ref}
            onViewableItemsChange={(info) => {
              group.onViewableItemsChange(info);
              if (currentRoute().name === "home") {
                visibleShelves.set(info.viewableItems.filter((item) => item.isViewable).map((item) => item.index));
              }
            }}
            onScrollDragStart={() => {
              wave.cancel();
              onMobileScrollStart();
            }}
            onScrollDragEnd={() => onMobileScrollEnd(180)}
            onScrollEnd={() => onMobileScrollEnd()}
            viewabilityConfig={KEYS_VIEWABILITY}
            each={data().sections}
            keyExtractor={(s) => s.title}
            estimatedItemSize={terminal ? 96 : 270}
            class="flex-1"
            contentClass={terminal || phoneLayout() ? "" : "px-3"}
            header={phonePageHeader() ? undefined : () => <Greeting text={data().greeting || t("home.title")} entrance={instant} />}
            footer={() => <View class={pageEnd()} />}
          >
            {(section, i) => (
              <If when={section()}>
                {(s) => (
                  <CardRow
                    title={s().title}
                    items={s().items}
                    nearViewport={nearViewport(i())}
                    wave={wave}
                    delay={waveDelay(i(), 4)}
                    group={group}
                    order={i()}
                    class={terminal ? "" : phonePageHeader() && i() === 0 ? "pt-2" : "pt-8"}
                  />
                )}
              </If>
            )}
          </List>
          );
        }}
      </Reveal>
    </AppPage>
  );
}
