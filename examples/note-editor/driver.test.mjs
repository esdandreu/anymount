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

test("browser workspace requires a secure context, picker, and IndexedDB", (t) => {
  for (const [name, value] of Object.entries({
    isSecureContext: true,
    showDirectoryPicker: () => {},
    indexedDB: {},
  })) {
    replaceGlobal(t, name, value);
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

test("selection uses the saved source and rebinds without picking another child", async (t) => {
  const savedSource = "root:123e4567-e89b-42d3-a456-426614174000/notes";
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
  const calls = [];
  const save = async (selection) => {
    calls.push(selection);
    return selection.source ?? savedSource;
  };
  const source = await bindWorkspace(await selectParentDirectory(), save);
  assert.equal(source, savedSource);
  assert.equal(await bindWorkspace(await selectParentDirectory(), save, source), source);

  const absolute = String.raw`D:\Projects\notes`;
  await bindWorkspace(replacement, save, absolute);
  assert.deepEqual(calls, [
    { parentHandle: parent, childName: "notes" },
    { parentHandle: replacement, source },
    { parentHandle: replacement, source: absolute },
  ]);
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
  const source = "root:123e4567-e89b-42d3-a456-426614174000/notes";
  const original = {};
  const bindings = new Map([[source, original]]);
  const save = async ({ source, parentHandle }) => bindings.set(source, parentHandle);
  canceled = true;
  await assert.rejects(bindWorkspace(parent, save), { name: "AbortError" });
  canceled = false;
  for (const result of [null, ["nested", "notes"]]) {
    relative = result;
    await assert.rejects(bindWorkspace(parent, save), /direct child/);
  }
  permission = "prompt";
  await assert.rejects(bindWorkspace(parent, save, source), /permission is needed/);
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
