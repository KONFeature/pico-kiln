# Performance, footprint and safety report — Rust side (2026-12)

Branch `chore/deps-perf-2026-12`. The web/CI side was applied directly on this branch (see
[Applied on the branch](#applied-on-the-branch-non-rust)). The Rust findings started out report-only;
the owner then picked which ones to fix, see [Status](#status-fixes-landed-2026-12-05). The rest of
the report is the original analysis, kept as written.

## Status: fixes landed 2026-12-05

Fixed on the branch: SA-2, SA-8 (same fix as CL-2), SA-9, CL-1, CL-5, FP-1..3, FP-5 (everything
but the device measurement), AM-4, AM-5, TS-1..6. Not taken: SA-1 (auth: home LAN only), SA-3..7,
AM-1..3, AM-6, CL-6.

| ID | Commit(s) | What changed | Measured (host / static; no device) |
|---|---|---|---|
| SA-2 | `3a88215` | NaN/inf: `clamp` gives no heat, over-temp trips on NaN, non-finite input is a sensor fault | 5 `sa_nan` tests fail before, pass after; goldens unchanged |
| CL-1 | `3981466` | Relay off on the COMPLETE tick | Relay-on after COMPLETE 18.9 s → 0 s (sim) |
| SA-8 | `ee82fe3` | Commands applied at every 100 ms sub-tick | Stop latency ≤1 s (≤3 s queued) → next sub-tick |
| SA-9 | `baa4672` | kiln-control cuts the relay after 10 s of blind control at ≥90 % output (Running, recovery hold, Tuning); latched until a fresh reading; ERROR timing unchanged | Element on while blind 39 s → ≤10 s |
| CL-5 | `57f6ced`, `42bd338` | Replay tolerances tightened to 5–10x the measured f32 drift; AGENTS.md / ARCHITECTURE.md / TESTING.md describe the real f32 policy | PID output tolerance 0.5 → 2e-2 (a 0.5 % duty bug now fails) |
| FP-1..3 | `f219cbe` | Default `release-log-cap` feature, cyw43 `firmware-logs` opt-in, DHCP pool follows `USE_USB_NCM`; `compile.sh --verbose-logs` brings debug logs back | text −35.5 KiB, bss −5.7 KiB |
| AM-4 | `3c7c603`, `697ac82` (web) | `GET /api/files/{dir}?offset=N` pages (32 per page, 8-entry scan batches); 2 KiB arena gone; client follows `next_offset`, old firmware unchanged | Listing complete at any size; `write_to` frame 27.6 → 15.8 KB |
| AM-5 | `f0c027b`, `ba44bae`, `7f35ac3`, `9a1923a`, `697ac82` (web) | `?since=N` returns only new lines, `X-Log-Seq` / `X-Log-Reset` (exposed to CORS); body streamed in 1 KiB pieces; random per-boot sequence start so a stale client resets | ~8.1 KB → ~0.4 KB per 3 s poll (estimate) |
| FP-5 | `e4dc6c2`, `f3914b0`, `fdf9b4b` | Stale "84 KB per worker" numbers replaced by dated static ones; probe script drives every safe endpoint and prints the high-water line | `web_task::POOL` 21,016 B; static web-poll chain ≥119 KB; **device peak still to measure** |
| TS-1, TS-2, TS-5 | `46bafb2` | Size profile (opt "s", fat LTO, abort, strip), reqwest without TLS (`https://` kiln URLs get a clear message; the UI falls back to a direct fetch), trimmed vendored tokio features | Shipping binary (`tauri build --no-bundle`) 17,622,528 → 4,399,616 B (−75 %) |
| TS-3 | `a77ca33`, `283f117` | Offline backoff to 60 s, 3 s connect timeout; UI nudges no longer defeat the backoff | Offline polls 720/h → 62/h (simulated) |
| TS-4 | `5553d6e`, `f870c00` | 5 webview permissions instead of 130; real CSP with `dangerousDisableAssetCspModification: ["style-src"]` (Radix injects `<style>` at runtime); harness in `web/src-tauri/tools/csp-check` | 0 violations in WebKit and Chromium over every route/dialog |
| TS-6 | `a77ca33`, `283f117` | Stale/unreachable state in the UI and the notification; event-driven service (0 wakeups/h while firing, was 240); append-only history with compaction + `limit`; `kiln://monitoring` only on change | History writes ~10.4 MB/h → ~22 KB/h (simulated) |

Firmware overall (release, nightly-2026-12-04, same checkout path): text 713,508 → ~682,200 B
(−4.4 %), bss 145,744 → 139,904 B. Host tests pass on both nightlies; web 102 tests, Biome, tsc and build
pass; Tauri lib tests, clippy and `cargo +stable check` pass.

One TS-6 item stays: in Tauri, `useKilnStatus` still re-reads the native snapshot at its refetch
interval. That is a local IPC call (no network, no Pico load), and the same query is the direct-fetch
fallback when the native monitor is not running, so turning it off would need the hook to know the
monitor's state. Not worth the coupling.

**Merging `fix/firmware-safety-audit`:** one conflict, in `kiln-control/src/controller.rs`. Apply the
blind-heating cap first and give `heat_watch` the capped output: in `iterate`, rename the PID result to
`pid_output` and write `let mut ssr_output = self.limit_blind_output(now_ms, pid_output);` before the
`heat_watch` block; in `tuning_iterate`, keep both sides with the cap line first. Checked: all host
tests, the firmware build (text 705,336 / bss 140,136 B) and the web suite (107 tests) pass on the
resolved merge.

**Device checks before a real firing** (beyond the dependency-bump checks listed further down):
1. `scripts/compile.sh --debug`, flash, then `rust/scripts/stack_probe.sh <ip>` while IDLE; record
   the `highwater` line in `PICOSERVE_RAM.md` (FP-5).
2. Short profile to COMPLETE: relay drops on the COMPLETE tick (CL-1). Stop mid-firing: relay drops
   within a sub-tick (SA-8).
3. At 100 % output, pull the thermocouple: relay drops at ~10 s, state stays RUNNING, ERROR at 20 s
   (≥100 °C) or 40 s (cold); reconnect early and heating resumes within one SSR cycle (SA-9).
4. More than 32 files in `logs/`: the file manager lists them all (AM-4). Live Logs tab: requests
   carry `?since=`, small bodies; reboot the kiln with the tab open and the text is replaced (AM-5).
5. Tauri desktop + Android: CSP (no violations in the devtools console), foreground service and
   notifications, "Kiln unreachable" when the kiln is off, ~62 polls/h on battery (TS-1..6).

- Lane reports with full evidence: [`lanes/`](lanes/) — `fw-safety`, `fw-loop`, `fw-footprint`,
  `fw-app-mem`, `tauri-shell`.
- Patches: [`patches/<lane>/`](patches/) (each applies on the branch head; `git apply --check` re-run
  2026-12-05). Benchmark scripts and small result logs: [`bench/<lane>/`](bench/).
- Toolchain for every number: `cargo +nightly-2026-12-04` (rustc 1.102.0-nightly), ARM GNU 15.3.rel2,
  macOS arm64 host. **No hardware was available**: anything that needs the device is flagged.

## The "10x" reality check

| Area | Today | Best measured | Verdict |
|---|---|---|---|
| Firmware flash | 698 KiB of 2560 KiB (27 %), of which 226 KiB is the CYW43 blob | 662 KiB (FP-1..3) | Flash is not a constraint. 10x is not meaningful. |
| Firmware static RAM (.bss) | 145,744 B | 131,688 B with the recommended stack (−13.7 KiB) | RAM/stack is the only footprint axis that matters. Gains are KiBs, not multiples. |
| Control loop (Core 1) | ~850 insns, ~9.4 µs per 1 Hz tick: **0.0017 % of a core**; already f32 with 0 soft-float calls | — | Already negligible. A 10x faster loop saves ~15 µs/s. What matters is latency: CL-1, CL-2, SA-*. |
| Core 0 (web, log, flash) | ~0.3 % average load; status JSON ~0.3–0.5 ms per request (estimated) | — | No compute win to find. RAM and robustness wins only. |
| Tauri desktop binary | 17.7 MB | 4.5 MB (TS-1 + TS-2) | **A real ~4x.** |
| Tauri Android, kiln offline | 720 polls/h, 2400 s/h radio busy | 62 polls/h, 177 s/h (TS-3, simulated) | **A real ~12x on battery-relevant wakeups.** |
| Web dashboard first load | 304 KB gzip | 180 KB gzip (already applied) | −41 %. react-dom + router (~146 KB gz) are the floor. |

The firmware is already lean and fast. The valuable findings are **safety and timing**, below.

## What to act on (priority order)

P0 = can cause uncontrolled heating or a fire risk. "Device" = needs on-device verification before shipping.

| ID | Finding | Prio | Effort | Measured benefit | Main drawback / risk | Patch | Device |
|---|---|---|---|---|---|---|---|
| [SA-1](lanes/fw-safety.md) | **No authentication; CSRF-able API; `GET /api/config` returns the WiFi password.** Any LAN host or any web page opened on the LAN can start a firing, change config (incl. `ENABLE_WATCHDOG=false`) or reboot. | **P0** | M | Closes the only path by which a third party can heat the kiln | Needs a coordinated change in firmware + web + Tauri (token header); each picoserve extractor grows handler futures, so measure `.bss`/stack | design-level | yes |
| [SA-2](lanes/fw-safety.md) | NaN fails open: `clamp(NaN)` → 100 % power; NaN/−inf `max_temp` or reading disables the over-temp cutoff | P1 (P0 without the audit branch's config validation) | S | 5/5 new tests fail before, pass after; all goldens unchanged | Deliberate departure from the Python reference (no NaN semantics there); document in ARCHITECTURE.md | `fw-safety/01` | no |
| [CL-1](lanes/fw-loop.md) | Relay keeps its latched duty after profile COMPLETE | P1 | S | Relay-ON after COMPLETE: **18.9 s → 0 s** (sim); 0 extra insns | Deviates from the reference's SSR semantics at one point | `fw-loop/01` | run to completion once |
| [SA-3](lanes/fw-safety.md) | Crash recovery has no outage-age gate: a run logged at 45 °C resumes days later at room temperature | P1 | M | Prevents unattended restart after a long power cut | Policy decision (reset-reason gate, or operator confirm after cold boot); reset-reason registers need device check | design-level | yes |
| [SA-4](lanes/fw-safety.md) | No independent hardware high-limit; a welded SSR or a sensor reading low-but-plausible is invisible to firmware | P1 | S doc / M hw | — | `heat_watch.rs` (audit branch) assumes a hardware cutoff exists; confirm it does | none (hardware) | — |
| [FP-5](lanes/fw-footprint.md) | Stack high-water never re-measured since picoserve 0.20→0.21; docs say ~84 KB per web worker, it is now **21,016 B** | P1 (gates every RAM decision) | S | Replaces three contradictory numbers with a measured one | Needs hardware | none | **yes** |
| [TS-1](lanes/tauri-shell.md) | Tauri has no `[profile.release]` | P1 | S | **17.7 MB → 5.8 MB** (opt "s", lto, cgu 1, abort, strip) | `panic="abort"` makes a supervisor-task panic kill the process (use unwind: 7.5 MB) | `tauri-shell/01` | smoke |
| [TS-2](lanes/tauri-shell.md) | reqwest links rustls + aws-lc for a plain-HTTP-only monitor | P1 | S | **−1.18 MiB** more (→ 4.5 MB); removes the Android platform-verifier JNI workaround | An `https://` kiln URL (reverse proxy) stops working; gate TLS behind a feature if needed | `tauri-shell/02` | smoke |
| [TS-3](lanes/tauri-shell.md) | Monitor polls an offline kiln every 2–5 s forever, no connect timeout | P1 | S | 720 → 62 polls/h; 2400 → 177 s/h radio busy (simulated) | Recovery detected within ≤60 s instead of 5 s | `tauri-shell/04` | battery |
| [TS-4](lanes/tauri-shell.md) | Webview can invoke 130 plugin commands; `csp: null` | P1 | S | 130 → 5 commands; real CSP | CSP never run in a webview: smoke-test desktop + Android | `tauri-shell/05` | **yes** |
| [CL-2](lanes/fw-loop.md) | Stop/Shutdown only read at the 1 Hz outer tick | P2 | S | Stop latency 0–1000 ms → µs (computed); +1,320 B flash | One sub-tick slot consumed per command | `fw-loop/02` | yes |
| [SA-5](lanes/fw-safety.md) | `park_until_idle` feeds the watchdog forever: a wedged Core 0 leaves the kiln parked (relay off) but never reset | P2 | S | Bounded park (≤3 s + watchdog) | A >3 s flash op would reset mid-write (largest modelled worst case 1.7 s; littlefs is power-loss safe) | `fw-safety/02` | yes |
| [SA-6](lanes/fw-safety.md) | `/api/reboot` does not de-energise first; whether `SYSRESETREQ` resets Core 1 on RP2350 is unverified | P2 | S | — | Fix depends on the device result | design-level | **yes (scope)** |
| [SA-7](lanes/fw-safety.md) | A hung Core 0 is invisible; Core 1 keeps firing blind (and its timers depend on Core 0's IRQ) | P2 | M | — | Needs a heartbeat policy decision | design-level | yes |
| [FP-1..3](lanes/fw-footprint.md) | Static `log` cap at `info`, drop cyw43 `firmware-logs`, DHCP pool follows `USE_USB_NCM` | P2 | S | **−35.9 KiB flash, −5.7 KiB RAM**, no stack-frame change | `LOG_LEVEL=debug` no longer yields debug lines in release images | `fw-footprint/04` | boot smoke |
| [AM-1](lanes/fw-app-mem.md) | 8 KiB redundant CSV scratch copy in the flusher | P2 | S | **−8,192 B .bss** | Borrow held across a ~100 ms flash write (safe today; breaks if an `.await` is added there) | `fw-app-mem/03` | firing smoke |
| [AM-3](lanes/fw-app-mem.md) | A rejected PUT still SSR-pauses mid-firing; a bad-name PUT stages up to 500 KB to flash first | P2 | S | No flash window / no SSR pause for rejected uploads; +292 B text | Touches the same `file_put` arm as the audit branch; checked: still applies cleanly after merging it | `fw-app-mem/04` | yes |
| [AM-2](lanes/fw-app-mem.md) | One web worker: a second client (browser + Tauri) is likely refused, not queued | P2 | S | 2 workers = +21.4 KB .bss | Only after FP-5's stack measurement | `fw-app-mem/02` | **yes** |
| [CL-5](lanes/fw-loop.md) | `AGENTS.md` says replay `TOL = 1e-6`; tests use 0.5 / 1e-1 / 1e-3 / 1e-4 since the f32 port; real drift ≤3.3e-3 | P3 | S | A ±0.5 % duty bug currently passes the PID replay | Fix the doc; optionally tighten to ~3–10x the measured drift | none | no |
| [CL-6](lanes/fw-loop.md) | `WATCHDOG_TIMEOUT` 8 s → 2.5–3 s would cut relay-on-after-loop-death from ~9 s to ~4 s | P3 | S | — | `KilnConfig::default()` must equal `config.example.py`; owner decision; test for false resets under load | none | yes |
| [AM-4](lanes/fw-app-mem.md) | `GET /api/files/logs` silently truncates at ~19–25 entries (2 KiB arena) | P3 | M | — | Page the directory scan | design-level | no |
| [AM-5](lanes/fw-app-mem.md) | `/api/logs` resends the whole 8 KiB ring every 3 s | P3 | M | ~2.7 KB/s → ~0.1 KB/s (estimate) | API contract change (firmware + web) | design-level | no |
| [TS-5](lanes/tauri-shell.md), [TS-6](lanes/tauri-shell.md), [SA-8/9](lanes/fw-safety.md) | tokio features in the vendored plugin (−16 KiB), stale-status display, history rewrite, sensor-fault blind budget | P3 | S | small | see lanes | `tauri-shell/03` / none | — |

## Ready-made firmware stack

[`patches/recommended-firmware-stack.patch`](patches/recommended-firmware-stack.patch) = FP-1+2+3 (`fw-footprint/04`),
SA-2 (`fw-safety/01`), SA-5 (`fw-safety/02`), CL-1 (`fw-loop/01`), CL-2 (`fw-loop/02`; its test conflicted textually
with CL-1's and is resolved in the stack), AM-1 (`fw-app-mem/03`), AM-3 (`fw-app-mem/04`).

Verified on 2026-12-05, not just by the lanes:

| Check | On branch head (2cb3e07) | On branch head merged with `fix/firmware-safety-audit` |
|---|---|---|
| `git apply` | clean | clean merge of the audit branch, then `git apply --3way` with no conflicts |
| `cargo test --workspace` + `-p kiln-control --features mock` | all pass (incl. the 2 new relay tests, 5 `sa_nan`, 84 kiln-app) | all pass (103 / 91 / 21 … incl. the audit branch's suites) |
| Firmware `cargo build --release` | text 714,692 → **678,368 B (−35.5 KiB)**, bss 145,744 → **131,688 B (−13.7 KiB)** | builds; text 700,868 / bss 131,920 B |

```sh
git apply docs/reports/2026-12-perf-safety/patches/recommended-firmware-stack.patch
cd rust && cargo test --workspace && cargo test -p kiln-control --features mock
cd kiln-firmware && ../scripts/compile.sh --debug   # then the device checklist below
```

Left out of the stack on purpose: AM-2 (needs FP-5 first), all design-level items, and all Tauri patches
(independent of the firmware; they stack cleanly with each other).

## Device checklist before flashing anything new to a firing kiln

Items 1–2 apply to the dependency bump that is **already committed** on this branch.

1. `compile.sh --debug` image: read the stack high-water log while exercising every endpoint (`/api/logs`,
   file PUT/GET, `files_list`) under LAN traffic (picoserve 0.21; FP-5).
2. SoftAP DHCP still leases to a phone; stale-lease reconnect (leasehund 0.8).
3. Run a short profile to COMPLETE; the relay drops on the COMPLETE tick (CL-1).
4. Stop mid-firing; the relay drops within one sub-tick (CL-2).
5. While firing: CSV flush and a config save complete, CSV rows and recovery tail intact (AM-1), no watchdog
   reset during flash ops (SA-5).
6. PUT a bad file name, and any PUT mid-firing: 400/403 with no SSR pause (AM-3).
7. Scope on the SSR pin: forced Core-0 panic, forced Core-1 panic, `/api/reboot` (SA-6).
8. Tauri: desktop + Android smoke test with the CSP, foreground service start, notifications (TS-1..4).

## Owner decisions this report cannot make

- **SA-1 auth design**: token in config, required header on every mutating route and on `GET /api/config`,
  echo a configured Origin, mask the WiFi password, and ideally a physical arming switch. This breaks the
  web and Tauri clients until they send the header.
- **SA-3 recovery policy**: auto-resume only after watchdog/panic resets, or only above ~100 °C, or ask the
  operator after a cold boot.
- **SA-4**: confirm that an independent hardware high-limit is installed.
- **TS-1 `panic="abort"`** vs unwind (5.8 MB vs 7.5 MB); **TS-2** drop HTTPS support for the monitor.
- **FP-1**: give up runtime `LOG_LEVEL=debug` in release images (or put the cap behind a feature).
- **CL-6** watchdog timeout; **AM-6** CSV flush interval (120 s today; up to 4 rows lost on power cut,
  0.08 % SSR-pause duty; 30 s is 3.6x the erases and 0.33 %).
- **Merge `fix/firmware-safety-audit`**: it already closes the dead-bus 0.0 °C reading, the TC-detached hold
  (7180 s → 881 s to trip), RunProfile silently clearing ERROR, and config/profile range checks. It merges
  cleanly with this branch (checked above).

## Measured and rejected (don't spend time here)

- f32/f64, fixed-point, RAM-resident hot path, faster SPI, InterruptExecutor priorities, Ticker instead of
  Timer: the loop is 0.0017 % of a core and SSR quantisation is already ≤0.3 pt (CL-3, CL-6).
- opt-level `s`/`z`/`3` for the firmware: `z` overflowed the stack on device before; the static call graph
  cannot be trusted to rank opt-levels; `3` costs +37 KiB for nothing. Stay at 2 (FP).
- `-Zlocation-detail=none` (−24 KiB) and `-Zfmt-debug=none` (−20 KiB): they destroy the panic file:line
  and Debug output used for field diagnosis (FP).
- Compact status JSON, ETag, gzip, SSE: ~80 B/s saved; SSE is infeasible with one worker (AM-8).
- Streaming JSON via `format_args!`: −1.3 KB .bss but +3.2 KB text and a bigger router frame (AM, patch 09
  kept for the record).
- Precompressed `static/*.html` (−8.5 KiB flash, 0.3 % of the region) and moving the CYW43 blob (FP).

## Applied on the branch (non-Rust)

| Commit | Change | Measured |
|---|---|---|
| `112ee8e` | Rust deps: picoserve 0.21, leasehund 0.8 (one API change in `dhcp.rs`), lockfile refresh | 209 host tests pass on both nightlies; text −5.4 KiB, bss −1.4 KiB |
| `be1125e` | Web deps (Biome 2.6, motion 15, jsdom 31, Vite 8.4, Vitest 5.1, TanStack), Tauri 2.13, picotool 2.3.1 in CI | build, 66 tests, Biome, tsc, Tauri cargo check/clippy on nightly + stable |
| `c90416d` | Route code-splitting (TanStack `autoCodeSplitting`) | main chunk 920 → 455 KB raw (285 → 144 KB gzip) |
| `2d95b73`, `cf05d58` | Persisted query cache: skip unchanged saves, single JSON encoding, no >64 KiB file bodies, daily re-save; file list refresh 30 s → 5 min + refetch when a run ends | 10 min of RUNNING polls with a 600 KB CSV open: 122 writes / 80 MB → 0 |
| `b4e36be` | Lazy-load the dashboard live chart (motion/visx off the critical path) | dashboard first-load JS 304 → 180 KB gzip (with the split) |
| `2cb3e07` | Drop the unused `@tauri-apps/plugin-notification` JS package | — |

Verified for these commits: `bun run build`, `bun run test` (74), `bun run check`, `bunx tsc --noEmit`, plus an
independent review (no P0/P1 findings).
