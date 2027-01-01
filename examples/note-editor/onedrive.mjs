import init, { JsFolderPicker, JsStorageConnector } from "./pkg/anymount_browser.js";
import { installOneDriveDiagnostics } from "./diagnostics.mjs";

installOneDriveDiagnostics();

const element = id => document.getElementById(id);
const connectionFields = element("connection-fields");
const setupSettings = element("setup-settings");
const mountClient = element("mount-client");
const setupClient = element("setup-client");
const mode = element("mode");
const retryMount = element("retry-mount");
const receiptPanel = element("grant-receipts");
const receiptStorageWarning = element("receipt-storage-warning");
const pickerPanel = element("picker");
const folderName = element("folder-name");
const listing = element("listing");
const status = element("status");
const identity = "note-editor-onedrive";
const intentKey = "anymount.note-editor.onedrive.intent";
const receiptsKey = "anymount.note-editor.onedrive.receipts";
const redirectUri = new URL(location.pathname, location.origin).href;
let ready = false;
let picker;
let path = [];
let confirmed;
let receipts = [];
let busy = false;

element("redirect-uri").textContent = redirectUri;

function syncControls() {
  const selected = mode.value === "selected";
  connectionFields.disabled = busy || !ready || Boolean(picker);
  element("picker-fields").disabled = busy;
  setupSettings.hidden = !selected;
  setupClient.disabled = !selected;
  element("connect").textContent = selected ? "Sign in to choose a folder" : "Sign in to mount";
  retryMount.hidden = !selected || confirmed?.client_id !== mountClient.value.trim();
  retryMount.disabled = busy || !ready || Boolean(picker);
}

function showReceipt(receipt) {
  const item = document.createElement("li");
  item.textContent = [
    `Drive ID: ${receipt.drive_id}`,
    `Item ID: ${receipt.item_id}`,
    `Permission ID: ${receipt.permission_id}`,
    `Role: ${receipt.role}`,
    `Mount application (client) ID: ${receipt.mount_client_id}`,
  ].join("\n");
  element("receipts").append(item);
  receiptPanel.hidden = false;
}

async function run(action, message) {
  if (busy) return;
  busy = true;
  if (message) status.textContent = message;
  syncControls();
  let navigating = false;
  try {
    navigating = (await action()) === true;
  } catch (error) {
    status.textContent = error?.name === "DeclinedError" || error?.name === "CancelledError"
      ? "Microsoft sign-in was cancelled. You can try again."
      : error?.message ?? String(error);
  } finally {
    if (!navigating) {
      busy = false;
      syncControls();
    }
  }
}

function pickerFor(config) {
  return new JsFolderPicker(JSON.stringify(config), identity);
}

function connectorFor(config) {
  return new JsStorageConnector(JSON.stringify(config), identity);
}

async function redirect(subject, intent) {
  let url;
  try {
    url = await subject.beginRedirect(redirectUri);
  } finally {
    subject.free();
  }
  sessionStorage.setItem(intentKey, JSON.stringify(intent));
  location.replace(url);
  return true;
}

function startMount(config) {
  return redirect(connectorFor(config), { phase: "mount", config });
}

function closePicker() {
  picker.free();
  picker = undefined;
  path = [];
  pickerPanel.hidden = true;
  folderName.value = "";
}

function showFolders(nextPath, children) {
  path = nextPath;
  element("folder-path").textContent = ["OneDrive", ...path.map(folder => folder.name)].join(" / ");
  element("up").disabled = path.length === 0;
  element("grant").disabled = path.length === 0;
  element("empty-folders").hidden = children.length > 0;
  const folders = element("folders");
  folders.replaceChildren();
  for (const folder of children) {
    const item = document.createElement("li");
    const button = document.createElement("button");
    button.type = "button";
    button.textContent = folder.name;
    button.addEventListener("click", () => run(() => browse([...path, folder]), "Listing folders…"));
    item.append(button);
    folders.append(item);
  }
  pickerPanel.hidden = false;
  status.textContent = path.length === 0 ? "Open or create a folder to select it." : "You can browse deeper or grant access to this folder.";
}

async function browse(nextPath) {
  const children = JSON.parse(await picker.list(nextPath.at(-1)?.id));
  showFolders(nextPath, children);
}

async function finishMount(config) {
  const connector = connectorFor(config);
  try {
    await connector.completeRedirect();
    const entries = JSON.parse(await connector.readDir(""));
    const list = element("entries");
    list.replaceChildren();
    for (const entry of entries) {
      const item = document.createElement("li");
      item.textContent = entry.is_dir ? `${entry.name} (folder)` : entry.name;
      list.append(item);
    }
    element("empty-entries").hidden = entries.length > 0;
    listing.hidden = false;
    confirmed = undefined;
    status.textContent = "Connected to OneDrive.";
  } finally {
    connector.free();
  }
}

mode.addEventListener("change", syncControls);
mountClient.addEventListener("input", syncControls);
element("connection").addEventListener("submit", event => {
  event.preventDefault();
  run(async () => {
    listing.hidden = true;
    const config = { type: "onedrive", client_id: mountClient.value.trim(), access: { mode: mode.value } };
    if (mode.value !== "selected") return startMount(config);
    config.setup_client_id = setupClient.value.trim();
    return redirect(pickerFor(config), { phase: "setup", config });
  }, "Starting Microsoft sign-in…");
});
retryMount.addEventListener("click", () => run(() => startMount(confirmed), "Starting mount sign-in…"));
element("up").addEventListener("click", () => run(() => browse(path.slice(0, -1)), "Listing folders…"));
element("new-folder").addEventListener("submit", event => {
  event.preventDefault();
  run(async () => {
    const folder = JSON.parse(await picker.create(folderName.value, path.at(-1)?.id));
    folderName.value = "";
    showFolders([...path, folder], []);
  }, "Creating folder…");
});
element("grant").addEventListener("click", () => run(async () => {
  const folder = path.at(-1);
  const writable = element("writable").checked;
  if (!confirm(`Grant the mount application ${writable ? "read and write" : "read"} access to “${folder.name}”?`)) return;
  status.textContent = "Granting selected folder access…";
  const { config, permission_id } = JSON.parse(await picker.select(folder.id, writable));
  const receipt = {
    drive_id: config.access.drive_id,
    item_id: config.access.item_id,
    permission_id,
    role: writable ? "write" : "read",
    mount_client_id: config.client_id,
  };
  confirmed = config;
  mountClient.value = config.client_id;
  receipts.push(receipt);
  showReceipt(receipt);
  closePicker();
  try {
    sessionStorage.setItem(receiptsKey, JSON.stringify({ receipts, config }));
    receiptStorageWarning.hidden = true;
    status.textContent = "Folder access granted. Copy the receipt, then continue to mount sign-in.";
  } catch {
    receiptStorageWarning.hidden = false;
    status.textContent = "Folder access granted. Copy the receipt before continuing to mount sign-in.";
  }
  element("receipt-heading").focus();
}));
element("cancel").addEventListener("click", () => run(() => {
  closePicker();
  status.textContent = "Folder selection cancelled.";
}));

await run(async () => {
  const callback = Boolean(location.search || location.hash);
  try {
    const saved = sessionStorage.getItem(receiptsKey);
    if (saved) {
      const state = JSON.parse(saved);
      receipts = state.receipts;
      confirmed = state.config;
    }
  } catch {
    receiptPanel.hidden = false;
    receiptStorageWarning.hidden = false;
  }
  for (const receipt of receipts) showReceipt(receipt);
  if (confirmed) {
    mode.value = "selected";
    mountClient.value = confirmed.client_id;
  }
  try {
    await init();
    ready = true;
    const saved = sessionStorage.getItem(intentKey);
    if (!saved) {
      if (callback) throw new Error("No OneDrive sign-in was started in this tab.");
      status.textContent = confirmed
        ? "Continue to mount sign-in, or choose another folder."
        : "Choose an access mode and sign in.";
      return;
    }
    sessionStorage.removeItem(intentKey);
    const intent = JSON.parse(saved);
    if (intent.phase === "setup") {
      mode.value = "selected";
      setupClient.value = intent.config.setup_client_id;
      mountClient.value = intent.config.client_id;
    } else if (intent.phase === "mount") {
      mode.value = intent.config.access.mode;
      mountClient.value = intent.config.client_id;
      if (mode.value === "selected") confirmed = intent.config;
    } else {
      throw new Error("Unknown sign-in step. Start again.");
    }
    if (!callback) throw new Error("Sign-in was not completed. You can try again.");
    if (intent.phase === "mount") {
      status.textContent = "Completing mount sign-in and listing OneDrive…";
      await finishMount(intent.config);
    } else {
      status.textContent = "Completing setup sign-in and listing folders…";
      picker = pickerFor(intent.config);
      try {
        await picker.completeRedirect();
        await browse([]);
      } catch (error) {
        closePicker();
        throw error;
      }
    }
  } finally {
    if (callback && location.href !== redirectUri) history.replaceState(history.state, "", redirectUri);
  }
});
