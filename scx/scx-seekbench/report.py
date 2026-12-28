#!/usr/bin/env python3
"""Tables from the raw measurements.

usage: report.py RESULTS_DIR > RESULTS.md

RESULTS_DIR holds prep_*.tsv and main_prep_*.tsv (seekbench prep, this branch and main), seeks.tsv.gz
(seekbench run), warm.tsv.gz (warm.py), python.tsv.gz (pybench.py). Missing files leave their tables out."""
import csv, glob, gzip, os, statistics, sys
from collections import defaultdict

D = sys.argv[1]
MB = 1e6


def rows(pattern):
    for path in sorted(glob.glob(os.path.join(D, pattern))):
        with (gzip.open(path, "rt") if path.endswith(".gz") else open(path)) as f:
            for r in csv.DictReader(f, delimiter="\t"):
                r["_file"] = os.path.basename(path)
                yield r


def pct(v, q):
    v = sorted(v)
    return v[min(len(v) - 1, int(q / 100 * len(v)))] if v else float("nan")


def size_class(n):
    return "short (1-10)" if n <= 10 else "medium (11-30)" if n <= 30 else "long (31-50)"


def table(head, body):
    print("| " + " | ".join(head) + " |")
    print("|" + "|".join("---" if i == 0 else "---:" for i in range(len(head))) + "|")
    for r in body:
        print("| " + " | ".join(str(x) for x in r) + " |")
    print()


f1 = lambda x: f"{x:.1f}"
f2 = lambda x: f"{x:.2f}"

# ---------------------------------------------------------------- sizes and CPU per way of writing
prep = defaultdict(lambda: defaultdict(dict))  # variant -> file -> session -> row
frames = {}
for r in list(rows("prep_*.tsv")) + list(rows("main_prep_*.tsv")):
    v = ("main: " if r["_file"].startswith("main") else "") + r["variant"]
    prep[v][r["_file"]][r["session"]] = r
    frames[r["session"]] = int(r["frames"])
enc_summary = {}
if prep:
    print("## Size and CPU per way of writing\n")
    print(f"{len(frames)} sessions, {sum(frames.values())} frames. CPU seconds are sums over all sessions, the median of the runs "
          "(their number in the last column). Decode = every frame in order, borrowed from the reader, compared with the source.\n")
    base = None
    body = []
    for v in sorted(prep, key=lambda v: (not v.startswith("main"), v != "g60", v)):
        runs = prep[v]
        one = next(iter(runs.values()))
        size = sum(int(r["bytes"]) for r in one.values())
        ideal = sum(int(r["bytes_ideal"]) for r in one.values())
        med = lambda col: statistics.median(sum(int(r[col]) for r in run.values()) / 1e9 for run in runs.values() if len(run) == len(frames))
        enc, dg, di = med("enc_cpu_ns"), med("dec_group_cpu_ns"), med("dec_inplace_cpu_ns")
        if v == "g60":
            base = size
        enc_summary[v] = (size, ideal, enc, dg, di)
        body.append([v, f2(size / MB), f2(ideal / MB) if ideal != size else "", "", f1(enc), f1(dg), f1(di) if not v.startswith("main") else "", len(runs)])
    for b in body:
        b[3] = f"{100 * (enc_summary[b[0]][0] / base - 1):+.1f}%" if base else ""
    table(["Written as", "MB", "MB without repeats", "against g60", "Encode CPU s", "Decode CPU s, whole groups", "Decode CPU s, in place", "Runs"], body)

# ---------------------------------------------------------------- single seeks
seeks = defaultdict(list)  # cell -> (run, session, n, kind, wall ms, cpu ms, rss MB, bytes)
bad = 0
for r in rows("seeks*.tsv*"):
    run, session, n, kind = r["tag"].split("|")
    if r["ok"] != "1":
        bad += 1
        continue
    seeks[r["cell"]].append((int(run), session, int(n), kind, int(r["wall_ns"]) / 1e6, int(r["cpu_ns"]) / 1e6, int(r["peak_rss"]) / MB, int(r["bytes_needed"])))
ORDER = ["main", "prefix", "inplace", "logs", "g30-group", "g16-group", "g12-group", "g8-group", "g4-group", "g30-logs", "g16-logs", "g12-logs", "g8-logs", "g4-logs",
         "w1-inplace", "w1-logs", "a50-60-group", "a50-60-logs", "a60-30-logs", "a30-12-logs", "dstar-logs", "dstar12-logs", "main-disk", "logs-disk", "logs-mmap"]
cells = [c for c in ORDER if c in seeks] + sorted(c for c in seeks if c not in ORDER)
if seeks:
    total = sum(len(v) for v in seeks.values())
    print("## Single seeks, one new process each\n")
    print(f"{total} seeks, {bad} with wrong pixels or a failed process (must be 0). Wall time from opening the file to the frame's pixels, "
          "inside the process. ms; MB = 1e6 bytes; KB = 1000 bytes.\n")

    def line(c, sel):
        v = [s for s in seeks[c] if sel(s)]
        w = [s[4] for s in v]
        return [c, len(v), *(f1(pct(w, q)) for q in (50, 90, 95, 99)), f1(pct([s[5] for s in v], 50)), f1(pct([s[6] for s in v], 50)), f1(max(s[6] for s in v)), f1(pct([s[7] for s in v], 50) / 1e3)]

    HEAD = ["Cell", "Seeks", "p50", "p90", "p95", "p99", "CPU p50", "Peak RSS p50 MB", "Peak RSS max MB", "KB to read p50"]
    print("### Random frames, all sessions\n")
    table(HEAD, [line(c, lambda s: s[3] == "random") for c in cells])
    for cl in ["short (1-10)", "medium (11-30)", "long (31-50)"]:
        ns = len({s[1] for s in seeks[cells[0]] if size_class(s[2]) == cl})
        print(f"### Random frames, {cl} frames: {ns} sessions\n")
        table(HEAD, [line(c, lambda s: s[3] == "random" and size_class(s[2]) == cl) for c in cells])
    for kind in ["first", "middle", "last"]:
        print(f"### The {kind} frame\n")
        table(HEAD, [line(c, lambda s: s[3] == kind) for c in cells])
    print("### Median of random seeks per run\n")
    nruns = 1 + max(s[0] for v in seeks.values() for s in v)
    table(["Cell"] + [f"Run {r}" for r in range(nruns)], [[c] + [f1(pct([s[4] for s in seeks[c] if s[3] == "random" and s[0] == r], 50)) for r in range(nruns)] for c in cells])

# ---------------------------------------------------------------- warm
warm = defaultdict(list)
wbad = 0
for r in rows("warm*.tsv*"):
    wbad += r["ok"] != "1"
    warm[r["cell"]].append((int(r["seek"]), int(r["wall_ns"]) / 1e6, int(r["peak_rss"]) / MB, r["session"], int(r["run"])))
if warm:
    print("## Seeks with a reader that is open\n")
    print(f"One reader per session, a first seek and 20 more to random frames, 3 runs. {wbad} frames with wrong pixels (must be 0). ms.\n")
    body = []
    for c in ["main", "group", "logs"]:
        w = [s[1] for s in warm[c] if s[0] > 0]
        first = [s[1] for s in warm[c] if s[0] == 0]
        peak = defaultdict(float)
        for s in warm[c]:
            peak[s[3], s[4]] = max(peak[s[3], s[4]], s[2])
        body.append([c, len(w), *(f2(pct(w, q)) for q in (50, 90, 95, 99)), f1(pct(first, 50)), f1(pct(list(peak.values()), 50)), f1(max(peak.values()))])
    table(["Cell", "Seeks", "p50", "p90", "p95", "p99", "First seek p50", "Peak RSS p50 MB", "Peak RSS max MB"], body)

# ---------------------------------------------------------------- python
py = defaultdict(list)
pbad = 0
for r in rows("python*.tsv*"):
    pbad += r["same"] != "1"
    py[r["lib"]].append(r)
if py:
    print("## The Python package, end to end\n")
    print(f"As in scx/SPRINT.md: the file's bytes in memory, numpy arrays out, a new process per session and library. "
          f"{pbad} sessions where a library returned other pixels than the first one (must be 0).\n")
    body = []
    for lib, v in py.items():
        warm_all = [int(x) / 1e6 for r in v for x in r["warm_ns"].split(",")]
        runs = sorted({r["run"] for r in v})
        full = statistics.median(sum(int(r["full_cpu_ns"]) for r in v if r["run"] == run) / 1e9 for run in runs)
        cold = [int(r["cold_wall_ns"]) / 1e6 for r in v]
        body.append([lib, f1(pct(cold, 50)), f1(pct(cold, 90)), f1(pct(cold, 99)), f2(pct(warm_all, 50)), f2(pct(warm_all, 90)), f1(full), f1(pct([int(r["peak_rss"]) / MB for r in v], 50))])
    table(["Library", "First access p50 ms", "p90", "p99", "Later access p50 ms", "p90", "Decode all frames, CPU s", "Peak RSS p50 MB (whole process)"], body)

# ---------------------------------------------------------------- pareto
if seeks and enc_summary:
    print("## All five together\n")
    print("One row per way of writing and reading. A row is marked when no other row is at least as good in all five columns and better in one.\n")
    variant = lambda c: {"main": "g60", "prefix": "g60", "inplace": "g60", "logs": "g60"}.get(c, c.rsplit("-", 1)[0])
    pts = []
    for c in cells:
        if c.endswith("-disk") or c.endswith("-mmap") or variant(c) not in enc_summary:
            continue
        size, ideal, enc, dg, di = enc_summary[variant(c)]
        if c == "main" and "main: g60" in enc_summary:
            size, ideal, enc, dg, di = enc_summary["main: g60"]
        rnd = [s for s in seeks[c] if s[3] == "random"]
        dec = dg if c == "main" or c.endswith("group") or c == "prefix" else di
        pts.append((c, size / MB, enc, dec, pct([s[4] for s in rnd], 50), pct([s[6] for s in rnd], 50)))
    best = lambda p: not any(all(q[i] <= p[i] for i in range(1, 6)) and any(q[i] < p[i] for i in range(1, 6)) for q in pts)
    table(["Cell", "MB", "Encode CPU s", "Decode CPU s", "Cold seek p50 ms", "Peak RSS p50 MB", "Not dominated"],
          [[p[0], f2(p[1]), f1(p[2]), f1(p[3]), f1(p[4]), f1(p[5]), "yes" if best(p) else ""] for p in pts])

# ---------------------------------------------------------------- the best mix of group sizes within 2%
if seeks and enc_summary and "logs" in seeks:
    one = {v: next(iter(prep[v].values())) for v in prep if not v.startswith("main")}
    cand = [v for v in one if v + "-logs" in seeks and not v.startswith("dstar")]
    per = defaultdict(lambda: defaultdict(list))  # cell -> session -> random seeks
    for c in ["logs"] + [v + "-logs" for v in cand]:
        for s in seeks[c]:
            if s[3] == "random":
                per[c][s[1]].append(s[4])
    med = lambda c, s: statistics.median(per[c][s])
    base_size = sum(int(r["bytes"]) for r in one["g60"].values())
    print("## The most that other group sizes can give within a size budget\n")
    print("Each session written the way that reads fastest (median of its random seeks, read in place with logs), "
          "chosen with the measured times and sizes in hand, the sessions with the most gain per added byte first. "
          "No encoder can choose better than this, so it bounds what adaptive group sizes are worth.\n")
    body = []
    for budget in (0.0, 0.005, 0.01, 0.02, 0.05, 0.10):
        moves = []
        for s in frames:
            best = None
            for v in cand:
                gain = med("logs", s) - med(v + "-logs", s)
                extra = int(one[v][s]["bytes"]) - int(one["g60"][s]["bytes"])
                if abs(extra) <= 64:
                    continue  # the same block, in another wrapper at most
                if gain > 0 and (best is None or gain / max(extra, 1) > best[0]):
                    best = (gain / max(extra, 1), extra, v)
            if best:
                moves.append((best[0], best[1], best[2], s))
        chosen, spent = {}, 0
        for _, extra, v, s in sorted(moves, reverse=True):
            if spent + extra <= budget * base_size:
                chosen[s] = v
                spent += extra
        pool = [x for s in frames for x in per[chosen[s] + "-logs" if s in chosen else "logs"][s]]
        body.append([f"{100 * budget:.1f}%", len(chosen), f"{100 * spent / base_size:+.2f}%", f1(pct(pool, 50)), f1(pct(pool, 90)), f1(pct(pool, 99))])
    table(["Size budget", "Sessions written another way", "Size", "Cold seek p50 ms", "p90", "p99"], body)
