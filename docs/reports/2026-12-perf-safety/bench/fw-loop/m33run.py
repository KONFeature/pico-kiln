#!/usr/bin/env python3
"""Run the m33bench ELF under Unicorn (Cortex-M33 model): dynamic instruction count + simple cycle model."""
import subprocess, struct, sys, collections
from unicorn import *
from unicorn.arm_const import *
from capstone import Cs, CS_ARCH_ARM, CS_MODE_THUMB, CS_MODE_MCLASS
ELF = sys.argv[1]
GCC = "/Applications/ArmGNUToolchain/15.3.rel2/arm-none-eabi/bin/arm-none-eabi-"
subprocess.check_call([GCC+"objcopy","-O","binary","-j",".text",ELF,"/tmp/m33.bin"])
syms = {}
for l in subprocess.check_output([GCC+"nm",ELF]).decode().split("\n"):
    p = l.split()
    if len(p)==3: syms[p[2]] = int(p[0],16)
code = open("/tmp/m33.bin","rb").read()
ROM, RAM = 0x10000000, 0x20000000
uc = Uc(UC_ARCH_ARM, UC_MODE_THUMB | UC_MODE_MCLASS)
uc.ctl_set_cpu_model(UC_CPU_ARM_CORTEX_M33) if hasattr(uc,"ctl_set_cpu_model") else None
uc.mem_map(ROM, 0x100000); uc.mem_map(RAM, 0x40000); uc.mem_map(0xE0000000, 0x100000)
uc.mem_write(ROM, code)
# enable FPU (CPACR CP10/CP11 full access)
uc.mem_write(0xE000ED88, struct.pack("<I", 0xF<<20))
try:
    uc.reg_write(UC_ARM_REG_FPEXC, 0x40000000)
except Exception as e: print("fpexc", e)
md = Cs(CS_ARCH_ARM, CS_MODE_THUMB | CS_MODE_MCLASS); md.detail = False
RET = ROM + 0xF0000
uc.mem_write(RET, b"\x00\xbe")  # bkpt
stats = {}
def cyc(mn, ops, taken):
    m = mn
    if m.startswith(("ldm","pop")): return 1 + ops.count(",") + 1
    if m.startswith(("stm","push")): return 1 + ops.count(",") + 1
    if m.startswith(("ldr","vldr","vldm","tbb","tbh")) : return 2
    if m.startswith(("str","vstr","vstm")): return 2
    if m.startswith(("udiv","sdiv")): return 6
    if m.startswith(("vdiv","vsqrt")): return 14
    if m.startswith("vcvt") or m.startswith("vmov"): return 1
    if m.startswith("b") or m.startswith("cb"): return 3 if taken else 1
    return 1
class Run:
    def __init__(s): s.n=0; s.cy=0; s.pending=None; s.mix=collections.Counter(); s.lines=set(); s.calls=collections.Counter()
def call(name, args=(), want_ret=False):
    r = Run()
    st = {"prev":None}
    def hook(u, addr, size, ud):
        raw = bytes(u.mem_read(addr, size))
        for i in md.disasm(raw, addr):
            mn, ops = i.mnemonic, i.op_str
            # previous instr taken-branch correction
            if st["prev"] is not None:
                pmn, pops, paddr, psize = st["prev"]
                taken = addr != paddr + psize
                r.cy += cyc(pmn, pops, taken)
            st["prev"] = (mn, ops, addr, size)
            r.n += 1; r.mix[mn.split(".")[0]] += 1
            r.lines.add(addr >> 3)
            if mn.startswith("bl") :
                pass
    h = uc.hook_add(UC_HOOK_CODE, hook)
    uc.reg_write(UC_ARM_REG_SP, RAM + 0x3F000)
    uc.reg_write(UC_ARM_REG_LR, RET | 1)
    for i, a in enumerate(args):
        if isinstance(a, float):
            a = struct.unpack("<I", struct.pack("<f", a))[0]   # hard-float ABI passes f32 in s0.. ; extern "C" on eabihf uses AAPCS-VFP? use int regs fallback below
        uc.reg_write([UC_ARM_REG_R0,UC_ARM_REG_R1,UC_ARM_REG_R2,UC_ARM_REG_R3][i], a)
    try:
        uc.emu_start(syms[name] | 1, RET, count=2_000_000)
    except UcError as e:
        print("ERR", name, e, hex(uc.reg_read(UC_ARM_REG_PC)))
    uc.hook_del(h)
    if st["prev"]: r.cy += cyc(st["prev"][0], st["prev"][1], False)
    ret = uc.reg_read(UC_ARM_REG_R0)
    return r, ret

def fbits(f): return struct.unpack("<I", struct.pack("<f", f))[0]
def report(label, r):
    print(f"{label:<34} insns={r.n:>6}  est_cycles(warm)={r.cy:>6}  = {r.cy/150.0:7.2f} us @150MHz   distinct 8B code lines={len(r.lines)}")
if __name__ == "__main__":
    # sanity: memory for CTL
    r,_ = call("bench_init"); report("bench_init (ctor+2 ticks+RunProfile)", r)
    now = 1000
    rows = []
    temp = 25.0
    for i in range(2, 14):
        now += 1000; temp += 0.7
        r, ret = call("bench_tick", (now, fbits(temp), i))
        rows.append((i, ret, r))
        report(f"iterate tick#{i} publish={ret&1} fault={ret>>1}", r)
    for off in (0, 100, 900):
        r,_ = call("bench_sub", (now+off,)); report(f"ssr_subtick @+{off}", r)
    r,_ = call("bench_snapshot", (now,)); report("snapshot/build_status", r)
    tot = sum(x[2].cy for x in rows)/len(rows)
    print(f"mean est cycles per outer tick over {len(rows)} ticks: {tot:.0f} = {tot/150:.2f} us; plus 10 subticks")
    print("mix (last tick):", r.mix.most_common(12))
