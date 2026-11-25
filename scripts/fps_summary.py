import re,sys,statistics
for path in sys.argv[1:]:
    t=open(path,encoding='utf-8',errors='replace').read()
    t=re.sub(r'\s*\n\s*',' ',t)
    rows=re.findall(r'host: ([0-9.]+) fps, ([0-9.]+) ms/frame \(([0-9.]+) preparing: copies ([0-9.]+) ms [0-9.]+ MB, textures ([0-9.]+) ms[^;]*; ([0-9.]+) on the GPU; ([0-9.]+) copying back',t)
    w=[r for r in rows if float(r[1])>100]
    if not w: print(path,'no world samples'); continue
    med=lambda i: round(statistics.median(float(r[i]) for r in w),1)
    print(f"{path}: {len(w)} world samples, median {med(1)} ms ({round(1000/med(1),2)} fps); preparing {med(2)} (textures {med(4)}), GPU {med(5)}, copy-back {med(6)}" + ("  CRASH" if 'device removed' in t else ''))
