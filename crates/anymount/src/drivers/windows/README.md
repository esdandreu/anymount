# CloudFilter API

- **Sync root:** A registered directory that Windows treats as a cloud-backed
  location. Anymount identifies it by `Anymount|<name>` for the current user
  and associates it with a local path.
- **Connection:** A live Cloud Filter session attached to the sync root. It
  supplies callbacks for placeholder enumeration, hydration, and other file
  events.

The MIT-licensed `vendor/cloud-filter` is a source-only copy of
[esdandreu/cloud-filter-rs](https://github.com/esdandreu/cloud-filter-rs) at
revision `982d908fce4a659d734c2564d5b56d98940352f7`. Its local changes add
retryable explicit disconnect, port the owned callback context and borrowed
`Weak` access from [ho-229/cloud-filter-rs](https://github.com/ho-229/cloud-filter-rs),
retain the context if final disconnect fails, and drain canceled directory I/O
before releasing its buffers.

## States

- **Unmounted:** No sync root with this identity is registered.
- **Mounted:** The sync root exists, but has no active Cloud Filter connection.
  - **Connected:** The sync root is registered and a Cloud Filter connection
    supplies callbacks for filesystem events.
  - **Disconnected:** The sync root is registered but there is no Cloud Filter
    connection.
