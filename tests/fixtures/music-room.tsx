// The test app uses the normal UI and player with a fixed set of LAN peers.
import "../../App";
import { host } from "nsh";
import type { RoomDevice, RoomState, SyncMetrics } from "nsh-music/native";
import { startMusicRoom } from "../../src/state/room";

const devices: RoomDevice[] = [
  { deviceId: "local", deviceName: "Laptop", outputEnabled: true, volume: 0.8, channel: "stereo" },
  { deviceId: "office", deviceName: "Office speaker", outputEnabled: true, volume: 0.4, channel: "stereo" },
  { deviceId: "kitchen", deviceName: "Kitchen speaker", outputEnabled: false, volume: 0.6, channel: "stereo" },
];

let state: RoomState = { enabled: false, deviceId: "local", deviceName: "Laptop", devices: [], playing: false };
let publish: ((state: RoomState) => void) | undefined;
let publishMetrics: ((metrics: SyncMetrics | null) => void) | undefined;
let latency = 0;
let failFirstEnable = host.params.failFirstEnable === true;
function update(next: Partial<RoomState>) {
  state = { ...state, ...next };
  publish?.(state);
}
function updateDevice(id: string, patch: Partial<RoomDevice>) {
  if (!state.devices.some((device) => device.deviceId === id)) throw new Error("ROOM_DEVICE_OFFLINE");
  update({ devices: state.devices.map((device) => device.deviceId === id ? { ...device, ...patch } : device) });
}
function sync() {
  if (!state.enabled) return;
  publishMetrics?.({
    isSource: host.params.roomSource === true, rttMs: 8, driftMs: -0.42, clockOffsetMs: 0,
    outputLatencyMs: 32, speed: 1, latencyOffsetMs: latency, hardSeek: false,
  });
}

startMusicRoom({
  get state() { return state; },
  async enable() {
    if (failFirstEnable) {
      failFirstEnable = false;
      throw new Error("ROOM_LISTEN: network not ready");
    }
    update({ enabled: true, devices: devices.map((device) => device.deviceId === "local"
      ? { ...device, deviceName: state.deviceName } : device) });
    sync();
    return state;
  },
  disable() {
    update({ enabled: false, devices: [] });
    publishMetrics?.(null);
  },
  setDeviceName(name) {
    if (!name) throw new Error("ROOM_NAME");
    update({ deviceName: name });
    if (state.enabled) updateDevice("local", { deviceName: name });
  },
  setDeviceVolume(id, volume) {
    updateDevice(id, volume > 0 ? { volume, outputEnabled: true } : { volume });
  },
  setDeviceChannel(id, channel) { updateDevice(id, { channel }); },
  setLatencyOffsetMs(ms) {
    latency = ms;
    sync();
  },
  onState(listener) {
    publish = listener;
    listener(state);
    return () => { publish = undefined; };
  },
  onSyncMetrics(listener) {
    publishMetrics = listener;
    sync();
    return () => { publishMetrics = undefined; };
  },
  dispose() {},
});
