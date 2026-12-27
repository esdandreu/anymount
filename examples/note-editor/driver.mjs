export function supportsBrowserWorkspace() {
  return (
    globalThis.isSecureContext &&
    "showDirectoryPicker" in globalThis &&
    "indexedDB" in globalThis &&
    typeof globalThis.crypto?.randomUUID === "function"
  );
}

const options = { mode: "readwrite" };

export function selectParentDirectory() {
  return globalThis.showDirectoryPicker(options);
}

export async function bindWorkspace(parent, rememberDirectory, source) {
  let nextSource = source;
  if (nextSource === undefined) {
    const child = await globalThis.showDirectoryPicker(options);
    const relative = await parent.resolve(child);
    if (!relative || relative.length !== 1 || relative[0] !== child.name) {
      throw new Error("Choose a direct child of the selected parent directory.");
    }
    nextSource = `binding:${globalThis.crypto.randomUUID()}/${child.name}`;
  }
  if ((await parent.queryPermission(options)) !== "granted") {
    throw new Error("Workspace permission is needed.");
  }
  await rememberDirectory(nextSource, parent);
  return nextSource;
}
