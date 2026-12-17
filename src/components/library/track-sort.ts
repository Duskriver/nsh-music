// How a playlist's tracks are shown: ordered as the playlist has them or by
// one of the built-in sorts, and as a list or compact. Only what is shown
// changes: playing a track still plays the playlist in its original order
// from that track.

import { locale, signal, Storage } from "nsh";
import { t } from "../../i18n";
import type { Track } from "../../backend/types";

export type TrackSort = "custom" | "title" | "artist" | "album" | "added" | "release" | "duration";
export type TrackView = "list" | "compact";

const TRACK_VIEW_KEY = "ui:trackView";

/** The chosen order, whether it runs against its usual direction, and the
 * view, kept while the app runs (view persisted across runs). */
export const trackSort = signal<TrackSort>("custom");
export const trackReversed = signal(false);
export const trackView = signal<TrackView>("list");

Storage.getItem(TRACK_VIEW_KEY)
  .then((saved) => {
    if (saved === "list" || saved === "compact") trackView.set(saved);
  })
  .catch(() => {});

/** Switches the playlist track row density and persists it. */
export function setTrackView(view: TrackView): void {
  trackView.set(view);
  Storage.setItem(TRACK_VIEW_KEY, view).catch(() => {});
}

/** Picks `order`; picking the one in use again turns it round. Custom order
 * has no other direction. */
export function chooseSort(order: TrackSort): void {
  if (order === trackSort() && order !== "custom") {
    trackReversed.set(!trackReversed());
    return;
  }
  trackSort.set(order);
  trackReversed.set(false);
}

/** The way `order` runs: title, artist, album and duration up (A to Z,
 * shortest first), recently added and release date down (newest first),
 * each turned round when `reversed`. */
export function directionOf(order: TrackSort, reversed: boolean): "asc" | "desc" {
  const usual = order === "added" || order === "release" ? "desc" : "asc";
  return reversed ? (usual === "asc" ? "desc" : "asc") : usual;
}

/** The order ids offered by the sort menu, in display order. */
export const TRACK_SORT_IDS: readonly TrackSort[] = ["custom", "title", "artist", "album", "added", "release", "duration"];

/** Localized label for a sort order (tracked by current locale). */
export function sortLabel(order: TrackSort): string {
  return t(`sort.orders.${order}`);
}

/** Localized label for a track density view (tracked by current locale). */
export function viewLabel(view: TrackView): string {
  return t(`sort.views.${view}`);
}

/** A time in ms, or -Infinity when `iso` is not a date (so it sorts last). A
 * bare year counts as its first day. */
function time(iso: string | undefined): number {
  const ms = Date.parse(iso ?? "");
  return Number.isNaN(ms) ? -Infinity : ms;
}

type SortToken = string | number;

/** Natural sort fallback for NSH 0.9.0, before Intl.Collator (#5740). */
function tokenize(text: string): SortToken[] {
  const parts = text.toLowerCase().match(/\d+|\D+/g);
  if (!parts) return [];
  return parts.map((part) => (/^\d/.test(part) ? Number(part) : part));
}

function compareTokens(left: SortToken[], right: SortToken[]): number {
  const len = Math.min(left.length, right.length);
  for (let i = 0; i < len; i++) {
    const x = left[i];
    const y = right[i];
    if (typeof x === "number" && typeof y === "number") {
      if (x !== y) return x - y;
      continue;
    }
    const sx = String(x);
    const sy = String(y);
    if (sx < sy) return -1;
    if (sx > sy) return 1;
  }
  return left.length - right.length;
}

/** `tracks` in `order`, turned round when `reversed`; the playlist's order is
 * returned as it came. A tie stays in the playlist's order, and a track with
 * no date comes last in either direction. */
export function sortTracks(tracks: Track[], order: TrackSort, reversed = false): Track[] {
  if (order === "custom") return tracks;
  const sign = reversed ? -1 : 1;
  if (order === "added" || order === "release") {
    const field = order === "added" ? "addedAt" : "releaseDate";
    return tracks
      .map((track, index) => ({ track, index, ms: time(track[field]) }))
      .sort((a, b) => {
        if (a.ms !== b.ms) {
          if (a.ms === -Infinity) return 1;
          if (b.ms === -Infinity) return -1;
          return (b.ms - a.ms) * sign;
        }
        return a.index - b.index;
      })
      .map((entry) => entry.track);
  }
  if (order === "duration") {
    return tracks
      .map((track, index) => ({ track, index }))
      .sort((a, b) => (a.track.durationMs - b.track.durationMs) * sign || a.index - b.index)
      .map((entry) => entry.track);
  }
  const field = order === "title" ? "name" : order === "artist" ? "artists" : "album";
  if (typeof Intl.Collator === "function") {
    const compare = new Intl.Collator(locale(), { numeric: true, sensitivity: "accent" }).compare;
    // Keep ties stable in either direction and skip collation for repeated artists and albums.
    return tracks.slice().sort((a, b) => {
      const left = a[field];
      const right = b[field];
      return left === right ? 0 : compare(left, right) * sign;
    });
  }
  return tracks
    .map((track, index) => ({ track, index, tokens: tokenize(track[field]) }))
    .sort((a, b) => compareTokens(a.tokens, b.tokens) * sign || a.index - b.index)
    .map((entry) => entry.track);
}
