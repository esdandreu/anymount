# Browser workspace driver

The browser driver mounts opened storage as a logical workspace. It does not
choose a storage provider or create an OS mount.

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
Call `await connector.open()` to get a `JsStorage`. Pass it to
`await driver.mount_workspace(name, path, storage)` to mount it. Mounting
takes ownership of the `JsStorage`.

For a provider that supports redirect sign-in, navigate to the URL returned by
`await connector.beginRedirect(redirectUri)`. On the callback page, recreate
the connector with the same configuration and identity, then call
`await connector.completeRedirect()` to sign in and get a `JsStorage`.
Providers without redirect sign-in return `NotSupportedError`.
The continuation is kept in this tab's `sessionStorage` only until completion
or replacement. If callback cleanup fails, start sign-in again. The grant
remains in memory, so reloading after completion can require sign-in again.
Start a fresh connector before signing in again after its credentials change.

To read directly without mounting, use the `JsStorage` on its own. It does not
need the connector to stay alive. `readDir(path)` returns JSON entries with `name`,
`is_dir`, and `size`. `readFile(path, offset, length)` returns a `Uint8Array`;
pass `offset` as a JavaScript `bigint` and request at most 65,536 bytes.
Paths are storage-relative. For `{"type":"browser"}`, pick a directory from a
user gesture and pass its handle to `await connector.open(handle)` the first
time. The connector saves the handle in IndexedDB under the configuration
identity. Recreate the connector with the same identity and call `open()`
after a reload or browser restart. The browser may require permission again
for the saved directory, but the connector never opens the picker. If no
handle was saved or the site's data was cleared, `open()` returns `SetupError`.
Pass reopened storage to `await driver.restore_workspace(name, path, storage)`.
If it returns `false`, the workspace is mounted but needs permission; call
`await driver.connect_workspace(name, true)` from a user gesture to reconnect.

For OneDrive, register the exact same-origin redirect URI as a Microsoft
single-page application (SPA) redirect. The token, Graph, and download endpoints
must allow the browser requests under CORS. Partial downloads must expose
`Content-Range`.
