export function installOneDriveDiagnostics() {
  if (location.origin === "http://localhost:4173" || location.origin === "http://127.0.0.1:4173") {
    window.fetch = observeOneDriveRequests(window.fetch.bind(window));
  }
}

export function observeOneDriveRequests(fetch) {
  return async (input, init) => {
    if (!(input instanceof Request) || input.method !== "GET" || init !== undefined) {
      return fetch(input, init);
    }
    const operation = input.headers.has("range") ? "download"
      : new URL(input.url).origin === "https://graph.microsoft.com" ? "graph"
      : undefined;
    if (!operation) return fetch(input, init);

    let response;
    try {
      response = await fetch(input);
      return response;
    } finally {
      void fetch("./__onedrive_diagnostics", {
        method: "POST",
        keepalive: true,
        body: JSON.stringify({
          operation,
          status: response?.status || null,
          content_range_visible: response?.headers.has("content-range") ?? false,
        }),
      }).catch(() => {});
    }
  };
}
