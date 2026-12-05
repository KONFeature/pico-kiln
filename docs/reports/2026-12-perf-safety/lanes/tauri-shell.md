<!-- Lane report `tauri-shell`, produced 2026-12-05 against chore/deps-perf-2026-12 @ be1125e (all patches re-checked to apply on the branch head). Relative `bench/...` paths mean `../bench/tauri-shell/...`; patches live in `../patches/tauri-shell/`. Large artefacts (ELFs, disassembly, build logs) were not kept. -->

## Tauri native shell (lane TS)

### Summary
- The desktop release binary was 17,724,688 B and is now 4,532,336 B (−74 %) with a size profile (opt-level "s", lto, cgu=1, panic=abort, strip) plus a reqwest build without TLS (patches 01 and 02). All numbers are on nightly-2026-12-04, macOS arm64, `cargo build --release`.
- The offline poll rate drops from 720/h to 62/h for a RUNNING kiln, and the radio-busy time on a blackholed Pico drops from 2400 s/h to 177 s/h (patch 04, simulated rather than measured on device).
- The webview-invokable plugin commands drop from 130 to 5, and a CSP replaces `csp: null` (patch 05).
- Not measured: CPU, RAM, or battery on a real device, and the runtime behaviour of the CSP, which needs a GUI smoke test.

### Findings (sorted by value/effort)

#### TS-1 Release profile: size-oriented
- **Where:** `web/src-tauri/Cargo.toml`. There is no `[profile.release]` today.
- **Today:** The binary is 17,724,688 B; `strip` alone would give 12,516,696 B (`strip -x` on the baseline binary). `cargo bloat --crates`: .text 7.7 MiB, of which app_lib 2.5 MiB, std 947 KiB, aws_lc_sys 687 KiB, rustls 440 KiB, reqwest 346 KiB.
- **Proposal:** `opt-level="s"`, `lto=true`, `codegen-units=1`, `panic="abort"`, `strip=true`.
- **Bench:** Measured with `bench/build.sh <label>` (clean release build each time), logs in `bench/1x-*-build.log`.

| Profile | Size (B) |
|---|---|
| baseline | 17,724,688 |
| lto + cgu1 + abort + strip, opt-level 3 | 8,040,480 |
| same, opt-level "s" | 5,766,608 |
| same, opt-level "z" | 4,641,584 |
| "s" with unwind instead of abort | 7,485,776 |

  - The "s" profile saves 11.96 MB (−67 %).
  - The abort/unwind difference alone is 1.72 MB.
  - Clean build time was about 2 to 4 minutes, versus about 2.5 minutes for the baseline.
- **Benefits:** A much smaller download, install and page-in. The monitor is I/O bound, so the lower opt-level costs nothing meaningful.
- **Drawbacks / risks:**
  - `panic="abort"` turns any panic into process death. The code in `monitor/mod.rs` recovers from mutex poisoning, which can no longer happen.
  - Today a panic in the supervisor task only kills that task, so polling stops silently.
  - With abort, Android's START_STICKY would restart the app.
  - If you want to keep unwind, use "s" with unwind (7.49 MB).
  - "z" is 1.1 MB smaller than "s", but brotli asset decompression speed at startup was not measured.
- **Effort:** S · **Confidence:** high on size, medium on the abort policy · **Priority:** P1
- **Patch:** `01-release-profile-size.patch` (uses "s" and abort)

#### TS-2 Drop the TLS stack from reqwest
- **Where:** `Cargo.toml` (reqwest `rustls` feature, the Android `webpki-root-certs` target dependency), `monitor/mod.rs` `Monitor::new`.
- **Today:** The monitor only polls `http://<pico>/api/status`, and the Pico firmware serves plain HTTP. The app still links rustls, aws-lc-sys (687 KiB in `bloat`), hyper-rustls and rustls-platform-verifier. It also carries an Android-specific workaround for the platform verifier's JNI panic.
- **Proposal:** reqwest with `features=["json"]` only, and remove the Android cert block.
- **Bench:** On top of the TS-1 profile, 5,766,608 → 4,532,336 B (−1,234,272 B, −1.18 MiB). The patch removes 474 lines from `Cargo.lock`.
- **Benefits:** Smaller binary, fewer dependencies to audit, and no Android JNI/platform-verifier panic risk.
- **Drawbacks / risks:**
  - An `https://` kiln URL (for example behind a reverse proxy) will no longer connect. The UI input currently accepts one.
  - The webview's own fetches are unaffected.
  - If HTTPS is needed, put TLS behind an opt-in cargo feature.
- **Effort:** S · **Confidence:** high · **Priority:** P1
- **Patch:** `02-reqwest-no-tls.patch`

#### TS-3 Offline backoff and connect timeout in the supervisor
- **Where:** `monitor/mod.rs` `cadence`, `next_delay`, `on_poll_err`, and the client builder.
- **Today:**
  - The cadence comes from `latest.state`, which is never cleared on failure. A RUNNING kiln that goes offline keeps being polled every 5 s indefinitely.
  - There is no backoff, and no connect timeout beyond the 10 s total.
  - `is_active` also stays true, so the foreground service never demotes while the kiln is offline.
- **Proposal:** Double the delay per consecutive failure, capped at 60 s (never below the state's base cadence), and add a `connect_timeout` of 3 s. Reset the failure count on success or when the URL changes. The 12 s refresh burst is unchanged.
- **Bench:** Four unit tests pass (`bench/30-backoff-test.log`), run with `cargo +nightly-2026-12-04 test --lib`. The wakeups/hour figures come from `bench/31-offline-sim.py`, a simulation of the loop logic rather than a device measurement.

| Kiln state, failure mode | Before polls/h (radio-busy s/h) | After polls/h (radio-busy s/h) |
|---|---|---|
| RUNNING (5 s), refused | 720 (0) | 62 (0) |
| RUNNING (5 s), blackhole timeout | 240 (2400) | 59 (177) |
| TUNING (2 s), refused | 1800 (0) | 63 (0) |
| TUNING (2 s), blackhole timeout | 300 (3000) | 60 (180) |
| ERROR (15 s), refused | 240 (0) | 61 (0) |
| IDLE (30 s), refused | 120 (0) | 60 (0) |

- **Benefits:** Far fewer wakeups and much less radio time while the kiln is unreachable. Recovery is still detected within 60 s.
- **Drawbacks / risks:**
  - Recovery detection is slower, up to 60 s instead of 5 s.
  - The 10-minute connection-lost alert is unaffected.
  - IDLE polling gets slightly more frequent, because 30 s doubles to 60 s only after failures, so there is no regression.
  - On-device battery impact is not measured.
- **Effort:** S · **Confidence:** medium (simulated, not measured on a phone) · **Priority:** P1
- **Patch:** `04-offline-backoff-connect-timeout.patch`

#### TS-4 Least-privilege capability and a real CSP
- **Where:** `capabilities/default.json`, `tauri.conf.json` (`app.security.csp`).
- **Today:** The capability grants `core:default`, `notification:default` and `background-service:default`, and the CSP is `null`. That exposes 130 plugin commands to the webview (core 93, background-service 20, notification 17; counted from `gen/schemas/acl-manifests.json`, `bench/40-acl-surface.txt`). The JS bridge only uses `plugin:event|listen`, `plugin:event|unlisten` and the background-service `start`, `stop` and `is_running`. Notifications are posted from Rust.
- **Proposal:**
  - Grant only `core:event:allow-listen`, `core:event:allow-unlisten` and `background-service:allow-start`, `allow-stop`, `allow-is-running`. Custom app commands are not ACL-gated.
  - Set a CSP: `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' ipc: http://ipc.localhost http: https:; object-src 'none'; …`, with `devCsp: null`.
- **Bench:** Commands go from 130 to 5. `cargo check` passes, so ACL resolution and the config are valid. A static scan of `dist/` found no external assets, no `new Function(` and no `url()` in the CSS. The only inline script is the theme script in `index.html`, which Tauri hashes itself.
- **Benefits:** A much smaller attack surface if the webview is ever compromised, and no remote scripts or eval.
- **Drawbacks / risks:**
  - The CSP was never run in a real webview. Smoke test desktop and Android, including control POSTs to the Pico, charts, and the foreground-service start.
  - `connect-src http:` is deliberately broad because the Pico address is user-supplied.
  - `style-src 'unsafe-inline'` is kept for inline styles from React and motion.
  - An unused `@tauri-apps/plugin-notification` JS dependency exists in `web/package.json` (out of scope, noted).
- **Effort:** S · **Confidence:** medium · **Priority:** P1
- **Patch:** `05-least-privilege-capability-and-csp.patch`

#### TS-5 Trim the vendored plugin's tokio features
- **Where:** `vendor/tauri-plugin-background-service/Cargo.toml`.
- **Today:** The plugin requests tokio `full`.
- **Proposal:** `["rt","sync","time","macros"]`. It compiles, and tokio still gets `net`, `fs`, `io-util` and `rt-multi-thread` through other crates (`bench/21-tokio-features-after.txt`).
- **Bench:** 5,766,608 → 5,749,808 B (−16.4 KiB).
- **Benefits:** Marginal; a slightly smaller dependency graph.
- **Drawbacks / risks:** Another divergence from upstream in the vendored plugin. Not worth it on its own.
- **Effort:** S · **Confidence:** high · **Priority:** P3
- **Patch:** `03-vendor-tokio-minimal-features.patch`

#### TS-6 Design-level observations (not measured, no patch)
- **Stale display:** `get_kiln_status` returns `latest` even after polls start failing, with no staleness marker. The UI may show an old RUNNING temperature unless the monitoring-status toast catches it. A `last_ok` age in the payload, or a "kiln unreachable" foreground notification, would fix it. This is safety-relevant for display only.
- **Service timer:** The foreground-service loop wakes every 15 s (240/h) just to read a flag. A `Notify`-based design would need roughly 0 wakeups/h. This is small next to the polls.
- **Persistence:** The history CSV is rewritten in full every 30 s, up to the 6000-point cap. A 4 h window at 5 s is about 2880 points, roughly 100 KB per write. `get_kiln_history` serialises the whole buffer on every mount, while the UI keeps only 240 samples, so a `limit` argument would help.
- **Redundant events:** `kiln://monitoring` is emitted on every poll even when unchanged, and the JS also polls the native snapshot on top of the events.

### Rejected ideas
- **Drop `chrono` and gate `tauri-plugin-log`:** measured at −16.2 KiB (5,750,064 vs 5,766,608 B), and the plugin loses its debug logging. Cargo also does not support `cfg(debug_assertions)` in target dependencies. Not worth it.
- **Fewer tauri default features:** the defaults are already lean (wry, compression, common-controls-v6). tray-icon is not on by default.
- **Making the monitor faster:** it is I/O bound at 0.2 to 0.5 Hz, so a 10x speedup is meaningless. The meaningful levers are size and wakeups, not compute.
- **opt-level "z":** saves a further 1.1 MB over "s", but the asset-decompression cost is unmeasured, so "s" is recommended.

### Method & environment
- **Toolchain:** `cargo +nightly-2026-12-04` (rustc 1.102.0-nightly, 2026-12-03). The default nightly is 2026-03-13.
- **Build:** `bun install --frozen-lockfile` and `bun run build` in `web/`; `dist` was embedded. Each size comes from `bench/build.sh <label>`, which runs `cargo clean --release` and then `cargo build --release` in `web/src-tauri` and records `ls -l target/release/app`. The profile variants were applied through `CARGO_PROFILE_RELEASE_*` environment variables (`bench/build-env.sh`).
- **Verification:** The final `git apply --check` of patches 01 to 05 passed on the clean worktree at be1125e.
- **Cleanup:** The worktree was reverted to clean. `cargo clean` removed 1.8 GiB, `node_modules` and `dist` were deleted, and the `*.bin` files were removed (sizes in `bench/binary-sizes.txt`).
- **Not done:** `tauri build`, bundling, Android builds, runtime and on-device tests. The final combined build (profile "s" with unwind plus no-TLS) was aborted at the timeout, so there is no number for it. Expect about 6.2 MB if the abort and no-TLS deltas are additive, but that is unmeasured.
