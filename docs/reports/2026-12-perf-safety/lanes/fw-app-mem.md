<!-- Lane report `fw-app-mem`, produced 2026-12-05 against chore/deps-perf-2026-12 @ be1125e (all patches re-checked to apply on the branch head). Relative `bench/...` paths mean `../bench/fw-app-mem/...`; patches live in `../patches/fw-app-mem/`. Large artefacts (ELFs, disassembly, build logs) were not kept. -->

## Core-0 app: memory management, I/O & API responsiveness (lane AM)

### Summary
- Measured wins are small and honest. A "10x lighter/faster" claim is not physically meaningful here: Core 0 runs at about 0.3 % average load (see the load table), and every Core-0 hot path I benched costs well under 1 ms per request.
- **AM-1** (`03-csv-flush-no-scratch.patch`) removes an 8 KiB CSV scratch copy in the flusher: `.bss` 145,744 → 137,552 B (−8,192 B, −5.6 %), `.text` −56 B.
- **AM-2** is a measured correction: the picoserve 0.21 web worker is **21,016 B** (`web_task::POOL`), not the "~84 KB" the docs and comments still state. A second worker costs +21.4 KB `.bss` (`02-two-web-workers.patch`). Whether the stack still fits needs an on-device `--debug` high-water read.
- **AM-3** (`04-upload-guard-before-stream.patch`) closes a hostile-PUT hole: a rejected PUT mid-firing still triggers an SSR-pausing flash window, and a bad-name PUT stages up to 500 KB to flash. It adds a host test (`cargo test -p kiln-app`: 84 pass) and adds 292 B `.text` / 0 B `.bss`.
- **Polling:** status polling is about 0.2–0.5 req/s, roughly 150–360 B/s. Compact JSON, ETag, gzip or SSE would save nothing meaningful, and SSE or long-poll is infeasible with one worker. The only polling worth changing is `/api/logs`, which re-sends the whole 8 KiB ring every 3 s (about 2.7 KB/s).

### Findings, sorted by value/effort

#### AM-1 Drop the 8 KiB `csv_scratch` copy in `flash_flush_task`
- Where: `rust/kiln-app/src/logging.rs`: `csv_take_into` (~L165), `flush_all` (~L250), the `csv_scratch` local in `flash_flush_task`.
- Today:
  - Every flush copies `CSV_PENDING` (8 KiB) into a second 8 KiB `String` inside the task future, then writes it.
  - `nm`: `flash_flush_task::POOL` = 0x40f0 = 16,624 B.
  - The copy is redundant. `flush_all` is fully synchronous, and `CSV_PENDING` is a `ThreadModeRawMutex` that only Core-0 tasks touch, so the CSV task cannot push while the borrow is held.
- Proposal: write straight from `CSV_PENDING.borrow()` inside the lock and clear it on success. The retry-on-failure semantics are unchanged: rows are kept if `write_batch` fails.
- Bench / evidence: `cd rust/kiln-firmware && CC_thumbv8m_main_none_eabihf=<arm gcc> cargo +nightly-2026-12-04 build --release --offline`, then `arm-none-eabi-size`.

  | Metric | Before | After |
  |---|---|---|
  | `.bss` | 145,744 B | 137,552 B (−8,192 B) |
  | `.text` | 714,692 B | 714,636 B (−56 B) |
  | `flash_flush_task::POOL` | 16,624 B | 8,432 B |

  Log: `bench/am-csv-scratch-size.txt`.
- Benefits:
  - 8 KiB more room for the Core-0 stack region.
  - One fewer 8 KiB memcpy per flush (every 120 s). Negligible CPU.
- Drawbacks / risks:
  - A `RefCell` borrow plus the mutex are held across a roughly 100 ms flash write. Safe because nothing else can run on the executor, but a future `.await` inside `flush_all` would break that invariant.
  - `logging.rs` is embassy-only, so there is no host test, and the golden-equivalence tests are unaffected. It needs an on-device smoke test: run a firing, then check the CSV rows and the recovery tail.
  - The audit branch does not touch `logging.rs`, so no overlap.
- Effort: S · Confidence: high on size, med on behavior (not device-run) · Priority: P2
- Patch: `../patches/fw-app-mem/03-csv-flush-no-scratch.patch`

#### AM-2 Stale RAM-per-worker numbers; one worker means a second client is refused, not queued
- Where: `kiln-app/src/api.rs:16-32` (the `MAX_CONCURRENT_CONNECTIONS` comment), `server.rs:61-77`, `PICOSERVE_RAM.md`, `web/src/lib/pico/hooks.ts:89` ("2-connection-limited").
- Today:
  - **RAM per connection:** the docs say about 84 KB per worker. The baseline ELF (picoserve 0.21, nightly-2026-12-04) has `web_task::POOL` = 0x5218 = 21,016 B. That includes the 1 KiB rx, 1 KiB tx and 2 KiB http buffers.
  - **Worker count:** one worker, with `keep_connection_alive()` and a 1 s `persistent_start_read_request`.
  - **No accept backlog (reasoning, not verified on device):** embassy-net/smoltcp has one `TcpSocket` per worker and `NET_SOCKETS = pool + 3` leaves no spare listener. The comment's "queue in the TCP backlog" is probably wrong. A browser's parallel requests, or the browser plus the Tauri monitor, would likely get RST or connection-refused while the single worker is busy or idling in keep-alive (up to 1 s).
  - The web client does not serialise requests: no queue or concurrency limit in `client.ts`/`hooks.ts`, and React Query fires several queries at once.
- Proposal:
  - Raise `MAX_CONCURRENT_CONNECTIONS` to 2 and fix the stale comments. The patch does exactly that.
  - Complementary and zero-risk: serialise requests client-side (concurrency 1 in `PicoAPIClient.request`).
- Bench / evidence: the same build with `MAX_CONCURRENT_CONNECTIONS = 2`.

  | Metric | 1 worker | 2 workers |
  |---|---|---|
  | `.bss` | 145,744 B | 167,112 B (+21,368 B) |
  | `.text` | 714,692 B | 715,028 B (+336 B) |
  | `web_task::POOL` | 21,016 B | 42,032 B |

  Log: `bench/am-pool2-size.txt`.
- Benefits: a keep-alive tab and the Tauri monitor can coexist.
- Drawbacks / risks:
  - The stack region shrinks by about 21 KB. The old stack peak was 271 KB of 331 KB, measured on picoserve 0.20; **it has not been re-measured on 0.21.** `Cargo.toml` itself says "NOT yet re-measured on device".
  - The poll stack does not scale with workers, because a single executor polls one worker at a time. Only `.bss` does.
  - **Must flash `compile.sh --debug` and read the high-water log before landing.** I could not do this.
  - The refused-SYN behavior is inferred from smoltcp semantics and needs a two-client test on hardware.
- Effort: S (code), M (device verification) · Confidence: high on the numbers, med on the refusal behavior · Priority: P2
- Patch: `../patches/fw-app-mem/02-two-web-workers.patch`

#### AM-3 Upload: validate the target before staging, and don't SSR-pause on a rejected PUT
- Where: `server.rs`, `file_put` (the `Err(resp) => { upload_abort(); … }` arm) and `Upload::from_request`.
- Today:
  - **Hole 1:** `Upload::from_request` refuses to stream when the kiln is not IDLE, precisely to avoid SSR chatter. But `file_put` then calls `file_guard`, which fails with 403, and runs `upload_abort()` unconditionally.
    - `upload_abort` is `with_flash_paused(mount + remove(upload.tmp))`. Each hostile PUT mid-firing therefore forces a flash-pause handshake: Core 1 de-energises the SSR and parks.
    - Modelled cost: about 1.3–2 ms per request (mount = 99 reads / 25 KB).
    - The device has no auth (CORS `*`, open reboot and stop), so this is a trivially reachable duty-cycle nuisance. Severity is low.
  - **Hole 2:** the extractor runs before the handler's `file_guard`. `PUT /api/files/profiles/.bad` or `/api/files/bogus/x` streams the whole body, up to 500 KB, through `upload_begin` and 8 KiB flushes before the 400.
    - In my littlefs model, a 500 KB upload is 188 erases, 61 flush windows and about 9.6 s of flash time (typical; datasheet-based, see Method).
    - Worst single 8 KiB window: 4 erases, about 200 ms typical and about 1.7 s worst-case.
    - This is wasted wear and executor stalls for a request that is always rejected.
- Proposal:
  - New pure fn `api::upload_target_valid(encoded_path)`, host-tested. The extractor checks it and returns a new `UploadOutcome::BadTarget` before any flash touch.
  - `file_put` aborts only when `outcome` is `Ok(_)` (the only state that leaves a scratch file).
- Bench / evidence: `cargo test -p kiln-app` passes 84 tests, including the new `upload_target_checks_dir_and_name`. The firmware release build gives `.text` 714,984 B (+292 B) and `.bss` unchanged.
- Benefits: no flash window or SSR pause for rejected PUTs, and no wasted wear on bad targets.
- Drawbacks / risks:
  - The check is on the percent-encoded path. It is stricter, but `%` is already outside the allowlist, so no valid name changes.
  - It assumes `RequestParts::path()` is the full request path, which I confirmed from picoserve 0.21's source.
  - The path is not device-tested. Run a PUT with a good name, a bad name, and mid-firing.
  - **Overlap:** `fix/firmware-safety-audit` rewrites the `file_put` arm for profile validation (`validate_profile_upload` plus `upload_abort`). Expect a textual conflict in the same arm. The profile-content check ("profile range checks") is addressed on fix/firmware-safety-audit; this finding is only about target validation and abort gating.
- Effort: S · Confidence: high on logic, med on device · Priority: P2
- Patch: `../patches/fw-app-mem/04-upload-guard-before-stream.patch`

#### AM-4 `GET /api/files/{dir}` silently truncates the listing at about 19–25 entries
- Where: `server.rs`: `FILE_LIST_ARENA = 2048`, `FILE_LIST_MAX = 48`, `collect_file_list`.
- Today (arithmetic from the exact JSON format, no device run): one log entry is 86 B for a 14-char profile name and 105 B for a 30-char name.
  - The 2 KiB arena holds 19–25 log entries. The nominal cap of 48 is unreachable for logs.
  - Excess entries are dropped with no indicator, and `count` equals the shown count. The retention prune scans up to 32 logs, so the UI can hide files it could otherwise delete.
  - Short, aborted or tuning logs are small, so more than 20 files is plausible on 1.5 MB.
- Proposal (design-level; not prototyped): page the directory scan (`list_page(dir, start, &mut [Entry; 8])`) and stream chunks without an arena, or add `"truncated":true`. Raising the arena costs `.bss` 1:1, so paging is the better route.
- Benefits: correctness of the file manager. Paging would also free the 2 KiB arena.
- Drawbacks / risks: one mount per page, about 2.6 ms each in my model; fine.
- Effort: M · Confidence: med-high · Priority: P3
- Patch: none (design-level)

#### AM-5 `/api/logs` re-sends the whole 8 KiB ring every poll
- Where: `logging.rs`: `RingSnapshot`, `logs_snapshot`, `RING_CAP = 8192`. Client: `useLiveLogs`, 3 s default.
- Today: about 8.1 KB per poll, about 2.7 KB/s while the log tab is open. That is 17× the status traffic in RUNNING, and it holds the single worker for roughly 8 chunk round trips per poll. Server cost is small: the `Ring::snapshot` host bench gives 4.8 µs per 8 KiB, about 0.5 ms on-device (estimate), once per 3 s.
- Proposal: a monotonic byte counter in `Ring`. `GET /api/logs?since=N` returns only the new whole lines plus an `X-Log-Seq` header. The client falls back to a full snapshot when its `N` is older than the ring.
- Evidence: the 8,134 B snapshot is from `bench/ringbench.txt`. The steady-state log rate is a few lines per minute at INFO, so the incremental reply would be about 0–200 B per poll, a reduction of more than 95 % in bytes. That is an estimate; I did not measure the real log rate.
- Benefits: lower worker occupancy, so fewer status polls blocked behind a log poll.
- Drawbacks / risks: touches `kiln-log` (host-testable), the web client, and the API contract. Absolute CPU savings are tiny.
- Effort: M · Confidence: med · Priority: P3
- Patch: none (design-level)

#### AM-6 Measurement: flash write pattern, wear, stalls (no change recommended except a decision)
Method: the same `littlefs2` 0.8.1 and geometry as `platform.rs` (4 KiB block × 384, 256 B cache/read/prog, lookahead 4 words, block_cycles 500) over an instrumented RAM device. It counts erases, programs and reads per op. Source and raw output: `bench/lfsbench/`, `bench/lfsbench.txt`. **Timings are datasheet-based estimates, NOT device measurements.** I assumed W25Q32 sector erase 45 ms typ / 400 ms max, page program 0.4 / 3 ms, and XIP reads at about 20 MB/s.

| Operation | Erases | Reads | Est. Core-0 stall (typ / worst) |
|---|---|---|---|
| mount + unmount | 0 | 99 reads / 25 KB | 1.3 ms |
| `read_chunk` 1 KiB (mount+open+seek+read) | 0 | 137 reads / 35 KB | 1.8 ms |
| `available_bytes` (full traverse) | 0 | 86 KB | 4.3 ms |
| `for_each` over 6 entries | 0 | 53 KB | 2.6 ms |
| steady CSV+diag flush, 120 s (4 rows + about 1 KB diag, one mount) | 2 | 110 KB | about 106 ms / about 890 ms |
| `write_config` | 1 | 125 KB | 54 / 427 ms |
| `write_active_run` | 0 | 45 KB | 3.5 ms |
| 8 KiB upload flush (worst window) | 4 | 188 KB | about 203 / 1,711 ms |
| prune of 3 files (batched) | 0 | 66 KB | 4.5 ms |

- **Write amplification:**
  - A 12 h firing at the 120 s flush cadence does 360 flushes, 880 erases and 2.2 MB of programmed bytes, to persist about 105 KB of CSV rows plus about 360 KB of diag (modelled at 1 KB per flush, my assumption), so about 4.8× the payload. Every flush re-copies each appended file's partial tail block (littlefs copy-on-append), which is why each flush costs one erase per file. Reads are about 110 KB per flush.
  - It touches 192 of 384 blocks. The hottest block takes at most 49 erases per firing in a fresh FS, and littlefs relocates metadata every 500 cycles.
  - Even at 3 erases per block per firing, a 100k-cycle part lasts tens of thousands of firings. **Wear is not a concern.**
- **Flush interval trade-off (owner decision):**

  | Flush interval | Erases per 12 h firing | Rows lost on power cut | SSR-pause duty (about 100 ms per flush) |
  |---|---|---|---|
  | 120 s (today) | 880 | up to 4 | 0.08 % |
  | 30 s | 3,156 (3.6×) | up to 1 | 0.33 % |
  | 10 s | 9,369 | 0 or 1 | 1 % |

  Recovery resumes from the last flushed row's elapsed time, so today up to about 150 s of program position can be stale (120 s of unflushed rows plus the 30 s logging interval). Cutting the flush to 30 s is cheap on wear but quadruples SSR pauses. For a kiln with a minutes-long thermal constant either is harmless; I would not change it without a reason. Priority P3.
- **Power-loss consistency:** every write is `write + sync` in one mount, and config / `active_run` use tmp + rename. littlefs commits atomically at `sync`, so a torn row cannot appear. The data loss is only the unflushed RAM window above.
- **Mount per operation:** 1.3 ms, but it happens once per roughly 120 s during a firing. A persistent mount would save about 0.001 % CPU, so it is not worth doing.
- **Recovery file write frequency:** the `active_run` pointer is written once at run start and removed at the end (about 4 ms in total).
- **Other executor blockers (estimates):**
  - **LCD:** a render is 2 rows × (1 command + 16 data) × 2 nibbles × 3 one-byte blocking I²C writes = 204 transactions. At 100 kHz that is about 40 ms every 5 s (about 0.8 % of Core 0, non-yielding). Batching the three nibble bytes into one write would roughly halve it; not worth it, because Core 1 is independent.
  - **Flash stalls:** every flash write is a blocking busy-wait on Core 0 plus an SSR pause, because XIP is off. `request_pause` can spin for up to 500 ms (`PARK_TIMEOUT`) if Core 1 is wedged.

#### AM-7 Request-path measurements (host bench; the 'status JSON built how many times' answer)
Bench: `cargo +nightly-2026-12-04 run --release -p kiln-app --example bench_am`, using a temporary example (patch 01). Raw output: `bench/host-json-csv.txt`. ns are on an Apple-silicon host; the on-device estimate is a rough ×50–100 (M33 @150 MHz), labelled as an estimate.

| Builder | Bytes | Host ns/op |
|---|---|---|
| `write_status_json` idle | 361 | 775 |
| `write_status_json` running | 530 | 5,390 |
| `write_status_json` error | 606 | 5,950 |
| `write_status_json` tuning | 461 | 3,805 |
| `write_scheduled_endpoint` | 132 | 1,142 |
| `KilnConfig::write_json` | 996 | 5,969 |
| `config::parse` (full body) | 996 | 10,926 |
| `csv::write_row` | 72 | 1,023 |
| `Status` copy (`Watch::try_get`) | 320 | 12 |

- The status JSON is built **once per request**, in `ApiResponse::write_to`, from one `Watch::try_get` copy (320 B). There is no pre-encode cache. It is rendered into a 2 KiB stack `String` and then written to the socket (1 KiB tx buffer). The on-device cost is about 0.3–0.5 ms, an estimate.
- **Not worth optimising:** at 0.2 req/s that is about 0.01 % CPU. The `fmt` float formatting dominates.
- **CORS header cost:** a response carries about 211 B of headers (status line, Content-Type, Content-Length, three CORS lines), of which the three CORS lines are about 106 B (`Allow-Methods` and `Allow-Headers` are only meaningful on OPTIONS responses). Trimming them would save about 13 % of a status response. Not worth the contract risk.
- **Request body limit:** `JsonBody` (`MAX_JSON_BODY` 2048) is capped by picoserve at 2048 minus request line and headers, because the body shares `http_buffer`. Browser headers of about 600 B (estimate) leave about 1.4 KB. The web app sends sparse patches, so this is fine today. A hand-built full-config POST (default 996 B; a maxed one about 1.5 KB) could get a spurious 413. Low priority.

#### AM-8 Web <-> firmware polling contract: request rate × bytes
Intervals come from `hooks.ts` and `web/src-tauri/src/monitor/mod.rs`. The Tauri monitor uses the same intervals and is the single poller there. Response size = measured body + about 211 B of headers.

| State / poll | Interval | Bytes per poll (response) | Throughput |
|---|---|---|---|
| status IDLE / COMPLETE | 30 s | 361 + 211 = 572 | about 19 B/s |
| status RUNNING | 5 s | 530 + 211 = 741 | about 150 B/s |
| status TUNING | 2 s | 461 + 211 = 672 | about 340 B/s |
| status ERROR | 15 s | 606 + 211 = 817 | about 55 B/s |
| `/api/logs` (tab open) | 3 s | 8,134 + about 200 | **about 2.8 KB/s** |
| config / file list | 10–30 s | 1–2 KB | negligible |

- **Compact status endpoint:** saves about 400 B per 5 s = 80 B/s. Not meaningful.
- **ETag / 304:** `timestamp` and `current_temp` change every tick, so the hit rate is about 0 in RUNNING.
- **gzip:** saves about 250 B of 740 B on a rarely polled endpoint. It would add code and CPU for nothing.
- **SSE / long-poll:** infeasible with one worker, since it would monopolise the only connection and starve everything else. It would need at least 2–3 workers and fits poorly with the RAM budget.
- **Conclusion:** do not rework the status contract. The only polling change with a measurable effect is the incremental `/api/logs` (AM-5).

#### AM-9 Robustness: input handling (evidence of good state, plus one note)
- **Fuzz:** a temporary debug-build fuzz (overflow checks on), 300k mutated inputs per parser plus 2M `i64` timestamps. It covers `json_get_str`/`json_get_f64`, `config::parse`/`parse_over`, `profile_json::parse_profile`, `recovery_io::*` and `timefmt::write_iso`. **0 panics** (`bench/fuzz-debug.txt`).
- **Path traversal:**
  - `safe_filename` is an allowlist, with no `/`, `\`, leading dot or `..`.
  - `Directory` is an enum.
  - `config.json` and `active_run` are only reachable through dedicated paths, and `/api/files` cannot address them.
  - File ops are IDLE-only. I found no traversal.
- **Upload limit:** `MAX_UPLOAD_SIZE` 500 KB is enforced on `Content-Length`, and uploads stream. A missing `Content-Length` is a 400 (chunked upload is unsupported). The extractor does not check free flash before streaming, but the run gate does.
- **Truncated download:** `StorageBody::write_content` `break`s on a mid-stream read error and returns `Ok`, which leaves `Content-Length` unmet. The client waits for a timeout; the connection is not corrupted. Low.
- **Overlap with the audit branch:** profile content / range validation on upload is addressed on fix/firmware-safety-audit. I did not duplicate it.

### Rejected ideas (measured or reasoned)
- **Stream JSON bodies with `format_args!` instead of the 2 KiB render buffer** (`09-rejected-stream-json-via-format-args.patch`, built and measured): `.bss` −1,288 B, `.text` +3,180 B, `Router::handle_request` frame 47,872 → 49,408 B, `ApiResponse::write_to` unchanged at 27,520 B. It also changes the wire behavior, with many tiny writes. Not a win.
- **Shrinking render / list buffers to cut stack:** `cors_preflight` (no body, no buffer) has the same 15.8 KB handler-wrapper frame as `status_json`. Shrinking `FILE_LIST_ARENA` and `MAX_PROFILES` left every handler frame at 15,872 B. The frames are picoserve-internal, which confirms the "`.bss`-buffer tuning doesn't move the stack" law in `PICOSERVE_RAM.md`. Static `sub sp` frames from `objdump` are a proxy only; the real peak needs the on-device high-water.
- **Dropping `FLASH_LOG_CHANNEL` (4,256 B) or `LOG_CHANNEL` (4,256 B):** each is under 1 % of RAM, and doing it restructures drop-oldest semantics. Not worth the risk.
- **Ring snapshot via two `copy_from_slice` calls instead of a byte loop:** about 0.5 ms (estimated) per 3 s poll at best, a tenth of a percent of CPU. Skip.
- **Mutex / channel contention with Core 1:**
  - The longest cross-core critical section Core 0 takes is the `Command` send, about 2.3 KB (profile-bearing), roughly 7–10 µs on-device (estimate).
  - The log channel and Watch copies are 132–320 B, about 1–2 µs.
  - All of this is invisible against 100 ms sub-ticks. The `ThreadModeRawMutex` choices on the ring and CSV buffers are already right.
- **Bigger download chunks:** a 100 KB download is 98 mounts of about 35 KB each, 3.5 MB of flash reads, about 175 ms of CPU spread over the transfer. The wire (1 KiB tx buffer) is the limit, not the mount.
- **Raising the flush frequency or doing a persistent mount for wear reasons:** see AM-6. Wear is not an issue.
- **Compact status, ETag, gzip, SSE:** see AM-8.

### Method & environment
- **Toolchain:** `cargo +nightly-2026-12-04` for everything (host benches/tests and the firmware release build); `.bss`/`.text` were measured with `arm-none-eabi-size` and `nm`. Branch `chore/deps-perf-2026-12` @ be1125e.
- **Firmware builds:** `cd rust/kiln-firmware && CC_thumbv8m_main_none_eabihf=/Applications/ArmGNUToolchain/15.3.rel2/arm-none-eabi/bin/arm-none-eabi-gcc cargo +nightly-2026-12-04 build --release --offline`.
  - Baseline: `.text` 714,692 B / `.bss` 145,744 B, matching the task note.
  - Frame sizes came from `arm-none-eabi-objdump -d` (`sub sp, #N`), script `bench/measure.sh`.
  - Not measured on any device. No picotool, no hardware, and no on-device stack high-water.
- **Host benches:** `cd rust && cargo +nightly-2026-12-04 run --release -p kiln-app --example bench_am` and `... --example fuzz_am` (debug, no `--release`). Both examples are in patch 01. The littlefs model (`bench/lfsbench`) and the ring bench (`bench/ringbench`) are standalone crates in `/tmp`, built with `cargo run --release --offline`.
- **Verification:** `git apply --check` passes for patches 01–04 and 09. `cargo test -p kiln-app` gives 84 passed, with patch 04 applied.
- **Estimates vs measurements:** host ns are measured on the host only. Device times and flash timings are datasheet- or ratio-based estimates, labelled as such throughout.
- **Housekeeping:** `cargo clean` was run in `rust/` and `rust/kiln-firmware/`, the temporary bench targets were deleted, and the worktree is clean with nothing staged. No `node_modules` were created.
- **Artifacts:** `../patches/fw-app-mem/` (patches `01`, `02`, `03`, `04`, `09-rejected`) and `../bench/fw-app-mem/` (logs, `lfsbench.txt`, `host-json-csv.txt`, `fuzz-debug.txt`, size outputs).
