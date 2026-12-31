// Motion over NSH's native animation: short entrances that explain where
// content came from. Every motion here honors the user's reduced-motion
// setting (NSH skips it then).
//
// A motion plays when it is created. Create it once, in a component body,
// and bind the style it gives: an `enter(...)` written inside a binding is
// created again, and so played again, whenever that binding re-runs. A
// component from `nsh/base` (a `Button`) reads all its props in one binding,
// so a prop that ticks (`selected` following the player) would replay it.

import {
  Animated,
  type AnimatedValue,
  batch,
  cleanup,
  type CompositeAnimation,
  computed,
  createAnimatedValue,
  createMotion,
  type Easing,
  effect,
  LayoutAnimation,
  linkedSignal,
  platform,
  reduceMotion,
  signal,
  untracked,
  type Motion,
  type MotionName,
  type MotionOptions,
  type MotionSpec,
} from "nsh";
import { DURATION, EASING, SPRING } from "./tokens";
import { phoneLayout } from "../layout";

/** Keep a previously visible layer mounted through its exit. The caller
 * clears the flag at completion. Reopening cancels the exit, and repeated
 * updates while hidden must not start another one. */
export function exitPending(visible: () => boolean) {
  const phase = computed<"initial" | "shown" | "leaving">((previous) => {
    if (visible()) return "shown";
    return previous === "shown" || previous === "leaving" ? "leaving" : "initial";
  });
  return linkedSignal(() => phase() === "leaving" && !untracked(reduceMotion));
}

/** Tracks whether a mobile list is actively being scrolled/flung so ambient
 * shaders (e.g. MiniPlayer's PlayerGlass) yield the frame budget to scrolling. */
const scrolling = signal(false);
let scrollSettle: ReturnType<typeof setTimeout> | null = null;

export const listScrolling = () => scrolling();

export function onMobileScrollStart(): void {
  if (!phoneLayout()) return;
  if (scrollSettle !== null) {
    clearTimeout(scrollSettle);
    scrollSettle = null;
  }
  if (!untracked(scrolling)) scrolling.set(true);
}

export function onMobileScrollEnd(delayMs = 0): void {
  if (!untracked(scrolling)) return;
  if (scrollSettle !== null) clearTimeout(scrollSettle);
  if (delayMs <= 0) {
    scrollSettle = null;
    scrolling.set(false);
    return;
  }
  scrollSettle = setTimeout(() => {
    scrollSettle = null;
    scrolling.set(false);
  }, delayMs);
}

/** A style that plays `preset` once when the view mounts; spread it into
 * `style`. Call it in a component body, or on a plain host view whose style
 * reads nothing else. */
export function enter(preset: MotionName = "fadeInUp", delay = 0) {
  return untracked(() => createMotion({ enter: preset, delay }).style);
}

/** A style that plays `preset` when the view mounts (after `firstDelay`),
 * and replays it (after `delay`) whenever `wave.entry()` advances past its
 * initial value (e.g. a kept page switched to again from the sidebar).
 * Settled immediately if `wave.cancel()` is called (e.g. user starts scrolling). */
export function enterOn(preset: MotionName, wave: ListWave, delay = 0, firstDelay = delay) {
  const m = untracked(() => createMotion(reduceMotion() ? undefined : { initial: { opacity: 0 } }));
  let offCancel: (() => void) | null = null;
  let seq = 0;
  const clearCancel = () => {
    offCancel?.();
    offCancel = null;
  };
  const play = (wait: number) => {
    const ticket = ++seq;
    clearCancel();
    if (reduceMotion()) {
      m.reset();
      return;
    }
    m.stop();
    m.opacity.set(0);
    offCancel = wave.onCancel(() => {
      offCancel = null;
      if (ticket !== seq) return;
      seq++;
      m.reset();
    });
    void m.play(preset, { delay: wait }).then(({ finished }) => {
      if (finished && ticket === seq) clearCancel();
    });
  };
  untracked(() => {
    if (!reduceMotion()) play(firstDelay);
  });
  let last = untracked(() => wave.entry());
  effect(() => {
    const now = wave.entry();
    untracked(() => {
      if (now === last) return;
      last = now;
      if (now <= 0) return;
      play(delay);
    });
  });
  cleanup(() => {
    seq++;
    clearCancel();
    m.stop();
  });
  return m.style;
}

// ---- Lean motions ----
//
// A list item's entrance moves two channels of a view (a row: its opacity
// and `translateX`; its cover: opacity and `rotateY`). `createMotion` makes
// an animated value for each of its nine channels (and two more nodes for
// the scale), so every cell of every list would cost eleven native nodes
// per motion, made, stopped and released with it. These make only the
// channels that move, and play the same keyframes on them with the same
// timing (`Animated.keyframes` is what a motion runs on each channel).

/** The channels lean motions move, with where each rests. */
const REST = { opacity: 1, translateX: 0, translateY: 0, rotateX: 0, rotateY: 0 } as const;
type LeanChannel = keyof typeof REST;

/** Keyframes of each channel, played with one timing (`MotionSpec`'s
 * per-channel form). */
interface LeanSpec<C extends LeanChannel> {
  tracks: Record<C, { offset: number; value: number }[]>;
  duration: number;
  easing: Easing;
}

/** Animated values for `channels` only, at rest, and keyframes to play on
 * them; as a `Motion` plays, honouring reduced motion (it lands where it
 * ends). */
function leanMotion<C extends LeanChannel>(channels: readonly C[]) {
  const values = {} as Record<C, AnimatedValue>;
  for (const c of channels) values[c] = createAnimatedValue(REST[c]);
  let running: CompositeAnimation | null = null;
  const stop = () => {
    running?.stop();
    running = null;
  };
  return {
    values,
    play(spec: LeanSpec<C>, delay: number, onDone?: () => void) {
      stop();
      if (reduceMotion()) {
        for (const c of channels) {
          const track = spec.tracks[c];
          values[c].set(track[track.length - 1].value);
        }
        onDone?.();
        return;
      }
      running = Animated.parallel(
        channels.map((c) =>
          Animated.keyframes(values[c], { keyframes: spec.tracks[c], duration: spec.duration, easing: spec.easing, delay }),
        ),
      );
      void running.start(({ finished }) => {
        if (finished) onDone?.();
      });
    },
    stop,
    /** Stops it and puts every channel back at rest. */
    reset() {
      stop();
      for (const c of channels) values[c].set(REST[c]);
    },
  };
}

/** A motion made the first time it is wanted (`get()`): until then its
 * `style` binds nothing, which looks the same (a motion at rest changes
 * nothing), so a control that may never move (a glyph never hovered, never
 * swapped) makes no native nodes, and none are stopped and released when
 * it goes. Read `style` where it binds (`style={m.style}`): it follows. */
export function lazyMotion(options?: MotionOptions) {
  const made = signal<Motion | null>(null);
  // Lazy allocation is imperative. A caller tracking a glyph or a label
  // must not subscribe to the motion it creates and replay the entrance.
  const get = (): Motion => untracked(() => {
    let m = made();
    if (!m) {
      m = createMotion(options);
      made.set(m);
    }
    return m;
  });
  return {
    /** The motion's style once it is made (tracked). */
    get style() {
      return made()?.style;
    },
    /** The motion, made now if it was not. */
    get,
    /** Plays `motion` (making it first). */
    play(motion: MotionName | MotionSpec, play?: Parameters<Motion["play"]>[1]) {
      return get().play(motion, play);
    },
    /** Stops it where it is (nothing if never made). */
    stop() {
      untracked(made)?.stop();
    },
    /** Puts it back at rest (nothing if never made: it is at rest). */
    reset() {
      untracked(made)?.reset();
    },
  };
}

/** The curve a list's items come in on: a cubic ease-out. Gentler at the
 * start than `SMOOTH_OUT`, which covers most of the way at once, so the
 * staircase a wave draws (each item a step behind the one before) stays
 * readable while it runs. */
const WAVE_EASE: [number, number, number, number] = [0.33, 1, 0.68, 1];

/** How far a list's items travel as they come in, points (each a little
 * more or less: `WAVE_VARY`). */
const WAVE_DISTANCE = 24;

/** An item sliding in along `axis` from `distance` points away (positive:
 * from the right, or from below) while it fades in, in one segment. A row comes in with `translateX` (NSH's
 * `fadeInRight`: right to left), a card with `translateY` (`fadeInUp`); each
 * as one piece.
 *
 * Keyframes ease each segment on its own (as CSS does): an overshoot as a
 * second segment starts the curve again, so the item all but stops short of
 * its place and then jumps the rest of the way, a visible hitch. The slide
 * is one segment; only the fade, which holds once it is in, has two. */
function slideIn<A extends "translateX" | "translateY">(axis: A, distance: number, duration: number): LeanSpec<"opacity" | A> {
  return {
    tracks: {
      opacity: [
        { offset: 0, value: 0 },
        { offset: 0.6, value: 1 },
        { offset: 1, value: 1 },
      ],
      [axis]: [
        { offset: 0, value: distance },
        { offset: 1, value: 0 },
      ],
    } as LeanSpec<"opacity" | A>["tracks"],
    duration,
    easing: WAVE_EASE,
  };
}

/** A skeleton's pulse (transitions.dev "Skeleton loader and reveal"): its
 * shapes dim to half and back, once a second, while the content loads. */
export const SKELETON_PULSE: MotionSpec = {
  keyframes: { opacity: [1, 0.5, 1] },
  duration: 1000,
  easing: EASING.inOut,
  iterations: "infinite",
};

/** The reveal: the skeleton fades out as the content fades in over it, both
 * over the same time. (The reference also cross-blurs them by 2px; NSH
 * cannot animate a filter, so it is a cross-fade alone.) */
export const REVEAL_IN: MotionSpec = {
  keyframes: { opacity: [0, 1] },
  duration: DURATION.slow,
  easing: EASING.inOut,
};
export const REVEAL_OUT: MotionSpec = {
  keyframes: { opacity: [1, 0] },
  duration: DURATION.slow,
  easing: EASING.inOut,
};

/** The wave lists enter in: each item about a step after the one before it
 * (rows top to bottom, cards left to right), so the items in motion form a
 * staircase, uneven (`WAVE_VARY`): items differ in pace, and neighbours now
 * and then trade places:
 *
 *     --
 *      --
 *       --
 *
 * Only about a screen's worth wait their turn; items past them come in with
 * the last, so the last turn starts within about 0.6s even after a reveal
 * (180 + 11 x 36 + 50 = 626ms). */
export const WAVE = {
  /** Between one item and the next, ms. */
  step: 36,
  /** How many rows down a list take a turn. */
  rows: 12,
  /** How many cards across a row take a turn. */
  cards: 8,
  /** Where an item's wave starts when shown at once (cached). */
  start: 16,
} as const;

/** A fixed pseudo-random number in 0..1 for item `index` (and `salt`, for
 * independent draws): the same for the same item on every render, so the
 * small irregularities never reshuffle. */
function scatter(index: number, salt: number): number {
  let h = Math.imul(index + 1, 0x9e3779b1) ^ Math.imul(salt + 1, 0x85ebca77);
  h = Math.imul(h ^ (h >>> 15), 0x2c1b3c6d);
  h = Math.imul(h ^ (h >>> 12), 0x297a2d39);
  return ((h ^ (h >>> 15)) >>> 0) / 4294967296;
}

/** How much items of a wave differ, so the staircase reads as made by hand,
 * not by a ruler. Each is a fixed draw per item (`scatter`). */
const WAVE_VARY = {
  /** The most an item starts later than its turn, ms: over a step, so now
   * and then an item starts before the one above it, while the wave still
   * runs top to bottom (or left to right) overall. */
  lag: 50,
  /** Distance, as a share either way (24pt: 19 to 29). */
  distance: 0.2,
  /** Duration, as a share either way: some items quicker, some slower. */
  duration: 0.2,
} as const;

/** `base` moved by up to `share` either way, by draw `t` (0..1). */
const vary = (base: number, share: number, t: number) => base * (1 - share + 2 * share * t);

/** How long each item of a wave takes to come in. */
const WAVE_DURATION = DURATION.slow;

/** When items that loaded start their wave: as the skeleton is half gone. */
export const AFTER_REVEAL = DURATION.slow / 2;

/** How long the item at `index` waits in a wave of `turns` items. */
export function waveDelay(index: number, turns: number): number {
  return waveDelayBy(index, turns, WAVE.step);
}

function waveDelayBy(index: number, turns: number, step: number): number {
  return Math.min(index, turns - 1) * step;
}

/** Which way a cover turns as it flips open: about its vertical axis
 * (`rotateY`) or its horizontal one (`rotateX`), from edge-on on one side
 * (`from`: 90° or -90°). */
interface CoverTurn {
  channel: "rotateX" | "rotateY";
  from: number;
}

/** A row's cover turns as the row moves: its left edge swings in toward the
 * viewer, following the row in from the right. */
const ROW_TURN: CoverTurn = { channel: "rotateY", from: -90 };
/** A card's cover turns any of four ways (left, right, up, down), a fixed
 * draw per card, so a row of cards doesn't flip in step. */
const CARD_TURNS: CoverTurn[] = [
  { channel: "rotateY", from: -90 },
  { channel: "rotateY", from: 90 },
  { channel: "rotateX", from: 90 },
  { channel: "rotateX", from: -90 },
];

/** A cover flipping open (NSH's `flipInY` / `flipInX`, in our tokens) over
 * `duration`: it turns from edge-on to face the viewer in one segment (an
 * overshoot would restart the curve: see `slideIn`), fading in over the
 * first part of the turn. The other axis stays at rest. */
function coverFlipSpec(turn: CoverTurn, duration: number): LeanSpec<"opacity" | "rotateX" | "rotateY"> {
  const still = [
    { offset: 0, value: 0 },
    { offset: 1, value: 0 },
  ];
  const turning = [
    { offset: 0, value: turn.from },
    { offset: 1, value: 0 },
  ];
  return {
    tracks: {
      opacity: [
        { offset: 0, value: 0 },
        { offset: 0.5, value: 1 },
        { offset: 1, value: 1 },
      ],
      rotateX: turn.channel === "rotateX" ? turning : still,
      rotateY: turn.channel === "rotateY" ? turning : still,
    },
    duration,
    easing: WAVE_EASE,
  };
}

/** How far the viewer is from a flipping cover, points: near enough that the
 * turn reads as 3D, far enough that its near edge doesn't balloon. */
const COVER_PERSPECTIVE = 600;

/** An item comes in in layers, each on its own timeline: the item itself
 * (the staircase), then its cover's flip and its words' slide, each this
 * long after the item starts, ms, plus up to `spread` of its own, drawn
 * apart, so sometimes the cover leads, sometimes the words. */
const LAYER_LAG = {
  cover: { base: 30, spread: 100 },
  text: { base: 50, spread: 110 },
} as const;

/** How far an item's words travel on top of the item, points (a little more
 * or less: `WAVE_VARY.distance`). */
const TEXT_DISTANCE = 10;

/** A terminal draws no motion. */
const platformTerminal = () => platform.idiom === "terminal";

// ---- List waves ----
//
// A list's visible items come in as a wave when its page opens (or when new
// search results arrive); going back to it in the stack shows it as it was,
// with nothing coming in. Items scrolled into view later appear immediately
// at rest, and settled cells detach their animated transform styles so fast
// scrolling through long playlists allocates no animated nodes and pays no
// per-cell style recomputation.

/** How long after the page is entered (or the content shows) its visible
 * items still come in as an opening wave; items shown after that (or once the
 * user scrolls) appear immediately at rest. */
const OPENING = 300;

/** A list's entrances: one per list (a child per card row), made where the
 * list's content is made. */
export interface ListWave {
  /** How many times the page has been entered (tracked): 0 while it is not
   * shown yet, then 1, and one more each time it is opened again (a root or
   * sidebar playlist chosen again: `reenter`). Going back to it doesn't enter
   * it again. */
  entry(): number;
  /** Asks to bring item `key` (at `index`) in during the opening window;
   * `run` gets its delay (ms) after the opening items in this tick are put in
   * order. Returns `true` when queued for opening, else `false`. Only items
   * near the viewport participate so off-screen overscan cells allocate no
   * animation nodes. */
  request(key: string, index: number, turns: number, run: (delay: number) => void): boolean;
  /** Closes the active opening window and settles any running opening
   * animations immediately (called when the user starts scrolling). */
  cancel(): void;
  /** Registers a settle callback invoked when `cancel()` fires; returns an
   * unsubscribe function. */
  onCancel(fn: () => void): () => void;
  /** Feeds `List`'s `onViewableItemsChange` so re-entries only animate rows
   * actually in view, and scrolling away cancels any active opening wave. */
  onViewableItemsChange(info: { viewableItems: { index: number; isViewable: boolean }[] }): void;
  /** Starts a new wave for items not shown yet (a new search's results). */
  restart(): void;
  /** A wave of its own over the same entries, starting `offset` ms later (a
   * row of cards in a page). */
  child(offset?: number): ListWave;
}

/** Makes a list's wave. `isTop`: whether its page is the one shown
 * (tracked). `reenter`: a count (tracked) that goes up each time the page is
 * opened anew (a root or sidebar collection chosen again: `rootOpens`,
 * `sidebarOpens`); its visible items come in again then. `afterReveal`: its
 * content took a skeleton's place, so the first wave waits for the skeleton
 * to half fade. */
export function createListWave(options: { isTop: () => boolean; reenter?: () => number; afterReveal?: boolean }): ListWave {
  const made = Date.now();
  // Entered when it first shows, and again when it is opened anew while or
  // as it shows. Going back to it (a pop) shows it as it was, with nothing
  // coming in again: an opening seen while the page was not shown is taken
  // as seen, so it does not replay once the page is gone back to.
  const entries = signal(untracked(options.isTop) ? 1 : 0);
  let seenOpens = untracked(() => options.reenter?.() ?? 0);
  let windowStart = made;
  let closed = false;
  const cancels = new Set<() => void>();
  const clearPendingCallbacks = new Set<() => void>();
  const cancel = () => {
    closed = true;
    for (const clear of clearPendingCallbacks) clear();
    if (cancels.size === 0) return;
    const fns = Array.from(cancels);
    cancels.clear();
    batch(() => {
      for (const fn of fns) fn();
    });
  };
  const resetOnEntry = new Set<() => void>();
  effect(() => {
    const top = options.isTop();
    const opens = options.reenter?.() ?? 0;
    untracked(() => {
      const opened = opens !== seenOpens;
      seenOpens = opens;
      if (!top) return;
      if (entries() > 0 && !opened) return;
      windowStart = Date.now();
      closed = false;
      for (const reset of resetOnEntry) reset();
      entries.set(entries() + 1);
    });
  });
  const start = () => (options.afterReveal && windowStart === made ? AFTER_REVEAL : WAVE.start);
  const make = (offset: number, restartAt: { at: number }): ListWave => {
    const seen = new Map<string, number>();
    let pending: { index: number; turns: number; run: (delay: number) => void }[] = [];
    let viewFirst = -1;
    let viewLast = -1;
    let entryFirst = -1;
    let entryLast = -1;
    clearPendingCallbacks.add(() => {
      pending = [];
    });
    resetOnEntry.add(() => {
      entryFirst = viewFirst;
      entryLast = viewLast;
    });
    const inView = (index: number, turns: number): boolean => {
      if (viewFirst >= 0 && viewLast >= viewFirst) {
        // Include 1-row margin at each edge for partially visible items
        // (KEYS_VIEWABILITY uses itemVisibleThreshold: 1).
        return index >= viewFirst - 1 && index <= viewLast + 1;
      }
      // Before the first viewability report, the list is at the top: only
      // the first screen's worth enters the wave; off-screen overscan cells
      // stay at rest without allocating animated nodes.
      return index >= 0 && index < turns + 2;
    };
    const flush = () => {
      if (pending.length === 0) return;
      const items = pending.sort((a, b) => a.index - b.index);
      pending = [];
      if (closed) return;
      items.forEach((item, rank) => {
        item.run(start() + offset + waveDelay(rank, item.turns) + Math.round(scatter(item.index, 0) * WAVE_VARY.lag));
      });
    };
    return {
      entry: () => entries(),
      request(key, index, turns, run) {
        const entry = untracked(entries);
        const opening = !closed && Date.now() - Math.max(windowStart, restartAt.at) < OPENING;
        if (!opening || entry === 0 || seen.get(key) === entry || !inView(index, turns)) return false;
        seen.set(key, entry);
        if (pending.length === 0) void Promise.resolve().then(flush);
        pending.push({ index, turns, run });
        return true;
      },
      cancel,
      onCancel(fn) {
        cancels.add(fn);
        return () => {
          cancels.delete(fn);
        };
      },
      onViewableItemsChange(info) {
        let lo = -1;
        let hi = -1;
        for (const t of info.viewableItems) {
          if (!t.isViewable) continue;
          if (lo < 0 || t.index < lo) lo = t.index;
          if (t.index > hi) hi = t.index;
        }
        if (lo < 0) return;
        const moved = entryFirst >= 0 && (lo !== entryFirst || Math.abs(hi - entryLast) > 1);
        viewFirst = lo;
        viewLast = hi;
        if (entryFirst < 0) {
          entryFirst = lo;
          entryLast = hi;
        } else if (moved) {
          cancel();
        }
      },
      restart() {
        closed = false;
        restartAt.at = Date.now();
      },
      child(childOffset = 0) {
        return make(offset + childOffset, restartAt);
      },
    };
  };
  return make(0, { at: 0 });
}

/** An item's entrance in its list's wave, in three layers on their own
 * timelines during page opening: the item (`axis`: a row slides in right to
 * left, a card rises), then its cover's flip and its words' shorter slide.
 * Animated values and styles are allocated lazily only if an opening wave
 * runs, and detached once settled so recycled cells scrolled into view later
 * pay zero animation or style overhead. Call it once in the item's body and
 * read `entrance.style`, `entrance.cover` and `entrance.text`. */
export function listItemEntrance(options: {
  wave: ListWave | undefined;
  key: () => string;
  index: () => number;
  axis: "translateX" | "translateY";
  turns: number;
  /** How its cover turns: `"row"` (in from the right, with the row) or
   * `"any"` (a card: one of four ways). */
  coverTurn?: "row" | "any";
}) {
  const wave = options.wave;
  if (!wave || platformTerminal()) return { style: undefined, cover: undefined, text: undefined };
  const axis = options.axis;
  const lite = untracked(phoneLayout);
  const anyTurn = options.coverTurn === "any";
  const along = (v: AnimatedValue) => (axis === "translateX" ? { translateX: v } : { translateY: v });
  let motions: {
    item: ReturnType<typeof leanMotion<"opacity" | "translateX" | "translateY">>;
    words: ReturnType<typeof leanMotion<"opacity" | "translateX" | "translateY">> | null;
    flip: ReturnType<typeof leanMotion<"opacity" | "rotateX" | "rotateY">> | null;
    itemStyle: { opacity: AnimatedValue; transform: ({ translateX: AnimatedValue } | { translateY: AnimatedValue })[] };
    coverStyle?: {
      opacity: AnimatedValue;
      transform: ({ perspective: number } | { rotateX: AnimatedValue } | { rotateY: AnimatedValue })[];
    };
    textStyle?: { opacity: AnimatedValue; transform: ({ translateX: AnimatedValue } | { translateY: AnimatedValue })[] };
  } | null = null;
  const ensure = () => {
    if (motions) return motions;
    const item = leanMotion(["opacity", axis] as const);
    if (lite) {
      motions = {
        item,
        words: null,
        flip: null,
        itemStyle: { opacity: item.values.opacity, transform: [along(item.values[axis])] },
      };
      return motions;
    }
    const words = leanMotion(["opacity", axis] as const);
    const flip = leanMotion<"opacity" | "rotateX" | "rotateY">(
      anyTurn ? ["opacity", "rotateX", "rotateY"] : ["opacity", "rotateY"],
    );
    motions = {
      item,
      words,
      flip,
      itemStyle: { opacity: item.values.opacity, transform: [along(item.values[axis])] },
      coverStyle: {
        opacity: flip.values.opacity,
        transform: anyTurn
          ? [{ perspective: COVER_PERSPECTIVE }, { rotateX: flip.values.rotateX }, { rotateY: flip.values.rotateY }]
          : [{ perspective: COVER_PERSPECTIVE }, { rotateY: flip.values.rotateY }],
      },
      textStyle: { opacity: words.values.opacity, transform: [along(words.values[axis])] },
    };
    return motions;
  };
  const active = signal(false);
  let last = "";
  let lastEntry = -1;
  let seq = 0;
  let offCancel: (() => void) | null = null;
  const clearCancel = () => {
    offCancel?.();
    offCancel = null;
  };
  const resetActive = () => {
    clearCancel();
    if (active()) {
      motions?.item.reset();
      motions?.words?.reset();
      motions?.flip?.reset();
      active.set(false);
    }
  };
  effect(() => {
    const key = options.key();
    const entry = wave.entry();
    untracked(() => {
      if (key === last && entry === lastEntry) return;
      last = key;
      lastEntry = entry;
      const ticket = ++seq;
      const index = options.index();
      if (!key || reduceMotion()) {
        resetActive();
        return;
      }
      const distance = vary(lite ? 14 : WAVE_DISTANCE, WAVE_VARY.distance, scatter(index, 1));
      const textDistance = vary(TEXT_DISTANCE, WAVE_VARY.distance, scatter(index, 6));
      const turn = anyTurn ? CARD_TURNS[Math.floor(scatter(index, 7) * CARD_TURNS.length)] : ROW_TURN;
      const turns = lite ? Math.min(options.turns, 6) : options.turns;
      const requested = wave.request(key, index, turns, (delay) => {
        if (ticket !== seq || !motions) return;
        const pace = (salt: number) => Math.round(vary(lite ? DURATION.base : WAVE_DURATION, WAVE_VARY.duration, scatter(index, salt)));
        const lag = (layer: { base: number; spread: number }, salt: number) =>
          layer.base + Math.round(scatter(index, salt) * layer.spread);
        let remaining = lite ? 1 : 3;
        const done = () => {
          if (ticket === seq && --remaining === 0) {
            clearCancel();
            active.set(false);
          }
        };
        motions.item.play(slideIn(axis, distance, pace(2)), delay, done);
        motions.flip?.play(coverFlipSpec(turn, pace(4)), delay + lag(LAYER_LAG.cover, 3), done);
        motions.words?.play(slideIn(axis, textDistance, pace(8)), delay + lag(LAYER_LAG.text, 9), done);
      });
      if (!requested) {
        resetActive();
        return;
      }
      const m = ensure();
      m.item.stop();
      m.words?.stop();
      m.flip?.stop();
      // Hidden where each layer starts until its turn comes.
      m.item.values.opacity.set(0);
      m.item.values[axis].set(distance);
      if (m.words) {
        m.words.values.opacity.set(0);
        m.words.values[axis].set(textDistance);
      }
      if (m.flip) {
        m.flip.values.opacity.set(0);
        m.flip.values[turn.channel].set(turn.from);
      }
      clearCancel();
      offCancel = wave.onCancel(() => {
        offCancel = null;
        if (ticket !== seq) return;
        seq++;
        resetActive();
      });
      active.set(true);
    });
  });
  cleanup(() => {
    seq++;
    clearCancel();
    motions?.item.stop();
    motions?.words?.stop();
    motions?.flip?.stop();
  });
  return {
    get style() {
      return active() ? motions?.itemStyle : undefined;
    },
    get cover() {
      return active() ? motions?.coverStyle : undefined;
    },
    get text() {
      return active() ? motions?.textStyle : undefined;
    },
  };
}

/** Animates the layout when `step` changes (a breakpoint is crossed: the
 * sidebar opens or narrows, the player bar or Now Playing rearranges):
 * what moves or resizes glides there, what comes or goes fades. Not on every
 * size change (a window being dragged follows the pointer at once), only
 * when the arrangement does. */
export function animateLayoutOn(step: () => string): void {
  let last: string | null = null;
  effect(() => {
    const now = step();
    if (last !== null && now !== last && !reduceMotion()) {
      const fade = { type: "easeInEaseOut" as const, property: "opacity" as const };
      LayoutAnimation.configureNext({
        duration: DURATION.base,
        update: { type: "spring" as const, ...SPRING.snappy },
        create: fade,
        delete: fade,
      });
    }
    last = now;
  });
}
