// The phone's shell: full-screen pages in the navigation stack, the mini
// player, and bottom tabs for Explore, Search and Library. iOS and Android use their system bars.
// Mobile web uses `AppTabs`.

import { cleanup, effect, platform, Text, View } from "nsh";
import { Tab, Tabs } from "nsh/base";
import { t } from "../i18n";
import { BackHandler, Icon as TabIcon, TabBar } from "nsh/mobile";
import { MiniPlayer } from "../components/player/player-bar";
import { focusRing, LAYER } from "../components/ui/controls";
import { Icon, iconSvg, type IconName } from "../components/ui/icons";
import { selectionHaptic } from "../platform/haptics";
import { canBack, currentRoot, HOME, LIBRARY, SEARCH, switchRoot, type Route } from "../state/nav";
import { MainStack } from "./main";

const tabs = (): { root: Route; label: string; icon: IconName; symbol: string }[] => [
  { root: HOME, label: t("nav.explore"), icon: "compass", symbol: "safari" },
  { root: SEARCH, label: t("nav.search"), icon: "search", symbol: "magnifyingglass" },
  { root: LIBRARY, label: t("nav.library"), icon: "library", symbol: "books.vertical" },
];

function selectedTab(): Route {
  const root = currentRoot();
  return root === LIBRARY || root === SEARCH ? root : HOME;
}

function choose(root: Route) {
  if (root !== selectedTab()) selectionHaptic();
  switchRoot(root);
}

/** The tabs on mobile web. */
function AppTabs() {
  return (
    <Tabs
      class="shrink-0 flex-row items-stretch border-t border-border bg-player pt-1 pb-[env(safe-area-inset-bottom)]"
      style={{
        paddingLeft: "calc(env(safe-area-inset-left) + 8px)",
        paddingRight: "calc(env(safe-area-inset-right) + 8px)",
      }}
    >
      <Each of={tabs()} key={(tab) => tab.root.name}>
        {(tab) => (
          <Tab
            selected={selectedTab() === tab().root}
            accessibilityLabel={tab().label}
            onPress={() => choose(tab().root)}
            class={`group min-h-12 flex-1 items-center justify-center gap-1 rounded-(--radius) py-1 active:opacity-60 ${focusRing}`}
          >
            <View class={`h-8 w-14 items-center justify-center rounded-full group-selected:bg-accent ${LAYER}`}>
              <Icon name={tab().icon} size={22} color={selectedTab() === tab().root ? "accent-foreground" : "muted-foreground"} />
            </View>
            <Text class="text-xs font-medium text-muted-foreground group-selected:font-semibold group-selected:text-accent-foreground">
              {tab().label}
            </Text>
          </Tab>
        )}
      </Each>
    </Tabs>
  );
}

export function PhoneShell(props: { onTabHeight: (height: number) => void }) {
  // The sheet and stack handle native back directly. Only another tab's
  // root needs to intercept it and return to Explore.
  if (platform.os === "android") effect(() => {
    if (canBack() || currentRoot() === HOME) return;
    cleanup(BackHandler.on("press", () => {
      switchRoot(HOME);
      return true;
    }));
  });
  return (
    <View class="flex-1 bg-sidebar">
      <MainStack />
      <MiniPlayer />
      <View class="shrink-0" onLayout={(e) => props.onTabHeight(e.bounds.size.height)}>
        <If when={platform.os === "ios" || platform.os === "android"} else={<AppTabs />}>
          <TabBar
            testID="phone-tabs"
            // Reserve the Material minimum until the native bar reports its height and insets.
            class={platform.os === "android" ? "min-h-16 bg-player" : undefined}
            items={tabs().map((tab) => ({
              title: tab.label,
              icon: platform.os === "android" ? <TabIcon svg={iconSvg(tab.icon)} /> : tab.symbol,
            }))}
            selectedIndex={tabs().findIndex((tab) => tab.root === selectedTab())}
            onChange={({ index }) => {
              const tab = tabs()[index];
              if (tab) choose(tab.root);
            }}
          />
        </If>
      </View>
    </View>
  );
}
