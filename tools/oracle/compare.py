"""Compare reference-engine results with ours (both in oracle JSON lines).

Usage:
    python3 -I tools/oracle/compare.py <reference.jsonl> <ours.jsonl> [--top N] [--show K]

For every query it reports whether the totals agree, how many of the
returned paths agree (case-insensitive), how many shared paths carry the
same match score, and the overlap of the top-N lists taking score ties into
account (two lists agree on the top N when the N-th best score is the same
and every path scoring above it is shared). Exit status is non-zero on any
disagreement, so the script doubles as a regression gate.
"""

import argparse
import json
import sys


def load(path):
    out = {}
    with open(path, encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if line:
                d = json.loads(line)
                out[d["query"]] = d
    return out


def scores(d):
    return {r["path"].lower(): r["match_score"] for r in d["results"]}


def top_agrees(ref, ours, n):
    a = sorted(ref.items(), key=lambda kv: -kv[1])[:n]
    b = sorted(ours.items(), key=lambda kv: -kv[1])[:n]
    if not a and not b:
        return True
    if len(a) != len(b) or a[-1][1] != b[-1][1]:
        return False
    cut = a[-1][1]
    above_a = {p for p, s in a if s > cut}
    above_b = {p for p, s in b if s > cut}
    return above_a == above_b


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("reference")
    ap.add_argument("ours")
    ap.add_argument("--top", type=int, default=10)
    ap.add_argument("--show", type=int, default=3)
    a = ap.parse_args()
    ref, ours = load(a.reference), load(a.ours)
    bad = 0
    print(f"{'query':<18} {'total ref/ours':>15} {'paths':>12} {'scores':>12} {'top':>4}")
    for q, r in ref.items():
        o = ours.get(q)
        if o is None:
            print(f"{q:<18} missing from ours")
            bad += 1
            continue
        rs, os_ = scores(r), scores(o)
        shared = rs.keys() & os_.keys()
        same = sum(1 for p in shared if rs[p] == os_[p])
        union = len(rs.keys() | os_.keys())
        top = top_agrees(rs, os_, a.top)
        ok = r["total"] == o["total"] and len(shared) == union and same == len(shared) and top
        bad += not ok
        mark = "" if ok else "  <-- differs"
        print(f"{q:<18} {r['total']:>7}/{o['total']:<7} {len(shared):>5}/{union:<6} {same:>5}/{len(shared):<6} {'ok' if top else 'NO':>4}{mark}")
        if not ok and a.show:
            only_r = sorted(rs.keys() - os_.keys(), key=lambda p: -rs[p])[: a.show]
            only_o = sorted(os_.keys() - rs.keys(), key=lambda p: -os_[p])[: a.show]
            diff = sorted((p for p in shared if rs[p] != os_[p]), key=lambda p: -rs[p])[: a.show]
            for p in only_r:
                print(f"      only ref  {rs[p]:>6}  {p[-80:]}")
            for p in only_o:
                print(f"      only ours {os_[p]:>6}  {p[-80:]}")
            for p in diff:
                print(f"      score     {rs[p]:>6} vs {os_[p]:<6} {p[-70:]}")
    print(f"\n{len(ref) - bad}/{len(ref)} queries agree")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
