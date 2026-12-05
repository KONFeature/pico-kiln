<!-- Lane report `fw-footprint`, produced 2026-12-05 against chore/deps-perf-2026-12 @ be1125e (all patches re-checked to apply on the branch head). Relative `bench/...` paths mean `../bench/fw-footprint/...`; patches live in `../patches/fw-footprint/`. Large artefacts (ELFs, disassembly, build logs) were not kept. -->

## Firmware footprint (FP) — flash, static RAM, stack

### Summary
- Baseline (release, nightly-2026-12-04, @be1125e): .text 413,996 + .rodata 300,240 = **698 KiB flash of 2560 KiB (27 %)**; .data+.bss 145.8 KB; Core-0 stack region = 0x20080000 − `_stack_end` 0x200239f0 = **369.5 KiB**. Flash is not a constraint; RAM/stack is the only axis that matters, and "10x lighter" is not physically meaningful: 225.7 KiB (32 %) of the image is the CYW43 blob, which is already in XIP flash with 0 RAM.
- Top wins (combined patch 04, 3 one-line-class edits): flash **−35.9 KiB** (text −26.5 K, rodata −9.7 K), .bss **−5.7 KiB** (stack region 369.5 → 375.2 KiB), no stack-frame change (web chain 131,072 B and control chain ~5.6 KB identical before/after). The log level cap alone is −34 KiB flash.
- Stack: static lower bound of the deepest direct-call chain in the web task is 128 KiB at -O2, so the ~271 KiB runtime peak measured on the old picoserve is NOT reproduced statically. picoserve 0.21 is **still not measured on device**. Do not ship any opt-level change before running a `stack-debug` image.
- Doc staleness: a `web_task` pool slot is now **21,016 B** (nm), not "~84 KB". Re-enabling USB-NCM costs roughly 45 KB, not 84 KB+ (see FP-5).

### Findings (sorted by value/effort)

#### FP-1 Statically cap the `log` facade at `info` in release
- Where: `rust/kiln-firmware/Cargo.toml:21` (`log = "0.4"`). The runtime filter is `kiln-app/src/logging.rs:200-264` (`LOG_LEVEL` → `set_max_level`). `log` features unify across the tree, so this also strips embassy-rp, embassy-net, cyw43 and picoserve (all built with their `log` feature) at compile time.
- Today: every `debug!`/`trace!` in the deps is compiled, with its format strings and `core::fmt` glue, then dropped at runtime by `log::max_level()`. The kiln code has only 8 `debug!/trace!` sites; the weight is in the deps.
- Proposal: `log = { version = "0.4", features = ["release_max_level_info"] }`.
- Bench: `cd rust/kiln-firmware && ../bench/fw-footprint/m.sh <name>` (release build, `cargo +nightly-2026-12-04`, then `arm-none-eabi-size -A`), one level per build:

  | build | .text | .rodata | .bss | flash vs base |
  |---|---|---|---|---|
  | base | 413,996 | 300,240 | 145,672 | – |
  | `release_max_level_debug` (trace only) | 404,476 | 298,312 | 145,672 | −11.4 KiB |
  | `release_max_level_info` | 389,420 | 290,768 | 145,672 | **−33.8 KiB** |
  | `release_max_level_warn` | 386,804 | 290,284 | 145,672 | −36.4 KiB |

  `warn` gains only 2.6 KiB over `info` and would hide boot/net info lines from `/api/logs`, so `info` is the right knee.
- Benefits: −33.8 KiB flash. Also less format work on the cyw43 hot path, since the runner's `debug!`s vanish.
- Drawbacks / risks: `LOG_LEVEL=debug` in `config.json` stops producing debug lines in release images. Today that only yields cyw43/embassy debug chatter and 8 kiln `debug!`s. If debug is wanted for field diagnosis, put the feature behind a Cargo feature that the stack-debug image disables. No equivalence-test or safety impact (host crates untouched). Behaviour is otherwise identical, so a device boot-smoke test is enough.
- Effort: S · Confidence: high · Priority: P2
- Patch: `../patches/fw-footprint/01-log-release-max-level-info.patch`

#### FP-2 Drop the cyw43 `firmware-logs` feature
- Where: `rust/kiln-firmware/Cargo.toml:49` (`features = ["firmware-logs", "log"]`), vendored `vendor/cyw43/src/runner.rs:92,387-440`.
- Today: with the feature on, **every iteration of `Runner::run`** does an extra backplane read of the WLAN firmware console struct over PIO-SPI (`log_read`, `runner.rs:458`) and keeps a 256 B line buffer plus a 1 KiB `[u8; 0x400]` stack buffer. The output goes only to `debug!("LOGS: …")`, which is already dead at the default `info` level.
- Proposal: `features = ["log"]`.
- Bench: same method. .text 413,996 → 411,700 (−2.2 KiB), .rodata −256 B, **.bss −800 B**. Runtime saving: one SPI/PIO transaction per cyw43 loop, not measured on device.
- Benefits: −2.5 KiB flash, −0.8 KiB RAM, less SPI traffic in the radio task. Almost free.
- Drawbacks / risks: loses WLAN firmware console lines (only visible at `debug`). Re-enable when chasing a WiFi problem. Zero control-path or test impact.
- Effort: S · Confidence: high · Priority: P3
- Patch: `../patches/fw-footprint/02-cyw43-drop-firmware-logs.patch`

#### FP-3 `dhcp_server_task` pool_size follows `USE_USB_NCM`
- Where: `rust/kiln-firmware/src/dhcp.rs:19` (`pool_size = 2`), `main.rs:431` (`const USE_USB_NCM: bool = false`, local to `core0_main`).
- Today: `nm -S`: `dhcp_server_task::POOL` = 10,128 B (2 × 5,064 B, `DhcpServer<4,1>` + future). With USB-NCM off, a DHCP server only runs on the fallback SoftAP (unconfigured boot), so slot 2 is dead `.bss`.
- Proposal: hoist `USE_USB_NCM` to a module-level `pub(crate) const` and write `pool_size = if crate::USE_USB_NCM { 2 } else { 1 }`. Re-enabling USB later restores the second slot automatically.
- Bench: `.bss` 145,672 → 140,608 = **−5,064 B**. Text −16 B. Stack region +4.9 KiB.
- Benefits: −4.9 KiB RAM, no feature loss.
- Drawbacks / risks: if someone starts a second DHCP server without the flag, `spawn` fails and the existing `.unwrap()` panics at boot. That is loud and caught at boot, and the panic handler de-energises the SSR. No control impact.
- Effort: S · Confidence: high · Priority: P3
- Patch: `../patches/fw-footprint/03-dhcp-pool-follows-usb-flag.patch`

#### FP-4 Combined result of FP-1+2+3 (and the resulting headroom)
- Bench: `bench/m3.sh combo` (with `-Zemit-stack-sizes`, which does not change codegen: base sizes were identical). .text 387,468 / .rodata 290,576 / .bss 139,808.
- Flash: **−35.9 KiB** (698.0 → 662.1 KiB). Static RAM: **−5.7 KiB**. `_stack_end` 0x200239f0 → 0x20022308, so the Core-0 stack region goes **378,384 → 384,248 B (369.5 → 375.2 KiB)**.
- Stack impact: none. The web chain stays at 131,072 B and the control chain at 5,576 B (vs 5,584 B), per `bench/cg-combo.txt` vs `cg-o2.txt`.
- All three patches apply cleanly on be1125e (`git apply --check` run for 01-04). Patch: `../patches/fw-footprint/04-combined-01-02-03.patch`.
- Priority P2, effort S.

#### FP-5 Refresh the stale "~84 KB per worker / 249 KB peak" numbers and re-measure on device (design-level)
- Where: comments at `rust/kiln-app/src/server.rs:64-77`, `rust/kiln-firmware/src/main.rs:424-430`, `rust/PICOSERVE_RAM.md` tables, `kiln-firmware/Cargo.toml:93-100`.
- Today: after picoserve 0.21, `nm -S` shows `web_task::POOL` = **21,016 B**, i.e. the future is ~4x smaller than the doc's 84 KiB, while the poll frame chain is on the stack. Static chain (direct calls only, from -Zemit-stack-sizes plus an objdump call graph, `bench/cg.py`): Router `handle_request` closure 48,104 + `call_method_handler` 34,608 + handler closure 15,944 + `ApiResponse::write_to` 27,584 + `respond` 4,240 + misc ≈ **128 KiB**. The old runtime peak was 271 KiB, so either indirect/ISR/executor frames add a lot or 0.21 improved the peak. Only the device can say.
- Proposal: flash `compile.sh --debug` (the `stack-debug` image), exercise every endpoint (esp. `/api/logs`, which has the 27 KB `logs_snapshot` frame, file PUT/GET, `files_list`) and read the high-water log. Then update the docs. If the peak is ≲150 KiB of 375 KiB, re-enabling USB-NCM (~21 KB web worker + ~12 KB NCM net state + 5 KB DHCP + sockets ≈ 40-45 KB) becomes affordable.
- Benefits: replaces three contradictory numbers with a measured one; removes the justification for the knife-edge posture.
- Drawbacks / risks: needs hardware. Effort S · Confidence med · Priority P1 (it gates the safety posture of every other stack-related choice).
- Patch: none — design-level.

### Findings on the largest static RAM owners (no change proposed, with numbers)
`.bss` 145,672 B (base) by symbol (`nm -S --size-sort`): `web_task::POOL` 21,016 · `flash_flush_task::POOL` 16,624 (holds an 8 KiB CSV scratch + 8 KiB diag buffer in the future) · `CORE1_STACK` 16,416 · `core0_main::POOL` 12,888 · cyw43 `State` 12,696 (8 × 1514 MTU buffers, fixed by cyw43) · `dhcp_server_task::POOL` 10,128 · littlefs `STORAGE` 8,212 (upload staging) · `LOG_RING` 8,208 · `CSV_PENDING` 8,200 · cyw43_task POOL 5,224 · `FLASH_LOG_CHANNEL` + `LOG_CHANNEL` 4,256 each · control_task POOL 4,064 · STA net `RES` 3,128 · AP `RES` 2,776 · `COMMANDS` 2,088. All of the rest is under 1.3 KiB.
Reasoned verdicts: the 8 KiB CSV/diag batch buffers are load-bearing for SSR flush cadence (PICOSERVE_RAM.md §2). `CORE1_STACK` 16 KiB must not shrink: the static control chain is 5.6 KB, and the runtime high-water from the older build (7,188 B) is already under half. Channel depths (32 × 128 B lines) could lose ~4 KiB but risk dropping boot-burst lines for a gain that does not change anything while the stack region is 375 KiB.

### Rejected ideas (measured or reasoned)
- **opt-level `s`/`z`/`3` (flash −100 KiB for `s`)**: not worth it. Flash is 27 % used. Measured (`m3.sh o{3,s,z}`, `-Zemit-stack-sizes`, call-graph script):

  | opt | .text | .rodata | .bss | web chain (static) | control chain (static) | biggest executor poll |
  |---|---|---|---|---|---|---|
  | 2 (shipped) | 413,996 | 300,240 | 145,672 | 131,072 | 5,584 | 8,024 |
  | 3 | 450,972 | 300,168 | 145,648 | 131,088 | 4,328 | 8,016 |
  | s | 309,588 | 303,548 | 145,680 | 91,360 | 7,696 | 8,816 |
  | z | 264,504 | 307,540 | 145,664 | 87,168 | 7,896 | **33,496** |

  Per-function max frame also falls at s/z (48,104 → 30,400), which looks "safe", but that disagrees with the device-verified history (z overflowed at >161 KiB), so my call-graph (direct calls only, no vtables or ISRs) cannot be trusted to rank opt-levels. Opt 3 costs +37 KiB flash for no stack gain. `s` raises the Core-1 control chain 5.6 → 7.7 KB (Core 1 has 16 KiB). Recommendation: stay at 2; do not move to s/z without the on-device `stack-debug` high-water of that exact build.
- **panic=abort / overflow-checks**: already minimal (target default panic=abort, release overflow-checks off); nothing to gain. lto="fat"/codegen-units=1 already set.
- **`-Zlocation-detail=none`**: −24.4 KiB flash (text −5.1 K, rodata −19.3 K; 111 path strings ≈ 10.7 KB plus Location structs) but it destroys the file:line the panic handler stashes in `FAULT_MARKER` (`main.rs:667`), which is the field crash diagnostic. Not worth it.
- **`-Zfmt-debug=none`**: −19.7 KiB, but turns every `{:?}`/derive(Debug) into empty output (4 `{:?}` sites in app code plus cyw43/leasehund panics). Not worth the diagnostic loss. (Debug impls total only 10.9 KiB across 32 retained symbols.)
- **defmt / fewer `{:?}`**: the Debug cost is 10.9 KiB retained and float formatting 21.5 KiB (flt2dec) + 16.2 KiB (float parse) + 19.7 KiB other `core::fmt`. Float Display is needed for JSON/CSV parity with Python, and replacing it risks the golden tests (TOL 1e-6). A defmt migration would replace the `/api/logs` text pipeline. Neither is justified by a flash number that is <1.5 % of the region.
- **Precompress `static/*.html`**: index 3,955 → 1,318 B gz, tuning 8,425 → 2,607 B gz (−8.5 KiB flash, 0.3 % of the region). Requires a build-time gzip step, `Content-Encoding` plumbing in `platform.rs:802`, and breaks "tiny fallback page that always works". Not worth it.
- **cyw43 firmware/CLM placement**: the 231,080 B blob is already `.rodata` in XIP flash (no RAM copy, no relocation); nothing to place better. The alternative of keeping it in the littlefs region would cost flash-read RAM during `init`.
- **embassy-net features**: `dns` is used (`platform.rs:1874` `dns_query("pool.ntp.org")`), `udp` (NTP + DHCP server), `tcp`, `dhcpv4`, `medium-ethernet` all in use; `sntpc` is already `default-features = false`. embassy-net is 5.4 KiB and smoltcp 16.4 KiB total. Nothing to disable.
- **Duplicate crates (`cargo tree -d -e normal --target thumbv8m.main-none-eabihf`)**: heapless 0.8/0.9, embedded-io(-async) 0.6/0.7, embedded-hal 0.2/1.0, nb, bitflags, rand_core, serde, syn (proc-macro only). `cargo bloat --crates` attributes only 2.7 KiB to all of heapless, 262 B to `log`, 2.2 KiB to leasehund. No meaningful flash left to recover.
- **cargo-bloat crate view** (`bench/bloat-crates.txt`, .text 404 KiB): embassy_executor 73 KiB (task poll bodies inlined, so mostly app code), core/"std" 65 KiB, picoserve 55 KiB, kiln_app 55 KiB, kiln_firmware 48 KiB, cyw43 36 KiB, smoltcp 16 KiB. Largest single symbols are generic picoserve routing closures (≤22 KiB) and task polls (≤16 KiB). Nothing to cut without re-architecting the router, which PICOSERVE_RAM.md showed does not move RAM.
- **Core 1 stack into the 8 KiB scratch banks SRAM8/9**: banks are 4 KiB each, Core 1 needs 16 KiB, and memory.x would need new regions. No.

### Method & environment
- Worktree `chore/deps-perf-2026-12 @ be1125e`, host Apple Silicon. Firmware built from `rust/kiln-firmware` with `cargo +nightly-2026-12-04 build --release` (profile opt 2 / fat LTO / cgu 1 / default panic=abort), `CC_thumbv8m_main_none_eabihf=/Applications/ArmGNUToolchain/15.3.rel2/arm-none-eabi/bin/arm-none-eabi-gcc`. Sizes: `arm-none-eabi-size -A`; symbols: `arm-none-eabi-nm -S --size-sort`; crate share: `cargo +nightly-2026-12-04 bloat --release --crates`. Baseline matches the commit message (714,692 B text+rodata on this nightly would be 413,996 + 300,240 = 714,236 + vector/start blocks; within 0.1 %).
- Stack sizes: `RUSTFLAGS="-C link-arg=-Tlink.x -C link-arg=--nmagic -Zemit-stack-sizes"` (RUSTFLAGS env replaces the `.cargo/config.toml` rustflags, so those link args must be repeated) → `objcopy --dump-section .stack_sizes` → `bench/ss.py`; deepest direct-call chain via `objdump -d` in `bench/cg.py <elf> <ss.bin>`. It is a **lower bound** (indirect calls, ISR frames and the executor vtable are not followed) and is only used for relative comparison.
- Reproduce a variant: `bench/m.sh <name>` (sizes only) or `EXTRA="-Z…" bench/m3.sh <name>` (+ stack sizes); opt-level variants via `CARGO_PROFILE_RELEASE_OPT_LEVEL=s bench/m2.sh os`. Raw logs, size files, ELFs, nm dumps and call-graph output are in `../bench/fw-footprint/`.
- Not measured: on-device behaviour (no hardware), runtime CPU, the real Core-0 peak with picoserve 0.21. Nothing here touches the python/ tree, golden fixtures or kiln-core; no host tests were run because no host crate changed.
- Housekeeping: free disk stayed ≥15 GiB; `cargo clean` was run in `rust/kiln-firmware` (1.2 GiB freed); no node_modules were created; worktree reverted to clean (`git status` empty); nothing committed or staged. I briefly used a second target dir (`target-ss`) for the first stack-size build and deleted it.
