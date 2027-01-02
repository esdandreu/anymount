import init, {
  BrowserDriverApi,
  JsFolderPicker,
  JsStorageConnector,
  forget_directory_handle,
  save_directory_handle,
} from "./pkg/anymount_browser.js";
import {
  NoteWorkspace,
  bindWorkspace,
  directoryField,
  supportsDirectory,
} from "./driver.mjs";

const status = document.querySelector("#status");
const workspace = document.querySelector("#workspace");
const addForm = document.querySelector("#add-workspace");
const addButton = addForm.querySelector('button[type="submit"]');
const addInputs = document.querySelector("#add-inputs");
const kindInput = document.querySelector("#storage-kind");
const nameInput = document.querySelector("#workspace-name");
const fields = document.querySelector("#storage-fields");
const folderPicker = document.querySelector("#folder-picker");
const pickerInputs = document.querySelector("#folder-picker-inputs");
const folderPath = document.querySelector("#folder-path");
const folderList = document.querySelector("#folders");
const emptyFolders = document.querySelector("#empty-folders");
const newFolder = document.querySelector("#new-folder");
const folderName = document.querySelector("#folder-name");
const up = document.querySelector("#up");
const selectFolder = document.querySelector("#select-folder");
const cancelFolderSetup = document.querySelector("#cancel-folder-setup");
const rebind = document.querySelector("#rebind");
const reconnect = document.querySelector("#reconnect");
const load = document.querySelector("#load");
const save = document.querySelector("#save");
const content = document.querySelector("#content");

const recordsKey = "anymount.notes.workspaces";
const redirectKey = "anymount.notes.redirect-workspace";
const recoveryLabels = {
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
let pendingFolder;
let busy = false;

function render() {
  const choosingFolder = Boolean(pendingFolder);
  workspace.disabled = busy || choosingFolder || !records?.length;
  addInputs.disabled = busy || !kindInput.value;
  nameInput.disabled = choosingFolder;
  fields.hidden = choosingFolder;
  addButton.hidden = choosingFolder;
  addButton.textContent = directoryField(kinds.get(kindInput.value))
    ? "Choose parent directory"
    : "Add workspace";
  folderPicker.hidden = !choosingFolder;
  pickerInputs.disabled = busy;
  rebind.hidden = !directoryField(active?.kind);
  rebind.disabled = busy || choosingFolder || !supportsDirectory();
  const reconnectLabel = recoveryLabels[recovery];
  reconnect.hidden = !reconnectLabel;
  reconnect.disabled = busy || choosingFolder;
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
  const kind = kinds.get(kindInput.value);
  const textFields = kind?.fields.filter(({ type }) => type === "text") ?? [];
  fields.replaceChildren(...textFields.map(({ key, label, required }) => {
    const row = document.createElement("label");
    const input = document.createElement("input");
    input.name = key;
    input.required = required;
    row.append(label, input);
    return row;
  }));
  render();
}

function addWorkspaceOption(record) {
  workspace.add(new Option(`${record.name} — ${record.config.type}`, record.id));
}

function createWorkspace(record) {
  const kind = kinds.get(record.config.type);
  if (!kind) throw new Error("This build does not include that storage kind.");
  const { access_mode: accessMode = "read_write" } = record;
  return new NoteWorkspace(
    driver,
    () => new JsStorageConnector(JSON.stringify(record.config), record.id, accessMode),
    record.id,
    kind,
    accessMode,
  );
}

async function addWorkspace(record) {
  records.push(record);
  addWorkspaceOption(record);
  nameInput.value = "";
  await activate(record);
}

async function closeFolderSetup({ discard = true } = {}) {
  const setup = pendingFolder;
  if (!setup) return;
  pendingFolder = undefined;
  folderName.value = "";
  folderList.replaceChildren();
  setup.picker?.free();
  if (discard) await forget_directory_handle(setup.source);
}

async function browse(path) {
  const setup = pendingFolder;
  try {
    setup.picker ??= new JsFolderPicker(JSON.stringify(setup.config), setup.id, "read_write");
    const children = JSON.parse(await setup.picker.list(path.at(-1)?.id));
    setup.path = path;
    folderPath.textContent = [setup.rootName, ...path.map(({ name }) => name)].join(" / ");
    up.disabled = selectFolder.disabled = path.length === 0;
    emptyFolders.hidden = children.length > 0;
    folderList.replaceChildren(...children.map((folder) => {
      const row = document.createElement("li");
      const button = document.createElement("button");
      button.type = "button";
      button.textContent = folder.name;
      button.addEventListener("click", () => run(() => browse([...setup.path, folder])));
      row.append(button);
      return row;
    }));
    status.textContent = path.length
      ? "Choose this folder or browse deeper."
      : "Open or create a folder for the workspace.";
  } catch (error) {
    await closeFolderSetup();
    throw error;
  }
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
  if (!workspaces.has(record.id)) workspaces.set(record.id, createWorkspace(record));
  active = workspaces.get(record.id);
  if (callback) {
    recovery = "sign-in";
    await active.completeSignIn();
    recovery = null;
  }
  await loadNote();
}

kindInput.addEventListener("change", () => run(async () => {
  renderFields();
  if (pendingFolder) {
    await closeFolderSetup();
    status.textContent = "Folder selection canceled.";
  }
}));

cancelFolderSetup.addEventListener("click", async () => {
  await run(async () => {
    await closeFolderSetup();
    status.textContent = "Folder selection canceled.";
  });
  addButton.focus();
});

addForm.addEventListener("submit", (event) => {
  event.preventDefault();
  if (pendingFolder) return;
  const kind = kinds.get(kindInput.value);
  const directory = directoryField(kind);
  if (!directory && !confirmDiscard()) return;
  return run(async () => {
    const name = nameInput.value.trim();
    if (!name) throw new Error("Enter a workspace name.");
    const settings = Object.create(null);
    for (const input of fields.querySelectorAll("input")) {
      const value = input.value.trim();
      if (value) settings[input.name] = value;
      else if (input.required) throw new Error("Fill in all required storage fields.");
    }
    const id = crypto.randomUUID();
    const config = { ...settings, type: kind.kind };
    if (directory) {
      const source = `root:${crypto.randomUUID()}`;
      const parentHandle = await bindWorkspace(save_directory_handle, { source });
      config[directory.key] = source;
      pendingFolder = { id, name, config, source, rootName: parentHandle.name };
      await browse([]);
      return;
    }
    await addWorkspace({ id, name, config, access_mode: "read_write" });
  });
});

up.addEventListener("click", () => run(() => browse(pendingFolder.path.slice(0, -1))));

newFolder.addEventListener("submit", (event) => {
  event.preventDefault();
  return run(async () => {
    const { picker, path } = pendingFolder;
    const folder = JSON.parse(await picker.create(folderName.value, path.at(-1)?.id));
    folderName.value = "";
    await browse([...path, folder]);
  });
});

selectFolder.addEventListener("click", () => {
  if (!confirmDiscard()) return;
  return run(async () => {
    const { id, name, picker, path } = pendingFolder;
    let record;
    let note;
    try {
      const { config, access_mode } = JSON.parse(await picker.select(path.at(-1).id, "read_write"));
      record = { id, name, config, access_mode };
      note = createWorkspace(record);
      status.textContent = "Opening workspace…";
      await note.mount();
    } catch (error) {
      await closeFolderSetup();
      throw error;
    }
    await closeFolderSetup({ discard: false });
    workspaces.set(id, note);
    await addWorkspace(record);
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
    await bindWorkspace(save_directory_handle, {
      source: record.config[directory.key],
      directory: record.config.directory,
    }, globalThis, record.access_mode);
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
