// The session: who is signed in, and when data may load anew. SQLite (or
// `DemoBackend`) owns account-scoped page storage; `epoch` goes up when the
// player becomes ready, the account changes or a token refreshes.

import { effect, signal, untracked } from "nsh";
import { cleanupLegacyCacheStorage } from "../data/cache";
import { resetSessionQueryState } from "../data/queries";
import { resetNav } from "./nav";
import { backend } from "./engine";
import { notify, report } from "./feedback";
import { closeOverlays } from "./overlays";

/** The cache scope name while signed out. */
const SIGNED_OUT = "signed-out";

const account = signal<string | null>(backend.peekMe()?.data.id ?? null);
const epoch = signal(0);

void cleanupLegacyCacheStorage();

// A new epoch: the player became ready, or the account changed.
let wasReady = false;
effect(() => {
  const ready = backend.health().status === "ready";
  untracked(() => {
    if (ready && !wasReady) epoch.update((e) => e + 1);
    wasReady = ready;
  });
});

let lastSignedIn: boolean | null = null;
effect(() => {
  const signedIn = backend.signedIn();
  untracked(() => {
    if (signedIn === lastSignedIn) return;
    const was = lastSignedIn;
    lastSignedIn = signedIn;
    if (signedIn === false) {
      account.set(null);
      // The query module initializes its own empty state on startup.
      if (was !== null) resetSessionQueryState();
    } else if (signedIn === true) {
      const peek = backend.peekMe();
      if (peek?.data.id) account.set(peek.data.id);
    }
    if (was !== null) epoch.update((e) => e + 1);
  });
});

backend.onAuth(() => {
  account.set(backend.peekMe()?.data.id ?? null);
  resetSessionQueryState();
  epoch.update((e) => e + 1);
});

// Learn the account's id once signed in (and after each new epoch).
effect(() => {
  const e = epoch();
  if (backend.signedIn() !== true) return;
  const cached = backend.peekMe();
  if (cached?.data.id && account() !== cached.data.id) {
    account.set(cached.data.id);
  }
  if (cached?.fresh) return;
  backend
    .me()
    .then((me) => {
      if (e !== untracked(epoch) || backend.signedIn() !== true || !me.id) return;
      if (account() !== me.id) account.set(me.id);
    })
    .catch((error) => console.warn("nsh-music: couldn't read the account:", String(error)));
});

/** The session's status (tracked). */
export const health = () => backend.health();

/** Whether the player is ready for controls (tracked). */
export const ready = () => backend.health().status === "ready";

/** Whether an account is signed in; null while unknown (tracked). */
export const signedIn = () => backend.signedIn();

/** The signed-in account's id, null until known (tracked). */
export const accountId = () => account();

/** Cache scope identifier (`uid` or `"signed-out"`, or `null` while auth is unknown). */
export function cacheAccount(): string | null {
  const s = backend.signedIn();
  if (s === null) return null;
  if (s === false) return SIGNED_OUT;
  return account() ?? backend.peekMe()?.data.id ?? "signed-in";
}

/** Goes up when data may load anew (tracked). */
export const dataEpoch = () => epoch();

/** Starts QR sign-in. */
export function signIn(): void {
  backend.signIn().catch((error) => report("signInFailed", error));
}

/** Cancels QR sign-in. */
export function cancelSignIn(): void {
  backend.cancelSignIn().catch((error) => console.warn("nsh-music: cancel sign-in:", String(error)));
}

/** Signs out: clears the account's native/demo cache, resets nav and closes overlays. */
export async function signOut(): Promise<void> {
  account.set(null);
  resetSessionQueryState();
  closeOverlays();
  resetNav();
  try {
    await backend.signOut();
  } catch (error) {
    console.warn("nsh-music: sign out:", String(error));
  }
}

/** Starts the failed session again. */
export function retry(): void {
  backend.retry().catch((error) => report("retryFailed", error));
}

/** Asks the signed-out user to log in (a toast with a Log in button). */
export function askToSignIn(): void {
  notify("signInToPlay", { label: "Log in", run: signIn });
}
