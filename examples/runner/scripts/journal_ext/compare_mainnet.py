#!/usr/bin/env python3
"""Compare replayed transaction outcomes with mainnet receipts.

Inputs: an --outcomes-out TSV of skeleton_vs_perhash_bench (mode, block,
position, tx type, success, gas) and a fetch_receipts.py TSV (block,
position, type, status, gasUsed). Every receipt must have a replay outcome of
the same type and every outcome a receipt. Deposits (type 0x7e), which the
replay executes untimed before the measured transactions, are counted
separately. Prints the number of transactions whose success and gas both
equal the receipt, the differences by transaction type, and the first
differing transactions. Exit status 1 when a transaction is missing on either
side or any transaction differs.
"""
import sys
from collections import Counter

DEPOSIT = 0x7E


def main():
    outcomes, receipts = sys.argv[1], sys.argv[2]
    mine = {}
    for line in open(outcomes):
        _, b, i, t, ok, gas = line.rstrip("\n").split("\t")
        mine[(int(b), int(i))] = (int(t), int(ok), int(gas))
    n = same = deposits = deposits_same = 0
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
        mt, mok, mgas = mine[(b, i)]
        if mt != t:
            sys.exit(f"block {b} position {i}: replay has type {mt}, receipt has type {t}")
        match = (mok, mgas) == (ok, gas)
        if t == DEPOSIT:
            deposits += 1
            deposits_same += match
        else:
            n += 1
            same += match
        if not match:
            by_type[t] += 1
            if len(shown) < 20:
                shown.append((b, i, t, (mok, mgas), (ok, gas)))
    blocks = {b for b, _ in seen}
    print(f"blocks {len(blocks):,}  non-deposit txs {n:,}  identical status+gas {same:,}  differ {n - same:,}")
    print(f"deposits {deposits:,}  identical status+gas {deposits_same:,}  differ {deposits - deposits_same:,}")
    print("differences by tx type:", dict(by_type))
    for b, i, t, m, r in shown:
        print(f"  block {b} position {i} type {t}: replay {m} mainnet {r}")
    unreceipted = set(mine) - seen
    if unreplayed:
        missing_blocks = sorted({b for b, _ in unreplayed})
        print(f"{len(unreplayed):,} receipts in {len(missing_blocks):,} blocks have no replay outcome, e.g. blocks {missing_blocks[:5]}")
    if unreceipted:
        print(f"{len(unreceipted):,} replay outcomes have no receipt, e.g. {sorted(unreceipted)[:3]}")
    differ = (n - same) + (deposits - deposits_same)
    sys.exit(1 if unreplayed or unreceipted or differ else 0)


if __name__ == "__main__":
    main()
