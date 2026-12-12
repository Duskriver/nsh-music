import { signal, Text, View } from "nsh";
import type { RoomChannel } from "nsh-music/native";
import { t } from "../../i18n";
import {
  latencyOffsetMs, MAX_ROOM_LATENCY, MIN_ROOM_LATENCY, previewRoomLatency, roomDevices, roomEnabled,
  roomError, roomErrorKey, roomStarting, roomState, setRoomDeviceChannel, setRoomDeviceName, setRoomEnabled, setRoomLatency, syncMetrics,
} from "../../state/room";
import { layout } from "../layout";
import { ActionButton, BarSlider, FormField, SegmentedControl, SettingGroup, SettingRow, SettingSwitch } from "../ui/controls";

const channelOptions = (): { value: RoomChannel; label: string }[] => [
  { value: "stereo", label: t("room.stereo") },
  { value: "left", label: t("room.left") },
  { value: "right", label: t("room.right") },
];

export function MusicRoomSettings() {
  const nameDraft = signal<string | null>(null);
  const nameError = signal<string | null>(null);
  const name = () => nameDraft() ?? roomState().deviceName;
  const saveName = () => {
    const error = setRoomDeviceName(name());
    nameError.set(error);
    if (!error) nameDraft.set(null);
  };

  return (
    <SettingGroup title={t("room.title")}>
      <SettingRow first title={t("room.enable")} description={t(roomStarting() ? "room.enabling" : "room.enableHelp")}>
        <SettingSwitch label={t("room.enable")} checked={roomEnabled() || roomStarting()}
          disabled={roomStarting()} onChange={(enabled) => void setRoomEnabled(enabled)} />
      </SettingRow>
      <If when={roomError()}>
        {(error) => <Text accessibilityLiveRegion="polite" class="px-4 pb-3 text-sm text-destructive">{t(roomErrorKey(error()))}</Text>}
      </If>
      <SettingRow stacked title={t("room.deviceName")}>
        <FormField label={t("room.deviceName")} hideLabel value={name()} maxLength={96}
          onChange={(value) => {
            nameDraft.set(value);
            nameError.set(null);
          }}
          onSubmit={saveName} />
        <View class="mt-2 flex-row flex-wrap items-center gap-2">
          <ActionButton label={t("room.saveName")} disabled={name().trim() === roomState().deviceName} onPress={saveName} />
          <If when={nameError()}>
            {(error) => <Text accessibilityLiveRegion="polite" class="shrink text-sm text-destructive">{t(roomErrorKey(error()))}</Text>}
          </If>
        </View>
      </SettingRow>
      <If when={roomEnabled()}>
        <SettingRow stacked title={t("room.onlineDevices")} description={t("room.online", { count: roomDevices().length })}>
          <View class="gap-3">
            <If when={roomDevices().length > 1}>
              <Text class="text-xs text-muted-foreground">{t("room.channelHelp")}</Text>
            </If>
            <Each of={roomDevices()} key={(device) => device.deviceId}>
              {(device) => (
                <View testID={`room-channel-${device().deviceId}`}
                  class={layout() === "desktop" ? "flex-row items-center gap-4" : "gap-1.5"}>
                  <Text class={layout() === "desktop" ? "min-w-0 flex-1 text-sm text-foreground" : "text-sm text-foreground"}>
                    {device().deviceId === roomState().deviceId
                      ? t("room.localDeviceName", { name: device().deviceName }) : device().deviceName}
                  </Text>
                  <SegmentedControl label={t("room.channelFor", { name: device().deviceName })}
                    value={device().channel} options={channelOptions()}
                    onChange={(value) => setRoomDeviceChannel(device().deviceId, value)} />
                </View>
              )}
            </Each>
          </View>
        </SettingRow>
        <SettingRow stacked title={t("room.sync")}>
          <If when={syncMetrics()} else={<Text class="text-sm text-muted-foreground">{t("room.syncPending")}</Text>}>
            {(metrics) => (
              <View class="flex-row flex-wrap gap-x-4 gap-y-2">
                <If when={!metrics().isSource} else={<Text class="text-sm text-foreground">{t("room.source")}</Text>}>
                  <Text class="text-sm tabular-nums text-foreground">{t("room.rtt", { ms: Math.round(metrics().rttMs) })}</Text>
                  <Text class="text-sm tabular-nums text-foreground">{t("room.drift", { ms: Math.round(metrics().driftMs * 10) / 10 })}</Text>
                </If>
                <Text class="text-sm tabular-nums text-foreground">{t("room.outputDelay", { ms: Math.round(metrics().outputLatencyMs) })}</Text>
              </View>
            )}
          </If>
        </SettingRow>
      </If>
      <SettingRow stacked title={t("room.latency")} description={t("room.latencyHelp")}>
        <View class="flex-row items-center gap-3">
          <BarSlider class="min-w-0 flex-1" label={t("room.latency")} value={latencyOffsetMs()}
            min={MIN_ROOM_LATENCY} max={MAX_ROOM_LATENCY} step={0.5} showThumb
            onChange={previewRoomLatency} onChangeEnd={setRoomLatency} />
          <Text class="w-24 text-right text-xs tabular-nums text-muted-foreground">
            {t("room.latencyValue", { ms: latencyOffsetMs() > 0 ? `+${latencyOffsetMs()}` : latencyOffsetMs() })}
          </Text>
        </View>
        <View class="mt-2 flex-row flex-wrap gap-2">
          <ActionButton label={t("room.latencyValue", { ms: "−0.5" })} accessibilityLabel={t("room.later")}
            disabled={latencyOffsetMs() <= MIN_ROOM_LATENCY} onPress={() => setRoomLatency(latencyOffsetMs() - 0.5)} />
          <ActionButton label={t("room.latencyValue", { ms: "+0.5" })} accessibilityLabel={t("room.earlier")}
            disabled={latencyOffsetMs() >= MAX_ROOM_LATENCY} onPress={() => setRoomLatency(latencyOffsetMs() + 0.5)} />
          <ActionButton label={t("room.resetLatency")} disabled={latencyOffsetMs() === 0} onPress={() => setRoomLatency(0)} />
        </View>
      </SettingRow>
    </SettingGroup>
  );
}
