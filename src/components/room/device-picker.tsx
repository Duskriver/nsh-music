import { platform, safeArea, Scroll, signal, Text, View, windowSize } from "nsh";
import type { RoomDevice } from "nsh-music/native";
import { t } from "../../i18n";
import { roomDevices, roomEnabled, setRoomDeviceVolume } from "../../state/room";
import { barSize, phoneLayout } from "../layout";
import { BarSlider, IconButton, terminal } from "../ui/controls";
import { AppDialog, AppPopover, AppSheet, SheetHandle } from "../ui/overlays";

export function DevicePicker() {
  return <If when={roomEnabled()}><PlaybackDevices /></If>;
}

function PlaybackDevices() {
  const open = signal(false);
  const label = () => t("room.devices");
  const trigger = (onPress?: () => void) => (
    <IconButton name="deviceSpeaker" label={label()} short={t("room.devicesShort")} hint
      pressed={open()} expanded={open()} onPress={onPress} />
  );

  // On macOS Tab can leave a popover for the main window between sliders.
  // A dialog keeps keyboard navigation in the list, as it does in a terminal.
  if (terminal || platform.os === "macos") {
    return (
      <>
        {trigger(() => open.set(true))}
        <AppDialog open={open()} onOpenChange={open.set} accessibilityLabel={label()}>
          <DeviceList />
        </AppDialog>
      </>
    );
  }
  return (
    <If when={phoneLayout()} else={
      <AppPopover open={open()} onOpenChange={open.set} align={barSize() === "compact" ? "end" : "start"} trigger={trigger()}>
        <DeviceList />
      </AppPopover>
    }>
      {trigger(() => open.set(true))}
      <AppSheet open={open()} side="bottom" onOpenChange={open.set} accessibilityLabel={label()} closeOnSwipe>
        <SheetHandle />
        <DeviceList />
      </AppSheet>
    </If>
  );
}

function DeviceList() {
  const maxHeight = () => {
    const height = windowSize().height - safeArea().top - safeArea().bottom;
    if (terminal) return Math.max(16, height - 64);
    return Math.min(phoneLayout() ? 480 : 370, Math.max(88, height - 180));
  };
  return (
    <View class="min-h-0 shrink" testID="playback-devices" accessibilityLabel={t("room.devices")}>
      <If when={roomDevices().length > 0} else={<Text class="p-3 text-sm text-muted-foreground">{t("room.noDevices")}</Text>}>
        <Scroll class="min-h-0 shrink" style={{ maxHeight: maxHeight() }} testID="playback-device-list"
          contentClass={terminal ? "px-2 py-1" : phoneLayout() ? "gap-2 px-5 py-3" : "gap-2 px-3 pb-1 pt-3"}>
          <Each of={roomDevices()} key={(device) => device.deviceId}>
            {(device) => <DeviceRow device={device()} />}
          </Each>
        </Scroll>
      </If>
    </View>
  );
}

function DeviceRow(props: { device: RoomDevice }) {
  const draft = signal<number | null>(null);
  const percent = () => draft() ?? (props.device.outputEnabled ? Math.round(props.device.volume * 100) : 0);
  // Preview a drag without broadcasting a room update for every pointer event.
  let lastSentAt = -Infinity;
  let lastSent: number | undefined;
  function send(value: number) {
    lastSentAt = Date.now();
    lastSent = value;
    setRoomDeviceVolume(props.device.deviceId, value / 100);
  }
  return (
    <View testID={`playback-device-${props.device.deviceId}`}
      class={terminal ? "flex-row items-center gap-2 focus-within:bg-muted" : ""}>
      <Text class={terminal ? "w-2/5 line-clamp-1 text-popover-foreground" :
        `line-clamp-2 font-medium text-popover-foreground ${phoneLayout() ? "text-base" : "text-sm"}`}>
        {props.device.deviceName}
      </Text>
      <BarSlider
        class={terminal ? "min-w-0 flex-1" : "w-full"}
        label={t("room.volumeFor", { name: props.device.deviceName })}
        value={percent()}
        max={100}
        step={1}
        showThumb
        onChange={(value) => {
          draft.set(value);
          if (value === 0 || Date.now() - lastSentAt >= 50) send(value);
        }}
        onChangeEnd={(value) => {
          if (value !== lastSent) send(value);
          lastSent = undefined;
          draft.set(null);
        }}
      />
    </View>
  );
}
