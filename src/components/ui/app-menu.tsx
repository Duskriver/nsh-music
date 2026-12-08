import { context, horizontalSizeClass, platform, safeArea, Scroll, View, windowSize } from "nsh";
import type { JSX, ViewStyle } from "nsh";
import { Menu, MenuItem, Sheet, type MenuItemProps, type MenuProps } from "nsh/base";
import { phoneLayout } from "../layout";
import { focusRing, menuItem } from "./controls";
import { menuPopupHidden, menuPopupLeaving, menuPopupStyle } from "./menu";
import { SheetHandle } from "./overlays";

const drawerSurface = "w-full overflow-hidden rounded-t-(--radius-panel) bg-popover pb-[env(safe-area-inset-bottom)]";
const drawerBackdrop = "bg-scrim/45";
const drawerInset = {
  paddingLeft: "calc(env(safe-area-inset-left) + 8px)",
  paddingRight: "calc(env(safe-area-inset-right) + 8px)",
} satisfies ViewStyle;
const DrawerClose = context<(() => void) | undefined>(undefined);

export const menuRow = () => phoneLayout()
  ? `min-h-12 flex-row items-center rounded-(--radius) px-2.5 hover:bg-muted focus:bg-muted active:bg-accent disabled:opacity-40 ${focusRing}`
  : menuItem;

export function AppMenuItem(props: MenuItemProps) {
  const close = DrawerClose();
  return (
    <MenuItem
      {...props}
      focusable={close ? true : props.focusable}
      onSelect={() => {
        if (props.closeOnSelect !== false) close?.();
        props.onSelect?.();
      }}
    />
  );
}

type DrawerTrigger = { onPress: () => void; accessibilityState: { expanded: boolean } };

export function AppMenu(props: {
  label: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  placement: NonNullable<MenuProps["placement"]>;
  align: NonNullable<MenuProps["align"]>;
  offset: number;
  popupClass: string;
  popupStyle?: ViewStyle;
  trigger: (drawer?: DrawerTrigger) => JSX.Element;
  children?: JSX.Element;
}) {
  const close = () => props.onOpenChange(false);
  // NSH selects the anchored presentation in a desktop browser or a
  // regular-width iPad. The app's phone layout still needs a bottom sheet.
  const forceDrawer = () => phoneLayout() && (platform.desktop
    || (platform.os === "ios" && platform.idiom === "pad" && !platform.catalyst && horizontalSizeClass() === "regular"));
  return (
    <If when={forceDrawer()} else={
      <Menu
        open={props.open}
        onOpenChange={(e) => props.onOpenChange(e.open)}
        placement={props.placement}
        align={props.align}
        offset={props.offset}
        popupClass={phoneLayout() ? drawerSurface : props.popupClass}
        popupStyle={phoneLayout() ? drawerInset : { ...menuPopupStyle(props.placement, props.align), ...props.popupStyle }}
        popupStartingStyle={phoneLayout() ? undefined : menuPopupHidden(props.placement, props.align)}
        popupEndingStyle={phoneLayout() ? undefined : menuPopupLeaving(props.placement, props.align)}
        backdropClass={phoneLayout() ? drawerBackdrop : undefined}
        trigger={props.trigger()}
      >
        <If when={phoneLayout()}><SheetHandle /></If>
        {props.children}
      </Menu>
    }>
      {props.trigger({ onPress: () => props.onOpenChange(true), accessibilityState: { expanded: props.open } })}
      <Sheet
        open={props.open}
        onOpenChange={(e) => props.onOpenChange(e.open)}
        accessibilityLabel={props.label}
        closeOnSwipe
        popupClass={drawerSurface}
        popupStyle={{ ...drawerInset, maxHeight: Math.max(0, windowSize().height - safeArea().top) }}
        backdropClass={drawerBackdrop}
      >
        <SheetHandle />
        <Scroll class="min-h-0 shrink">
          <View role="menu">
            <DrawerClose.Provider value={close}>{props.children}</DrawerClose.Provider>
          </View>
        </Scroll>
      </Sheet>
    </If>
  );
}
