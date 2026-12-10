// The main content's navigation: one stack for every shell. Home, Search
// and Library are roots (choosing one replaces the stack);
// collections are pushed on top.
// Desktop's Back and Forward move through it; Forward re-opens what Back
// (or the system's back: Escape, Alt+Left, the mouse's back button, Android's
// back) took off.

import { batch, effect, platform, signal, untracked } from "nsh";
import { createNavStack } from "nsh/base";

/** A page of the main content. */
export type Route =
  | { name: "home" }
  | { name: "library" }
  | { name: "search" }
  | { name: "collection"; uri: string }
  | { name: "settings" };

/** The root routes: the same objects every time, so a stack that keeps one
 * keeps its page. */
export const HOME: Route = { name: "home" };
export const LIBRARY: Route = { name: "library" };
export const SEARCH: Route = { name: "search" };
export const SETTINGS: Route = { name: "settings" };

/** The stack (made once: it keeps its pages across hot updates). */
export const nav = createNavStack<Route>([HOME]);

/** Shared search input value kept across the desktop header and search page. */
export const searchQuery = signal("");

/** How pages come and go for the change being made: the sidebar's choice
 * is a switch between places (a cross-fade), Back, Forward and opening a
 * card move through the stack (the slide). Each page reads it as it is
 * shown and as it leaves (`AppPage`). */
const motion = signal<"slide" | "fade">("slide");
export const pageAnimation = () => motion();
let settle: ReturnType<typeof setTimeout> | null = null;
let pendingSwitch: ReturnType<typeof setTimeout> | null = null;
let fadeCommitted = false;

/** How many times a non-root page was switched to from the sidebar
 * (tracked). A collection kept in the stack is entered anew then (its
 * header and rows animate in again, matching a freshly pushed page);
 * going back to it with Back does not increment this. */
const sidebarOpenCount = signal(0);
export const sidebarOpens = () => sidebarOpenCount();

function cancelPendingSwitch(): void {
  if (pendingSwitch !== null) {
    clearTimeout(pendingSwitch);
    pendingSwitch = null;
    fadeCommitted = false;
    motion.set("slide");
  }
}

function resetToSlide(): void {
  cancelPendingSwitch();
  if (settle !== null) {
    clearTimeout(settle);
    settle = null;
  }
  fadeCommitted = false;
  motion.set("slide");
}

/** Whether opening `route` will pop back to a page already in the stack. */
function willPop(route: Route): boolean {
  const routes = nav.routes();
  if (routes.length <= 1) return false;
  if (route.name === "home" || route.name === "library" || route.name === "search") {
    const root = route.name === "home" ? HOME : route.name === "library" ? LIBRARY : SEARCH;
    return routes[0] === root;
  }
  for (let i = routes.length - 2; i >= 0; i--) {
    if (same(routes[i], route)) return true;
  }
  return false;
}

/** Opens `route` from the sidebar: a switch, not a step through the stack. */
export function switchTo(route: Route): void {
  cancelPendingSwitch();
  if (settle !== null) clearTimeout(settle);
  const run = () => {
    batch(() => {
      if (route.name !== "home" && route.name !== "library" && route.name !== "search" && !same(currentRoute(), route)) {
        sidebarOpenCount.update((n) => n + 1);
      }
      navigate(route);
    });
    // Back to the stack's own motion once this change is under way, for the
    // system's back (Escape, the mouse's back button) and the rest.
    settle = setTimeout(() => {
      settle = null;
      fadeCommitted = false;
      motion.set("slide");
    }, 400);
  };
  if (willPop(route) && !fadeCommitted) {
    // Commit `animation: "fade"` on the leaving screen before popping it;
    // popping in the same turn drops its ScreenConfig update with Delete
    // and leaves the native stack reading its settled `"slide"` animation.
    motion.set("fade");
    pendingSwitch = setTimeout(() => {
      pendingSwitch = null;
      fadeCommitted = true;
      run();
    }, 0);
    return;
  }
  motion.set("fade");
  fadeCommitted = true;
  run();
}

/** The most pages kept above the root. Each page in the stack stays alive
 * (its list, its views, its covers), so a stack that only grew would hold
 * every page visited: past this, the oldest go once the new page is in.
 * Their data stays cached, so going to one again shows it at once; only
 * Back no longer reaches it. Mobile keeps fewer mounted pages to save RAM. */
const MAX_PAGES = platform.desktop ? 4 : 2;
/** After a push's slide, so trimming the bottom does not disturb it. */
const TRIM_AFTER_MS = 600;
let trimTimer: ReturnType<typeof setTimeout> | null = null;

function trimSoon(): void {
  if (trimTimer !== null) clearTimeout(trimTimer);
  trimTimer = setTimeout(() => {
    trimTimer = null;
    const routes = nav.routes();
    if (routes.length <= MAX_PAGES + 1) return;
    // The same route objects: the stack keeps the pages it still has.
    // What is ahead stays: nothing on top changed.
    intent = { kind: "keep" };
    nav.setRoutes([routes[0], ...routes.slice(routes.length - MAX_PAGES)]);
  }, TRIM_AFTER_MS);
}

/** Routes Back took off, the next Forward last. */
const ahead = signal<Route[]>([]);
/** What the app's own change of the stack means for what is ahead: Forward
 * keeps the rest, opening a page or a root clears it. Read by the effect
 * below when it sees the change. */
let intent: { kind: "forward"; route: Route } | { kind: "clear" } | { kind: "keep" } | null = null;
let previous: readonly Route[] = nav.routes();

// Hear every change of the stack, the system's back included: a pop puts
// what it took off ahead; Forward keeps the rest; anything else clears it.
effect(() => {
  const routes = nav.routes();
  untracked(() => {
    const before = previous;
    previous = routes;
    const mine = intent;
    intent = null;
    if (mine?.kind === "clear") {
      ahead.set([]);
      return;
    }
    if (mine?.kind === "keep") return;
    if (mine?.kind === "forward" && routes[routes.length - 1] === mine.route) return;
    const popped = routes.length < before.length && routes.every((r, i) => r === before[i]);
    if (popped) ahead.update((a) => [...a, ...before.slice(routes.length).reverse()]);
    else if (routes.length !== before.length || routes.some((r, i) => r !== before[i])) ahead.set([]);
  });
});

function same(a: Route | undefined, b: Route): boolean {
  if (!a || a.name !== b.name) return false;
  return a.name !== "collection" || (b.name === "collection" && a.uri === b.uri);
}

/** The page on top (tracked where it is read). */
export function currentRoute(): Route {
  const routes = nav.routes();
  return routes[routes.length - 1];
}

/** The root the stack starts at: Home, Search or Library (tracked). */
export function currentRoot(): Route {
  return nav.routes()[0];
}

function navigate(route: Route): void {
  if (route.name === "home" || route.name === "library" || route.name === "search") {
    openRoot(route.name === "home" ? HOME : route.name === "library" ? LIBRARY : SEARCH);
    return;
  }
  if (same(currentRoute(), route)) return;
  const routes = nav.routes();
  for (let i = routes.length - 2; i >= 0; i--) {
    if (same(routes[i], route)) {
      nav.pop(routes.length - 1 - i);
      return;
    }
  }
  if (same(ahead()[ahead().length - 1], route)) {
    forward();
    return;
  }
  intent = { kind: "clear" };
  nav.push(route);
  trimSoon();
}

/** Opens `route`: a root replaces the stack. A collection already in the
 * stack is gone back to (Back's motion, its page as it was); the next one
 * ahead is gone forward to; any other is pushed (Forward's motion). */
export function open(route: Route): void {
  resetToSlide();
  navigate(route);
}

/** Switches the stack's root from a top-level mobile tab (`HOME`, `SEARCH`,
 * `LIBRARY`) with a peer cross-fade rather than a hierarchical push/pop slide. */
export function switchRoot(root: Route): void {
  cancelPendingSwitch();
  if (settle !== null) clearTimeout(settle);
  const routes = nav.routes();
  if (routes.length === 1 && routes[0] === root) {
    openRoot(root);
    return;
  }
  const run = () => {
    openRoot(root);
    settle = setTimeout(() => {
      settle = null;
      fadeCommitted = false;
      motion.set("slide");
    }, 400);
  };
  if (routes.length > 1 && routes[0] === root && !fadeCommitted) {
    motion.set("fade");
    pendingSwitch = setTimeout(() => {
      pendingSwitch = null;
      fadeCommitted = true;
      run();
    }, 0);
    return;
  }
  motion.set("fade");
  fadeCommitted = true;
  run();
}

/** How many times a root has been opened (tracked): from the sidebar or a
 * tab, even the one shown. A root's page kept in the stack is entered anew
 * then (its lists come in again: `createListWave`'s `reenter`); gone back to
 * with Back, it is not. */
const rootOpenCount = signal(0);
export const rootOpens = () => rootOpenCount();

/** Makes `root` (`HOME`, `SEARCH`, `LIBRARY`) the stack's root: back to it
 * when it is already, else the stack replaced; nothing ahead. */
function openRoot(root: Route): void {
  cancelPendingSwitch();
  batch(() => {
    rootOpenCount.update((n) => n + 1);
    if (nav.routes().length === 1 && nav.routes()[0] === root) return;
    intent = { kind: "clear" };
    if (nav.routes()[0] === root) nav.popToRoot();
    else nav.setRoutes([root]);
  });
}

/** Whether Back has a page to go to (tracked). */
export const canBack = () => nav.routes().length > 1;

/** Whether Forward has a page to go to (tracked). */
export const canForward = () => ahead().length > 0;

export function back(): void {
  resetToSlide();
  if (nav.routes().length > 1) nav.pop();
}

export function forward(): void {
  resetToSlide();
  const next = ahead()[ahead().length - 1];
  if (!next) return;
  ahead.update((a) => a.slice(0, -1));
  intent = { kind: "forward", route: next };
  nav.push(next);
  trimSoon();
}

/** Back to Home, with nothing ahead (signing out). */
export function resetNav(): void {
  cancelPendingSwitch();
  batch(() => {
    const routes = nav.routes();
    if (routes.length !== 1 || routes[0] !== HOME) {
      intent = { kind: "clear" };
      nav.setRoutes([HOME]);
    }
    ahead.set([]);
  });
}
