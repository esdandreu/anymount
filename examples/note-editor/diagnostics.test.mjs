import assert from "node:assert/strict";
import test from "node:test";

import { observeOneDriveRequests } from "./diagnostics.mjs";

test("OneDrive diagnostics distinguish Graph from partial downloads without recording secrets", async () => {
  const events = [];
  const graph = new Request("https://graph.microsoft.com/v1.0/me/drive/root:/private.txt", {
    headers: { Authorization: "Bearer private-token" },
  });
  const download = new Request("https://download.example/private.txt?token=private-token", {
    headers: { Range: "bytes=0-9" },
  });
  const login = new Request("https://login.microsoftonline.com/oauth2/token", { method: "POST" });
  const partial = new Response("private-content", { status: 206 });
  const fetch = observeOneDriveRequests(async (request, init) => {
    if (request === "./__onedrive_diagnostics") {
      events.push(JSON.parse(init.body));
      return new Response(null, { status: 204 });
    }
    return request === download ? partial : new Response(null, { status: 200 });
  });

  await fetch(graph);
  assert.equal(await (await fetch(download)).text(), "private-content");
  partial.headers.set("Content-Range", "bytes 0-9/10");
  await fetch(download);
  await fetch(login);

  assert.deepEqual(events, [
    { operation: "graph", status: 200, content_range_visible: false },
    { operation: "download", status: 206, content_range_visible: false },
    { operation: "download", status: 206, content_range_visible: true },
  ]);
});

test("a diagnostic sink failure does not replace the original fetch error", async () => {
  const events = [];
  const offline = new TypeError("Failed to fetch");
  const fetch = observeOneDriveRequests(async (request, init) => {
    if (request === "./__onedrive_diagnostics") {
      events.push(JSON.parse(init.body));
      throw new TypeError("Diagnostic sink is offline");
    }
    throw offline;
  });

  await assert.rejects(fetch(new Request("https://graph.microsoft.com/v1.0/me/drive")), error => error === offline);
  assert.deepEqual(events, [{ operation: "graph", status: null, content_range_visible: false }]);
});
