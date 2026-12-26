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
  let saved = original;
  let mounted = original;
  const connector = {};
  const rememberDirectory = async (identity, handle) => {
    assert.equal(identity, "workspace");
    saved = handle;
  };
  const driver = {
    async mount_workspace(_name, _path, source) {
      assert.equal(source, connector);
      mounted = saved;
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

  const select = () => mountSelectedWorkspace(driver, connector, "workspace", rememberDirectory);
  await assert.rejects(select(), /permission is needed/);
  permission = "canceled";
  await assert.rejects(select(), { name: "AbortError" });
  assert.equal(saved, original);
  assert.equal(mounted, original);

  permission = "granted";
  await select();
  assert.equal(saved, handle);
  assert.equal(mounted, handle);
});
