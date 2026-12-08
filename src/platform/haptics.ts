import { platform } from "nsh";
import { Haptics } from "nsh/mobile";

const nativeMobile = !platform.desktop && !platform.catalyst && (platform.os === "ios" || platform.os === "android");

export function selectionHaptic(): void {
  if (nativeMobile) Haptics.selection();
}

export function lightHaptic(): void {
  if (nativeMobile) Haptics.impact("light");
}
