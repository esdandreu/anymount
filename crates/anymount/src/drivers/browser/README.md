# Browser workspace driver

The browser driver opens a configured storage connector and mounts its storage
as a logical workspace. It does not choose a provider or create an OS mount.

## States

- **Unmounted:** The workspace is not registered with the driver.
- **Mounted:** The driver holds opened storage for the workspace.
  - **Connected:** Access is granted and workspace file operations are enabled.
  - **Disconnected:** Storage remains mounted but file operations are disabled.

The driver manages workspace connections and browser permissions. Permission
denials disconnect the workspace.

File writes use streaming sessions. Call `finish` to commit or await `abort`
to discard staged changes. Dropping a session does not guarantee cleanup.

Create a `JsStorageConnector` with tagged storage JSON, such as
`{"type":"onedrive","client_id":"..."}`, and a stable configuration identity.
Pass it to `await driver.mount_workspace(name, path, connector)`. The driver
opens the connector before registering the workspace.

For a provider that supports redirect sign-in, navigate to the URL returned by
`await connector.beginRedirect(redirectUri)`. On the callback page, recreate
the connector with the same configuration and identity, then call
`await connector.completeRedirect()` to sign in. Mount the workspace using the
same connector.
Providers without redirect sign-in return `NotSupportedError`.
The continuation is kept in this tab's `sessionStorage` only until completion
or replacement. If callback cleanup fails, start sign-in again. The grant
remains in memory, so reloading after completion can require sign-in again.
Start a fresh connector before signing in again after its credentials change.

For `{"type":"local","path":"binding:<uuid-v4>/<directory-name>"}`, pick
a parent directory from a user gesture and call
`await remember_directory_handle(path, parentHandle)`. Generate the UUID once
with `crypto.randomUUID()`. The child must exist under the selected parent.
This saves the parent handle in IndexedDB under the UUID, separately from the
portable configuration. A native absolute source path instead uses its parent
path as the handle key. Rebinding the same source replaces the handle only after
the child is found. `mount_workspace` uses the saved handle without taking a
directory handle argument.
After a reload or browser restart, recreate the connector with the same local
source and call `await driver.restore_workspace(name, path, connector)`.
No picker opens. If no handle was saved or site data was cleared, it returns
`SetupError`. If it returns `false`, the workspace is mounted but needs
permission; call `await driver.connect_workspace(name, true)` from a user gesture
to reconnect.

For OneDrive, register the exact same-origin redirect URI as a Microsoft
single-page application (SPA) redirect. The token, Graph, and download endpoints
must allow the browser requests under CORS. Partial downloads must expose
`Content-Range`.
