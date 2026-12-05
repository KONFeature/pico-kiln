#!/bin/bash
# usage: measure.sh <label>   (run from rust/kiln-firmware after a release build)
ELF=target/thumbv8m.main-none-eabihf/release/kiln-firmware
B=/Applications/ArmGNUToolchain/15.3.rel2/arm-none-eabi/bin
L=$1; O=/tmp/pico-kiln-2026-12/fw-app-mem/bench
echo "== $L"; $B/arm-none-eabi-size $ELF | tail -1
$B/arm-none-eabi-nm -S -C $ELF | awk '$3=="b"&&($4 ~ /POOL|LOG_|CSV_|STORAGE|COMMANDS|RING/)' | awk '{printf "  %d B %s\n", strtonum("0x"$2), substr($0, index($0,$4), 60)}' | sort -rn | head -8
$B/arm-none-eabi-objdump -d --no-show-raw-insn -C $ELF > $O/$L.dis 2>/dev/null
python3 - "$O/$L.dis" <<'PY'
import re,sys
fn=None; out={}
for l in open(sys.argv[1]):
    m=re.match(r'^[0-9a-f]+ <(.*)>:$',l)
    if m: fn=m.group(1); continue
    m=re.search(r'\bsub(?:w|\.w)?\s+sp(?:, sp)?, #(\d+)',l)
    if m and fn: out[fn]=max(out.get(fn,0),int(m.group(1)))
top=sorted(out.items(),key=lambda x:-x[1])[:12]
for f,n in top:
    f=re.sub(r'<picoserve::routing::HandlerFunctionRequestHandler<kiln_app::(server::web|logging)::(\w+).*','handler[\\2]',f)
    f=re.sub(r'^<picoserve::routing::Router.*','Router::handle_request',f)
    f=re.sub(r'^<picoserve::futures::Either.*','Either<call_method_handler>',f)
    print(f"  frame {n:6d} B  {f[:90]}")
PY
