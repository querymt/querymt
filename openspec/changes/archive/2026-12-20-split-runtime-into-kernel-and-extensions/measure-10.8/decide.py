#!/usr/bin/env python3
"""Task 10.8: the table and the Q4 decision rule, computed from the raw logs of runner.sh.

Read-only: it reads the two logs and prints. It acts on nothing (the user's Q5 point 11: the table is reported
before any change to .config/hakari.toml; the outcome printed here only says what the rule computes).
Standard library only.

Usage: decide.py [--log raw-deciding.tsv] [--sccache-log raw-sccache.tsv] [--sessions d1,d2,d3,d4]
       decide.py --needs-third X|Y [--log raw-deciding.tsv]   exit 0 if that variant has exactly two complete sessions
                                                               and they differ by more than 10% on some command (the
                                                               third session of that variant is then mandatory, the
                                                               user's 10.8 mean answer point 2), 1 if not, 3 if the
                                                               log cannot be read or compared (runner.sh stops on 3:
                                                               an error must not read as "no third session needed").
                                                               The Wk-revert warm-up wall times are not compared.
       decide.py --selftest                                   the rule on synthetic logs written under /tmp (no repo file)

Log line (tab-separated): date, rustc -V, 1-minute load, commit, variant, label, result. Labels read here:
  <session>/cold/<t-kernel|t-mesh|t-agent>, <session>/probe-kernel/<t-kernel|t-mesh>,
  <session>/probe-services/<t-kernel|t-mesh>, <session>/Wk-revert/<t-kernel|t-mesh>, size/<session>-target,
  session/start, session/end, sccache/before|after.
Quantities (Q4 and the user's 10.8 mean answer point 1), each the mean of ALL complete sessions of a variant, none
dropped (two, or three if a third was run):
  K = cold t-kernel wall; S = K + cold t-mesh + cold t-agent; Wk = the kernel probe pair (t-kernel + t-mesh);
  Ws = the services probe pair. The two `Wk-revert` commands (the warm-up between the two cells, the user's 10.8 Ws
  answer) are printed per session and enter neither Wk nor Ws nor the Q4 rule nor the 10% test of --needs-third.
Third session (mean answer points 2 to 4): if a variant's two sessions differ by more than 10% on a command, its third
session is mandatory (runner.sh runs it; at most one per variant). Whenever a third session was run, or was needed and
not run, the outcome is "stop and report" and the rule does not decide alone: for every quantity the script then prints
every session's value, the median and the mean of the first two, and the outcome the rule would give under each of
the three (mean of all, median, first two); these are for the user's reading only. The sccache guard is unchanged.
Also printed (the user's 10.8 verify point 2 and Q9.4 point 4): per session, every third-party crate (name and
version) compiled in a t-mesh or t-agent step that an earlier step of the same session had already compiled
(expected at X: none; at Y: kameo only), and per variant the number of crates compiled in the cold t-kernel step.
Rule (Q4 points 1 to 3, Q5 point 6), X to Y:
  exclude   if K falls at least 20%, S rises at most 10%, Wk rises at most 5% and Ws rises at most 15%;
  keep      (do not exclude) if K falls less than 10% or S rises more than 20%;
  ask       anything between (stop, report the table, the user decides);
  sccache guard: if the measured sccache S (the second session of each variant, cold commands only) rises by more
  than 10% from X to Y, the outcome is "stop and report", whatever the other figures say.
Peak RSS and the du of the target are printed and do not decide. The `Compiling querymt-*` lists are printed for
every command (Q4 point 5), with the comparison with the expectation of the user's point 5 for the t-mesh step.
"""
import argparse
import os
import re
import sys

CMDS = ("t-kernel", "t-mesh", "t-agent")
LABEL_RE = re.compile(r"^(?P<sess>[ds]\d+)/(?P<cell>cold|probe-kernel|Wk-revert|probe-services)/(?P<cmd>t-[a-z]+)$")
EXPECT_REPEAT = {"X": set(), "Y": {"kameo"}}  # the user's 10.8 verify point 2
EXPECT_Y_MORE = {"kameo", "querymt-agent-index", "querymt-agent-knowledge", "querymt-agent-services"}
EXPECT_X_MESH = {"querymt-remote", "querymt-agent-config", "querymt-agent-kernel"}


def read_log(path):
    sessions = {}
    order = []
    cur = None
    for line in open(path, encoding="utf-8"):
        f = line.rstrip("\n").split("\t")
        if len(f) < 7:
            continue
        variant, label, result = f[4], f[5], f[6]
        if label == "session/start":
            m = re.search(r"session=([ds]\d+)", result)
            cur = m.group(1)
            # a session run again (after a stop) replaces the earlier lines of that session; it is listed once
            sessions[cur] = {"variant": variant, "cmds": {}, "ok": False, "du": "", "rustc": f[1], "commit": f[3]}
            if cur in order:
                order.remove(cur)
            order.append(cur)
            continue
        if cur is None:
            continue
        s = sessions[cur]
        if label == "session/end":
            s["ok"] = True
            continue
        if label.startswith("size/") and label.endswith("-target"):
            s["du"] = result
            continue
        m = LABEL_RE.match(label)
        if not m or m.group("sess") != cur:
            continue
        w = re.search(r"wall=([0-9.]+)s", result)
        r = re.search(r"max_rss_bytes=(\d+)", result)
        c = re.search(r"querymt_compiled=\d+ \[([^\]]*)\]", result)
        a = re.search(r"compiling=\[([^\]]*)\]", result)
        t = re.search(r"third=\[([^\]]*)\]", result)
        e = re.search(r"exit=(\d+)", result)
        s["cmds"][(m.group("cell"), m.group("cmd"))] = {
            "wall": float(w.group(1)) if w else None,
            "rss": int(r.group(1)) if r else None,
            "compiled": [x for x in c.group(1).split(",") if x] if c else [],
            # every Compiling line as name@version (kameo and the third-party crates)
            "all": [x for x in a.group(1).split(",") if x] if a else [],
            # the Compiling lines without a path: registry and git crates (the third-party ones), name@version
            "third": [x for x in t.group(1).split(",") if x] if t else [],
            "exit": int(e.group(1)) if e else None,
        }
    return sessions, order


def quantities(s):
    c = s["cmds"]

    def wall(cell, cmd):
        return c[(cell, cmd)]["wall"]

    k = wall("cold", "t-kernel")
    q = {
        "K": k,
        "S": k + wall("cold", "t-mesh") + wall("cold", "t-agent"),
    }
    if ("probe-kernel", "t-kernel") in c:
        q["Wk"] = wall("probe-kernel", "t-kernel") + wall("probe-kernel", "t-mesh")
        q["Ws"] = wall("probe-services", "t-kernel") + wall("probe-services", "t-mesh")
    return q


def mean(xs):
    return sum(xs) / len(xs)


def pct(a, b):
    return (b - a) / a * 100.0


def variant_sessions(sessions, order, variant, pick, prefix="d"):
    return [n for n in order if sessions[n]["variant"] == variant and sessions[n]["ok"] and n.startswith(prefix)
            and (pick is None or n in pick)]


def needs_third(sessions, order, variant):
    names = variant_sessions(sessions, order, variant, None)
    if len(names) != 2:
        return False, ["%s has %d complete sessions (a third is allowed only after exactly two)" % (variant, len(names))]
    a, b = sessions[names[0]]["cmds"], sessions[names[1]]["cmds"]
    out = []
    for key in sorted(set(a) & set(b)):
        if key[0] == "Wk-revert":  # the warm-up is not used by the rule (the user's 10.8 Ws answer point 2)
            continue
        x, y = a[key]["wall"], b[key]["wall"]
        d = abs(x - y) / min(x, y) * 100.0
        if d > 10.0:
            out.append("%s/%s: %.1f s and %.1f s differ by %.1f%% of the smaller" % (key[0], key[1], x, y, d))
    return bool(out), out


def outcome(dk, ds, dwk, dws, guard):
    if guard is not None and guard > 10.0:
        return "stop and report (sccache guard: the measured sccache S rises %+.1f%% from X to Y, more than 10%%)" % guard
    if dk <= -20.0 and ds <= 10.0 and dwk <= 5.0 and dws <= 15.0:
        return "exclude (K %+.1f%% <= -20, S %+.1f%% <= +10, Wk %+.1f%% <= +5, Ws %+.1f%% <= +15)" % (dk, ds, dwk, dws)
    if dk > -10.0 or ds > 20.0:
        return "do not exclude (K %+.1f%%: falls less than 10%% = %s; S %+.1f%%: rises more than 20%% = %s)" % (
            dk, "yes" if dk > -10.0 else "no", ds, "yes" if ds > 20.0 else "no")
    return "stop and ask the user (between the two rules: K %+.1f%%, S %+.1f%%, Wk %+.1f%%, Ws %+.1f%%)" % (dk, ds, dwk, dws)


def median(xs):
    s = sorted(xs)
    n = len(s)
    return s[n // 2] if n % 2 else (s[n // 2 - 1] + s[n // 2]) / 2.0


def aggregate(sessions, names, how):
    """The four quantities of a variant under one way of combining its sessions: mean of all, median, first two."""
    use = names[:2] if how == "first two" else names
    qs = [quantities(sessions[n]) for n in use]
    f = median if how == "median" else mean
    return {k: f([q[k] for q in qs]) for k in ("K", "S", "Wk", "Ws")}


def third_status(sessions, order, v):
    """(third session run, third session needed and not run, reasons) for one variant."""
    names = variant_sessions(sessions, order, v, None)
    need, why = needs_third(sessions, order, v)
    return len(names) > 2, need, why


def third_report(sessions, order, pick, g):
    """The user's 10.8 mean answer point 4: only called when a third session was run or was needed and not run."""
    print("\nThird-session data (for the user's reading only; the rule does not decide alone on it):")
    # every complete session, whatever --sessions picks (mean answer point 1: no session is dropped)
    names = {v: variant_sessions(sessions, order, v, None) for v in ("X", "Y")}
    for k in ("K", "S", "Wk", "Ws"):
        for v in ("X", "Y"):
            vals = [quantities(sessions[n])[k] for n in names[v]]
            print("  %-2s %s: %s; median %.1f; mean of the first two %.1f; mean of all %.1f" % (
                k, v, " ".join("%s=%.1f" % (n, x) for n, x in zip(names[v], vals)), median(vals), mean(vals[:2]), mean(vals)))
    print("  the outcome the rule would give under each way of combining the sessions (the sccache guard as above):")
    for how in ("mean of all", "median", "first two"):
        x, y = aggregate(sessions, names["X"], how), aggregate(sessions, names["Y"], how)
        d = [pct(x[k], y[k]) for k in ("K", "S", "Wk", "Ws")]
        print("    %-11s: %s" % (how, outcome(d[0], d[1], d[2], d[3], g)))


def repeated_third(sessions, order):
    """The user's 10.8 verify point 2: per session, every third-party crate (name@version) compiled in a t-mesh or
    t-agent step that an earlier step of the same session had already compiled. Returns {variant: set of names}."""
    print("\nThird-party crates compiled in a t-mesh or t-agent step after an earlier step of the same session compiled them")
    print("(from every Compiling line without a path; expected at X: none; at Y: kameo only):")
    seen = {"X": set(), "Y": set()}
    for n in order:
        s = sessions[n]
        if not s["ok"]:
            continue
        first = {}
        reps = []
        for key, c in s["cmds"].items():
            step = "%s/%s" % key
            if key[1] in ("t-mesh", "t-agent"):
                for crate in c["third"]:
                    if crate in first:
                        reps.append("%s in %s (first in %s)" % (crate, step, first[crate]))
                        seen[s["variant"]].add(crate)
            for crate in c["third"]:
                first.setdefault(crate, step)
        print("  %s %s: %s" % (n, s["variant"], "; ".join(reps) or "(none)"))
    for v in ("X", "Y"):
        names = set(x.split("@")[0] for x in seen[v])
        if any(s["variant"] == v and s["ok"] for s in sessions.values()):
            print("  %s: %s -> %s" % (v, ",".join(sorted(seen[v])) or "(none)",
                                      "as expected" if names == EXPECT_REPEAT[v] else "DIFFERS from the expectation (%s): report it" % (",".join(sorted(EXPECT_REPEAT[v])) or "none")))


def cold_kernel_counts(sessions, order):
    """The user's 10.8 Q9.4 point 4: per variant, the number of crates compiled in the cold t-kernel step."""
    print("\nCrates compiled in the cold t-kernel step (every Compiling line; of them third-party, without a path):")
    for v in ("X", "Y"):
        rows = [(n, len(sessions[n]["cmds"][("cold", "t-kernel")]["all"]), len(sessions[n]["cmds"][("cold", "t-kernel")]["third"]))
                for n in order if sessions[n]["variant"] == v and sessions[n]["ok"] and ("cold", "t-kernel") in sessions[n]["cmds"]]
        if rows:
            print("  %s: %s; mean %.1f (third-party %.1f)" % (
                v, " ".join("%s=%d(%d)" % r for r in rows), mean([r[1] for r in rows]), mean([r[2] for r in rows])))


def compiled_lines(sessions, order):
    print("\n`Compiling querymt-*` lines per command (Q4 point 5; kameo is in the comparison above, from compiling=[...]):")
    for n in order:
        s = sessions[n]
        if not s["ok"]:
            continue
        for key in sorted(s["cmds"]):
            print("  %s %s %s/%s: %s" % (n, s["variant"], key[0], key[1], ",".join(s["cmds"][key]["compiled"]) or "(none)"))


def compare_mesh_step(sessions, order, pick):
    xs = variant_sessions(sessions, order, "X", pick)
    ys = variant_sessions(sessions, order, "Y", pick)
    if not xs or not ys:
        return
    mx = sessions[xs[0]]["cmds"][("cold", "t-mesh")]
    my = sessions[ys[0]]["cmds"][("cold", "t-mesh")]

    def kameo(c):  # the user's expectation names kameo, which is not a querymt-* crate
        return {"kameo"} if any(x.split("@")[0] == "kameo" for x in c["all"]) else set()
    cx = set(mx["compiled"]) | kameo(mx)
    cy = set(my["compiled"]) | kameo(my)
    print("\nQ4 point 5, cold t-mesh step (first session of each variant; querymt-* and kameo):")
    print("  X recompiles: %s" % ",".join(sorted(cx)))
    print("  expected for X: %s -> %s" % (",".join(sorted(EXPECT_X_MESH)), "as expected" if cx >= EXPECT_X_MESH else "DIFFERS: missing %s" % ",".join(sorted(EXPECT_X_MESH - cx))))
    print("  Y adds over X: %s; X-only: %s" % (",".join(sorted(cy - cx)) or "(none)", ",".join(sorted(cx - cy)) or "(none)"))
    print("  expected Y additions: %s -> %s" % (",".join(sorted(EXPECT_Y_MORE)), "as expected" if (cy - cx) == EXPECT_Y_MORE else "DIFFERS"))
    ax, ay = set(mx["all"]), set(my["all"])
    print("  every Compiling line (name@version): X %d, Y %d; Y adds: %s; X-only: %s" % (
        len(mx["all"]), len(my["all"]), ",".join(sorted(ay - ax)) or "(none)", ",".join(sorted(ax - ay)) or "(none)"))


def sccache_table(path):
    if not path or not os.path.exists(path):
        return None
    sessions, order = read_log(path)
    seen = {"X": 0, "Y": 0}
    measured = {}
    print("\nsccache sessions (cold commands only; the first of each variant is the warm-up, the second the measured one):")
    for n in order:
        s = sessions[n]
        if not s["ok"]:
            continue
        v = s["variant"]
        seen[v] += 1
        role = "warm-up" if seen[v] == 1 else "measured"
        try:
            q = quantities_cold(s)
        except KeyError:
            continue
        print("  %s %s %-8s K=%.1f s S=%.1f s  du %s" % (n, v, role, q["K"], q["S"], s["du"]))
        if seen[v] == 2:
            measured[v] = q["S"]
    repeated_third(sessions, order)
    if "X" in measured and "Y" in measured:
        g = pct(measured["X"], measured["Y"])
        print("  measured sccache S: X %.1f s, Y %.1f s, %+.1f%% (guard: more than +10%% is 'stop and report')" % (measured["X"], measured["Y"], g))
        return g
    print("  the measured sessions of both variants are not complete yet")
    return None


def quantities_cold(s):
    c = s["cmds"]
    k = c[("cold", "t-kernel")]["wall"]
    return {"K": k, "S": k + c[("cold", "t-mesh")]["wall"] + c[("cold", "t-agent")]["wall"]}


def main(argv):
    ap = argparse.ArgumentParser(add_help=True)
    here = os.path.dirname(os.path.abspath(__file__))
    ap.add_argument("--log", default=os.path.join(here, "raw-deciding.tsv"))
    ap.add_argument("--sccache-log", default=os.path.join(here, "raw-sccache.tsv"))
    ap.add_argument("--sessions", default="")
    ap.add_argument("--needs-third", choices=("X", "Y"))
    ap.add_argument("--selftest", action="store_true")
    a = ap.parse_args(argv)
    if a.selftest:
        return selftest()
    if a.needs_third:
        try:
            sessions, order = read_log(a.log)
            need, why = needs_third(sessions, order, a.needs_third)
        except Exception as e:  # exit 1 means "not needed": an unreadable log or a missing wall time is exit 3
            print("cannot decide whether %s needs a third session: %s: %s" % (a.needs_third, type(e).__name__, e))
            return 3
        for w in why:
            print(w)
        return 0 if need else 1
    sessions, order = read_log(a.log)
    pick = set(a.sessions.split(",")) if a.sessions else None
    print("deciding sessions (no compiler cache), from %s" % a.log)
    for n in order:
        s = sessions[n]
        if not n.startswith("d"):
            continue
        if not s["ok"]:
            print("  %s %s: INCOMPLETE (no session/end); not used" % (n, s["variant"]))
            continue
        q = quantities(s)
        rss = max((c["rss"] or 0) for c in s["cmds"].values())
        wr = [s["cmds"][("Wk-revert", c)]["wall"] for c in ("t-kernel", "t-mesh") if ("Wk-revert", c) in s["cmds"]]
        print("  %s %s: K=%.1f s S=%.1f s Wk=%.1f s Ws=%.1f s; Wk-revert %s (not used); largest peak RSS %.2f GiB; target du %s; rustc %s; commit %s" % (
            n, s["variant"], q["K"], q["S"], q.get("Wk", float("nan")), q.get("Ws", float("nan")),
            ("%.1f s (%s)" % (sum(wr), " + ".join("%.1f" % w for w in wr))) if wr else "-", rss / 2**30, s["du"], s["rustc"], s["commit"]))
    means = {}
    for v in ("X", "Y"):
        names = variant_sessions(sessions, order, v, pick)
        if not names:
            print("no complete session of %s yet" % v)
            return 1
        qs = [quantities(sessions[n]) for n in names]
        means[v] = {k: mean([q[k] for q in qs]) for k in ("K", "S", "Wk", "Ws")}
        need, why = needs_third(sessions, order, v)
        print("  mean of %s over %s: %s" % (v, ",".join(names), " ".join("%s=%.1f" % (k, means[v][k]) for k in ("K", "S", "Wk", "Ws"))))
        if need:
            print("  %s: a third session is MANDATORY (>10%% on: %s)" % (v, "; ".join(why)))
    x, y = means["X"], means["Y"]
    dk, ds, dwk, dws = (pct(x[k], y[k]) for k in ("K", "S", "Wk", "Ws"))
    print("\nTable (mean of the sessions, wall seconds; change from X to Y):")
    print("  quantity        X         Y      change")
    for k, d in (("K", dk), ("S", ds), ("Wk", dwk), ("Ws", dws)):
        print("  %-8s %9.1f %9.1f %+8.1f%%" % (k, x[k], y[k], d))
    g = sccache_table(a.sccache_log)
    compare_mesh_step(sessions, order, pick)
    cold_kernel_counts(sessions, order)
    repeated_third(sessions, order)
    compiled_lines(sessions, order)
    res = outcome(dk, ds, dwk, dws, g)
    short = [v for v in ("X", "Y") if len(variant_sessions(sessions, order, v, pick)) < 2]
    if short:
        res += " [provisional: fewer than two complete deciding sessions of %s (Q4: the mean of a variant's two sessions)]" % ",".join(short)
    if g is None:
        res += " [provisional: the sccache guard of Q5 point 6 is not evaluated yet (no measured sccache session of both variants)]"
    # the user's 10.8 mean answer point 3: a third session run, or needed and not run, means stop and report
    ts = {v: third_status(sessions, order, v) for v in ("X", "Y")}
    why = []
    for v in ("X", "Y"):
        if ts[v][0]:
            why.append("a third session of %s was run" % v)
        if ts[v][1]:
            why.append("a third session of %s was needed (>10%%) and not run" % v)
    if why:
        third_report(sessions, order, pick, g)
        on = "the mean of all sessions" if pick is None else "the sessions picked by --sessions (the third-session data above uses every session)"
        res = "stop and report (%s; the rule does not decide alone on such data). The rule on the table above, %s, would give: %s" % ("; ".join(why), on, res)
    print("\nOutcome by the rule (computed only; nothing is acted on, the table is reported first): " + res)
    return 0


def selftest():
    tmp = "/tmp/m10-8-selftest"
    os.makedirs(tmp)  # fails if it exists: nothing is overwritten
    d_path = os.path.join(tmp, "raw-deciding.tsv")
    s_path = os.path.join(tmp, "raw-sccache.tsv")

    def lines(kind, plan):
        out = []
        # extra = the wall of the Wk-revert pair (the warm-up; 0 = the default 8 s); it must not enter Wk, Ws or the 10% test
        for n, (variant, k, mesh, agent, wk, ws, extra) in enumerate(plan, 1):
            sess = "%s%d" % (kind, n)
            base = ["2026-01-01T00:00:00+0000", "rustc <v>", "1.0", "abcdef123", variant]
            out.append(base + ["session/start", "session=%s commit=abcdef123 worktrees=39 no_cache=1" % sess])

            def cmd(cell, name, wall, comp, third=()):
                every = ["%s@0.1.0" % x for x in comp] + list(third)
                out.append(base + ["%s/%s/%s" % (sess, cell, name),
                                   "wall=%.1fs user=1s sys=1s max_rss_bytes=1073741824 (1.00 GiB) compiled_total=%d querymt_compiled=%d [%s] compiling=[%s] third=[%s] exit=0" % (
                                       wall, len(every), len(comp), ",".join(comp), ",".join(every), ",".join(third))])
            # third-party crates (Compiling lines without a path). X: libp2p is in the kernel's closure (the hack's
            # kameo/remote); Y: kameo is compiled twice (the kernel's feature set, then the mesh's), nothing else is
            if variant == "X":
                kt, mt = ["serde@1.0.0", "tokio@1.0.0", "libp2p@0.56.0"], ["iroh@1.0.0"]
            else:
                kt, mt = ["serde@1.0.0", "tokio@1.0.0", "kameo@0.22.2"], ["kameo@0.22.2", "libp2p@0.56.0", "iroh@1.0.0"]
            cmd("cold", "t-kernel", k, ["querymt-agent-kernel"], kt)
            mesh_c = ["querymt-remote", "querymt-agent-config", "querymt-agent-kernel"] + (["querymt-agent-index", "querymt-agent-knowledge", "querymt-agent-services"] if variant == "Y" else [])
            cmd("cold", "t-mesh", mesh, mesh_c, mt)
            cmd("cold", "t-agent", agent, [], ["tokio@1.0.0"] if variant == "Y" and kind == "s" and n == 2 else [])
            if kind == "d":
                cmd("probe-kernel", "t-kernel", wk / 2, [])
                cmd("probe-kernel", "t-mesh", wk / 2, [])
                cmd("Wk-revert", "t-kernel", (extra or 8.0) / 2, [])
                cmd("Wk-revert", "t-mesh", (extra or 8.0) / 2, [])
                cmd("probe-services", "t-kernel", ws / 2, [])
                cmd("probe-services", "t-mesh", ws / 2, [])
            out.append(base + ["size/%s-target" % sess, "30G /tmp/m10-8-%s-%s-target" % (sess, variant)])
            out.append(base + ["session/end", "session=%s" % sess])
        return ["\t".join(f) for f in out]

    cases = {
        # the Wk-revert pair differs by 75% between the two X sessions (8 s and 14 s): it must not enter Wk or Ws, and must not call for a third session
        "exclude": ([("X", 100, 50, 50, 20, 20, 8), ("Y", 70, 70, 55, 20.5, 22, 0), ("Y", 70, 70, 55, 20.5, 22, 0), ("X", 100, 50, 50, 20, 20, 14)], None),
        "keep": ([("X", 100, 50, 50, 20, 20, 0), ("Y", 95, 70, 55, 20, 20, 0), ("Y", 95, 70, 55, 20, 20, 0), ("X", 100, 50, 50, 20, 20, 0)], None),
        "ask": ([("X", 100, 50, 50, 20, 20, 0), ("Y", 85, 70, 50, 20, 20, 0), ("Y", 85, 70, 50, 20, 20, 0), ("X", 100, 50, 50, 20, 20, 0)], None),
        "guard": ([("X", 100, 50, 50, 20, 20, 0), ("Y", 70, 70, 55, 20.5, 22, 0), ("Y", 70, 70, 55, 20.5, 22, 0), ("X", 100, 50, 50, 20, 20, 0)],
                  [("X", 100, 50, 50, 0, 0, 0), ("X", 100, 50, 50, 0, 0, 0), ("Y", 100, 70, 70, 0, 0, 0), ("Y", 100, 70, 70, 0, 0, 0)]),
        # the user's 10.8 mean answer point 3: a third session was needed (X: 20 s and 25 s on the services pair) and not run
        "third needed, not run": ([("X", 100, 50, 50, 20, 20, 0), ("Y", 70, 70, 55, 20, 20, 0), ("Y", 70, 70, 55, 20, 20, 0), ("X", 100, 50, 50, 20, 25, 0)], None),
        # a third session of X was run (d5): the three ways of combining the sessions give different outcomes
        "third run": ([("X", 100, 50, 50, 20, 20, 0), ("Y", 90, 70, 55, 20, 20, 0), ("Y", 90, 70, 55, 20, 20, 0), ("X", 115, 50, 50, 20, 20, 0), ("X", 140, 50, 50, 20, 20, 0)], None),
    }
    for name, (plan, splan) in cases.items():
        with open(d_path, "w", encoding="utf-8") as fh:
            if name == "exclude":
                # session d2 stopped once (start, no end) and run again: it must count once, not twice
                d2 = [l for l in lines("d", plan) if "\td2/" in l or "session=d2" in l]
                fh.write("\n".join(d2[:3]) + "\n")
            fh.write("\n".join(lines("d", plan)) + "\n")
        sp = ""
        if splan:
            # order X Y Y X: warm-up and measured of each variant
            splan = [splan[0], splan[2], splan[3], splan[1]]
            with open(s_path, "w", encoding="utf-8") as fh:
                fh.write("\n".join(lines("s", splan)) + "\n")
            sp = s_path
        print("==== selftest case %r (synthetic numbers, not measurements)" % name)
        main(["--log", d_path, "--sccache-log", sp])
        print()
    # needs-third: a spread above 10% on one command
    plan = [("X", 100, 50, 50, 20, 20, 0), ("X", 100, 50, 50, 20, 20, 0)]
    plan[1] = ("X", 100, 50, 50, 20, 25, 0)
    with open(d_path, "w", encoding="utf-8") as fh:
        fh.write("\n".join(lines("d", plan)) + "\n")
    print("==== selftest needs-third X (a 25%% spread on the services pair): exit %d" % main(["--log", d_path, "--needs-third", "X"]))
    plan.append(("X", 100, 50, 50, 20, 25, 0))
    with open(d_path, "w", encoding="utf-8") as fh:
        fh.write("\n".join(lines("d", plan)) + "\n")
    print("==== selftest needs-third X after its third session was run (at most one extra per variant): exit %d" % main(["--log", d_path, "--needs-third", "X"]))
    # a command logged without its wall time (no-time-l-output): exit 3, not 1 (runner.sh stops instead of skipping)
    bad = [re.sub(r"wall=\S+ user=\S+ sys=\S+ max_rss_bytes=\d+ \([^)]*\)", "no-time-l-output", l) if "\td2/probe-services/t-mesh\t" in l else l
           for l in lines("d", plan[:2])]
    with open(d_path, "w", encoding="utf-8") as fh:
        fh.write("\n".join(bad) + "\n")
    print("==== selftest needs-third X on a log with a missing wall time (an error, not 'not needed'): exit %d" % main(["--log", d_path, "--needs-third", "X"]))
    for p in (d_path, s_path):
        if os.path.exists(p):
            os.remove(p)
    os.rmdir(tmp)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
