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

test("setup and rebind prompt once and request the saved mount's access mode", async () => {
  const source = "root:123e4567-e89b-42d3-a456-426614174000";
  const directory = "notes/2026";
  let expectedMode = "readwrite";
  const queryPermission = async ({ mode }) => {
    assert.equal(mode, expectedMode);
    return "granted";
  };
  const parent = { name: "parent", queryPermission };
  const replacement = { name: "replacement", queryPermission };
  let selected = parent;
  let prompts = 0;
  const host = {
    isSecureContext: true,
    indexedDB: {},
    async showDirectoryPicker({ mode }) {
      assert.equal(mode, expectedMode);
      prompts++;
      return selected;
    },
  };
  const writes = [];
  const save = async (selection) => writes.push(selection);

  assert.equal(await bindWorkspace(save, { source }, host), parent);
  assert.equal(prompts, 1);
  selected = replacement;
  expectedMode = "read";
  await bindWorkspace(save, { source, directory }, host, "read");
  await assert.rejects(bindWorkspace(save, { source }, host, "write"), /Invalid access mode/);
  assert.equal(prompts, 2);
  assert.deepEqual(writes, [
    { parentHandle: parent, source },
    { parentHandle: replacement, source, directory },
  ]);
});

test("canceling or losing permission leaves the existing binding unchanged", async () => {
  const source = "root:123e4567-e89b-42d3-a456-426614174000/notes";
  const original = {};
  let binding = original;
  let canceled = true;
  const host = {
    isSecureContext: true,
    indexedDB: {},
    async showDirectoryPicker() {
      if (canceled) throw new DOMException("Canceled", "AbortError");
      return { queryPermission: async () => "prompt" };
    },
  };
  const save = async ({ parentHandle }) => { binding = parentHandle; };

  await assert.rejects(bindWorkspace(save, { source }, host), { name: "AbortError" });
  canceled = false;
  await assert.rejects(bindWorkspace(save, { source }, host), /permission is needed/);
  assert.equal(binding, original);
});

test("a failed registration never returns a parent for folder browsing", async () => {
  const host = {
    isSecureContext: true,
    indexedDB: {},
    showDirectoryPicker: async () => ({ queryPermission: async () => "granted" }),
  };
  const save = async () => { throw new Error("registration failed"); };
  const source = "root:123e4567-e89b-42d3-a456-426614174000";
  await assert.rejects(bindWorkspace(save, { source }, host), /registration failed/);
});

test("a new workspace waits for a successful mount before loading its note", async () => {
  let canMount = false;
  let mounted;
  const driver = {
    async mount_workspace(id) {
      if (!canMount) throw new Error("mount failed");
      mounted = id;
    },
    async read_text(id) {
      assert.equal(id, mounted);
      return "existing note";
    },
  };
  const note = new NoteWorkspace(driver, () => ({}), "new-workspace", { fields: [] });

  await assert.rejects(() => note.mount(), /mount failed/);
  assert.equal(note.canSave, false);
  canMount = true;
  await note.mount();
  assert.deepEqual(await note.load(), { text: "existing note", missing: false });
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

test("a read-only workspace loads its note without enabling saves", async () => {
  const driver = {
    async restore_workspace() { return true; },
    async read_text() { return "private note"; },
    async write_text() { assert.fail("read-only workspace attempted a write"); },
  };
  const note = new NoteWorkspace(driver, () => ({}), "read-only", { fields: [] }, "read");
  assert.equal((await note.load()).text, "private note");
  assert.equal(note.canSave, false);
  await assert.rejects(() => note.save("edited"), { name: "NotAllowedError" });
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
