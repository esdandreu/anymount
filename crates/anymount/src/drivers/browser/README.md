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

`JsStorageConnector.storageKinds()` lists discoverable providers in this build
without opening them. Each entry includes the provider `kind` stored as `type`
in configuration JSON and its required public `fields`. A `text` field has a
label and a config key. A `directory` field tells the host to offer a folder
picker and save the handle separately from the configuration JSON.
To include a new provider, implement `StorageConfig` and submit
`StorageRegistration::new::<YourConfig>()` with `inventory::submit!` in the Wasm
build. Return `None` from `fields()` to omit it from the catalog without
disabling config decoding. Return `Some(&[])` if setup requires no inputs.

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

For `{"type":"browser"}`, pick a directory from a
user gesture and call `await remember_directory_handle(identity, handle)`.
This saves the handle in IndexedDB under the configuration identity. Use the
same identity when creating the connector. `mount_workspace` uses the saved
handle without taking a directory handle argument.
After a reload or browser restart, recreate the connector with the same
identity and call `await driver.restore_workspace(name, path, connector)`.
No picker opens. If no handle was saved or site data was cleared, it returns
`SetupError`. If it returns `false`, the workspace is mounted but needs
permission; call `await driver.connect_workspace(name, true)` from a user gesture
to reconnect.

For OneDrive, register the exact same-origin redirect URI as a Microsoft
single-page application (SPA) redirect. The token, Graph, and download endpoints
must allow the browser requests under CORS. Partial downloads must expose
`Content-Range`.
