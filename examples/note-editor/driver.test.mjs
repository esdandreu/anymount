import assert from "node:assert/strict";
import test from "node:test";

import {
  mountSelectedWorkspace,
  supportsBrowserWorkspace,
} from "./driver.mjs";

test("browser workspace requires a secure context, picker, and IndexedDB", (t) => {
  for (const [name, value] of Object.entries({
    isSecureContext: true,
    showDirectoryPicker: () => {},
    indexedDB: {},
  })) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, name);
    t.after(() => {
      if (previous) Object.defineProperty(globalThis, name, previous);
      else delete globalThis[name];
    });
    Object.defineProperty(globalThis, name, { configurable: true, value });
  }
  assert.equal(supportsBrowserWorkspace(), true);

  for (const [name, unavailable] of [
    ["isSecureContext", false],
    ["showDirectoryPicker", undefined],
    ["indexedDB", undefined],
  ]) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, name);
    if (unavailable === undefined) delete globalThis[name];
    else Object.defineProperty(globalThis, name, { configurable: true, value: unavailable });
    assert.equal(supportsBrowserWorkspace(), false, name);
    Object.defineProperty(globalThis, name, previous);
  }
});

test("canceled or ungranted selections do not replace the workspace", async (t) => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "showDirectoryPicker");
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, "showDirectoryPicker", previous);
    else delete globalThis.showDirectoryPicker;
  });
  const original = { name: "old location" };
  let mounted = original;
  const connector = {};
  const driver = {
    async mount_workspace(_name, _path, source, input) {
      assert.equal(source, connector);
      mounted = input;
    },
  };
  let permission = "prompt";
  const handle = {
    async queryPermission({ mode }) {
      assert.equal(mode, "readwrite");
      return permission;
    },
  };
  Object.defineProperty(globalThis, "showDirectoryPicker", {
    configurable: true,
    async value({ mode }) {
      assert.equal(mode, "readwrite");
      if (permission === "canceled") throw new DOMException("Canceled", "AbortError");
      return handle;
    },
  });

  await assert.rejects(mountSelectedWorkspace(driver, connector, "workspace"), /permission is needed/);
  permission = "canceled";
  await assert.rejects(mountSelectedWorkspace(driver, connector, "workspace"), { name: "AbortError" });
  assert.equal(mounted, original);

  permission = "granted";
  await mountSelectedWorkspace(driver, connector, "workspace");
  assert.equal(mounted, handle);
});
