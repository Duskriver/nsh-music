// Mirrors the native LAN group and restores this device's room preferences.

import { batch, computed, signal, Storage } from "nsh";
import { MusicRoom, type RoomDevice, type RoomState, type SyncMetrics } from "nsh-music/native";
import { t, type NoParamTranslationKey } from "../i18n";
import { backend } from "./engine";
import { announce } from "./feedback";

const ENABLED_KEY = "room:enabled";
const LATENCY_KEY = "room:latencyOffsetMs";
export const MIN_ROOM_LATENCY = -500;
export const MAX_ROOM_LATENCY = 500;

const state = signal<RoomState>({ enabled: false, deviceId: "", deviceName: "", devices: [], playing: false });
const metrics = signal<SyncMetrics | null>(null);
const offset = signal(0);
const available = signal(false);
const starting = signal(false);
const startupError = signal<string | null>(null);

export const roomState = () => state();
export const roomEnabled = computed(() => state().enabled);
export const roomDevices = computed(() => state().devices);
export const roomAvailable = () => available();
export const roomStarting = () => starting();
export const syncMetrics = () => metrics();
export const latencyOffsetMs = () => offset();
export const roomError = () => startupError() ?? state().error;

type RoomController = Pick<MusicRoom, "state" | "enable" | "disable" | "setDeviceName" | "setDeviceChannel"
  | "setDeviceVolume" | "setLatencyOffsetMs" | "onState" | "onSyncMetrics" | "dispose">;

type RoomHandle = { controller: RoomController; stops: (() => void)[]; enabling?: Promise<RoomState> };
const runtime = globalThis as typeof globalThis & { __nshMusicRoom?: RoomHandle };
let handle: RoomHandle | undefined;
let enabledEdited = false;
let offsetEdited = false;

/** Starts listening once at app launch. Reuse the native controller across hot updates. */
export function startMusicRoom(controller?: RoomController): void {
  if (handle && !controller) return;
  const previous = runtime.__nshMusicRoom;
  for (const stop of previous?.stops ?? []) stop();
  if (!controller && backend.kind !== "engine") {
    previous?.controller.dispose();
    delete runtime.__nshMusicRoom;
    return;
  }

  try {
    const active = controller ?? previous?.controller ?? new MusicRoom();
    if (previous && previous.controller !== active) previous.controller.dispose();
    const connection = !previous || previous.controller !== active
      ? { controller: active, stops: [] } : previous;
    handle = runtime.__nshMusicRoom = connection;
    connection.stops = [];
    state.set(active.state);
    connection.stops.push(active.onState(state.set), active.onSyncMetrics(metrics.set));
    available.set(true);
    void restorePreferences(connection);
  } catch (error) {
    for (const stop of handle?.stops ?? []) stop();
    handle?.controller.dispose();
    handle = undefined;
    delete runtime.__nshMusicRoom;
    available.set(false);
    console.warn("nsh-music: music rooms unavailable", String(error));
  }
}

async function restorePreferences(connection: RoomHandle): Promise<void> {
  const [saved, enabled] = await Promise.all([
    Storage.getItem(LATENCY_KEY).catch(() => null),
    Storage.getItem(ENABLED_KEY).catch(() => null),
  ]);
  if (handle !== connection) return;
  if (!offsetEdited) applyLatency(saved === null ? 0 : Number(saved));
  if (!enabledEdited && enabled === "1" && !roomEnabled()) await enableRoom(connection, true);
}

export async function setRoomEnabled(enabled: boolean): Promise<void> {
  const connection = handle;
  if (!connection || starting()) return;
  enabledEdited = true;
  startupError.set(null);
  if (!enabled) {
    connection.controller.disable();
    batch(() => {
      state.set(connection.controller.state);
      metrics.set(null);
    });
    await Storage.setItem(ENABLED_KEY, "0").catch(() => {});
    return;
  }

  await enableRoom(connection, false);
}

async function enableRoom(connection: RoomHandle, restoring: boolean): Promise<void> {
  starting.set(true);
  startupError.set(null);
  try {
    connection.enabling ??= startController(connection, restoring).finally(() => { connection.enabling = undefined; });
    const enabledState = await connection.enabling;
    if (handle !== connection) return;
    state.set(enabledState);
    if (!restoring) await Storage.setItem(ENABLED_KEY, "1").catch(() => {});
  } catch (error) {
    if (handle !== connection) return;
    // A temporary listener/player failure must not erase the user's preference.
    startupError.set(errorMessage(error));
  } finally {
    if (handle === connection) starting.set(false);
  }
}

async function startController(connection: RoomHandle, restoring: boolean): Promise<RoomState> {
  for (let attempt = 0; ; attempt++) {
    try {
      return await connection.controller.enable();
    } catch (error) {
      if (!restoring || attempt >= 3 || !/ROOM_(LISTEN|PLAYER_UNAVAILABLE|BUSY|DISCOVERY):/.test(errorMessage(error))) {
        throw error;
      }
      await new Promise<void>((resolve) => setTimeout(resolve, 500 * 2 ** attempt));
      if (runtime.__nshMusicRoom !== connection) throw error;
    }
  }
}

function applyLatency(ms: number): void {
  if (!Number.isFinite(ms)) return;
  const value = Math.min(MAX_ROOM_LATENCY, Math.max(MIN_ROOM_LATENCY, Math.round(ms * 2) / 2));
  handle?.controller.setLatencyOffsetMs(value);
  offset.set(value);
}

export function previewRoomLatency(ms: number): void {
  offsetEdited = true;
  applyLatency(ms);
}

export function setRoomLatency(ms: number): void {
  previewRoomLatency(ms);
  void Storage.setItem(LATENCY_KEY, String(offset())).catch(() => {});
}

export function setRoomDeviceName(name: string): string | null {
  if (!handle) return null;
  try {
    handle.controller.setDeviceName(name.trim());
    state.set(handle.controller.state);
    return null;
  } catch (error) {
    return errorMessage(error);
  }
}

function updateDevice(action: (controller: RoomController) => void): void {
  if (!handle || !roomEnabled()) return;
  try {
    action(handle.controller);
    state.set(handle.controller.state);
  } catch (error) {
    announce(t(roomErrorKey(errorMessage(error))));
  }
}

export function setRoomDeviceVolume(deviceId: string, volume: number): void {
  updateDevice((controller) => controller.setDeviceVolume(deviceId, volume));
}

export function setRoomDeviceChannel(deviceId: string, channel: RoomDevice["channel"]): void {
  updateDevice((controller) => controller.setDeviceChannel(deviceId, channel));
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function roomErrorKey(error: string): NoParamTranslationKey {
  switch (error.split(":")[0]) {
    case "ROOM_ADVERTISE":
    case "ROOM_DISCOVERY": return "room.errorDiscovery";
    case "ROOM_NAME": return "room.errorName";
    case "ROOM_LISTEN": return "room.errorListen";
    case "ROOM_DEVICE_OFFLINE": return "room.errorOffline";
    default: return "room.errorGeneric";
  }
}
