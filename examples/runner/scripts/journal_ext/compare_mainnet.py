#!/usr/bin/env python3
"""Compare replayed transaction outcomes with mainnet receipts.

Inputs: an --outcomes-out TSV of skeleton_vs_perhash_bench (mode, block,
position, success, gas) and a fetch_receipts.py TSV (block, position, type,
status, gasUsed). Every receipt must have a replay outcome and every outcome
a receipt. Deposits (type 0x7e) are not executed by the replay and are
counted separately. Prints the number of transactions whose success and gas
both equal the receipt, the differences by transaction type, and the first
differing transactions. Exit status 1 when a transaction is missing on either
side or any non-deposit transaction differs.
"""
import sys
from collections import Counter


def main():
    outcomes, receipts = sys.argv[1], sys.argv[2]
    mine = {}
    for line in open(outcomes):
        _, b, i, ok, gas = line.rstrip("\n").split("\t")
        mine[(int(b), int(i))] = (int(ok), int(gas))
    n = same = deposits = 0
    by_type = Counter()
    shown = []
    seen = set()
    unreplayed = set()
    for line in open(receipts):
        b, i, t, ok, gas = map(int, line.split("\t"))
        seen.add((b, i))
        if (b, i) not in mine:
            unreplayed.add((b, i))
            continue
        if t == 0x7E:
            deposits += 1
            continue
        n += 1
        if mine[(b, i)] == (ok, gas):
            same += 1
        else:
            by_type[t] += 1
            if len(shown) < 20:
                shown.append((b, i, t, mine[(b, i)], (ok, gas)))
    blocks = {b for b, _ in seen}
    print(f"blocks {len(blocks):,}  non-deposit txs {n:,}  identical status+gas {same:,}  differ {n - same:,}  deposits {deposits:,}")
    print("differences by tx type:", dict(by_type))
    for b, i, t, m, r in shown:
        print(f"  block {b} position {i} type {t}: replay {m} mainnet {r}")
    unreceipted = set(mine) - seen
    if unreplayed:
        missing_blocks = sorted({b for b, _ in unreplayed})
        print(f"{len(unreplayed):,} receipts in {len(missing_blocks):,} blocks have no replay outcome, e.g. blocks {missing_blocks[:5]}")
    if unreceipted:
        print(f"{len(unreceipted):,} replay outcomes have no receipt, e.g. {sorted(unreceipted)[:3]}")
    sys.exit(1 if unreplayed or unreceipted or same != n else 0)


if __name__ == "__main__":
    main()
