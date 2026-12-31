// NSH uses this alias only where the native crate isn't linked. The web
// demo has no native display guard.
export const Version = { api: () => 0 };

// Keep static imports resolvable without pretending the browser has these
// services. Their callers select the demo or skip native setup on the web.
function unavailable(): never {
  throw new Error("Native music services are unavailable on the web");
}

class NativeOnly {
  constructor() {
    unavailable();
  }
}

export {
  NativeOnly as AudioMeter,
  NativeOnly as MediaControls,
  NativeOnly as MusicEngine,
  NativeOnly as MusicRoom,
  NativeOnly as SystemTheme,
};

export const AndroidUpdate = { verifyDownloaded: async () => unavailable(), downloadAndInstall: async () => unavailable() };
export const LyricsDisplay = { acquire: async () => unavailable() };
