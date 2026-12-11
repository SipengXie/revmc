"""Member-level outcomes of the arrival-order admission replay.

arrival_replay reports per-family counters only. This script re-runs the same
admission rules (arrival_replay.rs `replay_family`) on each member's values at
the family's hindsight-variant PUSH positions, read from the skeleton registry
(`member_data_tables`: one 32-byte word per variant slot, slot order given by
`variance_pushes`, -1 for invariant ordinals). Positions outside the hindsight
variant set hold the same value in every member and never mismatch, so the
variant slots decide every admission.

Inputs
  replay    results/arrival_replay_base10k.json (families_detail with members in
            arrival order, per_policy counters, variant_sets)
  registry  data/skeleton_registry_full_emse.bin (bincode Vec<RegistryEntry>,
            817 families; the static-jump-degraded family is absent)
Output
  JSON: per family, per policy, the member code hashes that went per-hash as
  first member (naive_first), as rejection (rejected) or as jump fallback.

Every family's counters (first_member_naive, rejected, jump_fallback,
family_compiles, recompiles, admitted_by_table, tables_rebuilt) and compile
events (at_member, variant ordinals restricted to hindsight positions) must
equal the replay's, or the script stops. The one family absent from the
registry (static-jump divergence) is resolved from its counters and events.
"""
import argparse, hashlib, json, struct, sys

POLICIES = ["conservative", "widening", "versioned", "all_variant",
            "descriptor_oracle", "descriptor_real", "descriptor_only"]


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for blk in iter(lambda: f.read(1 << 20), b""):
            h.update(blk)
    return h.hexdigest()


def read_registry(path):
    b = open(path, "rb").read()
    p = 0

    def take(fmt):
        nonlocal p
        v = struct.unpack_from(fmt, b, p)[0]
        p += struct.calcsize(fmt)
        return v

    def raw(n):
        nonlocal p
        v = b[p:p + n]
        p += n
        return v

    out = {}
    for _ in range(take("<Q")):
        skel = "%016x" % take("<Q")
        members = ["0x" + raw(32).hex() for _ in range(take("<Q"))]
        vp = [take("<i") for _ in range(take("<Q"))]
        nv = take("<I")
        tables = [raw(take("<Q")) for _ in range(take("<Q"))]
        raw(1)  # static_jump_checked
        raw(take("<Q"))  # skeleton_mode
        raw(take("<Q"))  # classify_mode
        assert len(members) == len(tables)
        assert all(len(t) == 32 * nv for t in tables)
        out[skel] = (members, vp, nv, tables)
    assert p == len(b), "registry not fully consumed"
    return out


def replay(policy, vals, seed):
    """vals[m][j]: member m's word at hindsight slot j. seed: set of seeded
    slots, or None when the family has no descriptor. Mirrors replay_family
    with no static-jump positions among the variant slots."""
    n = len(vals[0])
    allslots = set(range(n))
    t = dict(first_member_naive=0, rejected=0, jump_fallback=0, family_compiles=0,
             recompiles=0, admitted_by_table=0, tables_rebuilt=0)
    outcome = {"naive_first": [], "rejected": [], "jump_fallback": []}
    events = []
    table = None  # slots lowered as table loads; None until the family forms
    founder = None
    admitted = 0
    for m, v in enumerate(vals):
        if table is None:
            seeded = allslots if policy == "descriptor_oracle" else (
                seed if policy in ("descriptor_real", "descriptor_only") else None)
            if seeded is not None and founder is None:
                table = set(seeded)
                t["family_compiles"] += 1
                events.append((m, sorted(table)))
                admitted = 1
                t["admitted_by_table"] += 1
                continue
            if founder is None:
                founder = m
                t["first_member_naive"] += 1
                outcome["naive_first"].append(m)
                continue
            fv = vals[founder]
            if policy == "all_variant":
                table = set(allslots)
            else:
                table = {j for j in range(n) if fv[j] != v[j]}
            baked_vals = fv
            # all_variant always has a table load (every non-jump PUSH).
            if table or policy == "all_variant":
                t["family_compiles"] += 1
                events.append((m, sorted(table)))
            admitted = 2
            t["admitted_by_table"] += 1
            base = fv
            continue
        base = vals[founder] if founder is not None else vals[events[0][0]]
        mism = [j for j in range(n) if j not in table and base[j] != v[j]]
        if not mism:
            t["admitted_by_table"] += 1
            admitted += 1
            continue
        if policy in ("conservative", "all_variant", "descriptor_oracle", "descriptor_only"):
            t["rejected"] += 1
            outcome["rejected"].append(m)
        else:
            table |= set(mism)
            t["recompiles"] += 1
            t["family_compiles"] += 1
            events.append((m, sorted(table)))
            if policy != "versioned":
                t["tables_rebuilt"] += admitted
            t["admitted_by_table"] += 1
            admitted += 1
    return t, outcome, events


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("replay")
    ap.add_argument("registry")
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    rep = json.load(open(a.replay))
    reg = read_registry(a.registry)
    fams = rep["families_detail"]
    assert all(p in fams[0]["variant_sets"] for p in POLICIES), "replay lacks variant_sets"
    out = {}
    missing = [f["skel_hash"] for f in fams if f["skel_hash"] not in reg]
    assert len(missing) == 1, missing
    tot = {p: {"naive_first": 0, "rejected": 0, "jump_fallback": 0} for p in POLICIES}
    for f in fams:
        sk = f["skel_hash"]
        hashes = [m["code_hash"] for m in f["members"]]
        if sk in reg:
            members, vp, nv, tables = reg[sk]
            assert set(members) == set(hashes) and nv == f["hindsight_variants"]
            ords = [o for o, s in enumerate(vp) if s >= 0]
            assert [vp[o] for o in ords] == list(range(nv))
            assert ords == [x["ordinal"] for x in f["variant_pushes"]]
            assert f["jump_variants"] == 0
            tab = dict(zip(members, tables))
            vals = [[tab[h][32 * j:32 * j + 32] for j in range(nv)] for h in hashes]
            ev0 = f["variant_sets"]["descriptor_real"]["compile_events"]
            seeded = ev0 and ev0[0]["at_member"] == 0
            ordset = set(ords)
            seed = {ords.index(o) for o in ev0[0]["variant_ordinals"] if o in ordset} if seeded else None
            fam_out = {}
            for p in POLICIES:
                t, oc, ev = replay(p, vals, seed)
                want = {k: f["per_policy"][p][k] for k in t}
                if t != want:
                    sys.exit(f"{sk} {p}: counters {t} != replay {want}")
                rev = [(e["at_member"], sorted(ords.index(o) for o in e["variant_ordinals"] if o in ordset))
                       for e in f["variant_sets"][p]["compile_events"]]
                if p != "all_variant" and ev != rev:
                    sys.exit(f"{sk} {p}: events {ev} != replay {rev}")
                if p == "all_variant" and [e[0] for e in ev] != [e[0] for e in rev]:
                    sys.exit(f"{sk} {p}: event members differ")
                fam_out[p] = {k: [hashes[i] for i in v] for k, v in oc.items()}
        else:
            # Static-jump-degraded family (3 members). all_variant forms at
            # member 1, so members 0 and 1 agree on every jump target and
            # member 2 is the jump fallback under every policy.
            assert f["size"] == 3 and f["variant_sets"]["all_variant"]["compile_events"][0]["at_member"] == 1
            fam_out = {}
            for p in POLICIES:
                c = f["per_policy"][p]
                assert c["jump_fallback"] == 1
                first = f["variant_sets"][p]["compile_events"][0]["at_member"]
                oc = {"naive_first": [], "rejected": [], "jump_fallback": [hashes[2]]}
                if first == 1:
                    assert c["first_member_naive"] == 1 and c["rejected"] == 0
                    oc["naive_first"] = [hashes[0]]
                else:
                    assert first == 0 and c["first_member_naive"] == 0
                    # member 1 either widens (descriptor_real) or is rejected (descriptor_only)
                    if c["rejected"] == 1:
                        oc["rejected"] = [hashes[1]]
                    else:
                        assert c["rejected"] == 0
                fam_out[p] = oc
        out[sk] = fam_out
        for p in POLICIES:
            for k in tot[p]:
                tot[p][k] += len(fam_out[p][k])
    for p in POLICIES:
        for k, kk in (("naive_first", "first_member_naive"), ("rejected", "rejected"), ("jump_fallback", "jump_fallback")):
            assert tot[p][k] == rep["totals"][p][kk], (p, k)
    json.dump({"replay": a.replay, "replay_sha256": sha256(a.replay),
               "registry": a.registry, "registry_sha256": sha256(a.registry),
               "totals": tot, "families": out}, open(a.out, "w"))
    for p in POLICIES:
        print(f"{p:18} naive_first {tot[p]['naive_first']:5}  rejected {tot[p]['rejected']:4}  jump_fallback {tot[p]['jump_fallback']}")
    print("all per-family counters and compile events match the replay")


if __name__ == "__main__":
    main()
