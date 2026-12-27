# Browser workspace POC

This example saves `anymount-note.txt` in the workspace directory you select.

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

Use a current Chromium browser on HTTPS or `localhost`. You can revoke
directory access in the browser settings. Workspace selections are remembered on
this device only; select the workspace again on another device.
