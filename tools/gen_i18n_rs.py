import os, re, sys, opencc
ROOT = sys.argv[1] if len(sys.argv) > 1 else 'app/src'
OUT = sys.argv[2] if len(sys.argv) > 2 else 'app/src/i18n'
os.makedirs(OUT, exist_ok=True)
cc = opencc.OpenCC('s2t')
cjk = re.compile(r'[\u4e00-\u9fff\u3400-\u4dbf]')
lit = re.compile(r'"((?:[^"\\]|\\.)*)"')

def unescape(s):
    out=[];i=0
    while i<len(s):
        c=s[i]
        if c=='\\' and i+1<len(s):
            n=s[i+1]; out.append({'n':'\n','t':'\t','r':'\r','"':'"','\\':'\\',"'":"'"}.get(n,n)); i+=2
        else: out.append(c); i+=1
    return ''.join(out)
def esc(s):
    return s.replace('\\','\\\\').replace('\n','\\n').replace('\t','\\t').replace('\r','\\r')

keys=[]; seen=set()
ROOTS=[ROOT]+[r for r in ['engine/src'] if os.path.isdir(r) and os.path.abspath(r)!=os.path.abspath(ROOT)]
walk=[w for r in ROOTS for w in os.walk(r)]
for dp,_,fs in walk:
    if 'i18n' in dp or 'target' in dp: continue
    for f in fs:
        if not f.endswith('.rs'): continue
        for raw_line in open(os.path.join(dp,f),encoding='utf-8'):
            if raw_line.strip().startswith('#[cfg(test)]'): break  # unit-test strings are not UI text
            if raw_line.lstrip().startswith('//'): continue
            for m in lit.finditer(raw_line):
                s=unescape(m.group(1))
                if '{' in s or '}' in s:  # format template fragment; keep only pure fragments
                    continue
                if cjk.search(s) and s not in seen:
                    seen.add(s); keys.append(s)

with open(os.path.join(OUT,'tw.tsv'),'w',encoding='utf-8') as tw:
    for s in keys: tw.write(esc(s)+'\t'+esc(cc.convert(s))+'\n')
# Whole CJK Unified Ideographs block, so dynamic text (server messages, names) converts too.
chars = [chr(c) for c in range(0x4E00, 0xA000)]
with open(os.path.join(OUT,'tw_chars.tsv'),'w',encoding='utf-8') as cf:
    for ch in chars:
        t=cc.convert(ch)
        if t!=ch: cf.write(ch+'\t'+t+'\n')
enpath=os.path.join(OUT,'en.tsv'); existing={}
for src in [os.environ.get('EN_EXTRA',''), enpath]:
    if not src or not os.path.exists(src): continue
    for line in open(src,encoding='utf-8'):
        if '\t' in line:
            k,v=line.rstrip('\n').split('\t',1)
            if v or k not in existing: existing[k]=v
with open(enpath,'w',encoding='utf-8') as en:
    for s in keys:
        k=esc(s); en.write(k+'\t'+existing.get(k,'')+'\n')
print('rust strings:',len(keys),'| differing chars:',sum(1 for ch in chars if cc.convert(ch)!=ch))
