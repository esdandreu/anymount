import init, {
  BrowserDriverApi,
  JsStorageConnector,
  remember_directory_handle,
} from "./pkg/anymount_browser.js";
import { NoteWorkspace, directoryField, pickDirectory, supportsDirectory } from "./driver.mjs";

const status = document.querySelector("#status");
const workspace = document.querySelector("#workspace");
const addForm = document.querySelector("#add-workspace");
const addButton = addForm.querySelector('button[type="submit"]');
const addInputs = document.querySelector("#add-inputs");
const kindInput = document.querySelector("#storage-kind");
const nameInput = document.querySelector("#workspace-name");
const fields = document.querySelector("#storage-fields");
const reconnect = document.querySelector("#reconnect");
const load = document.querySelector("#load");
const save = document.querySelector("#save");
const content = document.querySelector("#content");

const recordsKey = "anymount.notes.workspaces";
const redirectKey = "anymount.notes.redirect-workspace";
const recoveryLabels = {
  "directory": "Choose folder",
  "permission": "Reconnect workspace",
  "sign-in": "Sign in",
};
const kinds = new Map();
const workspaces = new Map();
let driver;
let records;
let active;
let baseline = "";
let recovery;
let busy = false;

function render() {
  workspace.disabled = busy || !records?.length;
  addInputs.disabled = busy || !kindInput.value;
  reconnect.hidden = !recovery;
  reconnect.disabled = busy;
  if (recovery) reconnect.textContent = recoveryLabels[recovery];
  load.disabled = busy || !active || !!recovery;
  save.disabled = busy || !active?.canSave || !!recovery;
  content.readOnly = save.disabled;
}

async function run(action) {
  if (busy) return;
  busy = true;
  render();
  try {
    await action();
  } catch (error) {
    status.textContent = error?.name === "AbortError"
      ? "Folder selection canceled."
      : error?.message ?? String(error);
  } finally {
    busy = false;
    render();
  }
}

function persist(id) {
  localStorage.setItem(recordsKey, JSON.stringify({ records, activeId: id }));
}

function confirmDiscard() {
  return content.value === baseline ||
    confirm("Discard unsaved changes? Cancel to keep or copy your draft.");
}

function renderFields() {
  const kind = kinds.get(kindInput.value);
  const directory = directoryField(kind);
  addButton.textContent = directory ? `Choose ${directory.label} and add workspace` : "Add workspace";
  const textFields = kind?.fields.filter(({ type }) => type === "text") ?? [];
  fields.replaceChildren(...textFields.map(({ key, label }) => {
    const row = document.createElement("label");
    const input = document.createElement("input");
    input.name = key;
    input.required = true;
    row.append(label, input);
    return row;
  }));
}

function addWorkspaceOption(record) {
  const kind = kinds.get(record.config.type);
  workspace.add(new Option(`${record.name} — ${kind?.label ?? record.config.type}`, record.id));
}

async function loadNote(draft) {
  try {
    const { text, missing } = await active.load();
    baseline = text;
    content.value = draft ?? text;
    recovery = null;
    status.textContent = missing
      ? "No saved note yet. Write something and save."
      : `Loaded note from ${workspace.selectedOptions[0].text}.`;
  } catch (error) {
    recovery = active.recoveryFor(error);
    throw error;
  }
}

async function activate(record, callback = false) {
  content.value = baseline = "";
  recovery = null;
  active = null;
  workspace.value = record.id;
  persist(record.id);
  const kind = kinds.get(record.config.type);
  if (!kind) throw new Error("This build does not include that storage kind.");
  if (!workspaces.has(record.id)) {
    workspaces.set(record.id, new NoteWorkspace(
      driver,
      () => new JsStorageConnector(JSON.stringify(record.config), record.id),
      record.id,
      kind,
    ));
  }
  active = workspaces.get(record.id);
  if (callback) {
    recovery = "sign-in";
    await active.completeSignIn();
    recovery = null;
  }
  await loadNote();
}

kindInput.addEventListener("change", renderFields);

addForm.addEventListener("submit", (event) => {
  event.preventDefault();
  if (!confirmDiscard()) return;
  return run(async () => {
    const kind = kinds.get(kindInput.value);
    const name = nameInput.value.trim();
    const settings = Object.fromEntries([...fields.querySelectorAll("input")]
      .map((input) => [input.name, input.value.trim()]));
    if (!name || Object.values(settings).some((value) => !value)) {
      throw new Error("Fill in the workspace name and all required storage fields.");
    }
    const record = { id: crypto.randomUUID(), name, config: { ...settings, type: kind.kind } };
    if (directoryField(kind)) await pickDirectory(record.id, remember_directory_handle);
    records.push(record);
    addWorkspaceOption(record);
    nameInput.value = "";
    await activate(record);
  });
});

workspace.addEventListener("change", () => {
  if (!confirmDiscard()) {
    workspace.value = active?.id ?? "";
    return;
  }
  return run(() => activate(records.find(({ id }) => id === workspace.value)));
});

reconnect.addEventListener("click", () => {
  if (recovery === "sign-in" && !confirmDiscard()) return;
  return run(async () => {
    if (recovery === "sign-in") {
      const redirectUri = `${location.origin}${location.pathname}`;
      const url = await active.beginSignIn(redirectUri);
      sessionStorage.setItem(redirectKey, active.id);
      location.assign(url);
      return;
    }
    if (recovery === "directory") {
      await pickDirectory(active.id, remember_directory_handle);
    } else {
      await active.requestPermission();
    }
    await loadNote(content.value !== baseline ? content.value : undefined);
  });
});

load.addEventListener("click", () => {
  if (confirmDiscard()) return run(() => loadNote());
});

save.addEventListener("click", () => run(async () => {
  try {
    await active.save(content.value);
    baseline = content.value;
    status.textContent = "Saved note.";
  } catch (error) {
    recovery = active.recoveryFor(error);
    throw error;
  }
}));

await run(async () => {
  await init();
  driver = new BrowserDriverApi();
  for (const kind of JsStorageConnector.storageKinds()) {
    kinds.set(kind.kind, kind);
    const needsSupport = directoryField(kind) && !supportsDirectory();
    const option = new Option(needsSupport ? `${kind.label} (unavailable)` : kind.label, kind.kind);
    option.disabled = needsSupport;
    kindInput.add(option);
  }
  kindInput.value = [...kindInput.options].find((option) => !option.disabled)?.value ?? "";
  renderFields();

  const saved = JSON.parse(localStorage.getItem(recordsKey) ?? '{"records":[]}');
  records = saved.records;
  for (const record of records) addWorkspaceOption(record);
  const redirectId = sessionStorage.getItem(redirectKey);
  const query = new URL(location.href).searchParams;
  if (redirectId && (query.has("code") || query.has("error"))) {
    sessionStorage.removeItem(redirectKey);
    const record = records.find(({ id }) => id === redirectId);
    if (!record) throw new Error("The workspace for this sign-in was not found.");
    await activate(record, true);
    return;
  }
  const record = records.find(({ id }) => id === saved.activeId);
  if (record) {
    await activate(record);
  } else {
    status.textContent = kindInput.value ? "Add a workspace to get started." : "No available storage kinds.";
  }
});
