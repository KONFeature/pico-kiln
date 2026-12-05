import struct,sys
B='/tmp/pico-kiln-2026-12/fw-footprint/bench/'
d=open(B+'ss.bin','rb').read()
syms={}
for l in open(B+'nm-ss.txt'):
    p=l.split(None,2)
    if len(p)==3 and p[1] in 'tT': syms[int(p[0],16)&~1]=p[2].strip()
i=0;out=[]
while i<len(d):
    a=struct.unpack_from('<I',d,i)[0];i+=4
    s=0;sh=0
    while True:
        b=d[i];i+=1;s|=(b&0x7f)<<sh;sh+=7
        if not b&0x80:break
    out.append((s,syms.get(a&~1,hex(a))))
out.sort(reverse=True)
print(len(out))
for s,n in out[:60]:print(s,n[:170])
