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

`BrowserStorageApi` is a separate Wasm export for direct storage reads. Create
it with tagged storage JSON, such as `{"type":"onedrive","client_id":"..."}`,
and a stable configuration identity.

For a provider that supports redirect sign-in, navigate to the URL returned by
`await api.beginRedirect(redirectUri)`. On the callback page, recreate the API
with the same configuration and identity and call `await api.completeRedirect()`.
Providers without redirect sign-in return `NotSupportedError`.
The continuation is kept in this tab's `sessionStorage` only until completion
or replacement. If callback cleanup fails, start sign-in again. The grant
remains in memory, so reloading after completion can require sign-in again.
Start a fresh API instance before signing in again after its credentials change.

`readDir(path)` returns JSON entries with `name`, `is_dir`, and `size`.
`readFile(path, offset, length)` returns a `Uint8Array`; pass `offset` as a
JavaScript `bigint` and request at most 65,536 bytes. Paths are storage-relative.
For local browser storage, call the first read from a user gesture so the browser
can open the directory picker.

For OneDrive, register the exact same-origin redirect URI as a Microsoft
single-page application (SPA) redirect. The token, Graph, and download endpoints
must allow the browser requests under CORS. Partial downloads must expose
`Content-Range`.
