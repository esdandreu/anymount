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

`connect NAME` opens one saved mount and keeps it connected in the foreground.
Press Ctrl+C to disconnect. Use `--config-dir` to select a different configuration
directory.

```bash
mise run anymount -- connect demo
```

Local storage uses `type = "local"` and a source `path` distinct from the mount
path. The source can be an absolute directory path or
`binding:<uuid-v4>/<directory-name>`. For a portable binding, create
`anymount/local/bindings.json` under the per-device configuration directory
(`%LOCALAPPDATA%` on Windows, `$XDG_CONFIG_HOME` or `~/.config` on Linux,
`~/Library/Application Support` on macOS). Map the UUID to an absolute parent
directory, for example:

```json
{"123e4567-e89b-42d3-a456-426614174000": "/home/me"}
```

The child directory must already exist under that parent. An absolute source
normally uses the native filesystem directly; its parent path can also be
mapped to another absolute parent in the same file. Remapping a parent changes
the location for every source that uses that key.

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
- Application code orchestrates use cases such as connecting a saved mount or
  updating its configuration using the domain interfaces.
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
        settings -->|"MountConfig: name, path, storage settings"| driver
        init -->|"Driver"| driver

        subgraph driver["Driver::mount(&MountConfig)"]
            connector["Create a StorageConnector from StorageConfig"]
            connector --> storage["Connect to get a live Storage"]
            storage --> register["Driver registers the mount at the configured path"]
        end
    end

    mounting --> result["Mount"]
```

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
Native Local storage, browser directory storage, and OneDrive support writes
(up to 1 MiB per file on OneDrive). This is a storage API capability: writes
through OS-mounted paths are not sent back to storage by the FUSE or Windows
Cloud Filter drivers.

OneDrive uses the same connector on native and Wasm targets. Set `client_id`
to your public app registration. Browser callers need a matching SPA redirect
URI and endpoints that allow their origin to make OAuth and Graph requests.
The download origin must expose `Content-Range` on partial responses. The
connector updates credentials in memory; mounting does not save them.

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
