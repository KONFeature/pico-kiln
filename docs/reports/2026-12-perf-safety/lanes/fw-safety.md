<!-- Lane report `fw-safety`, produced 2026-12-05 against chore/deps-perf-2026-12 @ be1125e (all patches re-checked to apply on the branch head). Relative `bench/...` paths mean `../bench/fw-safety/...`; patches live in `../patches/fw-safety/`. Large artefacts (ELFs, disassembly, build logs) were not kept. -->

## Firmware safety audit (lane SA)

Audited `chore/deps-perf-2026-12 @ be1125e` (rust/ + firmware shim), diff-checked against `fix/firmware-safety-audit`. Toolchain for every measurement: `cargo +nightly-2026-12-04`. Patches: `../patches/fw-safety/0N-*.patch` (all `git apply --check` clean, and they stack). Logs: `.../bench/`.

### Summary
- **The firmware has no authentication at all**, and the API is CSRF-able (CORS `*`, Content-Type ignored, body-less POSTs). Any LAN host or any web page opened on the LAN can start a firing, stop one, write config or reboot. `GET /api/config` also returns `WIFI_PASSWORD` in clear. This is the top item, and `fix/firmware-safety-audit` does not touch it (SA-1, NEW).
- **NaN fails open.** `Pid::clamp(NaN)` returns 100 % power, and a NaN or -inf `max_temp` or temperature disables the over-temp cutoff. 5/5 host tests fail on be1125e and on the branch. A 3-line fix (patch 01) passes them and all 78 golden/unit tests, with no tolerance change (SA-2, NEW).
- **Crash recovery has no outage-age gate.** A run logged at 45 °C "resumes" after any outage if the kiln is within 30 °C of that value, for example 3 days later at 22 °C (SA-3, NEW). Several other gaps are already fixed on the branch: dead-bus 0.0 °C, TC-detached hold, RunProfile clearing ERROR, config/profile range checks (list at the end).
- Parsers survived 400k mutated inputs with no panic, and 600k random-sensor/random-command ticks never violated a relay invariant. The raw register pokes are correct (disassembled below).

### Every path to SSR-off (current branch) and worst-case latency
| Path | Mechanism (file:line) | Worst-case latency |
|---|---|---|
| Over-temp (Running/Idle) | `state.rs:321` → `set_error`; `controller.rs` force_off in same `iterate` | ≤1 s tick + median-3 lag (≤2 s) |
| Over-temp (Tuning) | `controller.rs` `tuning_iterate` own `temp > max_temp` check | ≤1 s |
| Sensor fault | `temp_filter.rs:21-22`: 20 faults (≥100 °C) / 40 (cold) tolerated, then emergency + watchdog withheld | **20 / 40 s of blind control**, then immediate off (measured 39 s, element on 30 s: `bench/02-loop-main.log`) |
| Stop/Shutdown cmd | `handle_command` (`controller.rs:366`); one `try_receive` per outer tick, `COMMAND_DEPTH=3` | ≤1 s, ≤3 s if 2 commands are queued ahead |
| Core 0 or 1 panic | `main.rs:658`: `disarm_guard` → `raw_ssr_off` → record → `sys_reset` | µs, then reset (see SA-6) |
| HardFault / stack overflow (MSPLIM→STKOF→HardFault) | `main.rs:680` same sequence | µs |
| Core 1 hang | HW watchdog: fed only at the end of `iterate` (`controller.rs`) and by `raw_watchdog_feed` while parked | SSR stays in its last state ≤ `WATCHDOG_TIMEOUT` (default 8000 ms; unbounded on be1125e, ≤16 s on branch) |
| Core 0 hang / crash-without-panic | nothing; Core 1 keeps firing blind | SA-7 |
| Flash write | handshake: `pause_ssr_off` before park (`main.rs:324`) | µs; park itself has no bound (SA-5) |
| `Drop` | not a path: `panic=abort`, `control_task -> !`. `ConfiguredSsr::drop` (`platform.rs:366`) never runs | n/a |
| Boot / reset | `Output::new(.., Low)` for all pool pins (`main.rs`) | until GPIO init (ms) |

The watchdog is fed only by Core 1, never by Core 0. `ENABLE_WATCHDOG` defaults to true (`config.rs:296`) but is network-writable (SA-1).

### Findings (sorted by value/effort)

#### SA-1 No authentication / CSRF / credential leak on the control API (NEW) — P0
- Where: `kiln-app/src/server.rs:536-575` (routes), `:1083` (`Access-Control-Allow-Origin: *`), `:1459-1495` (`JsonBody` never checks Content-Type), `:719` (`run`), `:697` (`config_post`), `kiln-app/src/config.rs:383` (`WIFI_PASSWORD` emitted by `write_json`, which backs `GET /api/config`), `kiln-firmware/src/platform.rs:1247-1290` (open SoftAP), `main.rs:431` (`USE_USB_NCM=false`, so USB is not exposed).
- Today:
  - Nothing requires a credential. Reachable on STA (LAN) and on the open SoftAP `pico-kiln-setup`.
  - `POST /api/run {"profile":"x"}`, `/api/schedule`, `/api/tuning/start`, `/api/cmd/{stop,shutdown,clear-error}`, `/api/reboot` and `POST /api/config` (can set `ENABLE_WATCHDOG=false`, `THERMOCOUPLE_TYPE`, `SSR_PIN`, and on be1125e anything) are all open.
  - CSRF works from any web page: body-less POSTs are "simple requests", and a text/plain body is accepted because Content-Type is ignored. Cross-origin reads are allowed too (CORS `*`), so a page can list profiles then start one.
  - Start still needs NTP sync and a profile in flash, and the SoftAP has no NTP, so the open AP cannot start a firing. The AP can still rewrite config and reboot.
  - Chrome's Local-Network-Access prompt blunts the browser vector, but that is not a firmware control (Firefox/Safari behaviour differs).
  - Repro (needs a device, not run here): `curl -X POST -H 'Content-Type: text/plain' --data '{"profile":"cone6"}' http://<ip>/api/run`. Host evidence for the leak: ignored test `sa_get_config_leaks_wifi_password` fails.
- Proposal (design-level):
  1. A secret `API_TOKEN` (config; generated at provisioning) required as `Authorization: Bearer`/custom header on every non-GET route AND `GET /api/config`/`/api/files`. A custom header also forces a CORS preflight, which kills the CSRF vector.
  2. Echo a configured Origin instead of `*`.
  3. Mask `WIFI_PASSWORD` in GET (accept an absent/blank key on POST as "keep").
  4. Check the `Host` header to stop DNS rebinding.
  5. Physical: an arming key/switch in series with the SSR drive, so remote start cannot heat an unarmed kiln.
- Bench / evidence: code citations above; no on-device test.
- Benefits: closes the only path by which a third party can cause heating.
- Drawbacks / risks: breaks the web app and the Tauri app until they send the header (cross-lane change in `web/` and `src-tauri`). An extra extractor argument grows each picoserve handler future, so it needs a `.bss` measurement per `PICOSERVE_RAM.md` before landing; I did not prototype it for that reason.
- Effort: M · Confidence: high (code), med (browser exploitability) · Priority: **P0**
- Patch: none — design-level. Leak test is in patch 03 (`#[ignore]`d).

#### SA-2 NaN/non-finite values fail open: PID clamp → 100 % power, cutoff disabled (NEW) — P1
- Where: `kiln-core/src/pid.rs:18` (`clamp`), `state.rs:321` (`current_temp > max_temp`), `temp_filter.rs:83` (`raw + offset` is not range-checked after the offset).
- Today: `clamp(NaN)`: `x < hi` is false so it takes `hi`, then `hi > lo` gives 100.
  - A NaN setpoint or measurement, or `kp=inf` with exactly zero error, commands full power. Booleans like `saturated_*` are false for NaN, so the integral also accepts NaN.
  - `max_temp = NaN` makes `temp > NaN` always false: no over-temp cutoff.
  - `THERMOCOUPLE_OFFSET = -1e999` (parsed as -inf; the JSON number reader accepts it) makes every reading -inf: PID error +inf, 100 % power, cutoff never trips.
  - Reachable only through non-finite config/profile values. The branch validation rejects those inputs, which I verified: `bench/04-branch-validation.log`. The core math itself is still fail-open, and the branch does not change it (`bench/01-branch-nan.log`: 5/5 fail there).
  - `SsrSchedule::set_output(NaN)` is already safe (→0), but the PID clamps before it gets there.
- Proposal: patch 01.
  - `clamp`: `if x.is_nan() { return lo }`.
  - `state.update`: `if !(current_temp <= max_temp)` so NaN trips.
  - `TempFilter::push_reading`: a non-finite `raw + offset` counts as a fault.
- Bench: `cargo +nightly-2026-12-04 test -p kiln-core --test sa_nan` → before: `FAILED. 0 passed; 5 failed` (`bench/01-before.log`); after: all pass, and `cargo test -p kiln-core` → 11 `test result: ok`, 0 failed, including every `replay_*` golden at TOL 1e-6 (`bench/01-after-all-core.log`). `clippy -p kiln-core --tests` clean.
- Benefits: removes the fail-open class regardless of how a non-finite value arrives. A relay-off bias is the safe direction.
- Drawbacks / risks: `clamp` gains one NaN branch; the golden fixtures are finite, so they are unaffected. The Python reference has no NaN semantics, so this is a deliberate departure and should be noted in `ARCHITECTURE.md`. No on-device verification needed.
- Effort: S · Confidence: high · Priority: P1 (P0 if the branch's config validation is not merged)
- Patch: `../patches/fw-safety/01-nan-safe-clamp-and-cutoff.patch`

#### SA-3 Crash recovery can resume heating after an arbitrarily long outage (NEW) — P1
- Where: `kiln-firmware/src/platform.rs:1582-1700` (`recover_from_pointer`), `kiln-core/src/recovery.rs` (`check_recovery`), default `max_recovery_temp_delta = 30.0` (`config.rs:291`).
- Today:
  - The only recency gate is `|current − last_logged| ≤ 30 °C`; there is no time test.
  - A run interrupted early (45 °C logged), or in a low drying hold, resumes unattended on the next power-up days later at room temperature. The load may have been swapped or the lid left open.
  - The code comment claims the pointer is "considered once so it can never auto-resume stale", but the only staleness signal is temperature. The consecutive-crash cap (`MAX_RESUME_ATTEMPTS=3`) is about loops, not age.
  - Characterisation test `sa_recovery_resumes_low_temp_run_regardless_of_outage_length` passes today (documents the behaviour).
  - Power loss loses the clock, so the data cannot come from the CSV timestamp.
- Proposal:
  1. Distinguish reset reason at boot (power-on vs watchdog/software reset, from the RP2350 reset-reason registers). Auto-resume only after a watchdog/panic/software reset (outage ≈ seconds).
  2. After a cold power-on, require explicit operator confirmation, or only auto-resume when `last_temp` is well above ambient (e.g. ≥ 100 °C), where a 30 °C delta really implies "recent".
  3. Optionally expose "recoverable run pending: confirm / discard" in `/api/status`.
- Bench: host characterisation only; the reset-reason read needs on-device verification (register names not checked here).
- Effort: M · Confidence: high (logic), med (fix details) · Priority: P1
- Patch: none — design-level (characterisation test in patch 03).

#### SA-4 No independent over-temperature / SSR-welded protection; sensor-lies cases (NEW, hardware/design) — P1
- Where: `state.rs:321` and `controller.rs` tuning check. They are independent of the PID, but they use the same thermocouple and the same core.
- Today:
  - A probe that reads low but plausible, or an SSR that welds closed (the dominant SSR failure mode), cannot be handled by any firmware logic.
  - The branch's `heat_watch.rs` header says "the independent hardware over-temperature cutoff is the backstop". I found no such cutoff in the repo, so that statement is an assumption the owner should confirm.
- Proposal: document and require a physical layer: a mechanical high-limit/thermal fuse or an independent limit controller with its own TC in series with the element power, plus a contactor opened on ERROR. An optional firmware alarm: "output = 0 but temp rising > X °C/min".
- Evidence: reasoning plus code references. Branch heat-watch: TC-detached hold trips after 881 s of element-on time vs 7180 s (2 h cap) on be1125e (`bench/02-loop-*.log`); a welded SSR is invisible to both.
- Effort: S (doc) / M (hardware) · Confidence: high · Priority: P1
- Patch: none.

#### SA-5 `park_until_idle` feeds the watchdog forever: a wedged Core 0 leaves the kiln parked, not reset (NEW) — P2
- Where: `kiln-firmware/src/flash_handshake.rs:108-114`, `platform.rs:87`.
- Today:
  - Core 1 spins in RAM and feeds `LOAD=0xFFFFFF` (16.8 s) until `FLASH_LOCK == IDLE`. If Core 0 hangs between `request_pause` and `release`, Core 1 stays parked with the SSR off and the watchdog satisfied: a firing is silently dead and never reset.
  - There is also a narrow race: if `request_pause` times out (500 ms) and stores IDLE after Core 1 already decided to park, Core 1 stores PARKED and sits until the next `request_pause` cycle times out and clears it.
  - The direction is fail-safe (relay off), but unrecoverable.
- Proposal (patch 02): feed the watchdog for at most 3 s of parking (TIMER0 `TIMERAWL`, a single register read), then stop feeding so the watchdog resets the chip.
- Bench: `cargo +nightly-2026-12-04 check` and `build --release` in `kiln-firmware` pass. Disassembly of the patched RAM function (`bench/08-ramfuncs-patched.dis`) shows it stays RAM-only: `ldr [0x400b0028]` (TIMERAWL), the conditional `bl` goes to the RAM `raw_watchdog_feed`, no flash address referenced. Size: text 714692 → 714724 B (+32), bss 145744 unchanged.
- Benefits: bounded worst-case "parked" time (≤ 3 s + 8 s watchdog) instead of unbounded.
- Drawbacks / risks: a legitimately long flash op (>3 s) would reset the chip mid-write; every real op measured in the code comments is ≤ hundreds of ms, but this needs an on-device check with the biggest littlefs compaction / upload flush. The reset path then triggers recovery (SA-3).
- Effort: S · Confidence: med · Priority: P2
- Patch: `../patches/fw-safety/02-park-feed-bounded.patch`

#### SA-6 Reset semantics unverified; `/api/reboot` does not de-energise first (NEW) — P2
- Where: `main.rs:673,705` (panic/HardFault), `platform.rs:1935` (`reboot_task`).
- Today: every "reset" is `SCB::sys_reset()` (AIRCR.SYSRESETREQ). The repo has no recorded device evidence that on RP2350 this resets Core 1 and releases the GPIO (the comment says "reset immediately"); on RP2040-class parts SYSRESETREQ is core-local. The panic handler runs `raw_ssr_off` first, so panics are covered. `reboot_task` (unauthenticated `/api/reboot` mid-firing) does not call `raw_ssr_off`.
- Proposal: add `raw_ssr_off()` before `sys_reset` in `reboot_task` (one line). On device, verify with a scope on the SSR pin: (a) forced Core-0 panic, (b) forced Core-1 panic, (c) `/api/reboot`, confirming Core 1 restarts. If SYSRESETREQ is core-local, use a watchdog trigger (needs the PSM `WDSEL` set as `embassy_rp::watchdog::start` does, otherwise the trigger resets nothing when the watchdog is disabled).
- Evidence: none on host; marked UNVERIFIED.
- Effort: S · Confidence: low · Priority: P2
- Patch: none (the one-line change is trivial; held back because the right fix depends on the device result).

#### SA-7 A hung Core 0 is invisible; Core 1 keeps firing blind (NEW, design) — P2
- Where: `main.rs` (watchdog owned only by Core 1), `embassy-rp-0.10.0/src/time_driver.rs:121-130` (the alarm IRQ is enabled on Core 0).
- Today:
  - If Core 0 stops (executor deadlock, long critical section), logging, web, remote stop and the recovery pointer all die, while Core 1 continues the profile.
  - Core 1's `Timer::after` wakes depend on Core 0 servicing TIMER0 IRQ, so a Core 0 stuck with IRQs masked also freezes Core 1 at its next await. Then the 8 s watchdog is the only net; it works as designed.
  - `AppState::latest()` has no staleness check, so the UI can show a frozen status.
- Proposal: a Core 0 heartbeat to Core 1 (or the reverse); during a firing, if Core 0 is silent for N minutes, finish safely (ramp down or stop) or feed-withhold to reset. Needs an owner decision.
- Effort: M · Confidence: med · Priority: P2
- Patch: none.

#### SA-8 Stop latency / command queue (NEW) — P3
- `controller.rs` handles one command per ~1 s tick; `COMMAND_DEPTH=3`. Worst-case Stop ≈ 1–3 s. Polling for `Stop/Shutdown` each 100 ms sub-tick would cut it to ≤0.1 s. Not worth a risk to the control loop unless the owner wants it. Priority P3.

#### SA-9 Blind-heating budget on sensor faults (by design) — P3
- 20 (hot) / 40 (cold) consecutive faults keep running on `last_good` at the current duty: measured 39 s blind and 30 s element-on at the cold-start budget (`bench/02-loop-*.log`). Inherited from the Python reference; reasonable for noisy S-type TCs. Optionally cap at ~10 s when output ≥ 90 % and state is Running. No change recommended without owner input.

### Already fixed on `fix/firmware-safety-audit` (unmerged; verified by applying the branch diff onto be1125e and running my tests, then reverting)
- **Dead/absent MAX31856 bus read as healthy 0.0 °C (all-zero MISO)**: be1125e `has_fault=false, temperature=0 °C`, the PID would heat forever; branch `configure()` read-back gives `ConfigMismatch` and `has_fault=Ok(true)` for both 0x00 and 0xFF fills (`bench/09-dead-bus-*.log`). All-ones was already a fault.
- **TC-detached hold** (reads ambient, hold 1000 °C): be1125e still Running after 7180 s with the element on; branch Error after 881 s (`bench/02-loop-*.log`). A detached *ramp* trips after 654 s on both. Also covers the open-loop tuner and the recovery hold.
- **RunProfile/ResumeProfile silently cleared an ERROR** (over-temp → run clears it without Clear Error): be1125e FAILS, branch passes (`bench/07-*`).
- **Config validation + `FiringLocked`**: on be1125e `MAX_TEMP=1e999`/-10, `WATCHDOG_TIMEOUT=0` or 4e9, `THERMOCOUPLE_OFFSET=-500`/-inf, `SSR_CYCLE_TIME=0`, `PID_KP_BASE=1e999`, `SSR_PIN=99` (silent fallback to GPIO15) are all accepted and persisted. A watchdog timeout above 16.78 s (embassy-rp `MAX_PERIOD=0xFFFFFF` µs, `watchdog.rs:82-91`) panics Core 1 at boot → boot loop; `TEMP_READ_INTERVAL` huge freezes the control loop. All rejected on the branch (`bench/04-branch-validation.log`). Still accepted on the branch: `ENABLE_WATCHDOG=false` (see SA-1 for who can set it).
- **Profile range checks** (`1e999`, 2500 °C, negative rate, `1e30` s hold, above MAX_TEMP) and recovery now parse with `parse_runnable`: all rejected on the branch.

### Checked and OK (no finding)
- **Parsers/network input**: mutation fuzz of `profile_json::parse_profile`, `config::parse`, `api::json_get_str/_f64` — 400k inputs in a debug build (overflow checks on) → 0 panics (`bench/05-fuzz-main.log`). Non-test `unwrap`s in the control/core path are guarded; `server.rs:311,455` `receiver().unwrap()` run once at boot.
- **Whole-loop invariants** (`sa_invariants_under_random_sensor_and_commands`: 300 runs × 2000 ticks, random walk + out-of-range jumps + faults + Run/Stop/ClearError/Shutdown): relay never on in Idle/Error/Complete, never on during a faulted tick, temp > max ⇒ Error, output always in [0,100] → 0 violations (`bench/06-invariants-main.log`).
- **Time**: `embassy_time::Instant` is a u64 µs counter (no 49.7-day u32 wrap); `now_ms as i64`; `SsrSchedule` uses `saturating_sub`/`wrapping_add` on u64; no `as u32` of ms anywhere (grep). NTP steps cannot affect the control math (monotonic clock; the elapsed accumulator rejects deltas outside 0..60 s). The only `elapsed` f32 saturation (1.0 added at 2^24 s ≈ 194 days) is far past any firing.
- **Overflow with `overflow-checks=off`**: the only unbounded counters are u32 fault/stall counts at 1 Hz (136 years); no reachable arithmetic overflow found.
- **Raw register pokes** (`bench/08-ramfuncs-patched.dis`, `arm-none-eabi-objdump` of the release ELF, RAM addresses):
  - `raw_ssr_off`: `str → 0xd0000020` (SIO GPIO_OUT_CLR) and `0xd0000038` (GPIO_OE_SET), with the mask from a RAM word at `0x200000b4`.
  - `raw_watchdog_feed`: `str 0x00ffffff → 0x400d8004` (WATCHDOG LOAD).
  - Both run from RAM (flash→RAM via long thunks), so they are XIP-down safe. `SSR_PIN_MASK` defaults to GPIO15 until `build_kiln_io`, but all pool pins are driven low at boot anyway.
  - One caveat: the `panic`/`HardFault` handlers themselves are flash-resident, so a fault taken while XIP is disabled (Core 0 mid-flash-write) cannot reach `raw_ssr_off`. Covered today because Core 1 has already de-energised and parked before any write.
- **Flash handshake**: bounded on the Core 0 side (500 ms, write skipped on timeout, `request_pause` resets to IDLE). The unbounded Core 1 side is SA-5. `embassy-rp` additionally calls `pause_core1()` around the flash RAM helper (`flash.rs:945`).
- **Stack guard**: MSPLIM armed first thing on Core 0 (`main`) and on Core 1 (inside the spawn closure, banked per core), `GUARD_RESERVE=512`, disarmed in panic/HardFault handlers. ARMv8-M checks the new SP value, so a large frame cannot jump over the limit. Overflow → UsageFault(STKOF) escalates to HardFault (`stack.rs`).
- **Max-temp cutoff** runs before the PID in `KilnController::update` and in `tuning_iterate`; it is not bypassed by PID/NaN-free paths (but see SA-2/SA-4).

### Rejected ideas
- **"Drop de-energises the SSR" as a safety path**: `panic=abort` and the Core 1 task is `-> !`, so `Drop` never runs; and an embassy `Output` dropped would float the pin, not drive it low. Don't rely on it (and it is not a gap).
- **Check Content-Type on POST as the CSRF fix**: body-less POSTs (`/api/cmd/*`, `/api/reboot`) are still simple requests. Only a custom header or token closes CSRF.
- **Polling commands each sub-tick** (SA-8): saves ≤0.9 s on Stop, adds risk to the loop; P3.
- **Making the control loop faster/lighter**: not meaningful here; the control task is a 1 Hz loop with a 10 Hz sub-tick, and a 10× change would not alter any safety latency above. The latencies that matter are set by the watchdog (8 s), the fault budget (20/40 s) and the tick (1 s).
- **Replacing manual `clamp`/`abs` with `f32::clamp`/`min`/`max`** to fix NaN: `f32::clamp` panics on NaN bounds and `min/max` ignore NaN (returns the other operand → still fail-open). The explicit NaN guard in patch 01 is the correct shape.
- **USB-NCM exposure**: compiled off (`USE_USB_NCM=false`); revisit if it is re-enabled, it would be a third unauthenticated surface.

### Method & environment
- Repo `be1125e` worktree; toolchain `cargo +nightly-2026-12-04` (clippy + thumbv8m). Host tests: `cd rust && cargo +nightly-2026-12-04 test ...`. Firmware: `cd rust/kiln-firmware && export CC_thumbv8m_main_none_eabihf=/Applications/ArmGNUToolchain/15.3.rel2/arm-none-eabi/bin/arm-none-eabi-gcc && cargo +nightly-2026-12-04 build --release`; disassembly via `arm-none-eabi-objdump -d --start-address=0x20000000 ...`.
- Reproduce the gap tests on be1125e: apply patch 03, then `cargo +nightly-2026-12-04 test --no-fail-fast -p kiln-control --features mock -p kiln-app -p kiln-hal --tests -- --ignored --nocapture --test-threads=1`. Expect failures for every `#[ignore]`d test (they assert the safe behaviour; output in `bench/10-ignored-gaps-on-main.log`). Non-ignored tests (fuzz, invariants, characterisation, ramp-latency) pass.
- Branch comparison: `git diff main...fix/firmware-safety-audit -- rust | git apply` onto be1125e (applies clean), run the same tests, then `git apply -R`.
- Patches:
  - `01-nan-safe-clamp-and-cutoff.patch` — core fix plus `kiln-core/tests/sa_nan.rs` (5 tests, fail before / pass after).
  - `02-park-feed-bounded.patch` — firmware, `flash_handshake.rs` only (check + release build pass; disassembly verified).
  - `03-safety-audit-host-tests.patch` — tests only (`kiln-control/tests/sa_loop.rs`, `kiln-app/tests/{sa_input,sa_fuzz}.rs`, `kiln-hal/tests/sa_dead_bus.rs`); gap tests are `#[ignore]`d so the default suite stays green.
- Not done / limits: no on-device runs (SA-5 timing bound, SA-6 reset semantics, SA-1 browser behaviour need hardware); no authentication prototype because of the picoserve RAM budget. Worktree reverted clean; `cargo clean` run in `rust/` and `rust/kiln-firmware`; no `node_modules` created; no commits.
