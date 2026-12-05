#!/bin/bash
# usage: build.sh <label>; run from web/src-tauri with Cargo.toml already edited
L=$1
cargo +nightly-2026-12-04 clean --release >/dev/null 2>&1
/usr/bin/time -p cargo +nightly-2026-12-04 build --release > /tmp/pico-kiln-2026-12/tauri-shell/bench/$L-build.log 2>&1
tail -4 /tmp/pico-kiln-2026-12/tauri-shell/bench/$L-build.log
ls -l target/release/app | awk '{print "SIZE",$5}' | tee -a /tmp/pico-kiln-2026-12/tauri-shell/bench/$L-build.log
