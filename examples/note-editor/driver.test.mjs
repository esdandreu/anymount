import assert from "node:assert/strict";
import test from "node:test";

import { bindWorkspace, NoteWorkspace, selectParentDirectory, supportsDirectory } from "./driver.mjs";

test("a folder picker is only available in a secure context with IndexedDB", async () => {
  const host = { isSecureContext: true, showDirectoryPicker() {}, indexedDB: {} };
  assert.equal(supportsDirectory(host), true);
  for (const unsupported of [
    { ...host, isSecureContext: false },
    { ...host, showDirectoryPicker: undefined },
    { ...host, indexedDB: undefined },
  ]) {
    assert.equal(supportsDirectory(unsupported), false);
    await assert.rejects(selectParentDirectory(unsupported), /does not support local folders/);
  }
});

test("selection uses the saved source and rebinds without picking another child", async () => {
  const savedSource = "root:123e4567-e89b-42d3-a456-426614174000/notes";
  const child = { name: "notes" };
  const queryPermission = async ({ mode }) => {
    assert.equal(mode, "readwrite");
    return "granted";
  };
  const parent = {
    resolve: async (handle) => handle === child ? ["notes"] : null,
    queryPermission,
  };
  const replacement = { queryPermission };
  const selections = [parent, child, replacement];
  const host = {
    isSecureContext: true,
    indexedDB: {},
    async showDirectoryPicker({ mode }) {
      assert.equal(mode, "readwrite");
      assert.ok(selections.length, "rebind should not open a second picker");
      return selections.shift();
    },
  };
  const calls = [];
  const save = async (selection) => {
    calls.push(selection);
    return selection.source ?? savedSource;
  };
  const source = await bindWorkspace(await selectParentDirectory(host), save, undefined, host);
  assert.equal(source, savedSource);
  assert.equal(await bindWorkspace(await selectParentDirectory(host), save, source, host), source);
  assert.deepEqual(calls, [
    { parentHandle: parent, childName: "notes" },
    { parentHandle: replacement, source },
  ]);
});

test("canceling, choosing a non-child, or losing permission leaves the binding unchanged", async () => {
  const child = { name: "notes" };
  let relative = ["notes"];
  let permission = "granted";
  let canceled = false;
  const parent = {
    resolve: async () => relative,
    queryPermission: async () => permission,
  };
  const host = {
    isSecureContext: true,
    indexedDB: {},
    async showDirectoryPicker() {
      if (canceled) throw new DOMException("Canceled", "AbortError");
      return child;
    },
  };
  const source = "root:123e4567-e89b-42d3-a456-426614174000/notes";
  const original = {};
  const bindings = new Map([[source, original]]);
  const save = async ({ source, parentHandle }) => bindings.set(source, parentHandle);

  canceled = true;
  await assert.rejects(selectParentDirectory(host), { name: "AbortError" });
  await assert.rejects(bindWorkspace(parent, save, undefined, host), { name: "AbortError" });
  canceled = false;
  for (const result of [null, [], ["nested", "notes"], ["different"]]) {
    relative = result;
    await assert.rejects(bindWorkspace(parent, save, undefined, host), /direct child/);
  }
  relative = ["notes"];
  permission = "prompt";
  await assert.rejects(bindWorkspace(parent, save, undefined, host), /permission is needed/);
  await assert.rejects(bindWorkspace(parent, save, source, host), /permission is needed/);
  assert.deepEqual([...bindings], [[source, original]]);
});

test("a failed IndexedDB write does not return a source to save", async () => {
  const parent = { resolve: async () => ["notes"], queryPermission: async () => "granted" };
  const host = { showDirectoryPicker: async () => ({ name: "notes" }) };
  await assert.rejects(
    bindWorkspace(parent, async () => { throw new Error("registration failed"); }, undefined, host),
    /registration failed/,
  );
});

test("a missing note can be created, but a failed load cannot overwrite a workspace", async () => {
  const notes = new Map([["other", "other note"]]);
  let fail = true;
  const driver = {
    async restore_workspace() { return true; },
    async read_text(id) {
      if (id === "other" && fail) throw new Error("storage unavailable");
      if (!notes.has(id)) throw new DOMException("No file", "NotFoundError");
      return notes.get(id);
    },
    async write_text(id, _file, value) { notes.set(id, value); },
  };
  const working = new NoteWorkspace(driver, () => ({}), "first", { fields: [] });
  const other = new NoteWorkspace(driver, () => ({}), "other", { fields: [] });

  assert.deepEqual(await working.load(), { text: "", missing: true });
  await working.save("first note");
  await assert.rejects(() => other.save("first note"), /Load the note/);
  await assert.rejects(() => other.load(), /storage unavailable/);
  await assert.rejects(() => other.save("first note"), /Load the note/);

  fail = false;
  assert.equal((await other.load()).text, "other note");
  await other.save("updated separately");
  assert.equal((await working.load()).text, "first note");

  fail = true;
  await assert.rejects(() => other.load(), /storage unavailable/);
  await assert.rejects(() => other.save("stale note"), /Load the note/);
  assert.equal(notes.get("other"), "updated separately");
});

test("missing setup offers a picker only for a declared directory field", async () => {
  const missing = new DOMException("Missing setup", "SetupError");
  const driver = { async restore_workspace() { throw missing; } };
  for (const [field, recovery] of [
    [{ type: "directory", key: "path", label: "Folder" }, "directory"],
    [{ type: "text", key: "directory", label: "Folder" }, null],
  ]) {
    const note = new NoteWorkspace(driver, () => ({}), "workspace", { fields: [field] });
    await assert.rejects(() => note.load(), (error) =>
      error === missing && note.recoveryFor(error) === recovery);
  }
});

test("restoring a workspace never prompts; permission can be requested to reopen it", async () => {
  let granted = false;
  const driver = {
    async restore_workspace() { return granted; },
    is_connected() { return granted; },
    async connect_workspace(_id, prompt) {
      if (prompt) granted = true;
      return granted;
    },
    async read_text() { return "private note"; },
  };
  const note = new NoteWorkspace(driver, () => ({}), "permission", {
    fields: [{ type: "directory", key: "path", label: "Folder" }],
  });
  await assert.rejects(() => note.load(), (error) => note.recoveryFor(error) === "permission");
  assert.equal(granted, false);
  await note.requestPermission();
  assert.equal((await note.load()).text, "private note");
});

test("an OAuth callback mounts with the signed-in connector, and an expired write needs sign-in", async () => {
  function connector() {
    return {
      signedIn: false,
      async completeRedirect() { this.signedIn = true; },
    };
  }
  const signInError = new DOMException("Sign-in required", "SignInRequiredError");
  const driver = {
    async restore_workspace(_name, _path, instance) {
      if (!instance.signedIn) throw signInError;
      return true;
    },
    async read_text() { return "cloud note"; },
    async write_text() { throw signInError; },
  };
  const note = new NoteWorkspace(driver, connector, "redirect", { fields: [] });
  await assert.rejects(() => note.load(), (error) => note.recoveryFor(error) === "sign-in");

  const callback = new NoteWorkspace(driver, connector, "redirect", { fields: [] });
  await callback.completeSignIn();
  assert.equal((await callback.load()).text, "cloud note");
  await assert.rejects(() => callback.save("draft"), (error) => callback.recoveryFor(error) === "sign-in");
  await assert.rejects(() => callback.save("draft"), /Load the note/);
});
