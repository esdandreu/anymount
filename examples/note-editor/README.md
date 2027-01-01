# Browser workspace POC

This static example discovers storage kinds from the AnyMount WebAssembly
package. Each workspace reads and writes its own `anymount-note.txt` through
the same browser workspace API.

## Run

Build the WebAssembly package and start the static file server:

```sh
mise run examples:note-editor:build
mise run examples:note-editor:serve
```

Open `http://localhost:4173`. For a local workspace, select `local`, enter a
workspace name, and click **Choose parent directory**. After granting browser
access, browse or create a subfolder in the app and select it as the workspace.
**Cancel folder setup** discards the pending selection.

For `onedrive`, add the workspace and select **Sign in**. Enter your Microsoft
application (client) ID if the workspace form requires it. To embed a default,
set `ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID` when building Wasm. An ID entered
for a workspace overrides the default.
Register `http://localhost:4173/` as a single-page application redirect URI
in the app registration you use.

Use **Active workspace** to switch between notes. Click **Reconnect workspace**
if the browser needs permission again. To replace the parent of the active local
workspace, including when its saved handle is missing, click **Rebind existing
workspace** and select a parent that contains the original workspace folder
at the same relative path.

Run the adapter tests with:

```sh
mise run examples:note-editor:test
```

## Compatibility and limits

The directory picker requires a secure context and a user gesture. The example
feature-detects it and is intended for current Chromium browsers; support varies
across browsers. `localhost` is treated as a secure context for local testing.
The browser remains responsible for permission prompts and users can revoke
access. Directory permission is browser access control, not multi-user
authorization.

The browser remembers workspace names and public settings on this device.
IndexedDB remembers the selected parent directories. OneDrive credentials are
kept in memory; reload can require sign-in again. OneDrive writes are limited to
1 MiB. Notes are not copied between workspaces.

The shared `Driver`, `Mount`, and `Storage` traits allow non-`Send`
implementations and futures, including single-threaded browser handles. Native
filesystem callbacks use a worker that owns the storage provider. The browser
`Mount` represents a logical user workspace; native mounts expose
operating-system mount points.
