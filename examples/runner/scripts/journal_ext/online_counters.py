"""Acceptance counters over one or more online_replay outputs.

Usage: online_counters.py <online.json> [...]

Sums the event counters over the given runs and fails (exit 1) when any run
diverged from the interpreter, compared no transaction, or when any of these
is zero: a descriptor-seeded family compile at a family's first member, a
widening recompile, a lazy migration of a member from an older family
version, interpreter execution of a member while its family artifact was
compiling (a founder waiting for its own per-hash artifact does not count),
a static-jump fallback.
"""
import json
import sys

counts = {
    "seeded_first_member_family_compile": 0,
    "recompile": 0,
    "migration": 0,
    "interpreter_while_family_compiling": 0,
    "jump_fallback": 0,
}
bad = []
for path in sys.argv[1:]:
    run = json.load(open(path))
    t = run["totals"]
    print(f"{path}: policy {run['policy']}, blocks {run['start_block']}+{run['block_count']}, "
          f"txs compared {t['txs_compared']}, tx mismatches {t['tx_mismatches']}, "
          f"state mismatches {t['state_mismatches']}, events {t['events']}")
    if t["tx_mismatches"] or t["state_mismatches"] or t["txs_compared"] == 0:
        bad.append(f"{path}: mismatches or no transactions")
    for ev in run["events"]:
        k = ev["kind"]
        if k == "family_compile" and ev.get("member_index") == 0 and ev.get("detail") in (
            "compiler_immutables", "eip1167_clone"
        ):
            counts["seeded_first_member_family_compile"] += 1
        elif k == "migration" and ev.get("detail", "").startswith("from v"):
            counts["migration"] += 1
        elif k == "interpreter_while_compiling" and ev.get("detail", "").startswith("waiting for family"):
            counts["interpreter_while_family_compiling"] += 1
        elif k in ("recompile", "jump_fallback"):
            counts[k] += 1
for k, v in counts.items():
    print(f"  {k:38s} {v}")
    if v == 0:
        bad.append(f"counter {k} is zero")
if bad:
    print("FAIL: " + "; ".join(bad))
    sys.exit(1)
print("OK: all counters nonzero, 0 mismatches")
