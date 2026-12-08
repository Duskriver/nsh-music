// A page's header on the desktops, the web and in a terminal (iOS and
// Android show the system's, from the page's `title`): Back and Forward,
// and the account's action.

import { createMotion, signal, Text, token, untracked, View } from "nsh";
import { Input, Toolbar } from "nsh/base";
import { t } from "../i18n";
import { lightHaptic } from "../platform/haptics";
import { Region } from "./ui/regions";
import { back, canBack, canForward, currentRoute, forward, open, SEARCH } from "../state/nav";
import { DISTANCE, SPRING } from "./ui/tokens";
import { query } from "../state/search";
import { Icon } from "./ui/icons";
import { signedIn, signIn } from "../state/session";
import { layout, phonePageHeader, sidebarShown } from "./layout";
import { Account } from "./library/sidebar";
import { closeMainWindow, hasAppWindow } from "../platform/desktop";
import { sidebarCollapsed, toggleSidebar } from "../state/sidebar";
import { ActionButton, IconButton, terminal } from "./ui/controls";
import { controlsInTitleBar } from "./ui/title-bar";

/** Shows Log in once the session reports that it is signed out. */
export function AccountAction() {
  return (
    <View class="flex-row items-center gap-2">
      <If when={signedIn() === false}>
        <ActionButton label={t("account.logIn")} variant="primary" onPress={signIn} />
      </If>
    </View>
  );
}

export function PhoneHeaderAccount() {
  return (
    <View class="flex-row items-center gap-2">
      <If when={signedIn() === false}><AccountAction /></If>
      <Account compact placement="bottom" align="end" />
    </View>
  );
}

function PhonePageHeader(props: { title: string; root?: boolean }) {
  return (
    <View class="shrink-0 pt-[env(safe-area-inset-top)]">
      <View class={props.root ? "min-h-14 flex-row items-center gap-2 px-4" : "min-h-12 flex-row items-center gap-1 pl-2 pr-4"}>
        <If when={!props.root}>
          <IconButton name="chevronLeft" label={t("nav.goBack")} onPress={() => { lightHaptic(); back(); }} />
        </If>
        <Text role="header" class={`line-clamp-1 min-w-0 flex-1 font-bold text-foreground ${props.root ? "text-3xl" : "text-lg"}`}>
          {props.title}
        </Text>
        <If when={props.root}><PhoneHeaderAccount /></If>
      </View>
    </View>
  );
}

/** The desktop's search, in the header's top-right corner: a Search
 * button that opens into a field. Return searches (opens Search with what
 * was typed); on the search page the field stays open and the results
 * follow the typing. Leaving it empty (it loses the focus, or Escape)
 * folds it back. */
export function SearchField() {
  const onSearch = () => currentRoute().name === "search";
  const expanded = signal(onSearch() && query().trim() !== "");
  return (
    <If when={expanded() || onSearch()} else={<IconButton name="search" label={t("nav.search")} hint onPress={() => expanded.set(true)} />}>
      <SearchBox
        onSearch={onSearch()}
        onDone={() => expanded.set(false)}
      />
    </If>
  );
}

/** The opened field: it grows out from the right, focused. */
function SearchBox(props: { onSearch: boolean; onDone: () => void }) {
  const draft = signal(untracked(() => query()));
  const grow = untracked(() =>
    terminal
      ? undefined
      : createMotion({
          enter: {
            keyframes: { opacity: [0, 1], scaleX: [0.7, 1], translateX: [DISTANCE.large, 0] },
            spring: SPRING.snappy,
          },
        }).style,
  );
  const submit = (text: string) => {
    const term = text.trim();
    if (!term) return;
    query.set(text);
    if (!props.onSearch) open(SEARCH);
  };
  return (
    <View
      class="h-8 w-72 flex-row items-center gap-2 rounded-full border border-secondary bg-secondary px-3.5 transition duration-150 ease-out focus-within:border-foreground/40 motion-reduce:transition-none"
      style={grow}
    >
      <Icon name="search" size={16} color="muted-foreground" />
      <Input
        value={props.onSearch ? query() : draft()}
        onChange={({ value }) => (props.onSearch ? query.set(value) : draft.set(value))}
        onSubmit={({ text }) => submit(text)}
        onBlur={() => {
          if (!(props.onSearch ? query() : draft()).trim()) props.onDone();
        }}
        onKeyPress={({ key }) => {
          if (key === "Escape" && !props.onSearch) props.onDone();
        }}
        placeholder={t("search.placeholder")}
        accessibilityLabel={t("search.inputLabel")}
        returnKeyType="search"
        submitBehavior="submit"
        autoFocus
        class="flex-1 text-sm text-foreground"
        style={{ placeholderColor: token("muted-foreground"), caretColor: token("foreground") }}
      />
    </View>
  );
}

/** Getting around: the account when the sidebar is folded away, the
 * sidebar's toggle, Back and Forward. */
export function NavControls() {
  const desktop = () => layout() === "desktop";
  return (
    <>
      {/* With the sidebar folded away, the account comes up here: the
          user's picture, which opens the user menu (the title bar has it at
          its right end). */}
      <If when={desktop() && !terminal && !sidebarShown() && !controlsInTitleBar()}>
        <Account compact placement="bottom" />
      </If>
      {/* Folds the sidebar away entirely, or brings it back. */}
      <If when={desktop() && !terminal}>
        <IconButton
          name={sidebarCollapsed() ? "sidebarExpand" : "sidebarCollapse"}
          label={sidebarCollapsed() ? t("nav.expandSidebar") : t("nav.collapseSidebar")}
          hint
          onPress={toggleSidebar}
        />
      </If>
      <If when={canBack() || (terminal && canForward()) || desktop()}>
        <IconButton name="chevronLeft" label={t("nav.goBack")} short={t("nav.back")} disabled={!canBack()} onPress={back} />
      </If>
      <If when={desktop() || (terminal && canForward())}>
        <IconButton name="chevronRight" label={t("nav.goForward")} short={t("nav.forward")} disabled={!canForward()} onPress={forward} />
      </If>
    </>
  );
}

/** The trailing controls: search and the account's action, and in the
 * title bar (or on mobile phones without a sidebar), the account itself, in
 * the corner. */
export function TrailingControls() {
  const desktop = () => layout() === "desktop";
  const phone = () => layout() === "phone" && !terminal;
  return (
    <>
      <If when={desktop() && !terminal}>
        <SearchField />
      </If>
      <If when={phone() && currentRoute().name !== "search"}>
        <IconButton name="search" label={t("nav.search")} onPress={() => open(SEARCH)} />
      </If>
      <AccountAction />
      <If when={(controlsInTitleBar() && !sidebarShown()) || phone()}>
        <Account compact placement="bottom" align="end" />
      </If>
    </>
  );
}

/** The header of a page: Back (and Forward where there is room), the
 * page's title when `title` shows, and the account's action. Where the
 * title bar holds the controls (`controlsInTitleBar`), only the title, or
 * a little room above the page. */
export function PageHeader(props: { title: string; showTitle?: boolean; shown?: () => boolean; root?: boolean }) {
  return (
    <If when={phonePageHeader()} else={<ClassicPageHeader title={props.title} showTitle={props.showTitle} shown={props.shown} />}>
      <PhonePageHeader title={props.title} root={props.root} />
    </If>
  );
}

function ClassicPageHeader(props: { title: string; showTitle?: boolean; shown?: () => boolean }) {
  const desktop = () => layout() === "desktop";
  return (
    <If
      when={!controlsInTitleBar()}
      else={
        <If when={props.showTitle ?? false} else={<View class="h-3" />}>
          <View class="min-h-14 flex-row items-center px-4">
            <Text role="header" class="line-clamp-1 flex-1 text-lg font-bold text-foreground">
              {props.title}
            </Text>
          </View>
        </If>
      }
    >
      {/* The window's header region while its page shows (Ctrl+Up): one
          stop of Tab, Left and Right between its buttons. */}
      <Region.Provider value={{ name: "header", when: props.shown }}>
      <Toolbar
        accessibilityLabel={t("nav.header")}
        class={
          terminal
            ? "items-center gap-1"
            : layout() === "phone"
              ? "min-h-12 items-center gap-2 px-3 pb-1 pt-[env(safe-area-inset-top)]"
              : "min-h-14 items-center gap-2 px-4 pt-[env(safe-area-inset-top)]"
        }
      >
        <NavControls />
        <If when={props.showTitle ?? false}>
          <Text role="header" class="line-clamp-1 flex-1 text-lg font-bold text-foreground">
            {props.title}
          </Text>
        </If>
        <View class="flex-1" />
        <TrailingControls />
        {/* Closes the main window, as the title bar's close would: it hides
            while the tray keeps the app (the music plays on). Only where
            there is no title bar of the app's own (Linux keeps the
            system's, which a tiling desktop does not draw). */}
        <If when={desktop() && !terminal && hasAppWindow}>
          <IconButton name="close" label={t("nav.closeWindow")} hint onPress={closeMainWindow} />
        </If>
      </Toolbar>
      </Region.Provider>
    </If>
  );
}
