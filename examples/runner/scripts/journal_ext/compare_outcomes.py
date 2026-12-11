#!/usr/bin/env python3
"""Compare per-transaction outcomes of single-arm ledger runs.

Each input is a TSV written by skeleton_vs_perhash_bench --outcomes-out
(mode, block, position, success 0/1, gas). The first file is the reference;
every other file must list the same transactions in the same order. Prints
per-file totals, the number of transactions whose success or gas differs
from the reference, and the first differing transactions. Exit status 1
when any transaction differs.
"""
import sys
from itertools import zip_longest

SHOW = 20


def rows(path):
    with open(path) as f:
        for line in f:
            mode, block, pos, ok, gas = line.rstrip("\n").split("\t")
            yield mode, int(block), int(pos), int(ok), int(gas)


def main():
    paths = sys.argv[1:]
    if len(paths) < 2:
        sys.exit("usage: compare_outcomes.py REF.tsv OTHER.tsv [OTHER.tsv ...]")
    totals = [[None, 0, 0, 0] for _ in paths]  # mode, txs, successes, gas
    diffs = [0] * len(paths)
    shown = []
    for n, group in enumerate(zip_longest(*(rows(p) for p in paths))):
        if any(r is None for r in group):
            sys.exit(f"row {n}: files have different lengths")
        ref = group[0]
        for k, r in enumerate(group):
            t = totals[k]
            t[0] = r[0]
            t[1] += 1
            t[2] += r[3]
            t[3] += r[4]
            if r[1:3] != ref[1:3]:
                sys.exit(f"row {n}: {paths[k]} has block {r[1]} position {r[2]}, reference has {ref[1]} {ref[2]}")
            if k and r[3:] != ref[3:]:
                diffs[k] += 1
                if len(shown) < SHOW:
                    shown.append((ref[1], ref[2], ref[0], ref[3], ref[4], r[0], r[3], r[4]))
    for p, t in zip(paths, totals):
        print(f"{t[0]:<12} txs {t[1]:,}  successes {t[2]:,}  gas {t[3]:,}  ({p})")
    for p, d in zip(paths[1:], diffs[1:]):
        print(f"differing transactions vs reference: {d:,}  ({p})")
    for b, i, m0, ok0, g0, m1, ok1, g1 in shown:
        print(f"  block {b} position {i}: {m0} ok={ok0} gas={g0}  {m1} ok={ok1} gas={g1}")
    sys.exit(1 if any(diffs) else 0)


if __name__ == "__main__":
    main()
