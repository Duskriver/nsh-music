// Updates: a newer build of the app's TSX (an OTA package, run from the
// next start) and a newer app (a new binary, for Rust or NSH runtime
// changes), from the GitHub Releases of Duskriver/nsh-music (nsh.json
// "updater"). Quiet: a failed check is logged, and the next check tries
// again.
//
// Wiring (App.tsx, once the app has started; again every few hours if it
// stays open):
//
//   checkForUpdates({ notify: (message, action) => store.notify(message) });
//
// `notify` gets one message per finding, with an action where one makes
// sense ("Restart", "Download"); a toast or a banner shows it.
//
// --- How releases must be made -------------------------------------------
//
// Keys (once; keep the .secret files out of the repository, root.secret
// offline):
//   nsh keygen keys/root          # nsh.json updater.packages.roots ← root.pub
//   nsh keygen keys/release       # signs packages, in CI
//   nsh keygen keys/update        # signs latest.json; nsh.json updater.publicKey ← update.pub
//   nsh certify --root keys/root.secret --key keys/release.pub \
//     --apps io.github.duskriver.nsh-music -o keys/release.cert   # renew yearly
//   gh secret set NSH_RELEASE_KEY < keys/release.secret
//   gh secret set NSH_RELEASE_CERT < keys/release.cert
//   gh secret set NSH_UPDATE_KEY < keys/update.secret
// Until "publicKey" and "packages.roots" are in nsh.json, the app checks for
// new app builds only (unsigned manifests accepted from GitHub) and never
// for packages; only app builds made with them take OTA packages.
//
// Every release raises `build` in nsh.json (one counter for packages and
// app builds) and `version` (semver). Then, on a `v*` tag:
// - TSX only (screens and styles):
//     nsh publish --key release.secret --cert release.cert -o dist/io.github.duskriver.nsh-music-<build>.nshpkg
//     nsh update-manifest --package dist/…nshpkg --notes CHANGES.md --key update.secret -o dist
//   Publish with the nsh version of the app builds in the field, or set
//   nsh.json "minRuntime" to the oldest runtime the TSX supports; when the
//   TSX needs a newer Rust export, raise `Version.api()` (src/version.rs)
//   and gate on it, or ship an app build.
// - Rust, NSH runtime or nsh.json changes: a new app build.
//     nsh package --target linux|macos|windows   # per platform, *-<version>-<os>-<arch>.tar.gz/.zip
//     nsh update-manifest *.tar.gz *.zip [--package …] --notes CHANGES.md --key update.secret
//   On macOS, sign with a Developer ID and notarize before the manifest.
// Upload the archives and/or package, then latest.json and latest.json.sig,
// as assets of a published (not draft, not prerelease) GitHub Release.

import { lifecycle, openUrl, platform, signal } from "nsh";
import * as nshUpdater from "nsh/updater";
import { AndroidUpdate, Version } from "nsh-music/native";
import { t } from "../i18n";

/** Where `checkForUpdates` reports what it found. */
export interface UpdateOptions {
  /** Shows `message` to the user, with an optional primary `action`
   * ("Restart", "Download") and a quiet `secondary` choice ("On quit"). */
  notify(
    message: string,
    action?: { label: string; run(): void },
    secondary?: { label: string; run(): void },
  ): void;
  /** Called when a check completes and no package or app update is available. */
  onUpToDate?(): void;
}

/** What `checkForUpdates` uses of `nsh/updater` (tests pass their own). */
export type Updater = Pick<
  typeof nshUpdater,
  | "checkForPackage"
  | "checkForUpdate"
  | "downloadPackage"
  | "downloadUpdate"
  | "installAndRestart"
  | "installOnQuit"
  | "restartToPackage"
>;

const androidInstaller = {
  active: () => lifecycle() === "active",
  supportsVerification: () => Version.api() >= 6,
  verify: (version: string) => AndroidUpdate.verifyDownloaded(version),
  legacy: (version: string, url: string) => AndroidUpdate.downloadAndInstall(version, url),
  openStore: (url: string) => openUrl(url),
};

type AndroidInstaller = typeof androidInstaller;

/** Where the updates of one `nsh/updater` stand (tests pass their own). */
interface State {
  /** The check in progress, if any: it holds `nsh/updater`, which runs one
   * operation at a time. */
  checking?: Promise<void>;
  /** Whether Restart / On quit is installing or staging an update. */
  installing: boolean;
  /** The app update downloaded and verified, waiting for the user's
   * Restart or On quit: its version and archive URL. `checkForUpdate`
   * keeps the download of the same version only while the manifest's
   * archive (its SHA-256, which it does not report) stays the same, so
   * either install action downloads again when it finds the download gone. */
  downloaded?: { version: string; url: string };
  /** The app version already staged with `installOnQuit`, so later checks
   * don't re-notify for the same update. */
  staged?: string;
  /** The latest update (package or app) a check found; a newer check
   * replaces it, so a Restart or On quit from an older message does
   * nothing. */
  offered: number;
}

const states = new WeakMap<Updater, State>();
const androidDownload = signal(false);

/** Whether an Android APK download is in progress. */
export const downloadingAndroidUpdate = () => androidDownload();

function stateOf(updater: Updater): State {
  let state = states.get(updater);
  if (!state) states.set(updater, (state = { installing: false, offered: 0 }));
  return state;
}

/**
 * Checks for a newer build of the app's TSX (downloaded, it runs from the
 * next start unless the user chooses to restart into it now), and when
 * there is none, for a newer app. An app this run can install is
 * downloaded first, as a package is, and offered once it is ready: Restart
 * installs and relaunches now, while On quit stages it quietly to swap
 * when the app exits without interrupting playback. Android hands the APK
 * to the system installer after the user starts its download. Other builds
 * that cannot be installed or downloaded here are offered as a link.
 * Resolves when done; never rejects. In development runs and on the web
 * it finds nothing.
 */
export function checkForUpdates(
  opts: UpdateOptions,
  updater: Updater = nshUpdater,
  android: AndroidInstaller | undefined = platform.os === "android" ? androidInstaller : undefined,
): Promise<void> {
  const state = stateOf(updater);
  if (state.checking || state.installing) return Promise.resolve();
  const check = runCheck(state, opts, updater, android).finally(() => {
    state.checking = undefined;
  });
  state.checking = check;
  return check;
}

async function runCheck(state: State, opts: UpdateOptions, updater: Updater, android?: AndroidInstaller): Promise<void> {
  try {
    const pkg = await updater.checkForPackage();
    if (pkg) {
      await updater.downloadPackage();
      // The package replaces what an earlier check offered: it runs from
      // the next start.
      const offer = ++state.offered;
      // NSH also restarts signed packages in place on iOS and Android.
      // Only the user's action may interrupt the current session.
      opts.notify(`nsh-music ${pkg.version} is ready.`, {
        label: "Restart",
        run: () => void runAction(state, offer, () => restartToPackage(updater)),
      });
      return;
    }
    const app = await updater.checkForUpdate();
    // What this check found replaces what an earlier one offered.
    const offer = ++state.offered;
    // `checkForUpdate` drops its download when it finds no update it can
    // install.
    if (!app?.canInstall) state.downloaded = undefined;
    if (!app) {
      opts.onUpToDate?.();
      return;
    }
    if (state.staged === app.version) return;
    if (android) {
      offerAndroidUpdate(state, offer, app, opts, updater, android);
      return;
    }
    if (app.canInstall) {
      const same = state.downloaded?.version === app.version && state.downloaded.url === app.url;
      if (!same) {
        state.downloaded = undefined;
        try {
          await updater.downloadUpdate();
          state.downloaded = { version: app.version, url: app.url };
        } catch (error) {
          console.warn("update: download failed:", error);
        }
      }
      if (state.downloaded) {
        const readyMessage = app.shell ? `App shell ${app.version} is ready.` : `nsh-music ${app.version} is ready.`;
        opts.notify(
          readyMessage,
          {
            label: "Restart",
            run: () => void runAction(state, offer, () => installApp(state, app.version, opts, updater)),
          },
          {
            label: "On quit",
            run: () => void runAction(state, offer, () => stageApp(state, app.version, opts, updater)),
          },
        );
        return;
      }
    }
    opts.notify(`nsh-music ${app.version} is available.`, {
      label: "Download",
      run: () => void openUrl(app.url).catch(() => undefined),
    });
  } catch (error) {
    console.warn("update check failed:", error);
  }
}

function offerAndroidUpdate(
  state: State,
  offer: number,
  app: nshUpdater.AppUpdate,
  opts: UpdateOptions,
  updater: Updater,
  android: AndroidInstaller,
) {
  const { version, url } = app;
  const release = /^[a-zA-Z0-9.+-]+$/.test(version)
    && url === `https://github.com/Duskriver/nsh-music/releases/download/v${version}/nsh-music-android.apk`;
  const available = t("settings.updates.androidAvailable", { version });
  const label = t("settings.updates.androidDownload");
  if (!release) {
    if (!app.canInstall && url.startsWith("https://play.google.com/store/apps/details?")) {
      opts.notify(available, {
        label,
        run: () => void runAction(state, offer, async () => {
          const result = await android.openStore(url).catch(() => null);
          if (!result?.opened) opts.notify(t("settings.updates.androidFailed"));
        }),
      });
    } else {
      opts.notify(t("settings.updates.androidFailed"));
    }
    return;
  }

  // A new check can change the digest without changing the URL or version.
  // Reuse a verified download only for retries within the same offer.
  let ready = false;
  const start = () => void runAction(state, offer, async () => {
    try {
      if (!ready) {
        androidDownload.set(true);
        opts.notify(t("settings.updates.androidDownloading"));
        if (!app.canInstall || !android.supportsVerification()) {
          // Link-only releases have their digest in sha256sums.
          if (await android.legacy(version, url)) return;
        } else {
          await updater.downloadUpdate();
          await android.verify(version);
          ready = true;
        }
      }
      androidDownload.set(false);
      if (ready && android.active()) {
        await updater.installAndRestart();
      } else {
        opts.notify(t("settings.updates.androidReady"), {
          label: t("settings.updates.androidInstall"),
          run: start,
        });
      }
    } catch (error) {
      const permission = error && typeof error === "object" && "code" in error
        && error.code === "ERR_NSH_UPDATE_PERMISSION_REQUIRED";
      if (!permission) {
        ready = false;
        console.warn("Android update failed:", error);
      }
      opts.notify(permission ? t("settings.updates.androidPermission") : t("settings.updates.androidFailed"), {
        label: t("settings.updates.androidRetry"),
        run: start,
      });
    } finally {
      androidDownload.set(false);
    }
  });
  opts.notify(available, { label, run: start });
}

/** Runs `go` for the action of `offer`, unless a later check offered
 * something else or an install/stage is already under way. */
async function runAction(state: State, offer: number, go: () => Promise<void>): Promise<void> {
  if (state.installing) return;
  // A check in progress holds the updater; it may also find something
  // newer, which it offers in its own message.
  await state.checking;
  if (offer !== state.offered || state.installing) return;
  state.installing = true;
  try {
    await go();
  } finally {
    state.installing = false;
  }
}

async function restartToPackage(updater: Updater): Promise<void> {
  await updater.restartToPackage().catch((e: unknown) => console.warn("update: restart failed:", e));
}

/** A check can invalidate the archive even when its URL and version stay
 * the same. Only NSH knows whether the manifest checksum changed. */
async function withArchive(updater: Updater, version: string, opts: UpdateOptions, install: () => Promise<void>) {
  try {
    await install();
  } catch (error) {
    if (!error || typeof error !== "object" || !("code" in error) || error.code !== "ERR_NSH_UPDATE_NOT_DOWNLOADED") {
      throw error;
    }
    opts.notify(`Downloading nsh-music ${version}…`);
    await updater.downloadUpdate();
    await install();
  }
}

async function installApp(state: State, version: string, opts: UpdateOptions, updater: Updater): Promise<void> {
  try {
    await withArchive(updater, version, opts, () => {
      opts.notify(`Updating to nsh-music ${version}…`);
      return updater.installAndRestart();
    });
  } catch (error) {
    console.warn("update: install failed:", error);
    // The next check downloads it again.
    state.downloaded = undefined;
    if (state.staged === version) state.staged = undefined;
    opts.notify("The update could not be installed.");
  }
}

async function stageApp(state: State, version: string, opts: UpdateOptions, updater: Updater): Promise<void> {
  try {
    await withArchive(updater, version, opts, () => updater.installOnQuit());
    state.staged = version;
    opts.notify(`nsh-music ${version} will install on quit.`);
  } catch (error) {
    console.warn("update: stage failed:", error);
    state.downloaded = undefined;
    if (state.staged === version) state.staged = undefined;
    opts.notify("The update could not be installed.");
  }
}
