// Playback: the player's state as the UI shows it, and the intents that
// change it. The backend owns playback; this mirrors it, moves the position
// on locally between its messages, and shows a control's result at once
// (an optimistic change), the request going out at the same time. A change
// stays on screen until the backend reports it (or, once the request is
// done, a moment later the backend's word wins); unrelated messages (the
// heartbeat) don't wipe it, so nothing flickers back. A control that fails
// drops its change, so nothing stays on screen that did not happen.

import { Animated, cleanup, type CompositeAnimation, computed, createAnimatedValue, Easing, effect, linkedSignal, signal, Storage, untracked } from "nsh";
import { type AudioQuality, backendError, EMPTY_PLAYER, type Item, type PlayerState, type PlayMode, positionAt, type Track } from "../backend/types";
import { t } from "../i18n";
import { invalidateLikedSongs } from "../data/queries";
import { backend } from "./engine";
import { type MessageId, notify, report } from "./feedback";
import { roomEnabled } from "./room";
import { askToSignIn, ready, signedIn } from "./session";

/** A control's change on its way: shown until the backend agrees, or a
 * moment after its request is done (the backend wins), or a time limit. */
interface Pending {
  change: Partial<PlayerState>;
  /** The track this change targets (empty for track-independent settings). */
  trackUri: string;
  started: number;
  settled: number | null;
}

/** How long after its request is done a change still shows when the
 * backend disagrees (its state may lag the request a little), ms. */
const SETTLE_GRACE = 1500;
/** The longest a change shows without the backend agreeing, ms. */
const PENDING_LIMIT = 8000;

const pending = signal<Pending[]>([]);
const seekDraft = signal<number | null>(null);
const volumeDraft = signal<number | null>(null);

/** Keys that belong to the currently loaded track and must be dropped on track switch. */
const TRACK_KEYS = new Set<keyof PlayerState>([
  "trackUri",
  "contextUri",
  "title",
  "artist",
  "album",
  "artwork",
  "durationMs",
  "playing",
  "buffering",
  "positionMs",
  "at",
  "liked",
]);

function isTrackChange(change: Partial<PlayerState>): boolean {
  return (Object.keys(change) as (keyof PlayerState)[]).some((k) => TRACK_KEYS.has(k));
}

function isPureSeek(change: Partial<PlayerState>): boolean {
  const keys = Object.keys(change) as (keyof PlayerState)[];
  return keys.length > 0 && keys.every((k) => k === "positionMs" || k === "at");
}

function agrees(state: PlayerState, change: Partial<PlayerState>): boolean {
  const t = Date.now();
  for (const key of Object.keys(change) as (keyof PlayerState)[]) {
    if (key === "at" || key === "buffering") continue;
    if (key === "positionMs") {
      const actual = positionAt(state, t);
      const expected = positionAt({ ...state, ...change }, t);
      const raw = change.positionMs ?? 0;
      if (Math.abs(actual - expected) > 2000 && Math.abs(actual - raw) > 2000) return false;
      continue;
    }
    if (state[key] !== change[key]) return false;
  }
  return true;
}

let lastBackendTrackUri = "";

/** Drops the changes the backend has caught up with, or that are over. */
function prune(): void {
  const raw = backend.player();
  const state = { ...EMPTY_PLAYER, ...raw };
  const t = Date.now();
  if (raw.trackUri && lastBackendTrackUri && raw.trackUri !== lastBackendTrackUri) {
    seekDraft.set(null);
  }
  if (raw.trackUri) lastBackendTrackUri = raw.trackUri;
  const kept = pending().filter(
    (p) =>
      !(p.trackUri && state.trackUri && p.trackUri !== state.trackUri) &&
      !agrees(state, p.change) &&
      t - p.started < PENDING_LIMIT &&
      (p.settled === null || t - p.settled < SETTLE_GRACE),
  );
  if (kept.length !== pending().length) pending.set(kept);
}

// Every backend message checks the changes on their way.
effect(() => {
  backend.player();
  untracked(prune);
});

const optimistic = computed<Partial<PlayerState>>(() => Object.assign({}, ...pending().map((p) => p.change)));

/** The last thing played from the app: what it is, and from where. */
const lastPick = signal<{ trackUri: string; contextUri: string; title: string } | null>(null);

/** Uses the last pick until the backend's track and collection IDs arrive. */
function named(state: PlayerState): PlayerState {
  if (!state.title) return state;
  const pick = lastPick();
  let { trackUri, contextUri } = state;
  if (!contextUri && pick && (!roomEnabled() || pick.trackUri === trackUri)) contextUri = pick.contextUri;
  if (!trackUri && pick && pick.title === state.title) trackUri = pick.trackUri;
  return trackUri === state.trackUri && contextUri === state.contextUri ? state : { ...state, trackUri, contextUri };
}

/** The player as shown: the backend's state with the values of controls
 * still on their way over it, and what it could not name filled in
 * (tracked). */
export const player = computed<PlayerState>(() => named({ ...EMPTY_PLAYER, ...backend.player(), ...optimistic() }));

// A new playback anchor immediately supersedes the last timer sample.
const now = linkedSignal(() => {
  player();
  return Date.now();
});

// While playing (and not buffering), the clock ticks so the position moves on:
// once a second, just as the shown second changes (the times show whole seconds;
// the bar moves natively, `positionFill`).
effect(() => {
  const p = player();
  if (!p.playing || p.buffering) return;
  const at = positionAt(p, now());
  if (p.durationMs > 0 && at >= p.durationMs) return;
  const timer = setTimeout(() => now.set(Date.now()), 1000 - (at % 1000) + 4);
  cleanup(() => clearTimeout(timer));
});

/** The position to show: the drag in progress, else the player's (tracked).
 * While it plays it changes once a second (the shown second). */
export const position = () => seekDraft() ?? positionAt(player(), now());

/** The position as a share of the track (0..1), an animated value moving on
 * natively while it plays, at the display's rate with no JS per frame: a
 * linear timing to the end over the time left, set again on every change
 * of where the player is (a seek, a pause, a new track) and as a drag
 * moves. The position bar draws its range from it. */
export const positionFill = createAnimatedValue(0);
let fillAnchor = "";
let fillRun: CompositeAnimation | null = null;
/** Longer than any track: the end is held this long before the hold
 * repeats (as a deadline, with no frames). */
const HOLD_MS = 86_400_000;
effect(() => {
  const draft = seekDraft();
  const p = player();
  const duration = p.durationMs;
  const buffering = Boolean(p.buffering);
  // Nothing about where it is changed (a heartbeat): it moves on as it is.
  const anchor = `${draft}|${p.trackUri}|${p.positionMs}|${p.at}|${p.playing}|${buffering}|${duration}`;
  if (anchor === fillAnchor) return;
  fillAnchor = anchor;
  // As the slider shows `position()` over `max(1, duration)`: held to 0..1.
  const max = Math.max(1, duration);
  const at = draft ?? positionAt(p, Date.now());
  const from = Math.min(1, Math.max(0, at / max));
  fillRun?.stop();
  fillRun = null;
  positionFill.set(from);
  if (draft === null && p.playing && !buffering && duration > 0 && from < 1) {
    // To the end, then held there, as one animation that does not end by
    // itself (as a spinner's): what waits for animations to finish (a
    // test's step) does not wait for the song to end.
    fillRun = Animated.loop(
      Animated.sequence([
        Animated.timing(positionFill, { toValue: 1, duration: Math.max(1, duration - at), easing: Easing.linear }),
        Animated.delay(HOLD_MS),
      ]),
      { resetBeforeIteration: false },
    );
    void fillRun.start();
  }
});

/** The volume to show, 0 while muted: the drag in progress, else the
 * player's (tracked). */
export const volumeLevel = () => {
  const draft = volumeDraft();
  if (draft !== null) return draft;
  const p = player();
  return p.muted ? 0 : p.volume;
};

// What many views follow, each on its own: a backend message that changes
// none of them (the heartbeat, the position) wakes none of their readers
// (every row of a list asks whether it is the one loaded).
const loadedTrack = computed(() => player().trackUri);
const loadedContext = computed(() => player().contextUri);
const playingNow = computed(() => player().playing);
const loaded = computed(() => player().title !== "");
const titleNow = computed(() => player().title);
const artistNow = computed(() => player().artist);
const artworkNow = computed(() => player().artwork);
const durationNow = computed(() => player().durationMs);
const likedNow = computed(() => player().liked);
const playModeNow = computed(() => player().playMode);
const qualityNow = computed(() => player().quality);
const mutedNow = computed(() => player().muted);
const canNextNow = computed(() => player().canNext);
const canPreviousNow = computed(() => player().canPrevious);

/** The loaded track's URI, or "" (tracked; only when that changes). */
export const currentTrackUri = () => loadedTrack();

/** The loaded track's title (tracked; only when that changes). */
export const trackTitle = () => titleNow();

/** The loaded track's artist string (tracked; only when that changes). */
export const trackArtist = () => artistNow();

/** The loaded track's artwork URL (tracked; only when that changes). */
export const trackArtwork = () => artworkNow();

/** The loaded track's duration in ms (tracked; only when that changes). */
export const trackDurationMs = () => durationNow();

/** Whether the loaded track is liked (tracked; only when that changes). */
export const trackLiked = () => likedNow();

/** The active playback mode (tracked; only when that changes). */
export const playMode = () => playModeNow();

/** The active streaming audio quality (tracked; only when that changes). */
export const audioQuality = () => qualityNow();

/** Whether playback is muted (tracked; only when that changes). */
export const isMuted = () => mutedNow();

/** Whether skipping forward is enabled (tracked; only when that changes). */
export const canNext = () => canNextNow();

/** Whether skipping backward is enabled (tracked; only when that changes). */
export const canPrevious = () => canPreviousNow();

/** Whether it plays (tracked; only when that changes). */
export const isPlaying = () => playingNow();

/** Whether something is loaded (tracked). */
export const hasTrack = () => loaded();

/** Whether the controls can act (tracked): the player is ready, and a
 * track is loaded for the ones that need one. */
export const controlsEnabled = () => ready() && (roomEnabled() || signedIn() === true) && hasTrack();

/** Whether `uri` is the collection playing now (tracked). */
export function isPlayingContext(uri: string): boolean {
  return playingNow() && uri !== "" && loadedContext() === uri;
}

/** Whether `uri` is the collection loaded, playing or not (tracked). */
export function isCurrentContext(uri: string): boolean {
  return uri !== "" && loadedContext() === uri;
}

/** Whether `uri` is the track loaded (tracked). */
export function isCurrentTrack(uri: string): boolean {
  return uri !== "" && loadedTrack() === uri;
}

// ---- Intents ----

effect(() => {
  const state = backend.health();
  if (state.status !== "ready" || !state.error) return;
  const error = backendError(state.error.code, state.error.message);
  untracked(() => {
    const uri = player().trackUri;
    report("playFailed", error, {
      label: t("account.retry"),
      run: () => {
        if (player().trackUri === uri) play();
      },
    });
  });
});

/** Whether a play request may go to the backend: a signed-out user is asked
 * to log in. Controls are disabled until the player is ready. */
function allowed(allowRoom = true): boolean {
  if (!ready()) return false;
  if (allowRoom && roomEnabled()) return true;
  if (signedIn() !== true) {
    askToSignIn();
    return false;
  }
  return true;
}

/** Drops track-scoped pending edits (such as seeks or play/pause) before switching tracks. */
function clearTrackPending(): void {
  seekDraft.set(null);
  const kept = pending().filter((p) => !isTrackChange(p.change));
  if (kept.length !== pending().length) pending.set(kept);
}

function forgetSessionTracks(): void {
  clearTrackPending();
  lastBackendTrackUri = "";
  lastPick.set(null);
}

backend.onAuth(forgetSessionTracks);
effect(() => {
  if (backend.signedIn() === false) untracked(forgetSessionTracks);
});
effect(() => {
  if (roomEnabled()) untracked(forgetSessionTracks);
});

/** Sends a control, showing `change` until the backend answers; a failure
 * drops `change` (where no later control replaced it) and says so. */
function send(change: Partial<PlayerState>, action: () => Promise<void>, failure: MessageId = "playFailed", allowRoom = true): void {
  if (!allowed(allowRoom)) return;
  // Room playback follows the native command order, including later commands
  // sent by another device before this request has settled.
  const trackChange = isTrackChange(change);
  const sharedPlayback = roomEnabled() && trackChange && change.liked === undefined;
  const trackUri = change.trackUri ?? (trackChange ? untracked(() => player().trackUri) : "");
  const entry: Pending | null = !sharedPlayback && Object.keys(change).length > 0
    ? { change, trackUri, started: Date.now(), settled: null } : null;
  if (entry) {
    const replaceSeek = isPureSeek(change);
    pending.update((list) => [...(replaceSeek ? list.filter((p) => !isPureSeek(p.change)) : list), entry]);
  }
  action().then(
    () => {
      if (!entry) return;
      entry.settled = Date.now();
      // Give the backend's state a moment to catch up, then let it win.
      setTimeout(prune, SETTLE_GRACE + 50);
      prune();
    },
    (error) => {
      if (entry) pending.update((list) => list.filter((p) => p !== entry));
      report(failure, error);
    },
  );
}

export function toggle(): void {
  const p = player();
  if (!p.title) return;
  const at = Date.now();
  send({ playing: !p.playing, positionMs: positionAt(p, at), at }, () => (p.playing ? backend.pause() : backend.play()));
}

/** Plays (the system's media controls); nothing when it plays already. */
export function play(): void {
  if (!player().playing) toggle();
}

/** Pauses (the system's media controls); nothing when it is paused. */
export function pause(): void {
  if (player().playing) toggle();
}

export function next(): void {
  clearTrackPending();
  send({}, () => backend.next());
}

export function previous(): void {
  clearTrackPending();
  send({}, () => backend.previous());
}

/** The position drag moved: shown, not sent. */
export function dragSeek(ms: number): void {
  seekDraft.set(ms);
}

/** Seeks to `ms` (the drag ended there). */
export function seek(ms: number): void {
  // Record the optimistic position before clearing the drag draft so `positionFill`
  // never flashes back to the pre-drag position between the two updates.
  send({ positionMs: ms, at: Date.now() }, () => backend.seek(ms));
  seekDraft.set(null);
}

/** The volume drag moved: shown, not sent. */
export function dragVolume(volume: number): void {
  volumeDraft.set(volume);
}

/** Sets the volume (the drag ended there); a muted player unmutes. */
export function setVolume(volume: number): void {
  volumeDraft.set(null);
  if (roomEnabled()) {
    send({ volume, muted: volume === 0 }, () => backend.setVolume(volume));
  } else if (player().muted) {
    send({ muted: false, volume }, async () => {
      await backend.setMuted(false);
      await backend.setVolume(volume);
    });
  } else {
    send({ volume }, () => backend.setVolume(volume));
  }
}

export function toggleMute(): void {
  const muted = !player().muted;
  send({ muted }, () => backend.setMuted(muted));
}

const NEXT_PLAY_MODE: Record<PlayMode, PlayMode> = {
  repeatAll: "repeatOne",
  repeatOne: "shuffle",
  shuffle: "repeatAll",
};

const PLAY_MODE_KEY = "player:playMode";
const VALID_PLAY_MODES: PlayMode[] = ["repeatAll", "repeatOne", "shuffle"];

function restoreSetting<T extends string>(key: string, valid: readonly T[], current: () => T, apply: (value: T) => Promise<void>) {
  const saved = signal<T | null>(null);
  Storage.getItem(key)
    .then((v) => {
      if (v && (valid as readonly string[]).includes(v)) saved.set(v as T);
    })
    .catch(() => {});
  let applied = false;
  effect(() => {
    const value = saved();
    if (!ready() || !value || applied) return;
    applied = true;
    // Restoring a setting reads and changes the backend synchronously in
    // demo mode. Only readiness and the stored value trigger restoration.
    untracked(() => {
      if (current() !== value) apply(value).catch(() => {});
    });
  });
}

restoreSetting(PLAY_MODE_KEY, VALID_PLAY_MODES, () => backend.player().playMode, (mode) => backend.setPlayMode(mode));

function persistSetting<K extends keyof PlayerState>(
  change: Pick<PlayerState, K>,
  storageKey: string,
  value: string,
  action: () => Promise<void>,
): void {
  if (!ready()) return;
  const entry: Pending = { change, trackUri: "", started: Date.now(), settled: null };
  pending.update((list) => [...list, entry]);
  Storage.setItem(storageKey, value).catch(() => {});
  action().then(
    () => {
      entry.settled = Date.now();
      setTimeout(prune, SETTLE_GRACE + 50);
      prune();
    },
    (error) => {
      pending.update((list) => list.filter((p) => p !== entry));
      report("playFailed", error);
    },
  );
}

/** Cycles the playback mode: Repeat all -> Repeat one -> Shuffle -> Repeat all. */
export function cyclePlayMode(): void {
  const playMode = NEXT_PLAY_MODE[player().playMode];
  Storage.setItem(PLAY_MODE_KEY, playMode).catch(() => {});
  send({ playMode }, () => backend.setPlayMode(playMode));
}

/** Sets the playback mode directly and remembers it. */
export function setPlayMode(playMode: PlayMode): void {
  persistSetting({ playMode }, PLAY_MODE_KEY, playMode, () => backend.setPlayMode(playMode));
}

const QUALITY_KEY = "player:quality";
const VALID_QUALITIES: AudioQuality[] = ["standard", "exhigh", "lossless", "hires"];
restoreSetting(QUALITY_KEY, VALID_QUALITIES, () => backend.player().quality, (quality) => backend.setQuality(quality));

/** Switches the preferred audio streaming quality and remembers it. */
export function setQuality(quality: AudioQuality): void {
  persistSetting({ quality }, QUALITY_KEY, quality, () => backend.setQuality(quality));
}

export function toggleLike(): void {
  const liked = !player().liked;
  send(
    { liked },
    async () => {
      await backend.setLiked(liked);
      invalidateLikedSongs();
    },
    "likeFailed",
    false,
  );
}

/** What shows the moment a track is picked: it is the one loaded and it
 * plays (its row marks it, the bar shows it), until the backend says what
 * actually plays. */
function picked(trackUri: string, contextUri: string, track?: Track): Partial<PlayerState> {
  lastPick.set({ trackUri, contextUri, title: track?.name ?? "" });
  const change: Partial<PlayerState> = {
    trackUri,
    contextUri,
    playing: true,
    buffering: backend.kind === "engine",
    positionMs: 0,
    at: Date.now(),
  };
  if (track) Object.assign(change, { title: track.name, artist: track.artists, album: track.album, artwork: track.image, durationMs: track.durationMs });
  return change;
}

/** Plays a whole collection. */
function playCollection(uri: string): void {
  clearTrackPending();
  lastPick.set({ trackUri: "", contextUri: uri, title: "" });
  send({ contextUri: uri, playing: true, buffering: backend.kind === "engine", positionMs: 0, at: Date.now() }, () => backend.playContext(uri, null));
}

/** Plays `trackUri` within the collection `contextUri`. */
export function playFrom(contextUri: string, trackUri: string, track?: Track, mode?: "shuffle"): void {
  if (!allowed()) return;
  if (mode && playMode() !== mode) setPlayMode(mode);
  clearTrackPending();
  send(picked(trackUri, contextUri, track), () => backend.playContext(contextUri, trackUri));
}

/** Plays a track found outside a collection. */
export function playTrack(track: { uri: string } & Partial<Track>): void {
  if (!allowed()) return;
  clearTrackPending();
  const full = "name" in track && track.name ? (track as Track) : undefined;
  send(picked(track.uri, "", full), () => backend.playTrack(track.uri));
}

/** Plays a card: its collection, or the track it is. */
export function playItem(item: Item): void {
  if (item.kind === "track") playTrack({ uri: item.uri });
  else playCollection(item.uri);
}

/** The play button of a collection: pauses or resumes it while it is the
 * one loaded, else plays it. */
export function toggleCollection(uri: string): void {
  if (isCurrentContext(uri) && hasTrack()) toggle();
  else playCollection(uri);
}
