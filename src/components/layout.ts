// Which shell the window gets: the desktop's (sidebar, pages, player bar),
// the phone's (one column, tabs, a mini player) or the terminal's. A desktop
// window keeps the desktop's at any size: narrow, its sidebar is a rail and
// its player bar keeps only what fits.

import { computed, platform, signal, Storage, windowSize } from "nsh";

type Layout = "desktop" | "phone" | "terminal";

const SIDEBAR_KEY = "visual:sidebar-collapsed";
const collapsed = signal(false);

Storage.getItem(SIDEBAR_KEY)
  .then((saved) => collapsed.set(saved === "1"))
  .catch(() => {});

/** Whether the sidebar is folded by the user (tracked). */
export const sidebarCollapsed = () => collapsed();

/** Folds the sidebar, or opens it again, and remembers it. */
export function toggleSidebar(): void {
  const next = !collapsed();
  collapsed.set(next);
  Storage.setItem(SIDEBAR_KEY, next ? "1" : "0").catch(() => {});
}

/** With the pages narrower than this, the desktop's player bar is compact:
 * one row, what plays on the left, the transport on the right, no position
 * or volume. */
const COMPACT_BAR = 760;
/** Narrower than this, it is stacked: two rows, what plays over the
 * transport. */
const STACKED_BAR = 520;
/** The desktop sidebar's widths (a rail, and open), and the shell's gaps
 * around and between it and the pages. */
const RAIL_WIDTH = 72;
/** The open sidebar's width, pt: 274 in a wide window, 228 in a middle one
 * (860 to 1100pt), so the pages keep their room. The user menu is as wide
 * as the account row (`accountMenuWidth`), so it lines up with it edge to
 * edge at either width. */
const SIDEBAR_WIDE = 274;
const SIDEBAR_MIDDLE = 228;
/** The account panel's padding and border on each side (8 + 1). */
const ACCOUNT_INSET = 2 * (8 + 1);
const SHELL_GAPS = 3 * 8;
/** Narrower than this, a page in a browser gets the phone's layout. */
const WEB_NARROW = 640;
/** Narrower than this, the desktop's sidebar is a rail. */
const RAIL = 860;
/** Wider than this, track lists have room for an album column. */
const ALBUM_COLUMN = 1100;

const layoutMemo = computed<Layout>(() => {
  if (platform.idiom === "terminal") return "terminal";
  // A browser's page is as wide as its window: narrow, it is laid out as
  // a phone's (a phone's browser, or a sliver of a desktop's).
  if (!platform.desktop || (platform.os === "web" && windowSize().width < WEB_NARROW)) return "phone";
  return "desktop";
});

/** The layout for the window now (tracked, memoized across pixel resizes). */
export function layout(): Layout {
  return layoutMemo();
}

/** Compact touch layout, including narrow browser windows. */
export const phoneLayout = () => layout() === "phone";
export const phonePageHeader = () => phoneLayout() && platform.os !== "ios";
export const touchTarget = platform.os === "android" ? 48 : 44;

const railSidebarMemo = computed(() => windowSize().width < RAIL);
/** Whether the desktop's sidebar is a rail of icons (tracked): the window
 * is too narrow for it open. */
export const railSidebar = () => railSidebarMemo();

const sidebarShownMemo = computed(() => !sidebarCollapsed());
/** Whether the desktop's sidebar shows at all (tracked): the user can fold
 * it away entirely. */
export const sidebarShown = () => sidebarShownMemo();

const openSidebarWidthMemo = computed(() =>
  railSidebarMemo() ? RAIL_WIDTH : windowSize().width < ALBUM_COLUMN ? SIDEBAR_MIDDLE : SIDEBAR_WIDE,
);
/** The desktop sidebar's width when shown, pt (tracked). */
export const openSidebarWidth = () => openSidebarWidthMemo();

const sidebarWidthMemo = computed(() => (sidebarShownMemo() ? openSidebarWidthMemo() : 0));

const barSizeMemo = computed<"full" | "compact" | "stacked">(() => {
  // The pages' width, which the bar floats over.
  const w = windowSize().width - sidebarWidthMemo() - (sidebarShownMemo() ? SHELL_GAPS : 2 * 8);
  return w < STACKED_BAR ? "stacked" : w < COMPACT_BAR ? "compact" : "full";
});
/** How the desktop's player bar is laid out (tracked). */
export const barSize = () => barSizeMemo();

const accountMenuWidthMemo = computed(
  () => (railSidebarMemo() || !sidebarShownMemo() ? SIDEBAR_WIDE : sidebarWidthMemo()) - ACCOUNT_INSET,
);
/** The user menu's width, pt (tracked): the account row's, so it opens flush
 * with it; from the rail or the header, the wide sidebar's row. */
export const accountMenuWidth = () => accountMenuWidthMemo();

const wideTracksMemo = computed(() => layoutMemo() === "desktop" && windowSize().width > ALBUM_COLUMN);
/** Whether there is room for the album column of track lists (tracked). */
export const wideTracks = () => wideTracksMemo();

const pageEndMemo = computed(() =>
  layoutMemo() === "terminal" ? "" : layoutMemo() === "phone" ? "pb-8" : barSizeMemo() === "stacked" ? "pb-36" : "pb-28",
);
/** The room a page leaves at its end: on the desktops the player floats
 * over the bottom of the pages, so their last rows scroll clear of it. */
export const pageEnd = () => pageEndMemo();

const playerOverlapMemo = computed(() => (layoutMemo() !== "desktop" ? 0 : barSizeMemo() === "stacked" ? 144 : 112));
/** How much of a page's bottom the floating player covers, points (as
 * `pageEnd`'s room): what the keyboard scrolls a row clear of. */
export const playerOverlap = () => playerOverlapMemo();

/** Geometry shared by mobile content and its loading views. */
export const PHONE_CARD_WIDTH = 148;
export const PHONE_CARD_GAP = 12;
export const PHONE_CARD_STEP = PHONE_CARD_WIDTH + PHONE_CARD_GAP;
export const PHONE_HERO_SIZE = 184;
export const PHONE_LIBRARY_COVER = 52;
export const PHONE_LIBRARY_ROW = 68;
export const PHONE_TRACK_COVER = 46;

export const phoneTrackHeight = (compact: boolean) => (compact ? 48 : 60);
export const phoneTrackHeightClass = (compact: boolean) => (compact ? "h-12" : "h-15");
