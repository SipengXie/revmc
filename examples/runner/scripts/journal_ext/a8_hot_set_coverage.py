"""A8: precompiled hot set plus online widening, against per-hash AOT
(Base 10K window, execution-time weighted, no compilation).

Both systems precompile a hot set chosen on the first half of the window and
are evaluated on the second half.

Inputs
  data/exclusive_per_block_base10k.tsv   mode, block, code_hash, microseconds
      (interpreter exclusive time per contract per block, the RQ4 weights)
  data/family_map_emse_base.tsv          code_hash -> fam_<skel> | solo_<hash>
      (used only for the RQ4 anchor)
  data/compile_bench_emse_base_sorted.json.units.jsonl
      per-unit compile time: per_hash rows keyed by code hash, skelot rows
      keyed skel_<skel> (one artifact per batch family)
  results/arrival_replay_base10k.json    818 families, members in arrival
      order (first block, then code hash), widening compile events (at_member)
  results/member_outcomes_base10k.json   widening jump-fallback members
Output
  JSON with the anchor, hot-set sizes, new-bytecode counts, coverage per
  window and compile work.

Definitions. T = [B0, S), E = [S, B0 + 10000), S = B0 + 5000. t(h, b) is the
TSV time of code hash h in block b. a(h), the arrival block, is the member's
first block in the arrival replay for family members and the first block
with a TSV row otherwise. h is new if a(h) >= S.

Hot sets (the RQ4 budget point): units sorted by descending time over T, the
smallest prefix reaching 75% of the total time over T.
  per-hash AOT: one unit per code hash.
  SkelOT: K_f = members of family f with a(h) < S, minus jump-fallback
  members. |K_f| >= 2 gives one family unit (time = sum over K_f); |K_f| = 1
  gives a per-hash unit for that member. Every other code hash is a per-hash
  unit. A family is hot when the unit covering K_f is in the hot set; its
  precompiled artifact is the widening version current at S.

Online, over E. A compile enqueued at block b is usable from block
b + max(1, ceil(ms / 2000)) (Base blocks are 2 s apart; the artifact is
published at the first block boundary after the compile finishes). ms is
the unit's batch compile time from the units file; queueing is not modelled.
  New member j of a hot SkelOT family (not a jump fallback): a widening
  compile event at member i >= the first new member is enqueued at a(i) with
  the family's compile time. j runs native from max(a(j), ready of the last
  such event with i <= j), or from a(j) when there is none (table only).
  Mode A, other new code hashes in both systems: compiled per-hash in the
  background from a(h), native from a(h) + max(1, ceil(ms_h / 2000)); a code
  hash without a per-hash row is never compiled.
  Mode B: other new code hashes stay on the interpreter in both systems.
  Code hashes seen in T but outside the hot set stay on the interpreter.
Coverage = native time over E / total time over E.

Anchor: the RQ4 ranking over the full window with family_map gives SkelOT 35
units and per-hash 67 units at 75% (numbers ledger section 8).
"""
import argparse, collections, hashlib, json, math, sys
from pathlib import Path

B0, NBLK, WIN = 38004930, 10000, 1000
END = B0 + NBLK
BLOCK_MS = 2000.0
HORIZONS = (6, 24)
POOL = "036b808f28ee440b"  # UniswapV3Pool, the dominant hot family on Base


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for blk in iter(lambda: f.read(1 << 20), b""):
            h.update(blk)
    return h.hexdigest()


def hot_prefix(times, tgt):
    total = sum(times.values())
    acc, out = 0.0, set()
    for k, v in sorted(times.items(), key=lambda kv: (-kv[1], kv[0])):
        acc += v
        out.add(k)
        if acc / total >= tgt:
            return out
    raise AssertionError("target not reached")


def delay(ms):
    return max(1, math.ceil(ms / BLOCK_MS))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", required=True)
    ap.add_argument("--results", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--split", type=int, default=5000,
                    help="blocks used to choose the hot set; the rest are the evaluation half")
    ap.add_argument("--target", type=float, default=0.75,
                    help="execution-time coverage the hot set reaches over the selection blocks")
    ap.add_argument("--hot-set-dir",
                    help="write the hot sets online_replay --hot-set reads: skelot.json, "
                         "per_hash_same_target.json, per_hash_same_units.json, per_hash_same_seconds.json")
    a = ap.parse_args()
    D, R = Path(a.data), Path(a.results)
    HALF, TARGET = a.split, a.target
    S = B0 + HALF
    assert 0 < HALF < NBLK and 0 < TARGET <= 1

    # Weights.
    tT = collections.defaultdict(float)
    tE = collections.defaultdict(lambda: collections.defaultdict(float))
    tall = collections.defaultdict(float)
    first_exec = {}
    with open(D / "exclusive_per_block_base10k.tsv") as f:
        for line in f:
            mode, b, h, us = line.rstrip("\n").split("\t")
            assert mode == "interpreter", mode
            b, us = int(b), float(us)
            assert B0 <= b < END, b
            tall[h] += us
            if b < S:
                tT[h] += us
            else:
                tE[h][b] += us
            if h not in first_exec or b < first_exec[h]:
                first_exec[h] = b

    # Anchor: RQ4 over the full window.
    fmap = dict(l.rstrip("\n").split("\t") for l in open(D / "family_map_emse_base.tsv"))
    unit_full = collections.defaultdict(float)
    for h, v in tall.items():
        unit_full[fmap[h]] += v
    n_sk, n_ph = len(hot_prefix(unit_full, 0.75)), len(hot_prefix(dict(tall), 0.75))
    print(f"anchor: RQ4 at 75% over the full window: SkelOT {n_sk} units, per-hash {n_ph}")
    if (n_sk, n_ph) != (35, 67):
        sys.exit("ANCHOR MISMATCH")

    # Compile times.
    ms_ph, ms_fam = {}, {}
    for l in open(D / "compile_bench_emse_base_sorted.json.units.jsonl"):
        r = json.loads(l)
        if r["mode"] == "per_hash":
            ms_ph[r["unit"]] = r["ms"]
        elif r["unit"].startswith("skel_"):
            ms_fam[r["unit"][5:]] = r["ms"]

    rep = json.load(open(R / "arrival_replay_base10k.json"))
    mo = json.load(open(R / "member_outcomes_base10k.json"))
    assert rep["start_block"] == B0 and rep["block_count"] == NBLK
    fams = rep["families_detail"]
    assert sum(len(f["variant_sets"]["widening"]["compile_events"]) for f in fams) == \
        rep["totals"]["widening"]["family_compiles"]
    jump = {h for v in mo["families"].values() for h in v["widening"]["jump_fallback"]}

    arrival = dict(first_exec)
    fam_of = {}
    for f in fams:
        for m in f["members"]:
            arrival[m["code_hash"]] = m["first_block"]
            fam_of[m["code_hash"]] = f["skel_hash"]

    # Hot sets over T.
    hot_ph = hot_prefix({h: v for h, v in tT.items() if v > 0}, TARGET)
    units = collections.defaultdict(float)
    known = {}
    for f in fams:
        k = [m["code_hash"] for m in f["members"] if m["first_block"] < S and m["code_hash"] not in jump]
        known[f["skel_hash"]] = k
    unit_of = {}
    for f in fams:
        k = known[f["skel_hash"]]
        for h in k:
            unit_of[h] = ("fam", f["skel_hash"]) if len(k) >= 2 else ("solo", h)
    for h, v in tT.items():
        if v > 0:
            units[unit_of.get(h, ("solo", h))] += v
    hot_sk = hot_prefix(dict(units), TARGET)
    hot_fams = set()
    for f in fams:
        k = known[f["skel_hash"]]
        if k and unit_of[k[0]] in hot_sk:
            hot_fams.add(f["skel_hash"])
    print(f"hot sets over the first {HALF} blocks at {100*TARGET:g}%: per-hash {len(hot_ph)} code hashes; SkelOT {len(hot_sk)} units "
          f"({sum(1 for u in hot_sk if u[0] == 'fam')} family units), {len(hot_fams)} hot families")

    # New members of hot families: native-from block under widening.
    native_from_sk = {}
    member_kind = {}
    widen_events = []
    for f in fams:
        sk = f["skel_hash"]
        if sk not in hot_fams:
            continue
        mem = f["members"]
        new_idx = [i for i, m in enumerate(mem) if m["first_block"] >= S]
        if not new_idx:
            continue
        ev = sorted(e["at_member"] for e in f["variant_sets"]["widening"]["compile_events"]
                    if e["at_member"] >= new_idx[0])
        if ev:
            if sk not in ms_fam:
                sys.exit(f"hot family {sk} widens in E but has no family compile time")
            d = delay(ms_fam[sk])
        ready = {i: mem[i]["first_block"] + d for i in ev}
        for i in new_idx:
            h = mem[i]["code_hash"]
            if h in jump:
                continue
            last = [e for e in ev if e <= i]
            native_from_sk[h] = max(mem[i]["first_block"], ready[last[-1]]) if last else mem[i]["first_block"]
            member_kind[h] = "widening" if i in ev else ("waits" if last and ready[last[-1]] > mem[i]["first_block"] else "table")
        widen_events += [(sk, i, mem[i]["first_block"], ms_fam[sk]) for i in ev]

    totE = sum(sum(bs.values()) for bs in tE.values())
    windows = list(range(HALF // WIN, NBLK // WIN))

    def native_time(h, frm):
        return sum(v for b, v in tE[h].items() if b >= frm)

    def coverage(system, mode, ph_set=None):
        ph_set = hot_ph if ph_set is None else ph_set
        per_win = collections.defaultdict(float)
        for h, bs in tE.items():
            if system == "per_hash":
                if h in ph_set:
                    frm = S
                elif mode == "A" and arrival[h] >= S and h in ms_ph:
                    frm = arrival[h] + delay(ms_ph[h])
                else:
                    continue
            else:
                u = unit_of.get(h, ("solo", h))
                if (h in unit_of or arrival[h] < S) and u in hot_sk:
                    frm = S
                elif h in native_from_sk:
                    frm = native_from_sk[h]
                elif mode == "A" and arrival[h] >= S and h in ms_ph:
                    frm = arrival[h] + delay(ms_ph[h])
                else:
                    continue
            for b, v in bs.items():
                if b >= frm:
                    per_win[(b - B0) // WIN] += v
        winT = collections.defaultdict(float)
        for bs in tE.values():
            for b, v in bs.items():
                winT[(b - B0) // WIN] += v
        return {"E": sum(per_win.values()) / totE,
                "per_window": {w: per_win[w] / winT[w] for w in windows}}

    cov = {f"{s}_{m}": coverage(s, m) for s in ("per_hash", "skelot") for m in ("A", "B")}

    # Per-hash AOT at SkelOT's offline budget: the same number of compiled
    # units, and the same compile seconds (units ranked by time over T).
    ranked = [h for h, v in sorted(tT.items(), key=lambda kv: (-kv[1], kv[0])) if v > 0]
    unit_ms = lambda u: ms_fam[u[1]] if u[0] == "fam" else ms_ph[u[1]]
    sk_budget_s = sum(unit_ms(u) for u in hot_sk) / 1e3
    ph_by_units = set(ranked[:len(hot_sk)])
    ph_by_secs, acc = set(), 0.0
    for h in ranked:
        if h not in ms_ph:
            continue
        if (acc + ms_ph[h]) / 1e3 > sk_budget_s:
            break
        acc += ms_ph[h]
        ph_by_secs.add(h)
    equal_budget = {
        "skelot_units": len(hot_sk), "skelot_offline_seconds": sk_budget_s,
        "per_hash_offline_seconds_at_target": sum(ms_ph[h] for h in hot_ph) / 1e3,
        "per_hash_same_units": {m: coverage("per_hash", m, ph_by_units)["E"] for m in ("A", "B")},
        "per_hash_same_seconds": {"units": len(ph_by_secs),
                                  **{m: coverage("per_hash", m, ph_by_secs)["E"] for m in ("A", "B")}},
    }
    new_share = sum(sum(tE[h].values()) for h in tE if arrival[h] >= S) / totE

    # New code hashes executed in E.
    new_exec = [h for h in tE if arrival[h] >= S]
    hotnew = [h for h in new_exec if h in native_from_sk]
    kinds = collections.Counter(member_kind[h] for h in hotnew)
    no_pool = [h for h in hotnew if fam_of.get(h) != POOL]
    kinds_no_pool = collections.Counter(member_kind[h] for h in no_pool)
    t_hotnew = sum(sum(tE[h].values()) for h in hotnew)
    gainB = sum(native_time(h, native_from_sk[h]) for h in hotnew)
    gainA = lossA = 0.0
    no_ph = 0
    for h in hotnew:
        if h not in ms_ph:
            no_ph += 1
            gainA += native_time(h, native_from_sk[h])
            continue
        p = arrival[h] + delay(ms_ph[h])
        s_ = native_from_sk[h]
        if s_ < p:
            gainA += sum(v for b, v in tE[h].items() if s_ <= b < p)
        elif s_ > p:
            lossA += sum(v for b, v in tE[h].items() if p <= b < s_)
    horizon = {k: sum(v for h in hotnew for b, v in tE[h].items() if arrival[h] <= b < arrival[h] + k) / totE
               for k in HORIZONS}

    # Compile work over E.
    new_all = [h for h in arrival if arrival[h] >= S]
    ph_new = [h for h in new_exec if h in ms_ph]
    sk_other = [h for h in ph_new if h not in native_from_sk]
    work = {
        "per_hash_A": {"compiles": len(ph_new), "seconds": sum(ms_ph[h] for h in ph_new) / 1e3},
        "skelot_A": {"compiles": len(sk_other) + len(widen_events),
                     "seconds": (sum(ms_ph[h] for h in sk_other) + sum(e[3] for e in widen_events)) / 1e3},
        "per_hash_B": {"compiles": 0, "seconds": 0.0},
        "skelot_B": {"compiles": len(widen_events), "seconds": sum(e[3] for e in widen_events) / 1e3},
    }

    out = {
        "inputs_sha256": {p: sha256(D / p) for p in ("exclusive_per_block_base10k.tsv",
                                                   "compile_bench_emse_base_sorted.json.units.jsonl")}
        | {p: sha256(R / p) for p in ("arrival_replay_base10k.json", "member_outcomes_base10k.json")},
        "split_blocks": HALF, "split_block": S, "target": TARGET,
        "anchor_rq4_full": {"skelot": n_sk, "per_hash": n_ph},
        "hot_set": {"per_hash_code_hashes": len(hot_ph), "skelot_units": len(hot_sk),
                    "skelot_family_units": sum(1 for u in hot_sk if u[0] == "fam"),
                    "hot_families": len(hot_fams)},
        "new_executed_in_E": len(new_exec), "new_appearing_in_E": len(new_all),
        "new_in_hot_families": {"total": len(hotnew), "table_only": kinds["table"],
                                "triggers_widening": kinds["widening"], "waits_for_widening": kinds["waits"],
                                "without_per_hash_time": no_ph},
        "widening_compiles_in_E": len(widen_events),
        "without_pool_family": {
            "new_in_hot_families": len(no_pool), "table_only": kinds_no_pool["table"],
            "triggers_widening": kinds_no_pool["widening"],
            "avoided_per_hash_seconds": sum(ms_ph[h] for h in no_pool
                                            if h in ms_ph and member_kind[h] == "table") / 1e3,
            "time_share_of_E": sum(sum(tE[h].values()) for h in no_pool) / totE,
        },
        "avoided_per_hash_seconds": sum(ms_ph[h] for h in hotnew
                                        if h in ms_ph and member_kind[h] == "table") / 1e3,
        "time_share_of_E": {"new_in_hot_families": t_hotnew / totE,
                            "skelot_native_on_them_mode_B": gainB / totE,
                            "skelot_gain_over_per_hash_mode_A": gainA / totE,
                            "skelot_loss_against_per_hash_mode_A": lossA / totE,
                            "first_k_blocks_after_arrival": horizon},
        "coverage": cov, "compile_work_E": work,
        "equal_budget": equal_budget, "time_share_of_E_all_new": new_share,
        "compile_cores_busy_E": {k: v["seconds"] / (HALF * BLOCK_MS / 1e3) for k, v in work.items()},
    }
    json.dump(out, open(a.out, "w"), indent=1)

    if a.hot_set_dir:
        hd = Path(a.hot_set_dir)
        hd.mkdir(parents=True, exist_ok=True)
        def dump(name, families, solos):
            json.dump({"split_blocks": HALF, "target": TARGET,
                       "families": sorted(families),
                       "solos": sorted(f"{h}" for h in solos)},
                      open(hd / f"{name}.json", "w"), indent=1)
        dump("skelot", [u[1] for u in hot_sk if u[0] == "fam"],
             [u[1] for u in hot_sk if u[0] == "solo"])
        dump("per_hash_same_target", [], hot_ph)
        dump("per_hash_same_units", [], ph_by_units)
        dump("per_hash_same_seconds", [], ph_by_secs)
        print(f"hot sets written to {hd}")

    print(f"new code hashes executed in E: {len(new_exec)} (appearing: {len(new_all)}); "
          f"in hot SkelOT families: {len(hotnew)} = table only {kinds['table']}, "
          f"trigger widening {kinds['widening']}, wait for a widening {kinds['waits']}")
    print(f"widening compiles in E: {len(widen_events)}")
    print(f"without the {POOL} family: {len(no_pool)} new hot-family members, table only "
          f"{kinds_no_pool['table']}, triggers widening {kinds_no_pool['widening']}, "
          f"{sum(ms_ph[h] for h in no_pool if h in ms_ph and member_kind[h] == 'table') / 1e3:.0f} s of "
          f"per-hash compiling avoided")
    print(f"time share of E: new hot-family members {100*t_hotnew/totE:.2f}%; SkelOT native on them (mode B) "
          f"{100*gainB/totE:.2f}%; mode A gain {100*gainA/totE:.3f}%, loss {100*lossA/totE:.3f}%; "
          + ", ".join(f"first {k} blocks {100*v:.3f}%" for k, v in horizon.items()))
    print("coverage of E (overall, then windows " + ",".join(map(str, windows)) + "):")
    for k, c in cov.items():
        print(f"  {k:12} {100*c['E']:6.2f}%   " + " ".join(f"{100*c['per_window'][w]:6.2f}" for w in windows))
    print("compile work over E:", {k: (v["compiles"], round(v["seconds"], 1)) for k, v in work.items()})
    print(f"all new code hashes carry {100*new_share:.2f}% of E; compile cores kept busy over E: "
          + ", ".join(f"{k} {v['seconds'] / (HALF * BLOCK_MS / 1e3):.2f}" for k, v in work.items()))
    eb = equal_budget
    print(f"equal offline budget: SkelOT {eb['skelot_units']} units, {eb['skelot_offline_seconds']:.0f} s "
          f"(per-hash at the same target: {eb['per_hash_offline_seconds_at_target']:.0f} s); per-hash with the same units covers "
          f"A {100*eb['per_hash_same_units']['A']:.2f}% B {100*eb['per_hash_same_units']['B']:.2f}%; "
          f"with the same seconds ({eb['per_hash_same_seconds']['units']} units) A "
          f"{100*eb['per_hash_same_seconds']['A']:.2f}% B {100*eb['per_hash_same_seconds']['B']:.2f}%")


if __name__ == "__main__":
    main()
