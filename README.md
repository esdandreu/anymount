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

### OneDrive

Register your application in [Microsoft Entra ID][entra-registrations].
Set `ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID` when building Anymount to embed a
default public client ID. Rust apps can instead submit one
`anymount::DefaultOneDriveClientId` through `inventory`. Browser deployments
must register their exact redirect URI as a single-page application redirect.

Set `storage.client_id` to override the default or when no default is available.
Blank IDs are invalid. Changing the effective ID requires a fresh sign-in.

Set `storage.access.mode` to `full` (the default), `app_folder`, or `selected`.
`full` requests read/write access to the user's files. `app_folder` uses only
the application's special folder. `selected` uses one granted work or school
folder. `storage.root` is relative to the chosen mode's root; changing it does
not change permissions.

For `selected`, register a runtime app with the delegated
`Files.SelectedOperations.Selected` permission and obtain admin consent. Use a
separate setup app with delegated `Files.ReadWrite` to browse or create folders
and `Sites.FullControl.All` to grant access. An authorized user must sign in to
that app. The picker uses a temporary setup token; the mount signs in separately.
Use distinct runtime registrations for Full and restricted modes: Microsoft
refresh tokens can request other permissions already consented to for the same
app. Selected grants apply to the app registration, not to an individual mount.
They remain in OneDrive if mount sign-in fails or is canceled, or if a mount is
removed. AnyMount does not revoke them automatically: other mounts may rely on
the same permission.

Use `StorageConfig::create_folder_picker` in Rust or `new JsFolderPicker` in
JavaScript with tagged storage settings. For OneDrive setup, set `access.mode`
to `selected` and pass the setup registration as `setup_client_id`. The app can
browse and create folders using opaque IDs. Selecting a folder returns mount
settings without setup credentials. In JavaScript, `select` returns JSON with
`config` and `permission_id`. Save that ID with the drive and item IDs from the
mount settings before starting mount sign-in. An authorized user can revoke
access with [Microsoft Graph](https://learn.microsoft.com/en-us/graph/api/permission-delete?view=graph-rest-1.0):
`DELETE /drives/{drive-id}/items/{item-id}/permissions/{permission-id}`. The
[Note Editor example](examples/note-editor/README.md) shows and saves receipts
in the current tab.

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
