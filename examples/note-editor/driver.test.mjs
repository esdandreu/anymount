import assert from "node:assert/strict";
import test from "node:test";

import { NoteWorkspace, pickDirectory, supportsDirectory } from "./driver.mjs";

test("a folder picker is only available in a secure context with IndexedDB", () => {
  const host = { isSecureContext: true, showDirectoryPicker() {}, indexedDB: {} };
  assert.equal(supportsDirectory(host), true);
  assert.equal(supportsDirectory({ ...host, isSecureContext: false }), false);
  assert.equal(supportsDirectory({ ...host, showDirectoryPicker: undefined }), false);
  assert.equal(supportsDirectory({ ...host, indexedDB: undefined }), false);
});

test("canceling folder selection never replaces the remembered folder", async () => {
  const saved = new Map([["workspace", { name: "original" }]]);
  const remember = (id, handle) => saved.set(id, handle);
  const selected = { name: "selected" };
  let canceled = true;
  const host = {
    isSecureContext: true,
    indexedDB: {},
    async showDirectoryPicker({ mode }) {
      assert.equal(mode, "readwrite");
      if (canceled) throw new DOMException("Canceled", "AbortError");
      return selected;
    },
  };
  await assert.rejects(() => pickDirectory("workspace", remember, host), { name: "AbortError" });
  assert.equal(saved.get("workspace").name, "original");

  canceled = false;
  await pickDirectory("workspace", remember, host);
  assert.equal(saved.get("workspace"), selected);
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
    [{ type: "directory", label: "Folder" }, "directory"],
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
    fields: [{ type: "directory", label: "Folder" }],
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
