# Webview security notes

`tauri.conf.json` ships a real CSP (`app.security.csp`) and `capabilities/default.json`
grants the webview 5 plugin commands (`plugin:event|listen`, `plugin:event|unlisten`,
background-service `start` / `stop` / `is_running`) instead of the ~130 that
`core:default` + `notification:default` + `background-service:default` expose.
App commands (`set_kiln_url`, `get_kiln_status`, ...) are not ACL-gated.

## Why each directive

- `script-src 'self'`: no inline or eval'd script. Tauri appends hashes for the one
  inline theme script in `index.html` and for its own init scripts.
- `style-src 'self' 'unsafe-inline'`: Radix (`react-remove-scroll`) injects a
  `<style>` element at runtime whenever a Dialog/Select opens. **Per CSP3, a nonce
  or hash in `style-src` makes `'unsafe-inline'` ignored**, which blocks it. Tauri
  appends nonces/hashes for any `<style>` it finds in the bundled HTML, so
  `dangerousDisableAssetCspModification: ["style-src"]` pins `style-src` to exactly
  what is written here. (Today `index.html` has no `<style>`, so nothing would be
  appended; the flag keeps it that way if a build plugin ever inlines CSS.)
- `connect-src 'self' ipc: http://ipc.localhost http: https:`: `ipc:` is the Tauri
  IPC scheme on macOS/Linux/iOS, `http://ipc.localhost` on Windows/Android (the
  example in Tauri's own `SecurityConfig` docs). `http:`/`https:` stay open because
  the kiln address is user-supplied and the webview fetches it directly in the
  foreground UI.
- `object-src 'none'`, `frame-src 'none'`, `base-uri 'self'`, `form-action 'self'`.

## How it was verified (no device)

Serve `web/dist` with the exact CSP Tauri computes (read back from
`AssetResolver::get("index.html").csp_header` in a `custom-protocol` build) and load
every route in WebKit and Chromium with `securitypolicyviolation` capture, opening
every dialog/select, with a mock Pico on another `http://` origin (GET + POST).
Re-run it after changing the CSP or adding a UI library that injects styles/scripts.

The harness is in `tools/csp-check/` (`run.mjs <chromium|webkit> <dist> <csp-file>` for
every route + a control POST + negative controls, `tauri-mock.mjs` for the stale /
https / resume UI flow against a mocked `__TAURI_INTERNALS__`). `csp-header.txt` is the
header Tauri computed for the current `tauri.conf.json`; regenerate it after changing
the CSP (print `app.asset_resolver().get("index.html".into()).unwrap().csp_header` from a
`tauri::test` app built with `--features tauri/custom-protocol`).
