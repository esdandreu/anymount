# `anymount`

[![codecov](https://codecov.io/gh/esdandreu/anymount/graph/badge.svg)](https://codecov.io/gh/esdandreu/anymount)

_Mount anything anywhere_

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

## Storages

Local storage supports folder selection within a configured directory. Native
hosts supply a local path. In the browser, the app first obtains a directory
handle from the system picker, then uses `JsFolderPicker` to browse or create
folders within it. Selection returns mount settings rooted at the chosen
folder. Read-only selections don't allow writes through the mount.

### OneDrive

Register your application in [Microsoft Entra ID][entra-registrations].
Set `ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID` when building Anymount to embed a
default public client ID. Rust apps can instead submit one
`anymount::DefaultOneDriveClientId` through `inventory`. Browser deployments
must register their exact redirect URI as a single-page application redirect.

Set `storage.client_id` to override the default or when no default is available.
Blank IDs are invalid. Changing the effective ID requires a fresh sign-in.

[entra-registrations]: https://entra.microsoft.com/#view/Microsoft_AAD_RegisteredApps/ApplicationsListBlade/quickStartType~/null/sourceType/Microsoft_AAD_IAM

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
- [x] Storage auth interface.
- [ ] Local storage.
- [ ] FUSE driver.
- [x] OneDrive storage.
- [ ] S3 storage.
- [ ] GDrive storage.
- [ ] Interface for mount management. List mounts, connect/disconnect, edit existing mounts and add new ones.

## License

LGPL-3.0-or-later - See [LICENSE](LICENSE) and [LICENSE-GPL](LICENSE-GPL).
