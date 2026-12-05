#!/bin/bash
# usage: m2.sh name [ENV=VAL...] -> release build with -Zemit-stack-sizes (same RUSTFLAGS as config + the flag), sizes + top frames
export CC_thumbv8m_main_none_eabihf=/Applications/ArmGNUToolchain/15.3.rel2/arm-none-eabi/bin/arm-none-eabi-gcc
B=/tmp/pico-kiln-2026-12/fw-footprint/bench
N=$1; shift
cd /Users/quentin/Workspace/Perso/worktrees/pico-kiln/pi-worktree-9f1355bf-0c15-4296-9df6-bec02037a9d3-s0-0/rust/kiln-firmware
env "$@" RUSTFLAGS="-C link-arg=-Tlink.x -C link-arg=--nmagic -Zemit-stack-sizes $EXTRA" cargo +nightly-2026-12-04 build --release > $B/build-$N.log 2>&1 || { tail -30 $B/build-$N.log; exit 1; }
E=target/thumbv8m.main-none-eabihf/release/kiln-firmware
/opt/homebrew/bin/arm-none-eabi-size -A $E | awk '$1==".text"||$1==".rodata"||$1==".data"||$1==".bss"{printf "%s=%s ",$1,$2}' | tee $B/size-$N.txt; echo
/opt/homebrew/bin/arm-none-eabi-objcopy --dump-section .stack_sizes=$B/ss.bin $E /tmp/x-$N.elf; rm -f /tmp/x-$N.elf
/opt/homebrew/bin/arm-none-eabi-nm $E > $B/nm-ss.txt
python3 $B/ss.py > $B/stack-$N.txt
head -12 $B/stack-$N.txt | cut -c1-60,100-130
cp $E $B/$N.elf
