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
workspace name, and click **Choose parent directory**. Then click **Choose
workspace directory** and select a direct child of that parent to add the
workspace. **Cancel folder setup** clears the parent selection.

For `onedrive`, add the workspace and select **Sign in**. Enter your Microsoft
application (client) ID if the workspace form requires it. To set a default
with a prebuilt Wasm package, set `content` in
`<meta name="anymount-onedrive-client-id" content="">` in `index.html`. If you
build Wasm from Rust, you can instead set `ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID`
at build time. An ID entered for a workspace overrides either default.
Register `http://localhost:4173/` as a single-page application redirect URI
in the app registration you use.

Use **Active workspace** to switch between notes. Click **Reconnect workspace**
if the browser needs permission again. To replace the parent of the active local
workspace, including when its saved handle is missing, click **Rebind existing
workspace** and select a parent that contains a child with the original name.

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
