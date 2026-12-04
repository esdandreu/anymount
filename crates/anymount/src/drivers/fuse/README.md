# macOS FUSE driver

The FUSE driver exposes storage through a native FUSE mount at a local path.
Mounting starts a FUSE session that serves filesystem requests.

## States

- **Unmounted:** No FUSE session is mounted at the configured path.
- **Mounted:** A FUSE session is mounted at the path and serves filesystem
  requests.
  - **Connected:** The FUSE session is active.
  - **Disconnected:** The FUSE session has stopped but the mount point still
    exists.

Await explicit disconnect to confirm teardown has completed. Dropping a mount
normally starts teardown without waiting. If the upstream session is consumed
by a failed teardown, completion remains unconfirmed.
