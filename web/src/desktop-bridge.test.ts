// C10b: desktop bridge — unit test for the pure Tauri guard.
// (The dynamic import path is only exercised inside a real Tauri webview;
// the guard is the browser-vs-desktop decision point, so it gets the test.)
import { expect, it } from "vitest";
import { isTauriWindow } from "./desktop-bridge";

it("detects the Tauri 2 webview by presence of __TAURI_INTERNALS__", () => {
  // plain browser / non-window values
  expect(isTauriWindow({})).toBe(false);
  expect(isTauriWindow({ foo: 1 })).toBe(false);
  expect(isTauriWindow(null)).toBe(false);
  expect(isTauriWindow(undefined)).toBe(false);
  expect(isTauriWindow("window")).toBe(false);
  // the shell-injected internals object
  expect(isTauriWindow({ __TAURI_INTERNALS__: { invoke: () => undefined } })).toBe(true);
});
