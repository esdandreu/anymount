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

Open `http://localhost:4173` and add a workspace. For `browser`, choose a
local directory. For `onedrive`, enter your Microsoft application (client) ID,
then select **Sign in**. Register `http://localhost:4173/` as a single-page
application redirect URI in that app registration. Use **Active workspace** to
switch between notes.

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
IndexedDB remembers Local folder handles. OneDrive credentials are kept in
memory; reload can require sign-in again. OneDrive writes are limited to
1 MiB. Notes are not copied between workspaces.

The shared `Driver`, `Mount`, and `Storage` traits allow non-`Send`
implementations and futures, including single-threaded browser handles. Native
filesystem callbacks use a worker that owns the storage provider. The browser
`Mount` represents a logical user workspace; native mounts expose operating-system
mount points.
