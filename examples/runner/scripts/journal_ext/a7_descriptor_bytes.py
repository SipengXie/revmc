"""A7: on-chain descriptor size and deployment gas (Base 10K).

Encoding (one CBOR map entry appended to the solc metadata map; the map count
grows by one and the 2-byte trailer length is updated):
  key    text string "skelot"            1 header byte + 6 bytes
  value  byte string                     1 header byte (payload < 24 B),
                                         2 (< 256 B) or 3 (< 65,536 B)
  payload = skeleton hash (8 bytes, big-endian u64 as in skel_hash)
            || LEB128 unsigned varint of each variant PUSH ordinal, ascending,
               absolute values, no count prefix (the byte-string length
               delimits the list)
The map header stays one byte while the count stays <= 23 (checked by
cbor_key_check for its sample). entry_bytes = 7 + value header + payload is
what the runtime code grows by.

Two ordinal sets per family:
  hindsight  the batch split set (variant_pushes ordinals), 818 families:
             the descriptor that classifies every member at the first one
  seed       what the compiler-side producers emit (solc immutableReferences,
             EIP-1167 implementation slot) mapped to PUSH ordinals by
             arrival_replay: descriptor_real compile_events[0] when it fires
             at member 0 (637 families). Checked against the seed file's byte
             offsets through variant_pushes (ordinal, byte_offset).

Gas constants, quoted from eips.ethereum.org (EIP-3860, EIP-2028):
  code deposit 200 gas per byte of deployed code
  calldata (initcode of a create transaction) 4 gas per zero byte, 16 per
    nonzero byte
  initcode word cost 2 gas per 32-byte word, initcode_cost = 2 * ceil(len/32)
Extra gas per member:
  deposit_only  = 200 * entry_bytes           (every creation path)
  create_tx_max = deposit_only + calldata(entry) + 2 * ceil(entry_bytes / 32)
                  (direct create transaction; the word term is an upper
                  bound on the change of 2 * ceil(len/32))
Ratio to the member's own code deposit = extra / (200 * runtime code length);
lengths come from cbor_key_check (state snapshots, keccak-verified).

Groups: the key rides in the solc metadata map, so the main distributions
cover the 636 families with a solc descriptor (seed source "solc", verified
on Sourcify); the remaining families (EIP-1167 clone, unverified, no
immutables source) are reported as a separate group.

Inputs: arrival_replay JSON, descriptor_seeds JSON, cbor_key_check JSON.
"""
import argparse, hashlib, json, math, sys

UNIV3 = "036b808f28ee440b"
QUOTES = {
    "EIP-3860": ("Cost for calldata aka initcode : 4 gas for a byte with the value of zero, and 16 gas otherwise. "
                 "Cost for the resulting deployed code: 200 gas per byte."),
    "EIP-3860 parameters": ("INITCODE_WORD_COST 2 ... We define initcode_cost(initcode) to equal "
                            "INITCODE_WORD_COST * ceil(len(initcode) / 32) ."),
    "EIP-2028": ("We propose to reduce the gas cost of Calldata ( GTXDATANONZERO ) from its current value of "
                 "68 gas per byte to 16 gas per byte"),
}
G_DEPOSIT, G_ZERO, G_NONZERO, G_WORD = 200, 4, 16, 2


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for blk in iter(lambda: f.read(1 << 20), b""):
            h.update(blk)
    return h.hexdigest()


def leb128(v):
    out = bytearray()
    while True:
        b = v & 0x7F
        v >>= 7
        if v == 0:
            out.append(b)
            return bytes(out)
        out.append(b | 0x80)


def entry(skel_hex, ordinals):
    payload = bytes.fromhex(skel_hex) + b"".join(leb128(o) for o in ordinals)
    n = len(payload)
    hdr = bytes([0x40 | n]) if n < 24 else bytes([0x58, n]) if n < 256 else bytes([0x59, n >> 8, n & 0xFF])
    return b"\x66skelot" + hdr + payload, n


def gas(e):
    calldata = sum(G_ZERO if b == 0 else G_NONZERO for b in e)
    dep = G_DEPOSIT * len(e)
    return dep, dep + calldata + G_WORD * math.ceil(len(e) / 32)


def pct(xs, q):
    xs = sorted(xs)
    return xs[min(len(xs) - 1, math.ceil(q * len(xs)) - 1)]


def dist(xs):
    xs = sorted(xs)
    m = len(xs)
    med = xs[m // 2] if m % 2 else (xs[m // 2 - 1] + xs[m // 2]) / 2
    return {"n": m, "median": med, "p95": pct(xs, 0.95), "max": xs[-1], "min": xs[0]}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("replay")
    ap.add_argument("seeds")
    ap.add_argument("cbor_check")
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    rep = json.load(open(a.replay))
    seeds = json.load(open(a.seeds))
    cc = json.load(open(a.cbor_check))
    lens = cc["code_lengths"]
    fams = rep["families_detail"]
    assert len(lens) == sum(f["size"] for f in fams) == 9913

    sets = {"hindsight": {}, "seed": {}}
    seed_offset_mismatch = []
    for f in fams:
        H = [v["ordinal"] for v in f["variant_pushes"]]
        sets["hindsight"][f["skel_hash"]] = H
        ev = f["variant_sets"]["descriptor_real"]["compile_events"]
        if f["skel_hash"] in seeds:
            assert ev and ev[0]["at_member"] == 0
            S = ev[0]["variant_ordinals"]
            # Seed offsets on hindsight positions must map to the same ordinals.
            off2ord = {v["byte_offset"]: v["ordinal"] for v in f["variant_pushes"]}
            via_offsets = sorted(off2ord[o] for o in seeds[f["skel_hash"]]["offsets"] if o in off2ord)
            assert via_offsets == sorted(set(S) & set(H)), f["skel_hash"]
            if len(S) != len(seeds[f["skel_hash"]]["offsets"]):
                seed_offset_mismatch.append((f["skel_hash"], len(seeds[f["skel_hash"]]["offsets"]), len(S)))
            sets["seed"][f["skel_hash"]] = S
        else:
            assert not ev or ev[0]["at_member"] != 0
    assert len(sets["seed"]) == 637

    out = {"replay_sha256": sha256(a.replay), "seeds_sha256": sha256(a.seeds),
           "cbor_check_sha256": sha256(a.cbor_check), "gas_quotes": QUOTES,
           "encoding": "CBOR entry: 0x66 'skelot' + byte-string header + (8-byte skeleton hash || LEB128 absolute ordinals)",
           "seed_offsets_not_mapped_to_ordinals": seed_offset_mismatch}
    # The cbor_key_check sample used the hindsight entry: its byte growth must match.
    for c in cc["checks"]:
        e, _ = entry(c["skel_hash"], sets["hindsight"][c["skel_hash"]])
        assert c["entry_bytes"] == len(e) and c["modified_len"] == c["code_len"] + len(e), c["skel_hash"]
    out["cbor_check"] = {"passed": cc["passed"], "of": len(cc["checks"]),
                         "negative_control_detected": cc["negative_detected"]}
    if cc["passed"] != len(cc["checks"]) or cc["negative_detected"] != len(cc["checks"]):
        print("CBOR CHECK DID NOT PASS IN FULL", file=sys.stderr)

    solc = {sk for sk, s in seeds.items() if s["source"] == "solc"}
    assert len(solc) == 636
    groups = [("hindsight", "solc", lambda sk: sk in solc), ("seed", "solc", lambda sk: sk in solc),
              ("hindsight", "other", lambda sk: sk not in solc), ("seed", "other", lambda sk: sk not in solc)]
    for set_name, grp, keep in groups:
        S = sets[set_name]
        name = f"{set_name}_{grp}"
        fam_rows = {}
        per_member_dep, per_member_tx = [], []
        for f in fams:
            sk = f["skel_hash"]
            if sk not in S or not keep(sk):
                continue
            e, payload = entry(sk, S[sk])
            dep, tx = gas(e)
            ml = [lens[m["code_hash"]] for m in f["members"]]
            for L in ml:
                per_member_dep.append(dep / (G_DEPOSIT * L))
                per_member_tx.append(tx / (G_DEPOSIT * L))
            fam_rows[sk] = {"size": f["size"], "ordinals": len(S[sk]), "payload_bytes": payload,
                            "entry_bytes": len(e), "extra_gas_deposit": dep, "extra_gas_create_tx_max": tx,
                            "member_code_len_median": sorted(ml)[len(ml) // 2],
                            "ratio_deposit_median": dep / (G_DEPOSIT * sorted(ml)[len(ml) // 2]),
                            "source": seeds.get(sk, {}).get("source")}
        eb = [r["entry_bytes"] for r in fam_rows.values()]
        pb = [r["payload_bytes"] for r in fam_rows.values()]
        out[name] = {"families": len(fam_rows), "members": len(per_member_dep),
                     "payload_bytes": dist(pb), "entry_bytes": dist(eb),
                     "extra_gas_deposit": dist([r["extra_gas_deposit"] for r in fam_rows.values()]),
                     "extra_gas_create_tx_max": dist([r["extra_gas_create_tx_max"] for r in fam_rows.values()]),
                     "member_ratio_deposit": dist(per_member_dep),
                     "member_ratio_create_tx_max": dist(per_member_tx),
                     "univ3_pool": fam_rows.get(UNIV3), "per_family": fam_rows}
        r = out[name]
        print(f"[{name}] {r['families']} families / {r['members']} members")
        print(f"  entry bytes  median {r['entry_bytes']['median']}  p95 {r['entry_bytes']['p95']}  max {r['entry_bytes']['max']}  "
              f"(payload median {r['payload_bytes']['median']}, p95 {r['payload_bytes']['p95']}, max {r['payload_bytes']['max']})")
        print(f"  extra deposit gas median {r['extra_gas_deposit']['median']}  p95 {r['extra_gas_deposit']['p95']}  max {r['extra_gas_deposit']['max']}; "
              f"create-tx bound median {r['extra_gas_create_tx_max']['median']}  max {r['extra_gas_create_tx_max']['max']}")
        rd, rt = r["member_ratio_deposit"], r["member_ratio_create_tx_max"]
        print(f"  per member, extra / own code deposit: median {100*rd['median']:.3f}%  p95 {100*rd['p95']:.3f}%  max {100*rd['max']:.2f}%; "
              f"create-tx bound median {100*rt['median']:.3f}%  max {100*rt['max']:.2f}%")
        u = r["univ3_pool"]
        if u:
            print(f"  Uniswap V3 Pool: {u['ordinals']} ordinals, payload {u['payload_bytes']} B, entry {u['entry_bytes']} B, "
                  f"deposit +{u['extra_gas_deposit']} gas, create-tx bound +{u['extra_gas_create_tx_max']} gas, "
                  f"code {u['member_code_len_median']} B, ratio {100*u['ratio_deposit_median']:.3f}%")
    print(f"seed families whose offsets did not all map to ordinals: {len(seed_offset_mismatch)}")
    print(f"cbor check: {cc['passed']}/{len(cc['checks'])} passed, negative control detected {cc['negative_detected']}/{len(cc['checks'])}")
    json.dump(out, open(a.out, "w"), indent=1)


if __name__ == "__main__":
    main()