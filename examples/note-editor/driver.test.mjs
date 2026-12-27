import assert from "node:assert/strict";
import test from "node:test";

import {
  bindWorkspace,
  selectParentDirectory,
  supportsBrowserWorkspace,
} from "./driver.mjs";

function replaceGlobal(t, name, value) {
  const previous = Object.getOwnPropertyDescriptor(globalThis, name);
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, name, previous);
    else delete globalThis[name];
  });
  Object.defineProperty(globalThis, name, { configurable: true, value });
}

test("browser workspace requires a secure context, picker, IndexedDB, and UUIDs", (t) => {
  for (const [name, value] of Object.entries({
    isSecureContext: true,
    showDirectoryPicker: () => {},
    indexedDB: {},
    crypto: { randomUUID: () => "uuid" },
  })) {
    replaceGlobal(t, name, value);
  }
  assert.equal(supportsBrowserWorkspace(), true);

  for (const [name, unavailable] of [
    ["isSecureContext", false],
    ["showDirectoryPicker", undefined],
    ["indexedDB", undefined],
    ["crypto", {}],
  ]) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, name);
    if (unavailable === undefined) delete globalThis[name];
    else Object.defineProperty(globalThis, name, { configurable: true, value: unavailable });
    assert.equal(supportsBrowserWorkspace(), false, name);
    Object.defineProperty(globalThis, name, previous);
  }
});

test("selection binds a direct child and reuses the source on rebind", async (t) => {
  const id = "123e4567-e89b-42d3-a456-426614174000";
  let uuidCalls = 0;
  replaceGlobal(t, "crypto", { randomUUID: () => { uuidCalls++; return id; } });
  const child = { name: "notes" };
  const parent = {
    resolve: async (handle) => handle === child ? ["notes"] : null,
    queryPermission: async () => "granted",
  };
  const replacement = { queryPermission: async () => "granted" };
  const selections = [parent, child, replacement];
  replaceGlobal(t, "showDirectoryPicker", async (options) => {
    assert.equal(options.mode, "readwrite");
    assert.ok(selections.length, "rebind should not open a second picker");
    return selections.shift();
  });
  const bindings = new Map();
  const remember = async (path, directory) => bindings.set(path, directory);
  const source = await bindWorkspace(await selectParentDirectory(), remember);
  assert.equal(source, `binding:${id}/notes`);
  assert.equal(bindings.get(source), parent);
  await bindWorkspace(await selectParentDirectory(), remember, source);
  assert.equal(bindings.get(source), replacement);
  assert.equal(uuidCalls, 1);

  const absolute = String.raw`D:\Projects\notes`;
  await bindWorkspace(replacement, remember, absolute);
  assert.equal(bindings.get(absolute), replacement);
  assert.equal(uuidCalls, 1);
});

test("canceling, choosing a non-child, or losing permission leaves the binding unchanged", async (t) => {
  const child = { name: "notes" };
  let relative = ["notes"];
  let permission = "granted";
  let canceled = false;
  const parent = {
    resolve: async () => relative,
    queryPermission: async () => permission,
  };
  replaceGlobal(t, "showDirectoryPicker", async () => {
    if (canceled) throw new DOMException("Canceled", "AbortError");
    return child;
  });
  const source = "binding:123e4567-e89b-42d3-a456-426614174000/notes";
  const original = {};
  const bindings = new Map([[source, original]]);
  const remember = async (path, directory) => bindings.set(path, directory);
  canceled = true;
  await assert.rejects(bindWorkspace(parent, remember), { name: "AbortError" });
  canceled = false;
  for (const result of [null, ["nested", "notes"]]) {
    relative = result;
    await assert.rejects(bindWorkspace(parent, remember), /direct child/);
  }
  permission = "prompt";
  await assert.rejects(bindWorkspace(parent, remember, source), /permission is needed/);
  assert.deepEqual([...bindings], [[source, original]]);
});

test("a failed IndexedDB write does not return a source to save", async (t) => {
  const parent = { resolve: async () => ["notes"], queryPermission: async () => "granted" };
  replaceGlobal(t, "showDirectoryPicker", async () => ({ name: "notes" }));
  await assert.rejects(
    bindWorkspace(parent, async () => { throw new Error("registration failed"); }),
    /registration failed/,
  );
});
