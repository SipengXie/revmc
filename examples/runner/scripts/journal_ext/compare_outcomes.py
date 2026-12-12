#!/usr/bin/env python3
"""Compare per-transaction outcomes of single-arm ledger runs.

Each input is a TSV written by skeleton_vs_perhash_bench --outcomes-out
(mode, block, position, tx type, success 0/1, gas). The first file is the
reference; every other file must list the same transactions in the same
order. Prints per-file totals of the measured (non-deposit) transactions and
of the deposits, the number of transactions whose success or gas differs from
the reference, and the first differing transactions. Exit status 1 when any
transaction differs.
"""
import sys
from itertools import zip_longest

SHOW = 20
DEPOSIT = 0x7E


def rows(path):
    with open(path) as f:
        for line in f:
            mode, block, pos, tx_type, ok, gas = line.rstrip("\n").split("\t")
            yield mode, int(block), int(pos), int(tx_type), int(ok), int(gas)


def main():
    paths = sys.argv[1:]
    if len(paths) < 2:
        sys.exit("usage: compare_outcomes.py REF.tsv OTHER.tsv [OTHER.tsv ...]")
    # mode, txs, successes, gas, deposits
    totals = [[None, 0, 0, 0, 0] for _ in paths]
    diffs = [0] * len(paths)
    shown = []
    for n, group in enumerate(zip_longest(*(rows(p) for p in paths))):
        if any(r is None for r in group):
            sys.exit(f"row {n}: files have different lengths")
        ref = group[0]
        for k, r in enumerate(group):
            if r[1:4] != ref[1:4]:
                sys.exit(f"row {n}: {paths[k]} has block {r[1]} position {r[2]} type {r[3]}, reference has {ref[1:4]}")
            t = totals[k]
            t[0] = r[0]
            if r[3] == DEPOSIT:
                t[4] += 1
            else:
                t[1] += 1
                t[2] += r[4]
                t[3] += r[5]
            if k and r[4:] != ref[4:]:
                diffs[k] += 1
                if len(shown) < SHOW:
                    shown.append((ref[1], ref[2], ref[0], ref[4], ref[5], r[0], r[4], r[5]))
    for p, t in zip(paths, totals):
        print(f"{t[0]:<12} txs {t[1]:,}  successes {t[2]:,}  gas {t[3]:,}  deposits {t[4]:,}  ({p})")
    for p, d in zip(paths[1:], diffs[1:]):
        print(f"differing transactions vs reference: {d:,}  ({p})")
    for b, i, m0, ok0, g0, m1, ok1, g1 in shown:
        print(f"  block {b} position {i}: {m0} ok={ok0} gas={g0}  {m1} ok={ok1} gas={g1}")
    sys.exit(1 if any(diffs) else 0)


if __name__ == "__main__":
    main()
