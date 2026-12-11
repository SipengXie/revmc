"""A3: compile-time-weighted cost of the online admission policies (Base 10K).

Inputs
  data/compile_bench_emse_base_sorted.json.units.jsonl   rows {mode, unit, ms}
      per_hash arm: 19,130 rows keyed by code hash; skelot arm: 10,037 rows,
      817 family rows keyed skel_<hash> and 9,220 rows keyed by code hash
  data/compile_bench_emse_base_allvariant.json.units.jsonl   817 all-variant
      family rows keyed skel_<hash>
  results/arrival_replay_base10k.json    per-family per-policy compile events
      (at_member, variant_ordinals) for seven policies
  results/member_outcomes_base10k.json   (member_replay.py) members sent
      per-hash per policy: first member, rejection, jump fallback
Output
  JSON with the anchor check and per-policy serial-equivalent seconds.

All times are sums of unit ms (serial-equivalent, ledger section 5), not
16-thread wall clock.

Formula, per policy p:
  online(p) = sum over the 9,217 per-hash bytecodes of their skelot-arm row
            + sum over members sent per-hash under p of their own row
              (skelot arm when it has a code-hash row, else the per_hash arm;
              the per_hash-arm part is reported as mixed-arm seconds)
            + sum over compile events of the family row priced by the event's
              variant set V against the family's hindsight split set H and
              its all-variant set A:
                V == H         -> skelot-arm split row (point)
                V == A         -> all-variant row (point)
                otherwise      -> interval. Plan form: split row as the low
                                  end, all-variant row as the high end
                                  (online_s_plan_split / online_s_plan_allvariant).
                                  For some families the all-variant row is the
                                  faster one, so the plan form can come out
                                  with low > high; the envelope form takes
                                  min / max of the two rows per event
                                  (online_s_low / online_s_high). Families
                                  whose all-variant row is faster are listed.
  batch     = skelot-arm rows of the 817 families + the 9,217 per-hash rows
Arm check: the 9,217 per-hash bytecodes have a row in both arms; the ratio
of their sums bounds the arm-to-arm noise carried by the mixed-arm seconds.
The static-jump-degraded family (3 members, no family row in either file) is
excluded from both sides; its 3 skelot-arm rows are reported separately.

Anchor (ledger section 5): skelot-arm ms over the 817 family rows = 10,385.3 s,
all-variant rows over the same families = 12,690.8 s.
"""
import argparse, collections, hashlib, json, sys
from pathlib import Path

POLICIES = ["conservative", "widening", "versioned", "all_variant",
            "descriptor_oracle", "descriptor_real", "descriptor_only"]


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for blk in iter(lambda: f.read(1 << 20), b""):
            h.update(blk)
    return h.hexdigest()


def rows(path):
    out = collections.defaultdict(dict)
    for line in open(path):
        r = json.loads(line)
        assert r["unit"] not in out[r["mode"]], ("duplicate unit", r["unit"])
        out[r["mode"]][r["unit"]] = r["ms"] / 1000.0
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", required=True)
    ap.add_argument("--results", required=True)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    D, R = Path(a.data), Path(a.results)
    srt = rows(D / "compile_bench_emse_base_sorted.json.units.jsonl")
    av = rows(D / "compile_bench_emse_base_allvariant.json.units.jsonl")
    ph, sk, avs = srt["per_hash"], srt["skelot"], av["skelot"]
    assert len(ph) == 19130 and len(sk) == 10037 and len(avs) == 817 and set(av) == {"skelot"}
    fam_units = {u for u in sk if u.startswith("skel_")}
    assert len(fam_units) == 817 and set(avs) == fam_units
    sk_split = sum(sk[u] for u in fam_units)
    av_sum = sum(avs[u] for u in fam_units)
    print(f"anchor: skelot-arm 817 family rows {sk_split:.1f} s (expect 10385.3); all-variant {av_sum:.1f} s (expect 12690.8)")
    if round(sk_split, 1) != 10385.3 or round(av_sum, 1) != 12690.8:
        sys.exit("ANCHOR MISMATCH")

    rep = json.load(open(R / "arrival_replay_base10k.json"))
    mo = json.load(open(R / "member_outcomes_base10k.json"))
    fams = rep["families_detail"]
    assert all("variant_sets" in f for f in fams) and "descriptor_only" in rep["totals"]
    fam_map = dict(l.split("\t") for l in (D / "family_map_emse_base.tsv").read_text().splitlines())
    per_hash_codes = [h for h, u in fam_map.items() if u.startswith("solo_")]
    assert len(per_hash_codes) == 9217
    missing = [h for h in per_hash_codes if h not in sk]
    assert not missing, missing[:3]
    singles = sum(sk[h] for h in per_hash_codes)

    degraded = [f for f in fams if "skel_" + f["skel_hash"] not in fam_units]
    assert len(degraded) == 1 and degraded[0]["size"] == 3
    deg = degraded[0]
    deg_rows = {m["code_hash"]: sk[m["code_hash"]] for m in deg["members"]}
    code_rows = {u for u in sk if not u.startswith("skel_")}
    assert code_rows == set(per_hash_codes) | set(deg_rows)

    batch = sk_split + singles
    # Same code compiled in both arms: the arm-to-arm ratio over the 9,217
    # per-hash bytecodes shows the noise that mixing the two arms brings in.
    singles_ph = sum(ph[h] for h in per_hash_codes)
    print(f"arm check: 9,217 per-hash bytecodes, per_hash arm {singles_ph:.1f} s vs skelot arm {singles:.1f} s "
          f"(ratio {singles_ph/singles:.4f})")
    print(f"batch (817 family rows + 9,217 per-hash rows): {batch:.1f} s; skelot arm total {sum(sk.values()):.1f} s; "
          f"degraded family rows {sum(deg_rows.values()):.1f} s")

    faster = sorted(({"skel_hash": u[5:], "split_s": sk[u], "allvariant_s": avs[u]}
                     for u in fam_units if avs[u] < sk[u]), key=lambda r: r["allvariant_s"] - r["split_s"])
    print(f"families whose all-variant row is faster than the split row: {len(faster)} / 817; "
          f"largest gaps: " + ", ".join(f"{r['skel_hash']} {r['split_s']:.1f}->{r['allvariant_s']:.1f} s" for r in faster[:5]))
    res = {}
    for p in POLICIES:
        lo = hi = singles
        plan_s = plan_a = singles
        mixed = 0.0
        own_rows = 0.0
        n_member_rows = 0
        cls = collections.Counter()
        inverted = 0
        for f in fams:
            if f is deg:
                continue
            u = "skel_" + f["skel_hash"]
            o = mo["families"][f["skel_hash"]][p]
            for k in ("naive_first", "rejected", "jump_fallback"):
                for h in o[k]:
                    n_member_rows += 1
                    if h in sk:
                        own_rows += sk[h]
                    else:
                        mixed += ph[h]
            H = [v["ordinal"] for v in f["variant_pushes"]]
            A = f["variant_sets"]["all_variant"]["compile_events"][0]["variant_ordinals"]
            for e in f["variant_sets"][p]["compile_events"]:
                V = e["variant_ordinals"]
                if V == H:
                    c = "split"
                    lo += sk[u]; hi += sk[u]
                    plan_s += sk[u]; plan_a += sk[u]
                elif V == A:
                    c = "all_variant"
                    lo += avs[u]; hi += avs[u]
                    plan_s += avs[u]; plan_a += avs[u]
                else:
                    sv, sh = set(V), set(H)
                    c = ("interval_subset_of_split" if sv < sh else
                         "interval_superset_of_split" if sv > sh else "interval_incomparable")
                    lo += min(sk[u], avs[u]); hi += max(sk[u], avs[u])
                    plan_s += sk[u]; plan_a += avs[u]
                    if avs[u] < sk[u]:
                        inverted += 1
                cls[c] += 1
        lo += own_rows + mixed
        hi += own_rows + mixed
        plan_s += own_rows + mixed
        plan_a += own_rows + mixed
        units = 9217 + sum(rep["totals"][p][k] for k in ("first_member_naive", "rejected", "jump_fallback", "family_compiles"))
        res[p] = {"online_s_plan_split": plan_s, "online_s_plan_allvariant": plan_a,
                  "delta_pct_plan_split": 100 * (plan_s - batch) / batch,
                  "delta_pct_plan_allvariant": 100 * (plan_a - batch) / batch,
                  "online_s_low": lo, "online_s_high": hi,
                  "delta_s_low": lo - batch, "delta_s_high": hi - batch,
                  "delta_pct_low": 100 * (lo - batch) / batch, "delta_pct_high": 100 * (hi - batch) / batch,
                  "member_rows": n_member_rows, "member_rows_s": own_rows + mixed,
                  "mixed_arm_s": mixed, "mixed_arm_share_low": mixed / lo, "mixed_arm_share_high": mixed / hi,
                  "event_classes": dict(cls), "interval_events_allvariant_row_faster": inverted,
                  "units_incl_degraded_family": units,
                  "units_delta_pct_vs_10036": 100 * (units - 10036) / 10036}
    out = {"replay_sha256": sha256(R / "arrival_replay_base10k.json"),
           "member_outcomes_sha256": sha256(R / "member_outcomes_base10k.json"),
           "anchor": {"skelot_family_rows_s": sk_split, "allvariant_family_rows_s": av_sum},
           "batch_s": batch, "per_hash_rows_s": singles,
           "arm_check_per_hash_codes": {"per_hash_arm_s": singles_ph, "skelot_arm_s": singles, "ratio": singles_ph / singles},
           "degraded_family": {"skel_hash": deg["skel_hash"], "skelot_arm_rows_s": deg_rows,
                               "note": "no family row in either file; excluded from batch and online"},
           "allvariant_row_faster_families": faster,
           "policies": res}
    json.dump(out, open(a.out, "w"), indent=1)
    print("plan form (split row low end, all-variant row high end):")
    for p in POLICIES:
        r = res[p]
        print(f"  {p:18} {r['online_s_plan_split']:.0f} ({r['delta_pct_plan_split']:+.2f}%) .. "
              f"{r['online_s_plan_allvariant']:.0f} ({r['delta_pct_plan_allvariant']:+.2f}%)")
    print("envelope form (per-event min..max of the two rows):")
    print(f"{'policy':18} {'online s (low..high)':>24} {'vs batch':>18} {'mixed-arm s':>12} {'share':>6} {'units':>7} {'units%':>7}  events")
    for p in POLICIES:
        r = res[p]
        rng = f"{r['online_s_low']:.0f}..{r['online_s_high']:.0f}" if r["online_s_low"] != r["online_s_high"] else f"{r['online_s_low']:.0f}"
        d = (f"{r['delta_pct_low']:+.2f}%..{r['delta_pct_high']:+.2f}%" if r["online_s_low"] != r["online_s_high"]
             else f"{r['delta_pct_low']:+.2f}%")
        print(f"{p:18} {rng:>24} {d:>18} {r['mixed_arm_s']:>12.1f} {100*r['mixed_arm_share_low']:>5.1f}% "
              f"{r['units_incl_degraded_family']:>7} {r['units_delta_pct_vs_10036']:>+6.1f}%  {r['event_classes']}")


if __name__ == "__main__":
    main()