# Browser workspace POC

This static example discovers storage kinds from the AnyMount WebAssembly
package. Each workspace reads and writes its own `anymount-note.txt` through
the same browser workspace API.

## Run

Build the WebAssembly package and start the static file server:

```sh
mise run examples:note-editor:build
mise run examples:note-editor:serve
```

Open `http://localhost:4173`. For a local workspace, select `local`, enter a
workspace name, and click **Choose parent directory**. After granting browser
access, browse or create a subfolder in the app and select it as the workspace.
**Cancel folder setup** discards the pending selection.

For `onedrive`, add the workspace and select **Sign in**. Enter your Microsoft
application (client) ID if the workspace form requires it. To embed a default,
set `ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID` when building Wasm. An ID entered
for a workspace overrides the default.
Register `http://localhost:4173/` as a single-page application redirect URI
in the app registration you use.

Follow **Try the OneDrive folder picker** to try all three access modes. Enter
the mount application's client ID and register the displayed callback URL as a
single-page application redirect URI. In Selected mode, sign in with the setup
app, browse or create a folder, and approve the grant. Copy the receipt, then
click **Continue to mount sign-in**. Use the same button to retry sign-in
without granting access again. This demo lists the mounted folder; it does not
edit the note.

The grant stays in OneDrive if mount sign-in fails or is canceled, or if you
remove the mount. Each receipt contains the drive, item, permission, and
mount client IDs and the granted role, not tokens. Receipts stay in the same
tab across sign-in attempts, but save copies before closing the tab. AnyMount
does not revoke grants automatically because other mounts can use them. To
revoke access, an authorized user can use the receipt with
[Microsoft Graph](https://learn.microsoft.com/en-us/graph/api/permission-delete?view=graph-rest-1.0):
`DELETE /drives/{drive-id}/items/{item-id}/permissions/{permission-id}`.

Use **Active workspace** to switch between notes. Click **Reconnect workspace**
if the browser needs permission again. To replace the parent of the active local
workspace, including when its saved handle is missing, click **Rebind existing
workspace** and select a parent that contains the original workspace folder
at the same relative path.

The local server writes browser OneDrive HTTP diagnostics to
`logs/note-editor.log`. Each event records whether it was a Graph request or a
ranged download, the HTTP status (`null` if no response was available), and
whether `Content-Range` was visible to JavaScript. The log does not include
URLs, tokens, file names, or response bodies. Microsoft sign-in requests are
not logged.

The server exports logs using standard OTLP/HTTP with protobuf
(`http/protobuf`). Point it at any compatible backend or OpenTelemetry
Collector using the ignored root `.env` or the server environment:

- `OTEL_EXPORTER_OTLP_ENDPOINT`: Base URL. The exporter appends `/v1/logs`.
- `OTEL_EXPORTER_OTLP_HEADERS`: Authentication headers, if required.
- `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` and `OTEL_EXPORTER_OTLP_LOGS_HEADERS`:
  Override the shared settings for logs. Supply the full logs URL; no path
  is appended.

For [Grafana Cloud Free](https://grafana.com/docs/grafana-cloud/send-data/otlp/send-data-otlp/),
copy the HTTPS base URL ending in `/otlp` from your stack's **OpenTelemetry**
tile. Use a stack-scoped `logs:write` token and keep the space in the generated
header encoded as `Authorization=Basic%20…`. The browser never receives these
credentials. Start this instead of the local-only server:

```sh
mise run examples:note-editor:serve:otlp
```

In Grafana, query `{service_name="anymount-note-editor"}`. For remote API
access, use the [Loki query endpoint](https://grafana.com/docs/grafana-cloud/send-data/logs/authenticate-to-query-logs/)
with a separate stack-scoped `logs:read` credential. Keep both credentials out
of source control and chat.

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

The browser remembers workspace names and public settings on this device.
IndexedDB remembers the selected parent directories. OneDrive credentials are
kept in memory; reload can require sign-in again. OneDrive writes are limited to
1 MiB. Notes are not copied between workspaces.

The shared `Driver`, `Mount`, and `Storage` traits allow non-`Send`
implementations and futures, including single-threaded browser handles. Native
filesystem callbacks use a worker that owns the storage provider. The browser
`Mount` represents a logical user workspace; native mounts expose
operating-system mount points.
