import sys, subprocess, struct
sys.argv=[sys.argv[0], sys.argv[1]]
exec(open("m33run.py").read().split('if __name__')[0])
nm = {}
for l in subprocess.check_output([GCC+"nm",ELF]).decode().split("\n"):
    p=l.split()
    if len(p)==3 and (p[2].startswith("__aeabi") or "compiler_builtins" in p[2]): nm[int(p[0],16)&~1]=p[2][:60]
call("bench_init")
cnt = collections.Counter(); insn_in = collections.Counter()
def run_tick(i, now, temp):
    cur=[None]
    def hook(u, addr, size, ud):
        if addr in nm: cur[0]=nm[addr]; cnt[nm[addr]]+=1
    h=uc.hook_add(UC_HOOK_CODE, hook)
    uc.reg_write(UC_ARM_REG_SP, RAM+0x3F000); uc.reg_write(UC_ARM_REG_LR, RET|1)
    uc.reg_write(UC_ARM_REG_R0, now); uc.reg_write(UC_ARM_REG_R1, fbits(temp)); uc.reg_write(UC_ARM_REG_R2, i)
    uc.emu_start(syms["bench_tick"]|1, RET); uc.hook_del(h)
def fbits(f): return struct.unpack("<I", struct.pack("<f", f))[0]
now=1000; temp=25.0
for i in range(2,12):
    now+=1000; temp+=0.7; run_tick(i, now, temp)
print("runtime-library calls per tick (avg over 10 ticks):")
for k,v in cnt.most_common(): print(f"  {v/10:5.1f} x {k}")
