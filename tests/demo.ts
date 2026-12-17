import { open } from "nsh/test";

/** What a launch after the first one has in its storage. */
export const LAUNCHED = { "firstRun:done": "1" };

export function desktop(params: Record<string, string | number | boolean> = {}, storage: Record<string, string> = LAUNCHED) {
  return open("../App.tsx", {
    platform: "linux",
    width: 1280,
    height: 800,
    // Desktop selectors use English even when the native test host runs in another language.
    storage: { "ui:locale": "en", ...storage },
    host: { params: { backend: "demo", ...params } },
  });
}
