#!/bin/bash
# usage: m.sh name   -> builds release on nightly-2026-12-04 and records sizes
export CC_thumbv8m_main_none_eabihf=/Applications/ArmGNUToolchain/15.3.rel2/arm-none-eabi/bin/arm-none-eabi-gcc
B=/tmp/pico-kiln-2026-12/fw-footprint/bench
cd /Users/quentin/Workspace/Perso/worktrees/pico-kiln/pi-worktree-9f1355bf-0c15-4296-9df6-bec02037a9d3-s0-0/rust/kiln-firmware
cargo +nightly-2026-12-04 build --release > $B/build-$1.log 2>&1 || { tail -30 $B/build-$1.log; exit 1; }
E=target/thumbv8m.main-none-eabihf/release/kiln-firmware
/opt/homebrew/bin/arm-none-eabi-size -A $E | awk '$1==".text"||$1==".rodata"||$1==".data"||$1==".bss"||$1==".uninit"{printf "%s=%s ",$1,$2}' | tee $B/size-$1.txt; echo
cp $E $B/$1.elf
