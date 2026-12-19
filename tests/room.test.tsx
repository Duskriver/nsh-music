import { expect, open, test } from "nsh/test";

const launched = { "firstRun:done": "1", "ui:locale": "en" };
const roomToggle = "role:switch[Automatic LAN grouping]";
const selector = "role:button[Playback devices]";
const panel = "id:playback-devices";
const localVolume = "role:adjustable[Volume for Laptop]";
const officeVolume = "role:adjustable[Volume for Office speaker]";
const kitchenVolume = "role:adjustable[Volume for Kitchen speaker]";
const left = "id:room-channel-local >> role:radio[Left]";
const right = "id:room-channel-office >> role:radio[Right]";
const stereo = "id:room-channel-local >> role:radio[Stereo]";
const earlier = "role:button[Advance this device by 0.5 ms]";
const later = "role:button[Delay this device by 0.5 ms]";

function desktop(storage: Record<string, string> = launched) {
  return open("./fixtures/music-room.tsx", {
    platform: "macos", width: 1280, height: 900, storage,
    host: { params: { backend: "demo" } },
  });
}

test("LAN settings enable grouping, rename the device and save latency compensation", async () => {
  const app = await desktop({ ...launched, "room:latencyOffsetMs": "-750" });
  await app.keyboard.press("mod+,");
  await app.waitFor(roomToggle);
  expect(app.accessibility(roomToggle)?.checked).toBe("false");
  expect(app.shows(selector)).toBe(false);

  await app.clear("label:Device name");
  await app.type("label:Device name", "Listening room");
  await app.press("role:button[Save name]");
  expect(app.value("label:Device name")).toBe("Listening room");
  await app.press(roomToggle);
  await app.waitFor("Listening room (this device)");
  await app.waitFor("RTT 8 ms");
  await app.waitFor("Drift -0.4 ms");
  await app.waitFor("Hardware output 32 ms");
  expect(app.storage()["room:enabled"]).toBe("1");
  await app.waitFor("id:player >> " + selector);

  const delay = "role:adjustable[Audio delay compensation]";
  await app.waitFor("-500 ms");
  expect(app.accessibility(later)?.disabled).toBe(true);
  await app.drag(delay, { x: 100, y: 0 });
  const saved = Number(app.storage()["room:latencyOffsetMs"]);
  expect(saved > -500 && saved <= 500).toBe(true);

  await app.press(roomToggle);
  await app.waitUntil(() => !app.shows(selector));
  expect(app.storage()["room:enabled"]).toBe("0");
});

test("assign a stereo pair and trim this device in half milliseconds", async () => {
  const app = await desktop({ ...launched, "room:enabled": "1", "room:latencyOffsetMs": "-1.5" });
  await app.keyboard.press("mod+,");
  await app.waitFor(stereo);
  await app.scroll("id:settings-scroll", 460);
  expect(app.accessibility(stereo)?.checked).toBe("true");
  await app.hover(left);
  await app.press(left);
  await app.press(right);
  expect(app.accessibility(left)?.checked).toBe("true");
  expect(app.accessibility(right)?.checked).toBe("true");
  await app.press(stereo);
  expect(app.accessibility(stereo)?.checked).toBe("true");
  expect(app.accessibility(right)?.checked).toBe("true");
  // Tab enters the checked radio from the name field, skipping the disabled Save button.
  await app.clear("label:Device name");
  await app.type("label:Device name", "Laptop");
  await app.keyboard.press("tab");
  await app.keyboard.press("right");
  expect(app.accessibility(left)?.checked).toBe("true");
  await app.waitFor("-1.5 ms");
  await app.press(earlier);
  expect(app.storage()["room:latencyOffsetMs"]).toBe("-1");
  await app.press(later);
  expect(app.storage()["room:latencyOffsetMs"]).toBe("-1.5");
  await app.press("role:button[Reset]");
  expect(app.storage()["room:latencyOffsetMs"]).toBe("0");
  expect(app.accessibility("role:button[Reset]")?.disabled).toBe(true);
  await app.press(roomToggle);
  expect(app.shows(left)).toBe(false);
  await app.press(roomToggle);
  await app.waitFor(stereo);
  expect(app.accessibility(stereo)?.checked).toBe("true");
});

test("saved grouping restores the desktop picker at all three player widths", async () => {
  const app = await desktop({ ...launched, "room:enabled": "1" });
  for (const width of [1280, 970, 600]) {
    await app.setViewport(width, 900);
    await app.waitFor("id:player >> " + selector);
    await app.press(selector);
    await app.waitFor(panel);
    expect(app.accessibility(localVolume)?.value).toBe("80");
    expect(app.count(panel + " >> role:adjustable")).toBe(3);
    expect(app.count(panel + " >> role:switch")).toBe(0);
    expect(app.count(panel + " >> role:button")).toBe(0);
    await app.keyboard.press("escape");
    await app.waitUntil(() => !app.shows(panel));
  }
});

// Also run with `nsh test --target tui tests/room.test.tsx --filter "keyboard adjusts"`.
test("keyboard adjusts individual devices and returns to the player", async () => {
  const app = await open("./fixtures/music-room.tsx", {
    platform: "windows", width: 960, height: 640, storage: { ...launched, "room:enabled": "1" },
    host: { params: { backend: "demo" } },
  });
  await app.waitFor("id:player >> " + selector);
  await app.keyboard.press("ctrl+down");
  await app.keyboard.press("enter");
  await app.waitFor(panel);
  // A dialog focuses its first slider. Tab enters a desktop popover.
  if (!app.shows("role:dialog[Playback devices]")) await app.keyboard.press("tab");
  await app.keyboard.press("home");
  expect(app.accessibility(localVolume)?.value).toBe("0");
  await app.keyboard.press("right");
  expect(app.accessibility(localVolume)?.value).toBe("1");
  await app.keyboard.press("tab");
  await app.keyboard.press("left");
  expect(app.accessibility(officeVolume)?.value).toBe("39");
  await app.keyboard.press("tab");
  await app.keyboard.press("right");
  expect(app.accessibility(kitchenVolume)?.value).toBe("1");
  await app.keyboard.press("escape");
  await app.waitFor(panel, { state: "gone" });
  await app.keyboard.press("enter");
  await app.waitFor(panel);
  expect(app.accessibility(officeVolume)?.value).toBe("39");
  expect(app.accessibility(kitchenVolume)?.value).toBe("1");
});

test("Android restores grouping after a transient listener failure without another toggle", async () => {
  const app = await open("./fixtures/music-room.tsx", {
    platform: "android", width: 390, height: 844, storage: { ...launched, "room:enabled": "1" },
    host: { params: { backend: "demo", failFirstEnable: true } },
  });
  await app.waitFor("id:mini-player >> " + selector);
  expect(app.storage()["room:enabled"]).toBe("1");
  await app.press(selector);
  await app.waitFor(officeVolume);
});

test("phone volume sliders mute a single device and restore previously disabled output", async () => {
  const app = await open("./fixtures/music-room.tsx", {
    platform: "android", width: 390, height: 844, storage: { ...launched, "room:enabled": "1" },
    host: { params: { backend: "demo", roomSource: true } },
  });
  await app.waitFor("id:mini-player >> " + selector);
  await app.press(selector);
  await app.waitFor(panel);
  expect(app.accessibility(localVolume)?.value).toBe("80");
  expect(app.accessibility(officeVolume)?.value).toBe("40");
  expect(app.accessibility(kitchenVolume)?.value).toBe("0");
  expect(app.layout("id:playback-device-office")!.height).toBeGreaterThanOrEqual(48);

  await app.drag(officeVolume, { x: -175, y: 0 });
  expect(app.accessibility(officeVolume)?.value).toBe("0");
  expect(app.accessibility(localVolume)?.value).toBe("80");
  await app.drag(kitchenVolume, { x: 105, y: 0 });
  const kitchen = Number(app.accessibility(kitchenVolume)?.value);
  expect(kitchen > 0 && kitchen < 60).toBe(true);
  await app.back();
  await app.waitUntil(() => !app.shows(panel));
  await app.press(selector);
  await app.waitFor(officeVolume);
  expect(app.accessibility(officeVolume)?.value).toBe("0");
  expect(Number(app.accessibility(kitchenVolume)?.value)).toBe(kitchen);
  await app.drag(officeVolume, { x: 110, y: 0 });
  expect(Number(app.accessibility(officeVolume)?.value)).toBeGreaterThan(0);
  expect(app.accessibility(localVolume)?.value).toBe("80");
  await app.back();
  await app.waitUntil(() => !app.shows(panel));

  await app.keyboard.press("mod+,");
  await app.waitFor("id:page-settings");
  expect(app.shows(panel)).toBe(false);
  await app.waitFor("This device is the source. Check drift on the other speakers.");
  expect(app.shows("RTT 8 ms")).toBe(false);
  await app.press(left);
  await app.press(right);
  expect(app.accessibility(right)?.checked).toBe("true");
  expect(app.layout(left)!.height).toBeGreaterThanOrEqual(48);
  await app.press(earlier);
  expect(app.storage()["room:latencyOffsetMs"]).toBe("0.5");
  await app.press(roomToggle);
  await app.waitUntil(() => !app.shows(selector));
});

test("a device at zero volume can start a track, pause, resume, seek and skip", async () => {
  const app = await desktop({ ...launched, "room:enabled": "1" });
  await app.waitFor(selector);
  await app.press(selector);
  await app.drag(localVolume, { x: -app.layout(panel)!.width, y: 0 });
  expect(app.accessibility(localVolume)?.value).toBe("0");
  await app.keyboard.press("escape");
  await app.waitUntil(() => !app.shows(panel));

  await app.press("role:button[Morning Static]");
  await app.press("role:button[First Light, The Quiet Fields]");
  await app.waitFor("id:player >> text:First Light");
  await app.press("id:player >> role:button[Pause]");
  await app.press("id:player >> role:button[Play]");
  await app.waitFor("id:player >> role:button[Pause]");
  await app.press("id:player >> role:button[Pause]");
  const position = "id:player >> role:adjustable[Playback position]";
  const before = app.accessibility(position)?.value;
  await app.drag(position, { x: 70, y: 0 });
  expect(app.accessibility(position)?.value).not.toBe(before);
  await app.press("id:player >> role:button[Next]");
  await app.waitFor("id:player >> text:Orchard");
  await app.press("id:player >> role:button[Previous]");
  await app.waitFor("id:player >> text:First Light");
});

test("browser playback has no LAN selector even when grouping was saved", async () => {
  const app = await open("../App.tsx", { platform: "web", storage: { ...launched, "room:enabled": "1" } });
  await app.waitFor("role:tab[Explore]");
  expect(app.shows(selector)).toBe(false);
});
