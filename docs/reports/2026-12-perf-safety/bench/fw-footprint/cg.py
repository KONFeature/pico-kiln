# static worst-case stack depth per task poll: sum of -Zemit-stack-sizes frames along the deepest
# direct-call path (bl / tail b.w) in the disassembly. Indirect calls (blx reg, vtables) are NOT followed -> lower bound.
import re,struct,subprocess,sys
elf=sys.argv[1]; ssbin=sys.argv[2]
OD='/opt/homebrew/bin/arm-none-eabi-objdump'
out=subprocess.run([OD,'-d','--no-show-raw-insn',elf],capture_output=True,text=True).stdout
hdr=re.compile(r'^([0-9a-f]{8}) <(.*)>:$')
call=re.compile(r'\t(bl|b\.w|b)\t([0-9a-f]+) <([^>+]*)(?:\+0x[0-9a-f]+)?>')
funcs={};cur=None;addr2n={}
for l in out.splitlines():
    m=hdr.match(l)
    if m: cur=m.group(2);funcs[cur]=set();addr2n[int(m.group(1),16)]=cur;continue
    if cur:
        m=call.search(l)
        if m and m.group(3)!=cur: funcs[cur].add(m.group(3))
d=open(ssbin,'rb').read();i=0;fs={}
nm=subprocess.run(['/opt/homebrew/bin/arm-none-eabi-nm',elf],capture_output=True,text=True).stdout
a2s={}
for l in nm.splitlines():
    p=l.split(None,2)
    if len(p)==3 and p[1] in 'tT': a2s[int(p[0],16)&~1]=p[2]
while i<len(d):
    a=struct.unpack_from('<I',d,i)[0];i+=4;s=0;sh=0
    while True:
        b=d[i];i+=1;s|=(b&0x7f)<<sh;sh+=7
        if not b&0x80:break
    fs[a2s.get(a&~1,'?')]=s
sys.setrecursionlimit(100000)
memo={};onstack=set()
def depth(f):
    if f in memo:return memo[f]
    if f in onstack:return (0,[])
    onstack.add(f)
    best=(0,[])
    for c in funcs.get(f,()):
        r=depth(c)
        if r[0]>best[0]:best=r
    onstack.discard(f)
    res=(fs.get(f,0)+best[0],[f]+best[1]);memo[f]=res;return res
def short(n):
    return re.sub(r'^_R[A-Za-z]*','',n)[:90]
roots=[n for n in funcs if 'TaskStorage' in n and n.endswith('pollB'+n.split('pollB')[-1]) and '4poll' in n]
res=[]
for r in roots:
    dd,path=depth(r)
    t=re.search(r'___(\w+?)_task_task',r)
    res.append((dd,t.group(1) if t else r[:60],len(path)))
for r in ['_RNvCs'+x for x in []]:pass
res.sort(reverse=True)
for dd,n,l in res[:8]:print(f'{dd:8d} B  depth={l:3d}  {n}')
if '-v' in sys.argv:
    r=max(roots,key=lambda r:depth(r)[0])
    for f in depth(r)[1][:25]:print(fs.get(f,0),short(f))
