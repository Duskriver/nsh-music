import { Menu, type MenuProps } from "nsh/base";
import type { JSX, ViewStyle } from "nsh";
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

export const menuRow = () => phoneLayout()
  ? `min-h-12 flex-row items-center rounded-(--radius) px-2.5 hover:bg-muted focus:bg-muted active:bg-accent disabled:opacity-40 ${focusRing}`
  : menuItem;

export function AppMenu(props: {
  label: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  placement: NonNullable<MenuProps["placement"]>;
  align: NonNullable<MenuProps["align"]>;
  offset: number;
  popupClass: string;
  popupStyle?: ViewStyle;
  trigger: JSX.Element;
  children?: JSX.Element;
}) {
  return (
    <Menu
      open={props.open}
      onOpenChange={(e) => props.onOpenChange(e.open)}
      accessibilityLabel={props.label}
      presentation={phoneLayout() ? "sheet" : "popover"}
      placement={props.placement}
      align={props.align}
      offset={props.offset}
      popupClass={phoneLayout() ? drawerSurface : props.popupClass}
      popupStyle={phoneLayout() ? drawerInset : { ...menuPopupStyle(props.placement, props.align), ...props.popupStyle }}
      popupStartingStyle={phoneLayout() ? undefined : menuPopupHidden(props.placement, props.align)}
      popupEndingStyle={phoneLayout() ? undefined : menuPopupLeaving(props.placement, props.align)}
      backdropClass={phoneLayout() ? drawerBackdrop : undefined}
      grabber
      grabberContent={<SheetHandle />}
      trigger={props.trigger}
    >
      {props.children}
    </Menu>
  );
}
