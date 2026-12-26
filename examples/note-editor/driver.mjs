export function supportsBrowserWorkspace() {
  return (
    globalThis.isSecureContext &&
    "showDirectoryPicker" in globalThis &&
    "indexedDB" in globalThis
  );
}

export async function mountSelectedWorkspace(driver, connector, workspace, rememberDirectory) {
  const options = { mode: "readwrite" };
  const handle = await globalThis.showDirectoryPicker(options);
  if ((await handle.queryPermission(options)) !== "granted") {
    throw new Error("Workspace permission is needed.");
  }
  await rememberDirectory(workspace, handle);
  await driver.mount_workspace(workspace, workspace, connector);
}
