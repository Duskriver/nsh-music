import { signal } from "nsh";
import { expect, test } from "nsh/test";
import { exitPending } from "./motion";

test("only a visible layer can start an exit, and reopening cancels it", () => {
  const page = signal("other");
  const leaving = exitPending(() => page() === "home");
  expect(leaving()).toBe(false);
  page.set("home");
  expect(leaving()).toBe(false);
  page.set("album");
  expect(leaving()).toBe(true);
  page.set("home");
  expect(leaving()).toBe(false);
  page.set("album");
  expect(leaving()).toBe(true);
  leaving.set(false);
  page.set("search");
  expect(leaving()).toBe(false);
});
