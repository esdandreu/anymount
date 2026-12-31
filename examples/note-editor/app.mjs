import init, {
  BrowserDriverApi,
  JsStorageConnector,
  JsStorageHost,
  save_directory_handle,
} from "./pkg/anymount_browser.js";
import {
  NoteWorkspace,
  bindWorkspace,
  directoryField,
  selectParentDirectory,
  supportsDirectory,
} from "./driver.mjs";

const status = document.querySelector("#status");
const workspace = document.querySelector("#workspace");
const addForm = document.querySelector("#add-workspace");
const addButton = addForm.querySelector('button[type="submit"]');
const cancelFolderSetup = document.querySelector("#cancel-folder-setup");
const addInputs = document.querySelector("#add-inputs");
const kindInput = document.querySelector("#storage-kind");
const nameInput = document.querySelector("#workspace-name");
const fields = document.querySelector("#storage-fields");
const rebind = document.querySelector("#rebind");
const reconnect = document.querySelector("#reconnect");
const load = document.querySelector("#load");
const save = document.querySelector("#save");
const content = document.querySelector("#content");
const onedriveClientId =
  document.querySelector('meta[name="anymount-onedrive-client-id"]')?.content.trim() || undefined;

const recordsKey = "anymount.notes.workspaces";
const redirectKey = "anymount.notes.redirect-workspace";
const recoveryLabels = {
  "permission": "Reconnect workspace",
  "sign-in": "Sign in",
};
const kinds = new Map();
const workspaces = new Map();
let driver;
let storageHost;
let records;
let active;
let baseline = "";
let recovery;
let pendingParent;
let busy = false;

function render() {
  workspace.disabled = busy || !records?.length;
  addInputs.disabled = busy || !kindInput.value;
  addButton.textContent = pendingParent ? "Choose workspace directory"
    : directoryField(kinds.get(kindInput.value)) ? "Choose parent directory"
    : "Add workspace";
  cancelFolderSetup.hidden = !pendingParent;
  rebind.hidden = !directoryField(active?.kind);
  rebind.disabled = busy || !supportsDirectory();
  const reconnectLabel = recoveryLabels[recovery];
  reconnect.hidden = !reconnectLabel;
  reconnect.disabled = busy;
  if (reconnectLabel) reconnect.textContent = reconnectLabel;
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
  pendingParent = undefined;
  const kind = kinds.get(kindInput.value);
  const textFields = kind?.fields.filter(({ type }) => type === "text") ?? [];
  fields.replaceChildren(...textFields.map(({ key, label, required }) => {
    const row = document.createElement("label");
    const input = document.createElement("input");
    input.name = key;
    input.required = required
      || (kind.kind === "onedrive" && key === "client_id" && !storageHost.hasDefaultOneDriveClientId());
    row.append(label, input);
    return row;
  }));
  render();
}

function addWorkspaceOption(record) {
  workspace.add(new Option(`${record.name} — ${record.config.type}`, record.id));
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
      () => storageHost.createConnector(JSON.stringify(record.config), record.id),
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

cancelFolderSetup.addEventListener("click", () => {
  pendingParent = undefined;
  render();
  addButton.focus();
});

addForm.addEventListener("submit", (event) => {
  event.preventDefault();
  const kind = kinds.get(kindInput.value);
  const directory = directoryField(kind);
  if ((!directory || pendingParent) && !confirmDiscard()) return;
  return run(async () => {
    const name = nameInput.value.trim();
    if (!name) throw new Error("Enter a workspace name.");
    const settings = Object.create(null);
    for (const input of fields.querySelectorAll("input")) {
      const value = input.value.trim();
      if (value) settings[input.name] = value;
      else if (input.required) throw new Error("Fill in all required storage fields.");
    }
    if (directory) {
      if (!pendingParent) {
        pendingParent = await selectParentDirectory();
        return;
      }
      settings[directory.key] = await bindWorkspace(pendingParent, save_directory_handle);
      pendingParent = undefined;
    }
    const record = { id: crypto.randomUUID(), name, config: { ...settings, type: kind.kind } };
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

rebind.addEventListener("click", () => {
  if (!confirmDiscard()) return;
  return run(async () => {
    const record = records.find(({ id }) => id === active.id);
    const directory = directoryField(active.kind);
    const parentHandle = await selectParentDirectory();
    await bindWorkspace(parentHandle, save_directory_handle, record.config[directory.key]);
    workspaces.delete(record.id);
    await activate(record);
  });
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
    await active.requestPermission();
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
  storageHost = new JsStorageHost(onedriveClientId);
  driver = new BrowserDriverApi();
  for (const kind of JsStorageConnector.storageKinds()) {
    kinds.set(kind.kind, kind);
    const needsSupport = directoryField(kind) && !supportsDirectory();
    const option = new Option(needsSupport ? `${kind.kind} (unavailable)` : kind.kind, kind.kind);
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
