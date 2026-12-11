#!/usr/bin/env python3
"""Compare replayed transaction outcomes with mainnet receipts.

Inputs: an --outcomes-out TSV of skeleton_vs_perhash_bench (mode, block,
position, success, gas) and a fetch_receipts.py TSV (block, position, type,
status, gasUsed). Deposits (type 0x7e) are not executed by the replay and
are counted separately. Blocks the replay skipped are left out. Prints the
number of transactions whose success and gas both equal the receipt, the
differences by transaction type, and the first differing transactions.
Exit status 1 when any non-deposit transaction differs.
"""
import sys
from collections import Counter


def main():
    outcomes, receipts = sys.argv[1], sys.argv[2]
    mine = {}
    for line in open(outcomes):
        _, b, i, ok, gas = line.rstrip("\n").split("\t")
        mine[(int(b), int(i))] = (int(ok), int(gas))
    blocks = {b for b, _ in mine}
    n = same = deposits = 0
    by_type = Counter()
    shown = []
    seen = set()
    for line in open(receipts):
        b, i, t, ok, gas = map(int, line.split("\t"))
        if b not in blocks:
            continue
        seen.add((b, i))
        if t == 0x7E:
            deposits += 1
            continue
        n += 1
        if (b, i) not in mine:
            sys.exit(f"block {b} position {i}: no replay outcome")
        if mine[(b, i)] == (ok, gas):
            same += 1
        else:
            by_type[t] += 1
            if len(shown) < 20:
                shown.append((b, i, t, mine[(b, i)], (ok, gas)))
    missing = set(mine) - seen
    if missing:
        sys.exit(f"{len(missing)} replay outcomes have no receipt, e.g. {sorted(missing)[:3]}")
    print(f"blocks {len(blocks):,}  non-deposit txs {n:,}  identical status+gas {same:,}  differ {n - same:,}  deposits {deposits:,}")
    print("differences by tx type:", dict(by_type))
    for b, i, t, m, r in shown:
        print(f"  block {b} position {i} type {t}: replay {m} mainnet {r}")
    sys.exit(1 if same != n else 0)


if __name__ == "__main__":
    main()
