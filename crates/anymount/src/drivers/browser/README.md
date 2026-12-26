# Browser workspace driver

The browser driver exposes a user-selected directory as a logical workspace.
It uses the File System Access API rather than creating an OS mount.

## States

- **Unmounted:** The workspace is not registered with the driver.
- **Mounted:** The driver holds a directory handle for the workspace.
  - **Connected:** Permission is granted and workspace file operations are enabled.
  - **Disconnected:** The handle remains registered but file operations are disabled.

The driver manages workspace connections and browser permissions. Permission
denials disconnect the workspace.

File writes use streaming sessions. Call `finish` to commit or await `abort`
to discard staged changes. Dropping a session does not guarantee cleanup.

Create a `JsStorageConnector` with tagged storage JSON, such as
`{"type":"onedrive","client_id":"..."}`, and a stable configuration identity.
Call `await connector.open()` to get a `JsStorage` read handle.

For a provider that supports redirect sign-in, navigate to the URL returned by
`await connector.beginRedirect(redirectUri)`. On the callback page, recreate
the connector with the same configuration and identity, then call
`await connector.completeRedirect()` to sign in and get a `JsStorage`.
Providers without redirect sign-in return `NotSupportedError`.
The continuation is kept in this tab's `sessionStorage` only until completion
or replacement. If callback cleanup fails, start sign-in again. The grant
remains in memory, so reloading after completion can require sign-in again.
Start a fresh connector before signing in again after its credentials change.

Use the returned handle for all reads; it does not need the JavaScript
connector to stay alive. `readDir(path)` returns JSON entries with `name`,
`is_dir`, and `size`. `readFile(path, offset, length)` returns a `Uint8Array`;
pass `offset` as a JavaScript `bigint` and request at most 65,536 bytes.
Paths are storage-relative. For local browser storage, pick a directory from a
user gesture or restore a saved handle, then call
`JsStorageConnector.fromBrowserDirectory(handle, identity)` and `open()`.
Opening a JSON-only `{"type":"browser"}` connector returns `SetupError` for
the missing handle without showing a picker. The browser workspace API still
opens the picker when mounting a new directory.

For OneDrive, register the exact same-origin redirect URI as a Microsoft
single-page application (SPA) redirect. The token, Graph, and download endpoints
must allow the browser requests under CORS. Partial downloads must expose
`Content-Range`.
