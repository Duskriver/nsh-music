// The desktop shell: a tray icon with the player's controls, and a main
// window that hides instead of quitting when it is closed, so music keeps
// playing. On the
// web, phones and terminals `installDesktopShell` does nothing.
//
// It must run while a component renders: `currentWindow()` throws
// elsewhere. Everything it sets up goes with that component.
//
// Platform notes:
// - Linux: the tray is a StatusNotifierItem (Waybar, Plasma; GNOME needs the
//   AppIndicator extension). Without a tray host the hidden window has no
//   way back except the media controls' Raise (MPRIS) and launching the app
//   again; pass `hideOnClose: false` where that matters.
// - macOS: the tray icon is a template image in the menu bar; Cmd+Q quits.
// - Windows: the notification area.

import { cleanup, effect, platform, token } from "nsh";
import { Application, currentWindow, isAvailable, Tray, type WindowRef, windows } from "nsh/desktop";

/** What the desktop shell needs from the player. */
export interface DesktopShellOptions {
  /** Whether music plays now (reactive). */
  isPlaying: () => boolean;
  /** What plays now, as one line ("Title · Artist"; empty for nothing)
   * (reactive). */
  title: () => string;
  /** Plays or pauses. */
  togglePlay(): void;
  /** The next track. */
  next(): void;
  /** The previous track. */
  previous(): void;
  /** Opens the Now Playing view; shown in the tray menu when given. */
  showNowPlaying?(): void;
  /** Closing the main window hides it (true, the default) or quits. */
  hideOnClose?: boolean | (() => boolean);
}

/** What the desktop shell installed: show the main window from elsewhere
 * (the media controls' Raise, a second launch). */
export interface DesktopShell {
  /** Shows the main window and brings it to the front. */
  showWindow(): void;
}

const NONE: DesktopShell = { showWindow() {} };

/** A tray menu line for what plays: "Title · Artist", or "Not playing". */
export function trayTitle(title: string): string {
  const t = title.trim();
  if (!t) return "Not playing";
  return t.length > 60 ? `${t.slice(0, 59)}…` : t;
}

/** The tray glyph (the logo's music note) in `color`, as an SVG data
 * URI. Monochrome: a template on macOS, the panel's text color elsewhere. */
export function trayIcon(color: string): string {
  // `token()` gives #rrggbbaa; SVG renderers differ on 8-digit hex.
  if (/^#[0-9a-f]{8}$/i.test(color)) color = color.slice(0, 7);
  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="6 5 20 22" width="24" height="24">` +
    `<path fill="${color}" d="M13 20.2V9.5a1.3 1.3 0 0 1 1-1.3l9-2.2a1 1 0 0 1 1.2 1v13c0 2-1.7 3.5-3.8 3.5-1.8 0-3-1-3-2.5 0-1.9 1.8-3.5 3.9-3.5.3 0 .6 0 .9.1v-6.8l-7.1 1.7v9.8c0 2-1.7 3.6-3.9 3.6-1.8 0-3.1-1.1-3.1-2.6 0-1.9 1.8-3.4 3.9-3.4.4 0 .7.1 1 .2Z"/></svg>`;
  return `data:image/svg+xml,${encodeURIComponent(svg)}`;
}

/** Whether there is an app window to close and an app to exit (a desktop
 * app; not the web, a phone or a terminal). */
export const hasAppWindow = isAvailable;

/** Exits the app (its windows close, the music stops). */
export function quitApp(): void {
  if (isAvailable) Application.quit();
}

/** Whether closing the main window hides it (the shell is installed with
 * `hideOnClose`). */
let hidesOnClose = false;

/** Closes the main window as its title bar's close does: hidden while the
 * tray keeps the app (the music plays on), else closed (the app ends). */
export function closeMainWindow(): void {
  if (!isAvailable) return;
  const win = windows().find((w) => w.id === "main") ?? windows()[0];
  if (!win) return;
  if (hidesOnClose) win.hide();
  else win.close();
}

/** The main window, found while rendering. */
function mainWindow(): WindowRef | null {
  try {
    return currentWindow();
  } catch {
    return windows()[0] ?? null;
  }
}

/**
 * Installs the tray icon and hide-on-close for the main window. Call it once
 * from the root component's body. Returns a handle to show the window; on
 * platforms without desktop windows it does nothing.
 */
export function installDesktopShell(opts: DesktopShellOptions): DesktopShell {
  if (!isAvailable) return NONE;
  const win = mainWindow();
  if (!win) return NONE;
  // Linux keeps the system's title bar: nsh.json hides it for a bar of the
  // app's own (`TitleBar`), which suits macOS and Windows, but a tiling
  // desktop such as Omarchy's draws none, and the page header has Close.
  if (platform.os === "linux") win.set({ titleBar: { style: "default" } });

  // Focus shows hidden windows and lets AppKit restore a minimized window
  // before ordering it to the front.
  const showWindow = () => win.focus();

  cleanup(Application.on("reopen", () => {
    // The Dock activates the app. On older NSH runtimes, focusing a
    // minimized window also orders it front during AppKit's restore.
    if (platform.os === "macos" && win.state()?.minimized) win.restore();
    else showWindow();
  }));

  const stopClose = win.on("closePress", () => {
    if (hidesOnClose) win.hide();
  });
  effect(() => {
    const hide = typeof opts.hideOnClose === "function" ? opts.hideOnClose() : opts.hideOnClose !== false;
    hidesOnClose = hide;
    win.set({ closeOnPress: !hide });
  });
  cleanup(() => {
    hidesOnClose = false;
    stopClose();
    win.set({ closeOnPress: true });
  });

  // The tray follows the player and the theme (its ink is the foreground
  // token, so it reads on the panel in either appearance).
  effect(() => {
    const playing = opts.isPlaying();
    const title = trayTitle(opts.title());
    const ink = token("foreground");
    const showNowPlaying = opts.showNowPlaying;
    Tray.set({
      icon: trayIcon(ink),
      tooltip: opts.title().trim() ? `nsh-music: ${title}` : "nsh-music",
      onClick: showWindow,
      menu: [
        // The app, on its own.
        { label: "Open nsh-music", onSelect: showWindow },
        { type: "separator" },
        // What plays, and its controls.
        { label: title, disabled: true },
        { label: playing ? "Pause" : "Play", onSelect: () => opts.togglePlay() },
        { label: "Next track", onSelect: () => opts.next() },
        { label: "Previous track", onSelect: () => opts.previous() },
        showNowPlaying && {
          label: "Show Now Playing",
          onSelect: () => {
            showWindow();
            showNowPlaying();
          },
        },
        { type: "separator" },
        { label: "Exit", onSelect: quitApp },
      ],
    });
  });
  cleanup(() => Tray.set(null));

  return { showWindow };
}
