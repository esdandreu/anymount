const NOTE_FILE = "anymount-note.txt";

export function directoryField(kind) {
  return kind?.fields.find(({ type }) => type === "directory");
}

export function supportsDirectory(host = globalThis) {
  return !!host.isSecureContext && typeof host.showDirectoryPicker === "function" && !!host.indexedDB;
}

export async function selectParentDirectory(host = globalThis, options = { mode: "readwrite" }) {
  if (!supportsDirectory(host)) {
    throw new Error("This browser does not support local folders.");
  }
  return host.showDirectoryPicker(options);
}

export async function bindWorkspace(saveDirectoryHandle, selection, host = globalThis, accessMode = "read_write") {
  if (accessMode !== "read" && accessMode !== "read_write") throw new TypeError("Invalid access mode.");
  const options = { mode: accessMode === "read" ? "read" : "readwrite" };
  const parentHandle = await selectParentDirectory(host, options);
  if ((await parentHandle.queryPermission(options)) !== "granted") {
    throw new Error("Workspace permission is needed.");
  }
  await saveDirectoryHandle({ parentHandle, ...selection });
  return parentHandle;
}

export class NoteWorkspace {
  #connector;
  #mounted = false;
  #canSave = false;

  constructor(driver, connectorFor, id, kind, accessMode = "read_write") {
    this.driver = driver;
    this.connectorFor = connectorFor;
    this.id = id;
    this.kind = kind;
    this.accessMode = accessMode;
  }

  get canSave() {
    return this.accessMode === "read_write" && this.#canSave;
  }

  recoveryFor(error) {
    if (error?.name === "SignInRequiredError") return "sign-in";
    if (error?.name === "SetupError" && !this.#mounted && directoryField(this.kind)) return "directory";
    if (error?.name === "DisconnectedError" || (error?.name === "NotAllowedError" &&
      this.#mounted && !this.driver.is_connected(this.id))) return "permission";
    return null;
  }

  async mount() {
    this.#connector ??= this.connectorFor();
    await this.driver.mount_workspace(this.id, this.id, this.#connector);
    this.#mounted = true;
  }

  async load() {
    this.#canSave = false;
    this.#connector ??= this.connectorFor();
    if (!this.#mounted) {
      const connected = await this.driver.restore_workspace(this.id, this.id, this.#connector);
      this.#mounted = true;
      if (!connected) throw new DOMException("Workspace permission is needed.", "NotAllowedError");
    }
    try {
      const text = await this.driver.read_text(this.id, NOTE_FILE);
      this.#canSave = true;
      return { text, missing: false };
    } catch (error) {
      if (error?.name !== "NotFoundError") throw error;
      this.#canSave = true;
      return { text: "", missing: true };
    }
  }

  async save(text) {
    if (this.accessMode !== "read_write") throw new DOMException("This workspace is read-only.", "NotAllowedError");
    if (!this.#canSave) throw new Error("Load the note before saving.");
    try {
      await this.driver.write_text(this.id, NOTE_FILE, text);
    } catch (error) {
      if (this.recoveryFor(error)) this.#canSave = false;
      throw error;
    }
  }

  async requestPermission() {
    if (!(await this.driver.connect_workspace(this.id, true))) {
      throw new DOMException("Workspace permission is needed.", "NotAllowedError");
    }
  }

  beginSignIn(redirectUri) {
    return this.connectorFor().beginRedirect(redirectUri);
  }

  async completeSignIn() {
    this.#connector = this.connectorFor();
    await this.#connector.completeRedirect();
  }
}
