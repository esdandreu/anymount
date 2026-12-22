# `anymount`

[![codecov](https://codecov.io/gh/esdandreu/anymount/graph/badge.svg)](https://codecov.io/gh/esdandreu/anymount)

Mount cloud storage as local filesystems using platform-native APIs. Today,
storage providers offer both the storage service and the client software used to
access it. Storage providers have no incentive to build client software that
compresses on device in order to reduce transfer and storage costs. They are not
motivated either to include first-class end-to-end encryption features. The
software layer responsible for interacting with cloud storage should not be
owned by the storage provider, it should be owned by us.


> Working with agents is a lot about making sure the right context and tools are
  available to do the task. If both are covered, agents can get stuff done
  without you interfering. 
  [Ben's Bites - Jul 2,
  2026](https://www.bensbites.com/p/fable-is-back)

Harnesses are optimized for local storage handling. Re-using that interface to
access any storage allows agents to access your data more effectively and more
efficiently.

## Quick Start

### mise-en-place

This project uses [`mise`](https://mise.jdx.dev/getting-started.html) to manage
dev tools, environments and tasks.

### Commands

`connect` ensures configured named drivers are running in the background.
It is non-blocking.

`connect-sync` runs one provider process and blocks for its lifetime. It
supports either a configured named driver or a temporary `temp` driver.

Build and run the application:

```bash
mise run anymount -- connect --all
```

Run one configured driver in the foreground:

```bash
mise run anymount -- connect-sync demo
```

Ephemeral driver (mount path is the first argument after `temp`):

```bash
mise run anymount -- connect-sync temp /mnt/demo local /path/to/data
```

Build the release binary (`target/release/anymount-cli`):

```bash
mise run build
```

### Build options

Copy `.env.default` as `.env` and edit it to set build options.

## Mounts

```mermaid
stateDiagram-v2
    Unmounted --> Mounted
    Mounted --> Unmounted

    state Mounted {
        Disconnected --> Connected
        Connected --> Disconnected
    }
```

- **Unmounted**: Configuration might exist but there is no artifact associated
  to it on the system. For example, there is no Sync Root registered on Windows.
- **Mounted**: The system contains artifacts associated to the mount. But the
  mount doesn't necessarily have a live connection.
  - **Connected**: The mount has a live connection to the storage provider. For
    example, on Windows the Cloud Filter driver is running and providing
    callbacks for filesystem events.
  - **Disconnected**: The mount has no live connection to the storage provider.
    For example, on Windows the Cloud Filter driver is not running and there are
    no callbacks for filesystem events.



## Architecture

`anymount` is organized around three layers.

- `domain` models driver concepts and invariants. It owns driver,
  storage, and telemetry specifications without filesystem, UI, or platform
  code.
- `application` implements use cases such as `connect`, `connect-sync`, `auth`,
  `status`, and config updates. It orchestrates work over domain types and
  internal ports.
- Adapters live at the edges. CLI and TUI handle input and output, `config`
  persists named drivers, `telemetry` builds observability, `auth`
  handles external authorization flows, `service` hosts long-running
  driver processes and control transport, and `drivers` / `storages`
  integrate with platform APIs.

Dependency direction flows inward: frontends call `application`,
`application` works in terms of `domain`, and adapters implement the
external details around those layers.

```mermaid
flowchart TD
    app["App (TUI, CLI, or library caller)"]
    app --> repo["ConfigRepository::list() / ConfigRepository::find(name)"]
    repo -->|"Config"| mounting

    subgraph mounting["anymount::mount(&Config)"]
        settings["Read driver and mount settings"]
        settings --> init["Initialize the configured or default Driver"]
        settings -->|"MountConfig: name, path, storage settings"| driver["Driver::mount(&MountConfig)"]
        init -->|"Driver"| driver
        driver --> connector["Create a StorageConnector from StorageConfig"]
        connector --> storage["Connect to get a live Storage"]
        storage --> register["Driver registers the mount at the configured path"]
        register --> result["Return Box<dyn Mount> to the app"]
    end
```

The TUI follows this flow; the CLI's `connect` command does not yet mount.
An app calls `mount(&Config)` once per selected configuration and keeps each
successful `Mount` handle. `list()` and `find()` return full settings, including
credentials, without locking. Use a saved configuration in only one active
session at a time; concurrent reuse is not coordinated.

A [`Mount`](crates/anymount/src/domain/mount.rs) is a lifecycle handle. Use
`name()`, `root()`, and `is_connected()` to inspect it, `disconnect()` to stop
the connection, and `unregister()` to request removal of the mount. Whether
`connect()` can reconnect an existing handle depends on the driver; Windows and
FUSE require a new mount after disconnecting. File I/O is not part of `Mount`.

Storage implementations return directory entries through the domain `DirEntry`
trait. Each storage implementation defines its own entry type.

Range reads accept `futures::io::AsyncWrite + Unpin` sinks, including
`WriteFileSession` directly. Requested source bytes are written sequentially at
the sink's current position, independently of the source offset. Reads await
partial writes and backpressure, but never flush, close, finish, or abort the
caller-owned sink. Storage reads return the copied byte count, including short
reads at EOF; the `read_file_at` helper requires the entire requested range.
Sink failures retain their `std::io::Error` in `ReadFileAtError::Write`.

Writable storage starts a `WriteFileSession` through `Storage::start_write_file`.
Startup failures return `StartWriteFileError`; session failures use
`WriteFileError`.
Sessions implement `futures::io::AsyncWrite` with incremental backpressure;
neither flush nor close commits a file. Close seals input. Call `finish` to
finalize any transforming wrappers before committing downstream, or await
`abort` to discard staged output. Dropping a session cannot await cleanup, and
canceling a finish cannot undo a commit already submitted to the provider.
The browser adapter supports these writes; Local and OneDrive remain read-only.

## Notable dependencies

### Windows
- [**windows-rs**](https://github.com/microsoft/windows-rs) - Official
  Microsoft Rust bindings
- [**cloud-filter**](https://github.com/ho-229/cloud-filter-rs) - Cloud Filter
  API wrapper

## Testing

Run the full suite:

```bash
mise run test
```

## Roadmap

- [x] Storage write interface.
- [ ] Storage auth interface.
- [ ] Local storage.
- [ ] FUSE driver.
- [ ] OneDrive storage.
- [ ] S3 storage.
- [ ] GDrive storage.
- [ ] Interface for mount management. List mounts, connect/disconnect, edit existing mounts and add new ones.

## License

LGPL-3.0-or-later - See [LICENSE](LICENSE) and [LICENSE-GPL](LICENSE-GPL).
