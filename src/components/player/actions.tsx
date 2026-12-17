import { platform, signal, Text } from "nsh";
import { Button } from "nsh/base";
import { isAvailable, Window } from "nsh/desktop";
import { t } from "../../i18n";
import { announce } from "../../state/feedback";
import { hasTrack } from "../../state/player";
import { phoneLayout, touchTarget } from "../layout";
import { AppMenu, AppMenuItem, menuRow } from "../ui/app-menu";
import { focusRing, Hint, popupSurface } from "../ui/controls";
import { Icon } from "../ui/icons";
import { regionItem } from "../ui/regions";
import { keepLyricsAwake } from "./lyrics";
import { type PanelId, togglePanel } from "./panels";
import { createPoster, shareSong } from "./sharing";

async function run(action: () => void | Promise<void>) {
  try { await action(); } catch { announce(t("player.actions.unavailable")); }
}

export function PlayerActions() {
  const open = signal(false);
  const label = () => t("player.actions.label");
  const size = () => phoneLayout() ? touchTarget : 38;
  const row = (title: string, action: () => void | Promise<void>, disabled = false) => (
    <AppMenuItem class={menuRow()} onSelect={() => void run(action)} disabled={disabled}>
      <Text class="text-sm text-popover-foreground">{title}</Text>
    </AppMenuItem>
  );
  const panelRow = (id: PanelId, title: string) => (
    <AppMenuItem class={menuRow()} role="menuitemcheckbox" checked={!!Window.get(id)}
      onSelect={() => void run(() => togglePanel(id))}>
      <Text class="text-sm text-popover-foreground">{title}</Text>
    </AppMenuItem>
  );
  return (
    <AppMenu label={label()} open={open()} onOpenChange={open.set}
      placement="bottom" align="end" offset={6} popupClass={`w-64 ${popupSurface}`}
      trigger={(drawer) => (
        <Button ref={regionItem()} onPress={drawer?.onPress} selected={open()}
          accessibilityState={drawer?.accessibilityState} accessibilityLabel={label()}
          tooltip={phoneLayout() || open() ? undefined : <Hint label={label()} />}
          class={`items-center justify-center rounded-full hover:bg-foreground/10 selected:bg-foreground/10 active:bg-foreground/15 ${focusRing}`}
          style={{ width: size(), height: size() }}>
          <Icon name="more" size={22} color="foreground" />
        </Button>
      )}>
      {row(t("player.actions.share"), shareSong, !hasTrack())}
      <If when={platform.os !== "web"}>
        {row(t("player.actions.poster"), createPoster, !hasTrack())}
        <AppMenuItem class={menuRow()} role="menuitemcheckbox" checked={keepLyricsAwake()}
          onSelect={() => keepLyricsAwake.set(!keepLyricsAwake())}>
          <Text class="text-sm text-popover-foreground">{t("player.actions.awake")}</Text>
        </AppMenuItem>
      </If>
      <If when={isAvailable}>
        {panelRow("floating-lyrics", t("player.actions.float"))}
        {panelRow("mini-player", t("player.actions.mini"))}
      </If>
    </AppMenu>
  );
}
