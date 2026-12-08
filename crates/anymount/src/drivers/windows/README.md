# CloudFilter API

- **Sync root:** A registered directory that Windows treats as a cloud-backed
  location. Anymount identifies it by `Anymount|<name>` for the current user
  and associates it with a local path.
- **Connection:** A live Cloud Filter session attached to the sync root. It
  supplies callbacks for placeholder enumeration, hydration, and other file
  events.

Anymount pins [esdandreu/cloud-filter-rs](https://github.com/esdandreu/cloud-filter-rs)
for retryable disconnect and safe callback teardown. The crate keeps callback
state alive until Windows confirms disconnect and waits for pending directory
I/O before releasing its buffers. A failed I/O cancellation can be retried
without reconnecting the sync root. If the provider has already dropped,
callbacks that need a response report that the provider is not running.

## States

- **Unmounted:** No sync root with this identity is registered.
- **Mounted:** The sync root exists, but has no active Cloud Filter connection.
  - **Connected:** The sync root is registered and a Cloud Filter connection
    supplies callbacks for filesystem events.
  - **Disconnected:** The sync root is registered but there is no Cloud Filter
    connection.
