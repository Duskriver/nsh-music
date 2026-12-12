// The app's overlay surfaces: `nsh/base`'s `Dialog` and `Sheet` with the
// app's look. They bring focus, Escape, Android's back and dismissal; the
// caller owns `open` and follows `onOpenChange`.

import { createMotion, type JSX, type MotionSpec, platform, safeArea, View, windowSize } from "nsh";
import { AlertDialog, Dialog, Popover, Sheet } from "nsh/base";
import { t } from "../../i18n";
import { signOut } from "../../state/session";
import { popupSurface, terminal } from "./controls";
import { menuPopupHidden, menuPopupLeaving, menuPopupStyle } from "./menu";
import { enter } from "./motion";
import { TitleBar } from "./title-bar";
import { SPRING } from "./tokens";

/** Logs out once the user confirms: the account goes with the music, and
 * listening again requires signing in. */
export async function confirmSignOut(): Promise<void> {
  const { action } = await AlertDialog.show({
    title: t("account.logOutConfirmTitle"),
    description: t("account.logOutConfirmBody"),
    actions: [
      { id: "cancel", label: t("account.cancel"), role: "cancel" },
      { id: "logOut", label: t("account.logOut"), role: "destructive" },
    ],
    closeOnEscape: true,
  });
  if (action === "logOut") await signOut();
}

/** A dialog's entrance: up a little from slightly smaller, settling on a
 * crisp physical spring as the scrim fades. */
const RISE: MotionSpec = {
  keyframes: { opacity: [0, 1], scale: [0.97, 1], translateY: [10, 0] },
  spring: SPRING.snappy,
};

/** The scrim behind a modal surface. */
const BACKDROP = "bg-shell/80";

export function SheetHandle() {
  return (
    <View accessibilityElementsHidden class="pointer-events-none h-5 shrink-0 items-center justify-center">
      <View class="h-1 w-9 rounded-full bg-muted-foreground/50" />
    </View>
  );
}

/** Reserve space on both sides of a centered panel on Android. */
function androidDialogSize() {
  const { width, height } = windowSize();
  const { top, right, bottom, left } = safeArea();
  return {
    width: Math.max(0, width - 2 * (Math.max(left, right) + 12)),
    maxHeight: Math.max(0, height - 2 * (Math.max(top, bottom) + 8)),
  };
}

/** A centered dialog. `closeOnEscape` (default true) lets Escape and back
 * close it; `onOpenChange` hears it close. */
export function AppDialog(props: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Whether the first control takes keyboard focus when the dialog opens. */
  autoFocus?: boolean;
  closeOnEscape?: boolean;
  closeOnBackdropPress?: boolean;
  testID?: string;
  accessibilityLabel?: string;
  children?: JSX.Element;
}) {
  return (
    <Dialog
      open={props.open}
      testID={props.testID}
      accessibilityLabel={props.accessibilityLabel}
      animation={terminal ? "none" : "fade"}
      autoFocus={props.autoFocus}
      closeOnEscape={props.closeOnEscape ?? true}
      closeOnBackdropPress={props.closeOnBackdropPress ?? true}
      onOpenChange={(e) => props.onOpenChange(e.open)}
      style={platform.os === "android" ? androidDialogSize() : undefined}
      class={
        terminal
          ? "m-auto max-h-full w-full max-w-2xl border border-border bg-popover"
          : "m-auto w-full max-w-md overflow-hidden rounded-(--radius-panel) bg-popover shadow-2xl"
      }
      backdropClass={terminal ? undefined : BACKDROP}
    >
      {/* The panel pops in as the scrim fades. */}
      <If when={!terminal} else={props.children}>
        <View class={platform.os === "android" ? "min-h-0 shrink" : undefined} style={createMotion({ enter: RISE }).style}>
          {props.children}
        </View>
      </If>
    </Dialog>
  );
}

/** A panel at an edge: the phone's drawer (`left`), Now Playing and the
 * first-run sheet (`bottom`). */
export function AppSheet(props: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  side: "left" | "bottom";
  /** Covers the whole screen (Now Playing). */
  full?: boolean;
  closeOnSwipe?: boolean;
  testID?: string;
  accessibilityLabel?: string;
  children?: JSX.Element;
}) {
  const panel = () => {
    if (props.full) return "h-full w-full bg-background";
    if (props.side === "left") return "h-full w-80 max-w-full bg-background";
    return "max-h-full w-full rounded-t-(--radius-panel) bg-popover pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)] pr-[env(safe-area-inset-right)]";
  };
  return (
    <Sheet
      open={props.open}
      side={props.side}
      testID={props.testID}
      accessibilityLabel={props.accessibilityLabel}
      closeOnSwipe={props.closeOnSwipe ?? false}
      onOpenChange={(e) => props.onOpenChange(e.open)}
      popupClass={panel()}
      popupStyle={props.side === "left" && platform.os === "android"
        ? { maxWidth: windowSize().width - safeArea().right }
        : undefined}
      backdropClass={props.full ? "bg-background" : BACKDROP}
    >
      {/* A side panel reaches the window's top edge: the title bar's band
          keeps it clear of the window controls and drags the window. A
          full one (Now Playing) places its own top row under them. */}
      <If when={props.side === "left" && !props.full}>
        <TitleBar brand={false} />
      </If>
      {/* The content rises in behind the sliding panel. */}
      <If when={!terminal} else={props.children}>
        <View class={props.full || props.side === "left" ? "flex-1" : ""} style={enter("fadeInUp", 90)}>
          {props.children}
        </View>
      </If>
    </Sheet>
  );
}

/** A panel of contextual controls anchored above a toolbar trigger. */
export function AppPopover(props: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  align: "start" | "end";
  trigger: JSX.Element;
  children: JSX.Element;
}) {
  return (
    <Popover
      open={props.open}
      placement="top"
      align={props.align}
      offset={8}
      margin={12}
      popupClass={`w-80 ${popupSurface}`}
      popupStyle={menuPopupStyle("top", props.align)}
      popupStartingStyle={menuPopupHidden("top", props.align)}
      popupEndingStyle={menuPopupLeaving("top", props.align)}
      onOpenChange={(event) => props.onOpenChange(event.open)}
      trigger={props.trigger}
    >
      {props.children}
    </Popover>
  );
}
