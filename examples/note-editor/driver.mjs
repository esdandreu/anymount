export function supportsBrowserWorkspace() {
  return (
    globalThis.isSecureContext &&
    "showDirectoryPicker" in globalThis &&
    "indexedDB" in globalThis
  );
}

const options = { mode: "readwrite" };

export function selectParentDirectory() {
  return globalThis.showDirectoryPicker(options);
}

export async function bindWorkspace(parentHandle, saveDirectoryHandle, source) {
  let selection;
  if (source === undefined) {
    const child = await globalThis.showDirectoryPicker(options);
    const relative = await parentHandle.resolve(child);
    if (!relative || relative.length !== 1 || relative[0] !== child.name) {
      throw new Error("Choose a direct child of the selected parent directory.");
    }
    selection = { parentHandle, childName: child.name };
  } else {
    selection = { parentHandle, source };
  }
  if ((await parentHandle.queryPermission(options)) !== "granted") {
    throw new Error("Workspace permission is needed.");
  }
  return saveDirectoryHandle(selection);
}
