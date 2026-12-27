import init, {
  BrowserDriverApi,
  JsStorageConnector,
  remember_directory_handle,
} from "./pkg/anymount_browser.js";
import {
  bindWorkspace,
  selectParentDirectory,
  supportsBrowserWorkspace,
} from "./driver.mjs";

const status = document.querySelector("#status");
const workspaceButton = document.querySelector("#workspace");
const rebindButton = document.querySelector("#rebind");
const childButton = document.querySelector("#child");
const reconnectButton = document.querySelector("#reconnect");
const loadButton = document.querySelector("#load");
const saveButton = document.querySelector("#save");
const content = document.querySelector("#content");
await init();
const driver = new BrowserDriverApi();
const workspace = "workspace";
const sourceKey = "anymount.note-editor.source";
let source;
let parent;
let mount;

function createConnector(path) {
  return new JsStorageConnector(JSON.stringify({ type: "local", path }), workspace);
}

function browserMount() {
  return {
    name: workspace,
    isConnected: () => driver.is_connected(workspace),
    readText: () => driver.read_text(workspace, "anymount-note.txt"),
    writeText: (value) =>
      driver.write_text(workspace, "anymount-note.txt", value),
    connect: () => driver.connect_workspace(workspace, true),
  };
}

function setWorkspace(nextMount) {
  mount = nextMount;
  const connected = mount?.isConnected() ?? false;
  status.textContent = connected
    ? `Connected to ${mount.name}.`
    : "Workspace permission is needed.";
  reconnectButton.hidden = !mount || connected;
  loadButton.disabled = !connected;
  saveButton.disabled = !connected;
}

function showError(error) {
  if (error?.name === "NotAllowedError" && mount) {
    setWorkspace(mount);
    return;
  }
  status.textContent = error?.message ?? String(error);
}

workspaceButton.addEventListener("click", async () => {
  try {
    const selected = await selectParentDirectory();
    parent = selected;
    childButton.hidden = false;
    status.textContent = "Choose the workspace directory inside this parent.";
  } catch (error) {
    showError(error);
  }
});

childButton.addEventListener("click", async () => {
  try {
    const nextSource = await bindWorkspace(parent, remember_directory_handle);
    localStorage.setItem(sourceKey, nextSource);
    source = nextSource;
    rebindButton.hidden = false;
    await openWorkspace(nextSource);
    childButton.hidden = true;
  } catch (error) {
    showError(error);
  }
});

rebindButton.addEventListener("click", async () => {
  try {
    const selected = await selectParentDirectory();
    await bindWorkspace(selected, remember_directory_handle, source);
    await openWorkspace(source);
    childButton.hidden = true;
  } catch (error) {
    showError(error);
  }
});

async function openWorkspace(path) {
  const connected = await driver.restore_workspace(workspace, workspace, createConnector(path));
  content.value = "";
  setWorkspace(browserMount());
  if (connected) await loadNote();
}

reconnectButton.addEventListener("click", async () => {
  try {
    if (await mount.connect()) {
      setWorkspace(mount);
      await loadNote();
    }
  } catch (error) {
    showError(error);
  }
});

loadButton.addEventListener("click", loadNote);

saveButton.addEventListener("click", async () => {
  try {
    await mount.writeText(content.value);
    status.textContent = "Saved to the selected workspace.";
  } catch (error) {
    showError(error);
  }
});

async function loadNote() {
  const workspaceMount = mount;
  try {
    const value = await workspaceMount.readText();
    if (mount !== workspaceMount) return;
    content.value = value;
    status.textContent = "Loaded anymount-note.txt from the workspace.";
  } catch (error) {
    if (mount !== workspaceMount) return;
    if (error?.name === "NotFoundError") {
      content.value = "";
      status.textContent = "No saved note yet. Write something and save.";
      return;
    }
    showError(error);
  }
}

async function restoreWorkspace() {
  if (!supportsBrowserWorkspace()) {
    status.textContent =
      "This browser does not support the required File System Access APIs.";
    workspaceButton.disabled = true;
    rebindButton.disabled = true;
    return;
  }
  try {
    source = localStorage.getItem(sourceKey);
    if (!source) {
      status.textContent = "Choose a parent directory to get started.";
      return;
    }
    rebindButton.hidden = false;
    await openWorkspace(source);
  } catch (error) {
    if (error?.name === "SetupError") {
      status.textContent = "Rebind the workspace to a local parent directory.";
      return;
    }
    showError(error);
  }
}

restoreWorkspace();
