import json, sys, re
m = json.load(open(sys.argv[1]))
names = {}
for p in m["packages"]:
    names[p["id"]] = (p["name"], p["version"])
adj = {n["id"]: [d["pkg"] for d in n["deps"]] for n in m["resolve"]["nodes"]}
by = {}
for i, nv in names.items():
    by.setdefault("%s@%s" % nv, []).append(i)
lst = []
on = False
for line in open(sys.argv[2]):
    if line.startswith("NOT in the union"):
        on = True
        continue
    if on and line.strip():
        lst.append(line.strip())
diff_names = {"hyper-util@0.1.21", "reqwest@0.13.5", "spin@0.10.1", "tracing-subscriber@0.3.23",
              "querymt@0.6.0", "querymt-agent-kernel@0.6.0", "querymt-remote@0.6.0"}
def closure(start):
    seen = set(); st = list(start)
    while st:
        x = st.pop()
        for y in adj.get(x, []):
            if y not in seen:
                seen.add(y); st.append(y)
    return seen
hit = 0
for nv in lst:
    ids = by.get(nv)
    if not ids:
        print("NOT FOUND", nv); continue
    c = closure(ids)
    inter = sorted("%s@%s" % names[i] for i in c if "%s@%s" % names[i] in diff_names)
    if inter: hit += 1
    print("%-45s closure=%4d  differing in closure: %s" % (nv, len(c), inter))
print("entries:", len(lst), "with a differing package in the forward closure:", hit)
