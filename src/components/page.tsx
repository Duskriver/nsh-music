// A page of the main stack. Its content sits on the app's own background:
// NSH's Linux stack fills each page with libadwaita's grey, not the theme's
// (nsh-platform-linux navigation.rs `window_color`), so the page paints
// over it. Desktop, Android and compact web pages draw their own header
// over the optional `backdrop`. iOS uses its system header.

import { cleanup, colorScheme, computed, effect, type JSX, platform, View } from "nsh";
import { NavPage } from "nsh/base";
import { AccountAction, PageHeader, PhoneHeaderAccount } from "./header";
import { layout, phoneLayout, phonePageHeader } from "./layout";
import { PageArtwork, terminal } from "./ui/controls";
import { exitPending } from "./ui/motion";
import { DURATION } from "./ui/tokens";
import { pageAnimation } from "../state/nav";

export function AppPage(props: {
  title: string;
  testID: string;
  /** A tab's root page, with the large title and account on compact layouts. */
  root?: boolean;
  /** Whether the page is the one shown, on top of the stack (tracked): its
   * header is the window's header region then (Ctrl+Up). */
  shown: () => boolean;
  backdrop?: JSX.Element;
  children: JSX.Element;
}) {
  // In-page headers let the backdrop reach behind the status bar and keep
  // the Android and compact web title in the same row as navigation.
  const inside = () => !terminal && (layout() === "desktop" || platform.os === "android" || phonePageHeader());
  const mobile = platform.os === "android" || platform.os === "ios";
  const contentClass = () => {
    if (terminal) return "flex-1";
    if (inside()) {
      return platform.os === "android" || phonePageHeader()
        ? "absolute inset-0 bg-sidebar pl-[env(safe-area-inset-left)] pr-[env(safe-area-inset-right)]"
        : "absolute inset-0 bg-sidebar";
    }
    return "flex-1 bg-sidebar";
  };
  // Keep the outgoing page's artwork through the transition. The page
  // itself stays mounted, so its lists keep their scroll positions.
  const outgoing = exitPending(() => props.shown());
  effect(() => {
    if (terminal || !outgoing()) return;
    const timer = setTimeout(() => outgoing.set(false), DURATION.slower);
    cleanup(() => clearTimeout(timer));
  });
  const showArtwork = computed(() => terminal || props.shown() || outgoing());
  const headerRight = () => {
    if (terminal || platform.os === "android") return undefined;
    return phoneLayout() && platform.os === "ios" ? <PhoneHeaderAccount /> : <AccountAction />;
  };
  return (
    <NavPage
      title={props.title}
      headerVisible={platform.os === "android" ? false : undefined}
      statusBar={mobile ? { foreground: colorScheme() === "dark" ? "light" : "dark" } : undefined}
      header={inside() ? undefined : <PageHeader title={props.title} showTitle={terminal} shown={props.shown} />}
      headerRight={headerRight()}
      testID={props.testID}
      animation={pageAnimation()}
    >
      <PageArtwork.Provider value={showArtwork}>
        <View class={contentClass()}>
          <If when={inside()}>
            {props.backdrop}
            <PageHeader title={props.title} shown={props.shown} root={props.root} />
          </If>
          {props.children}
        </View>
      </PageArtwork.Provider>
    </NavPage>
  );
}
