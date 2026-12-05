<!-- Lane report `fw-loop`, produced 2026-12-05 against chore/deps-perf-2026-12 @ be1125e (all patches re-checked to apply on the branch head). Relative `bench/...` paths mean `../bench/fw-loop/...`; patches live in `../patches/fw-loop/`. Large artefacts (ELFs, disassembly, build logs) were not kept. -->

## Control loop performance & timing (lane CL)

### Summary
- **The "f64 soft-float" premise is already obsolete**: kiln-core/control/hal are f32 + integer-time (commits c62638b, 43d1b01). The monomorphised `Controller` for thumbv8m has **0** `__aeabi_d*`/`__adddf3` call sites and executes **0** double-precision libcalls per tick. One outer tick = **~850 instructions (~1.4 k cycles, ~9.4 µs @150 MHz)**, a publishing tick ~1.46 k insns (~16.7 µs), a 10 Hz SSR sub-tick 48 insns (~0.57 µs). Core 1 compute ≈ **16 µs/s ≈ 0.0017 % of one core** (+ ~50–60 µs/s blocking SPI at 1 MHz, computed). Making it "10x faster" is not physically meaningful (it would save ~15 µs/s).
- Counterfactual f64 build of the same code: 4 163 insns/tick (4.9x more), ≈75 µs/s ≈ 0.0075 % — also irrelevant; and the f32 port's drift vs the Python f64 goldens is **≤2.8e-3 % PID output, 1.4e-5 °C target, 1e-3 °C/h rate** (TC resolution is 0.0078 °C).
- Real wins are timing/safety latencies, not speed: **CL-1** relay stays ON up to one SSR cycle after profile COMPLETE (measured 18.9 s → 0 with a 3-line patch, zero cost in insns); **CL-2** Stop/Shutdown is only polled at the 1 Hz outer tick (worst 1000 ms, mean 500 ms → ≤ one wake, ~µs, with a patch; +1.3 KB flash).
- Doc/test drift found: AGENTS.md says replay `TOL = 1e-6`, but the replay tests already use 0.5 / 1e-1 / 1e-3 / 1e-4 (see CL-5).

### Findings (sorted by value/effort)

#### CL-1 Relay keeps heating after profile COMPLETE (locked duty runs out)
- Where: `rust/kiln-control/src/controller.rs` `iterate()` — the `if self.state.state == KilnState::Error { force_off }` block (~line 188); Complete branch ~line 128; `rust/kiln-core/src/ssr_schedule.rs:97-113` (duty latched per cycle).
- Today: on COMPLETE the PID is reset and `set_output(0.0)`, but `SsrSchedule` keeps the *locked* duty until the next cycle boundary. Only Error/Stop/Shutdown/ClearError/tuning-end call `force_off`. Measured in the sim (`cl_latency` example): hold step, PID saturated at 100 %, 20 s cycle → **relay ON 18 900 ms after the COMPLETE tick**. (The Python reference behaves the same, so this is parity, not a regression; for a normal profile that ends in cooldown the PID is already ~0, so the real-world residue is usually small, but a run that ends on a hold/ramp still gets up to a full cycle of extra heat.)
- Proposal: treat `Complete` like `Error` in that block (force the schedule and the pins off on the tick that enters COMPLETE).
- Bench / evidence: new unit test `completing_a_profile_de_energises_the_relay_immediately` — **fails on be1125e** ("relay still ON 1000 ms after COMPLETE"), passes with the patch; `cargo test --release -p kiln-control -p kiln-sim -p kiln-core` all green (kiln-core replay goldens untouched). Cost: M33 dynamic count of the tick unchanged (843 / 1463 insns before and after, `bench/m33-f32-patch01.txt`).
- Benefits: relay-ON residue after COMPLETE 18.9 s → 0 s.
- Drawbacks / risks: deviates from the reference's SSR semantics at one point (kiln-control only; no golden fixture covers `Controller`). A physically sensible change, but owner should confirm the intended behaviour; no on-device verification needed beyond a normal run to completion.
- Effort: S · Confidence: high · Priority: P1 (safety-adjacent, not covered by fix/firmware-safety-audit — checked its `kiln-control` diff: it adds force_off only for the heat-watch trip)
- Patch: ../patches/fw-loop/01-complete-force-ssr-off.patch

#### CL-2 Commands (Stop/Shutdown/ClearError…) are only read once per second
- Where: `rust/kiln-firmware/src/main.rs:~278-330` (`control_task`: `commands.try_receive()` only at the top of the outer loop; the 10 sub-tick `select(Timer, PAUSE_WAKE)` never looks at the channel).
- Today: a web Stop/Shutdown waits for the next outer tick: **worst 1000 ms, mean 500 ms** (+ nothing else; the handling itself is µs). Same in the Python reference.
- Proposal: add `commands.ready_to_receive()` to the sub-tick `select` (→ `select3`) and apply any pending command immediately through a new `Controller::apply_command()` (same `handle_command` that `iterate` runs first thing each tick; does not read the sensor, feed the watchdog or advance the PID).
- Bench / evidence: host test `stop_applied_between_ticks_de_energises_before_the_next_iterate` passes; firmware builds on nightly-2026-12-04: text **714 692 → 716 012 B (+1 320 B)**, bss unchanged (145 744). Latency is computed, not measured on-device: before = remaining time to next outer tick (0–1000 ms); after ≈ Core-0 `send` → `Signal` wake → SEV → Core-1 poll ≈ µs-scale.
- Benefits: E-stop latency 1000 ms → ~µs. Physical significance is small (1 s at a few °C/min ≈ <0.1 °C) — the value is responsiveness/UX and a tighter safety story.
- Drawbacks / risks: needs on-device test. A command wake (like the existing PAUSE_WAKE wake) consumes one sub-tick slot, so the outer period is shortened by <100 ms per command (harmless: PID uses real timestamps; could be fixed with absolute deadlines, see CL-6). RunProfile now takes effect up to 1 s earlier than before (same `current_temp` seed).
- Effort: S · Confidence: med · Priority: P2
- Patch: ../patches/fw-loop/02-apply-commands-between-ticks.patch

#### CL-3 (finding, no code) Per-tick cost on the M33 — and where 10x does/doesn't exist
- Where: whole Core-1 path (`kiln-control::Controller`, `kiln-core::*`).
- Today (measured, instruction-accurate): harness crate `m33bench` (thumbv8m.main-none-eabihf, opt-level 2, fat LTO, cgu 1 — same profile as the firmware) calling `Controller::iterate/ssr_subtick/snapshot`, executed under **Unicorn 2.1.4 with the Cortex-M33 CPU model**, instruction hook + Capstone for a simple cycle model (ALU 1, ld/st 2, taken branch 3, ldm/pop 1+N, vdiv/vsqrt 14, warm XIP cache, no wait states):

| | insns | est. cycles | µs @150 MHz | f64 counterfactual insns |
|---|---|---|---|---|
| `iterate` Running, no publish | 843–868 | ~1 410–1 450 | 9.4–9.6 | 4 163–4 372 |
| `iterate` with Status publish (every 5th) | 1 463–1 470 | ~2 510 | 16.7 | 5 145 |
| `ssr_subtick` | 48 | 85 | 0.57 | 320 |
| `snapshot`/`build_status` | 341 | 607 | 4.1 | 502 |
| ctor + 2 ticks + RunProfile | 3 284 | 5 640 | 37.6 | 7 271 |

  Per second: 1 outer + 10 sub-ticks + ⅕ publish ≈ 2 475 cycles ≈ **16.5 µs/s = 0.0017 %** of one core. f64 counterfactual ≈ 75 µs/s = 0.0075 %. Runtime-library calls per tick: 1 `__aeabi_l2f`, 1 `__aeabi_ul2f`, ~5 memcpy; **no double-precision call**. Static check: `arm-none-eabi-objdump -d` of the harness has 0 `__aeabi_d*`; in the full release ELF the 6 `dmul`/34 `dcmpge`/24 `d2f`… sites sit in Core-0 code (config/profile JSON parse, float formatting, `write_iso`) and in `control_task`'s poll only via the inlined boot-time `control_params_from` (f64 config → f32), executed once.
- Host benches (`kiln-sim/examples/cl_bench.rs`, Apple silicon, opt 3, best of 7): Pid::update 4.2 ns, TempFilter 7.8 ns (win 3), SsrSchedule::update 0.7 ns, GainSchedule 1.7 ns, TempHistory add+get_rate(600) 81.6 ns (the largest module; O(60) scans), KilnController::update 9.5 ns, **Controller::iterate 49 ns**, ssr_subtick 0.9 ns, build_status 66.7 ns. Not comparable to M33 cycles; only the relative ranking is useful.
- Context: blocking SPI at 1 MHz: 6 bytes/tick (fault reg 2 B + LTCB 4 B) ≈ 48 µs + CS/FIFO ≈ 50–60 µs — **3–4x the compute**. Embassy sleep/wake per sub-tick (alarm IRQ on Core 0 + SEV + poll) is a guess of 3–10 µs each ≈ 30–100 µs/s. Even if the XIP cache were cold on every tick (assume 280–350 distinct 8-byte lines × 30–60 cycles) that is +55–140 µs/s ≈ <0.02 %. Total Core-1 busy ≈ <0.03 %.
- Proposal: **none**. Do not spend effort on f32/f64, fixed-point or RAM-resident hot path for speed.
- Effort: — · Confidence: high on instruction counts, med on cycles (model, not silicon) · Priority: P3 (informational)
- Patch: none — measurement harness in ../bench/fw-loop/m33bench-src + m33run.py.

#### CL-4 (finding) f32 vs the Python f64 reference: actual numeric drift
- Where: `kiln-core/tests/replay_pid.rs`, `replay_rate.rs`, `replay_state.rs` (goldens from `python/kiln/*.py`).
- Evidence: temporarily printed |Δ| for every fixture row (`bench/drift-summary.txt`): PID output max **2.84e-3** (% of 0–100 range), p_term 3.7e-4, d_term 3.3e-3, i_term 1.7e-6; rate (°C/h) 1.6e-3 (rel. ~1e-7 at 1.4e4 °C/h); state target temp **1.36e-5 °C**. Physical scale: MAX31856 LSB 0.0078 °C; SSR duty resolution 100 ms/20 s = 0.5 %. All drift is ≥3 orders below anything physical. Tests reverted.
- Proposal: none for the port. (The f32 port is already done; an f64 variant is *not* desirable.)
- Priority: P3 (info). Patch: none.

#### CL-5 AGENTS.md says replay `TOL = 1e-6`; the tests are 2–5 orders looser than the actual drift
- Where: AGENTS.md "Equivalence testing"; `kiln-core/tests/replay_*.rs` consts: pid `TOL=0.5`, `I_TERM_TOL=1e-2`; state/profile/rate `1e-1`; temp_filter/tuner `1e-3`; ssr_schedule `1e-4`.
- Today: measured max drift (CL-4) is 3.3e-3 (pid) / 1e-3 (rate) / 1.4e-5 (target). The loosened tolerances were introduced by the f32 move (c62638b) and AGENTS.md was not updated; at 0.5 on `output` (0–100 %), a ±0.5 % duty bug would pass.
- Proposal: (a) fix AGENTS.md wording; (b) optionally tighten to ~3–10x the measured drift (pid output/p/d ≈ 2e-2, rate ≈ 1e-2 relative-aware, state target ≈ 1e-3). Not done here (owner asked not to loosen; tightening is safe but should be reviewed with the real fixtures on a second machine).
- Effort: S · Confidence: high · Priority: P3. Patch: none.

#### CL-6 Timing quality review (mostly design-level; numbers are computed unless stated)
- Where: `kiln-firmware/src/main.rs control_task`, `flash_handshake.rs`, embassy-rp 0.10 `time_driver.rs`/`flash.rs`/`multicore.rs`, `kiln-core/src/ssr_schedule.rs`.
- Facts established from code/ELF:
  1. **SSR resolution is fine**: `cl_ssr_quant` example, 500 cycles, sub-tick spacing 100.0/100.3/100.9 ms vs an ideal 1 ms grid: requested 33.3 % → 33.5 %, 66.7 % → 67.0 %, all other duties within 0.007 pt (`bench/ssr-quant.txt`). Max quantisation error ≈ 0.3 pt. Zero-cross SSRs make mains sync irrelevant (100 ms ≈ 5–6 mains cycles).
  2. **Timer vs Ticker drift is harmless**: each sub-tick does `Timer::after(100 ms)` so the outer period is 1000 ms + 10×(wake latency + 0.6 µs) (my estimate: +0.1–0.3 ms/s). `SsrSchedule` and PID use absolute `now_ms`/measured dt, so the schedule does not drift (CL-6 table above) and PID dt error is ~0.03 %. A `Ticker`/absolute-deadline loop would make the 1 Hz period exact; value ≈ nil, P3.
  3. **Core 1's timers are woken by a Core-0 interrupt.** The embassy-rp time driver has one alarm/one queue; `TIMER0_IRQ_0` is enabled in the NVIC of the core that ran `embassy_rp::init` (Core 0). Core 1's `Timer::after` therefore depends on Core 0 interrupt latency (long `critical_section`s on Core 0, none found besides flash ops during which Core 1 is parked) and on the shared spinlock-31 critical section. If Core 0 deadlocks inside a critical section, Core 1 stops waking and the relay stays in its last state until the **hardware watchdog** (default 8 s, fed once per outer tick) fires. An independent Core-1 time source cannot remove the shared-CS coupling → not worth it (Rejected). Core 0's panic handler already calls `raw_ssr_off`.
  4. **Flash writes / XIP**: Core 1 runs from flash. Only `park_until_idle`, `raw_watchdog_feed`, `raw_ssr_off` are RAM-resident — verified in the release ELF: all three at `0x2000_00xx`, `park_until_idle` (34 B) calls only the RAM feed, uses `stlb/ldab`. Note embassy-rp's `flash::in_ram` additionally calls `pause_core1()` → Core 1 takes `SIO_IRQ_FIFO` (embassy's handler, **flash-resident at 0x10036fa2**, 138 B) and spins in a `wfe` loop while XIP is down; it only survives if that 16-byte loop is in the XIP cache (or just stalls until the op ends — harmless). During that window the `raw_watchdog_feed` spin is pre-empted (the watchdog is protected by the LOAD=0xFFFFFF ≈ 16.8 s refill). Needs on-device confirmation; I cannot test it here. Parked relay-off time per flash op ≈ sector erase (typ. ~45 ms, up to 400 ms on W25Q-class parts) + page programs.
  5. **Watchdog placement**: fed only at the end of a clean `iterate` (1 Hz), not in sub-ticks; a wedged sub-tick loop is caught after ≤8 s (+≤1 s since last feed). After any park the counter is at ~16.8 s (raw feed writes the 24-bit max; RP2350 tick = 1 µs) so a Core-1 hang right after a park can take up to ~16.8 s to reset. Config-only suggestion: `WATCHDOG_TIMEOUT` 8 s → 2.5–3 s is safe for a loop with a 1 s feed and ≤0.5 s flash parks, which cuts worst-case relay-on-after-loop-death from ~9 s to ~4 s. `KilnConfig::default()` must equal `config.example.py`, so this is an owner decision; verify on device (no false resets under Wi-Fi + log flush load).
  6. **Fault → SSR-off latency (worst case)**: panic on either core: immediate (RAM `raw_ssr_off`). Over-temp (`MaxTempExceeded`): ≤1 s sampling + median(3) lag ≤2 s, then forced off in the same tick. Sensor fault: forced off in the tick the filter budget runs out — **1 s sampling + 20 consecutive faulted ticks (40 below 100 °C) ≈ 21 s / 41 s**, during which the PID keeps driving the relay on `last_good` (physically ~≤2 °C at full power; the sensor-liveness/heat-watch gaps are addressed on fix/firmware-safety-audit). Operator Stop: 1 s (CL-2). COMPLETE: up to one cycle (CL-1). Wedged core: watchdog.
  7. **MAX31856 strategy is already optimal**: autoconvert + non-blocking register read (no 160 ms one-shot wait). Datasheet conversion time (8-sample avg) ~300–380 ms; the 1 Hz reads return the latest finished conversion (measurement age ≤ ~0.4 s) — irrelevant vs kiln time constants. Fault status and temperature are read in two separate transactions (0x0F, then 0x0C..0x0E); registers 0x0C–0x0F are contiguous so one 4-byte burst would give a coherent fault+temperature snapshot and save ~16 µs/tick. Not worth a patch now: fix/firmware-safety-audit rewrites `max31856.rs` (+307 lines) so it would conflict — do it after that merges (P3).
  8. **On-device verification recipe** for jitter (the only way to get real jitter numbers): toggle a spare GPIO in `control_task` at each sub-tick and capture on a logic analyser, or ring-buffer `Instant::now()` deltas under the existing `stack-debug`-style feature; expected distribution: 100 ms + tens of µs, tail ≈ flash-op parks.
- Priority: P3 (information + owner decisions). Patch: none.

#### CL-7 Allocations / copies per tick (finding, no action)
- No heap anywhere on Core 1. Sizes (host `size_of`, `bench/host-bench-baseline.txt`): `Status` 320 B, `Command` 704 B (embeds `Profile` 592 B = 16 steps), `ScheduledItem` 664 B, `KilnController` 1 224 B, `Controller<Mock>` 3 920 B (the `control_task` future static is 4 064 B in .bss: `POOL` @0x2000c638), `TempHistory<60>` 496 B, `Pid` 88 B.
- Cross-core traffic: `Status` is published every 5 s (+ once on Error); `Watch::send`/`try_get` copy 320 B under a critical section (≈ 3 × 320 B memcpy per publish ≈ <1 µs per 5 s); `Command` channel depth 3 → 2.1 KB static, a command copy (704 B, ~250 cycles) only when the operator acts. `IterationOutcome` (~330 B) is returned via out-pointer each tick. Nothing worth changing; shrinking `Command` by indirection would save ≤1.4 KB of 520 KiB at the cost of `unsafe`/lifetimes.
- Priority: none.

### Rejected ideas (measured or reasoned: not worth doing)
- **Port to f32 / "kill soft-float f64"**: already done; 0 double libcalls on the control path (CL-3). An f64 build is 4.9x more instructions but still 0.0075 % CPU.
- **Fixed-point / SIMD / RAM-resident hot path for speed**: 16 µs/s total; XIP cache-cold worst case <0.02 %.
- **Remove the 2 residual `__aeabi_l2f/ul2f` (i64→f32) per tick** (`(d_ms as i32) as f32`): ~40–60 cycles ×2 per second.
- **InterruptExecutor / priorities on Core 1**: `executor-interrupt` is enabled but Core 1 hosts exactly one task (`control_task`); nothing competes for it, so priority tuning has nothing to arbitrate. The real contention is the shared timer IRQ on Core 0 (CL-6.3).
- **Raise SPI clock above 1 MHz**: saves ≤40 µs/s, adds EMI/long-wire risk.
- **Separate timer/alarm for Core 1**: shared critical-section spinlock still couples the cores.
- **Ticker for SSR accuracy**: quantisation error ≤0.3 pt independent of drift (CL-6.1).
- **Finer SSR sub-tick (e.g. 10 ms) or edge-scheduled sleeps** (sleep to next relay edge instead of 10 wakes/s): would cut 9 wakeups/s and quantisation to 1 ms, but with a 20 s cycle and ≤0.3 pt error the gain is cosmetic, and `ConfiguredSsr`'s multi-relay stagger needs the periodic `apply()` calls. Design-level P3 at most.
- **Shrinking `Command`/`Status`**: see CL-7.

### Method & environment
- Host: macOS arm64, 8 cores. Toolchain used for ALL measurements: **`cargo +nightly-2026-12-04`** (default nightly 2026-03-13 not used). Worktree on chore/deps-perf-2026-12 @ be1125e; reverted to clean (`git status` empty); `cargo clean` run in `rust/` and `rust/kiln-firmware/`; no node_modules created; scratch venv/targets under /tmp removed.
- Firmware baseline: `cd rust/kiln-firmware && CC_thumbv8m_main_none_eabihf=/Applications/ArmGNUToolchain/15.3.rel2/arm-none-eabi/bin/arm-none-eabi-gcc cargo +nightly-2026-12-04 build --release` → text 714 692 / bss 145 744 (matches the figures in the task); ELF disassembly in `bench/fw.dis.gz`; `__aeabi_*` per-function census via awk over it.
- M33 instruction counts: `bench/m33bench-src` (no_std bin: `Controller<MockSensor,MockSsr,CountingWatchdog>` with `#[no_mangle] extern "C"` entry points, linker script `link.ld`), build `cargo +nightly-2026-12-04 build --release` (profile opt 2, fat LTO, cgu 1, panic=abort), run `python m33run.py <elf>` (needs `pip install unicorn capstone`; Unicorn 2.1.4, `UC_CPU_ARM_CORTEX_M33`, FPU enabled via CPACR/FPEXC). `m33calls.py` counts runtime-library entries per tick. f64 counterfactual = the same crates with `perl -pi -e 's/\bf32\b/f64/g'` over kiln-{core,hal,control}/src (plus `_f32` literal suffixes), copy in /tmp only. **Caveats**: instruction counts are exact for the emulated model; cycle numbers are a simple model (no wait states, no real M33 pipeline/XIP effects); no physical M33 was available. qemu was not installed (15 brew deps; `-icount` would give the same instruction counts).
- Host benches / sims: patch 03 adds `kiln-sim/examples/{cl_bench,cl_latency,cl_ssr_quant}.rs`; run `cd rust && cargo +nightly-2026-12-04 run --release -p kiln-sim --example cl_bench --config 'profile.release.opt-level=3'` (workspace release is opt-level z, so override), same for `cl_latency` (CL-1 18.9 s) and `cl_ssr_quant`. Drift figures: temporarily added an `eprintln!` of |Δ| in the three replay `assert_close/close` helpers and ran `cargo test --release -p kiln-core --test replay_pid --test replay_rate --test replay_state -- --nocapture` (reverted).
- Raw outputs: ../bench/fw-loop/ (`host-bench-baseline.txt`, `m33-f32-baseline.txt`, `m33-f32-patch01.txt`, `m33-f64-counterfactual.txt`, `m33-libcalls-per-tick.txt`, `drift-summary.txt`, `ssr-quant.txt`, `size-*.txt`, `fw-build.log`).
- Patches (each `git apply --check` verified on be1125e): `01-complete-force-ssr-off.patch` (kiln-control), `02-apply-commands-between-ticks.patch` (kiln-control + kiln-firmware; firmware build verified, on-device untested), `03-bench-examples.patch` (kiln-sim examples, throw-away).
