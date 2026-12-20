import re, sys, collections
def load(p):
    d = collections.defaultdict(set)
    for line in open(p):
        line = line.rstrip("\n").replace(" (*)", "").replace(" (proc-macro)", "")
        m = re.match(r"^(\S+) v(\S+)(?: \(([^)]*)\))? \[(.*)\]$", line)
        if not m:
            print("UNPARSED", line, file=sys.stderr); continue
        n, v, src, f = m.groups()
        key = (n, v, "path" if src and src.startswith("/") else "reg")
        d[key] |= set(x for x in f.split(",") if x)
    return d
k = load("/tmp/m10-tree/kernel.raw"); m = load("/tmp/m10-tree/mesh.raw")
print("packages: kernel", len(k), "mesh", len(m), "common", len(set(k) & set(m)))
print("== common packages whose feature sets differ (kernel tree vs mesh tree), path packages first ==")
rows = []
for key in sorted(set(k) & set(m), key=lambda x: (x[2] != "path", x[0], x[1])):
    if k[key] != m[key]:
        rows.append(key)
        print("%s %s [%s]\n   only kernel: %s\n   only mesh  : %s" % (key[0], key[1], key[2], sorted(k[key] - m[key]), sorted(m[key] - k[key])))
print("count differing:", len(rows))
