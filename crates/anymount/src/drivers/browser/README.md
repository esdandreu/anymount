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

Call `new JsStorageConnector(configJson, identity, accessMode)` with tagged
storage JSON, a stable configuration identity, and `"read"` or `"read_write"`.
In saved mount files, set `access_mode` alongside `path` and `storage`.
Omitting it in a mount file defaults to `read_write`. Pass the connector to
`await driver.mount_workspace(name, path, connector)`.
The driver opens it before registering the workspace. A read-only workspace
rejects writes and requests only read access when checking permissions or
starting sign-in. It can still use existing credentials with broader access.

`new JsFolderPicker(configJson, identity, accessMode)` takes the same modes.
`await picker.select(folderId, accessMode)` returns JSON with `config` and the
selected `access_mode`. A picker opened in `"read"` cannot select `"read_write"`.

For a provider that supports redirect sign-in, navigate to the URL returned by
`await connector.beginRedirect(redirectUri)`. On the callback page, recreate
the connector with the same configuration, identity, and access mode.
Call `await connector.completeRedirect()` to sign in, then mount the workspace
using the same connector.
Providers without redirect sign-in return `NotSupportedError`.
The continuation is kept in this tab's `sessionStorage` only until completion
or replacement. If callback cleanup fails, start sign-in again. The grant
remains in memory, so reloading after completion can require sign-in again.
Start a fresh connector before signing in again after its credentials change.

To bind a browser directory, pick a parent directory from a user gesture and
call `await save_directory_handle({ parentHandle, childName })`. Use the
returned source in the advertised `directory` field. To rebind, call
`await save_directory_handle({ parentHandle, source })` with the existing source.

After a reload, recreate the connector with the same config and call
`await driver.restore_workspace(name, path, connector)`. If no directory was
saved, it returns `SetupError`. If it returns `false`, call
`await driver.connect_workspace(name, true)` from a user gesture to reconnect.

Storage endpoints must allow browser requests from the application's origin
under CORS and expose any response headers the connector needs.
