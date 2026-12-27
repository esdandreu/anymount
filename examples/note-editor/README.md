# Browser workspace POC

This static example uses the Rust `Driver` and `Mount` traits through the
`anymount` WebAssembly adapter. Its browser-facing storage port uses the
File System Access API for the selected directory. IndexedDB remembers the
parent directory handle; the portable local source is saved separately in local
storage. Application data stays in `anymount-note.txt` in the selected child
directory.

## Run

Build the WebAssembly package and start the static file server:

```sh
mise run examples:note-editor:build
mise run examples:note-editor:serve
```

Open `http://localhost:4173`. Choose a parent directory, then choose its direct
child as the workspace. Write a note and save it. Reload the page and load the
note from the same directory. The browser can ask you to reconnect if permission
did not persist. To rebind the workspace, choose **Rebind existing workspace**
and select a new parent containing a child with the same name.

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

IndexedDB remembers the parent directory handle for this site on this device.
The saved local source identifies its direct child and remains unchanged when
the parent is rebound. Neither browser storage mechanism shares the handle or
data between devices. A user may select a folder that is already synchronized by
another provider, but synchronization is outside this POC. There are no app
accounts, authentication service, or application backend.

The browser driver does not provide FUSE, Windows Cloud Filter, arbitrary
filesystem access, cloud-provider access, or encryption. Browser and native
providers implement the same asynchronous `Storage` interface. Reads are bounded
ranges; the note editor collects them into a whole file, and writes replace the
whole file. Parent directories must already exist. Native filesystem mounts
expose reads only.

The shared `Driver`, `Mount`, and `Storage` traits allow non-`Send`
implementations and futures, including single-threaded browser handles. Native
filesystem callbacks use a worker that owns the storage provider. The browser
`Mount` represents a logical user workspace; native mounts expose operating-system
mount points.
