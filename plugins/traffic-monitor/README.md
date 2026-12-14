# Traffic Monitor plugin frontend

This directory is the independently built frontend for
`official.traffic-monitor`. It does not import files from the host application
source tree and does not receive arbitrary host Tauri permissions.

## Bridge contract

The host injects a read-only `window.__VEYRIX_PLUGIN_IDENTITY__` value before
the page starts:

```ts
{
  pluginId: "official.traffic-monitor",
  leaseToken: "<host-issued token>",
  webviewLabel: "veyrix-plugin-official:traffic-monitor"
}
```

Every command goes through the single generic host command:

```ts
window.__TAURI_INTERNALS__.invoke("plugin_bridge_invoke", {
  request: {
    leaseToken,
    claimedPluginId: "official.traffic-monitor",
    command,
    payload
  }
})
```

The host derives plugin identity from the Tauri WebView label and lease. A page
that supplies another plugin ID is rejected.

Supported commands:

| Command | Payload | Result used by the UI |
| --- | --- | --- |
| `traffic.snapshot` | `{}` | `WorkerSnapshot` with `state`, `pid`, `updated_at`, `partial`, `message`, and `recent` application rates |
| `traffic.report` | `{ start, end }` | App totals, alert rows, non-zero timeline points, threshold, and partial state |
| `traffic.configure` | `{ threshold, clear }` | `{ configured: true }` |
| `traffic.pause` | `{}` | Updated `WorkerSnapshot` |
| `traffic.resume` | `{}` | Updated `WorkerSnapshot` |

Unavailable and partial states never render as zero usage. Missing history
minutes remain missing. The Worker's `recent` values are per-second
application rates, so the live chart aggregates them without inventing a
cumulative counter that the bridge does not provide.

## Development

This directory is an independent Node package with its own dependencies and
lock file. It does not resolve build tools or runtime libraries from the
desktop checkout.

```powershell
npm.cmd ci
npm.cmd run typecheck
npm.cmd test
npm.cmd run build
```

The production package builder will place the contents of `dist/` under
`ui/` in the signed `.vxp` archive.

`npm.cmd run verify` runs the TypeScript check, bridge/model tests, and the
standalone Vite build.
