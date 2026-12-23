# Configured mount ownership

Proposal for [#52](https://github.com/esdandreu/anymount/pull/52). No
implementation is included.

## Plan A: One shared application manager (recommended)

Replace `ConnectedMount` with a manager in the `anymount` library. Each host
uses the same manager implementation; the TUI and CLI do not implement an
`OwnedMount`, a registry of live mounts, or a credential save loop. Keep
`Mount` as the driver's registration and connection contract. The
[README diagrams](../../README.md#mounts) still describe mount creation and
platform state; pending credential saves are application state.

### Ownership and public operations

- **Manager:** `connect(name)` resolves a saved record and returns an opaque
  owned ID. `status` reports connection, registration, pending cleanup/save,
  and an actionable authorization error when present. `disconnect(id)`,
  `unregister(id)`, `retry_renewal(id)`, and `abandon_save(id)` act on that
  owned entry, never by looking the name up again. `shutdown()` attempts every
  entry, including ones only awaiting a save, and reports failures per ID. It
  does not start new unregister operations. An ID superseded by reconnect
  cannot affect the replacement. Block reconnect while cleanup or saves remain
  unresolved.
- **Driver and connector:** The driver owns the platform registration and
  request drain. The connector owns the live grant and renewal. Observe the
  exact connector serving requests, on its own executor. An explicit no-auth
  acknowledgment means no credentials to save; dropping the observer is not
  evidence of no authorization. If a driver cannot provide the managed
  contract, fail the managed open explicitly rather than mount unwatched.
- **Repository:** Bind the loaded record to an opaque identity and expected
  credential revision before the connector can renew. Serialize conditional
  save against competing managed writers, including sign-in. Admit only one
  live credential owner for the record, including aliases. Neither the name,
  file path, nor provider type is sufficient identity. Keep this binding
  internal; callers do not have to load or hold a repository lease themselves.
- **Frontend:** Presents metadata and errors, chooses whether to retry or
  abandon, and handles UI/process exit. It owns the manager, not its entries.

### Shutdown and recovery

1. Stop request admission, then drain or explicitly cancel admitted work so
   it cannot touch the connector again. Once drained, settle renewals and
   hand off the final snapshot or an explicit no-change acknowledgment. Losing
   an attached observer without this acknowledgment is an unconfirmed
   finalization, not a clean stop. If a connector is lost before handoff, the
   manager cannot recreate an unpublished snapshot; report that limit.
2. Track driver cleanup and persistence separately. Disconnect stops serving
   without explicitly removing registration; unregister also removes the
   driver artifact, not the saved configuration. If unregister fails after a
   confirmed drain, still save the final snapshot and report removal failure
   separately. Retrying runs only pending steps. Keep enough registration
   state to unregister later without reconnecting, where the driver supports
   it. Never replay a completed platform effect just to retry a save.
3. While live, save the latest dirty snapshot with bounded backoff. Advance the
   saved generation only on durable confirmation. After handoff the manager
   can retry a pending save without retaining the worker or calling the
   provider again. `retry_renewal` instead rearms an eligible temporary
   provider failure on the serving connector; it does not retry persistence.
4. Check record membership, identity and expected revision inside the same
   serialized repository write that patches the credential fields. Preserve
   unrelated edits. Deletion, alias retargeting, replacement, or a newer grant
   is a conflict, not a retry by name. An uncertain commit can confirm or
   retry only its own write against the same record; it cannot overwrite an
   intervening grant. `ConfigDir`'s atomic rename alone is not that check.
   Native managed writers must share a guard that survives file replacement;
   direct editors that ignore it are outside the guarantee and must edit
   offline. Surface conflicts without credentials and require explicit
   recovery or abandonment rather than retrying them in a loop.
5. `abandon_save(id)` is an explicit choice after confirmed drain and after any
   in-flight write has returned. It stops retrying and discards only that
   entry's pending snapshot, without writing to the replacement or undoing an
   already applied write. Any outstanding driver cleanup stays owned.
   Reconnect is allowed once both cleanup and the save decision are complete.
6. A canceled caller wait does not discard started work. Failed startup must
   clean up what it opened or leave outstanding work visible via status.
   Failed disconnect or quit leaves entries available for retry; forced
   process or tab termination can still lose a snapshot held only in memory.

### Migration and verification plan

1. In #52, move ownership out of `connected_mount.rs` and the TUI service into
   the library manager. Reuse the native storage worker's drain signal and
   separate it from save completion. Keep the known unmanaged
   `anymount::mount(&Config)` path; it does not promise persistence. Make
   configured mounts go through managed open rather than silently using
   that low-level path. Keep failed disconnect/quit interactive in the TUI.
2. Reuse Windows and FUSE drivers. Windows disconnect preserves the sync
   root; FUSE disconnect unmounts and joins, while unregister also removes the
   mount directory. Keep shared contracts usable on native and Wasm without
   requiring a native thread, a blocking wait, or `Send` connector futures.
   Send snapshots and control messages across executors, not the connector.
   A managed browser adapter needs a local drain acknowledgment and a compatible
   repository; browser permissions and handle storage stay at the edge.
3. Verify with a deterministic local-only connector: renew while a storage
   request drains, then assert durable save of the latest generation. Cover
   no authorization, observer loss, cancellation or partial startup, failure
   after unregister drain, save-only retry, and rejection of superseded IDs.
   Verify one failed save on TUI quit leaves the TUI usable and does not stop
   cleanup of the other mounts. Check the shared API on native and Wasm.
4. Replace the existing regression's expectation that a recreated name receives
   the old snapshot. Test same-provider replacement, alias changes, concurrent
   credential and unrelated edits, and uncertain commit followed by a newer
   writer. Retry may confirm its original commit; it must never overwrite that
   newer grant. Also check that explicit abandonment leaves the replacement
   untouched, permits reconnect after cleanup, and cannot act through a stale
   ID. Verify write conditions at the repository boundary and retry outcomes
   through the manager.
5. Treat the downstream stack as a compatibility check, not an implementation
   requirement in #52. [#49](https://github.com/esdandreu/anymount/pull/49)
   must exercise this contract with the live OneDrive connector.
   [#42](https://github.com/esdandreu/anymount/pull/42) maps `disconnect_all`
   to manager shutdown, keeps failed owners alive, and takes renewal retry and
   authorization status from the manager in both frontends. Preserve its
   refusal to open unwatched named OAuth mounts. For the browser sibling
   [#36](https://github.com/esdandreu/anymount/pull/36), check the local adapter
   can drain admitted work and unregister the correct workspace. Do not import
   the downstream branches' older loaded-config API to achieve parity.

## Plan B: Return the existing `Mount` from a managed factory

Keep one public handle. The library decorates `Box<dyn Mount>` with private
credential state; extend lifecycle errors to distinguish driver failure, save
pending, and conflict. The decorator resumes incomplete steps on the next
call. Add shared bulk shutdown so consumers do not duplicate that loop, and
provide a way for managed callers to query authorization status and retry.
Migrate the TUI and later CLI to those handles; exercise raw and managed mount
implementations against the changed contract. This is viable for library users
who want independent handles, but raw and managed objects would share a trait
with different durability guarantees. Consumers would still retain handle
collections and keep failed handles alive.

## Plan C: Introduce an explicit domain `MountSession`

Keep raw `Mount` unchanged. The application opens or binds a saved record and
returns a platform-neutral domain session with explicit stop/remove progress
and retry outcomes. The session owns one connection and enforces the lifecycle
through driver and credential-sink ports; the application supplies a shared
collection for batch shutdown. First prove an independent session identity or
lifetime matters to a caller, then migrate one frontend and verify that session
operations cannot affect a different or superseding connection. This is the
stronger fit for independently managed sessions, but #52 only establishes the
need for shared orchestration around the existing mount. Do not promote
repository finalization into the domain just to rename `ConnectedMount`.
