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
in configuration JSON and its public `fields`. Each field has a label and a
config key. A `text` field takes a string and declares whether it is `required`;
a `directory` field takes the source returned by the browser's directory
binding step.
To include a new provider, create a registration constant with
`StorageKind::new::<YourConfig>(kind, fields)` and submit it with
`inventory::submit!` in the Wasm build. Have `StorageConfig::kind()` return the
kind from that same constant. Pass `None` for fields to omit the provider from
discovery without disabling decoding, or `Some(&[])` if setup needs no inputs.

Create a host with `new JsStorageHost(onedriveClientId)`, omitting the ID if
there is no deployment default. A static site using prebuilt Wasm can supply
the public ID from a meta tag. Call `host.createConnector(configJson, identity)`
with tagged storage JSON and a stable configuration identity.
For OneDrive, `client_id` in the config overrides all defaults. Otherwise, the
connector uses the host's ID, then a linked Rust application's
`DefaultOneDriveClientId` registration, then `ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID`
if set when building the Rust library. An explicitly blank ID, a missing ID, or
multiple linked registrations when relying on them raises `SetupError`.
Use `host.hasDefaultOneDriveClientId()` to decide whether to require an ID in a
form for a new OneDrive workspace.
Pass the connector to `await driver.mount_workspace(name, path, connector)`.
The driver opens it before registering the workspace.

For a provider that supports redirect sign-in, navigate to the URL returned by
`await connector.beginRedirect(redirectUri)`. On the callback page, recreate
the host and connector with the same settings, configuration, and identity.
Call `await connector.completeRedirect()` to sign in, then mount the workspace
using the same connector.
Providers without redirect sign-in return `NotSupportedError`.
The continuation is kept in this tab's `sessionStorage` only until completion
or replacement. If callback cleanup fails, start sign-in again. The grant
remains in memory, so reloading after completion can require sign-in again.
Start a fresh connector before signing in again after its credentials change.

For new local storage, pick a parent directory from a user gesture and call
`await save_directory_handle({ parentHandle, childName })`. Use the returned
source as `path` in the `local` storage config. To rebind, call
`await save_directory_handle({ parentHandle, source })` with the existing source.

After a reload, recreate the connector with the same config and call
`await driver.restore_workspace(name, path, connector)`. If no directory was
saved, it returns `SetupError`. If it returns `false`, call
`await driver.connect_workspace(name, true)` from a user gesture to reconnect.

For OneDrive, register the exact same-origin redirect URI as a Microsoft
single-page application (SPA) redirect. The token, Graph, and download endpoints
must allow the browser requests under CORS. Partial downloads must expose
`Content-Range`.
