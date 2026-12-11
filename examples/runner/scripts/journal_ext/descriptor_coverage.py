"""Descriptor coverage: which hindsight variant PUSH positions a compiler-side
descriptor would have marked at the first member.

Sources:
  solc   Sourcify v2 returns `runtimeBytecode.immutableReferences` for a
         verified contract: {astId: [{start, length}]} where `start` is the
         offset of the 32-byte immutable VALUE in the runtime bytecode. The
         PUSH32 opcode sits at start-1.
  clone  EIP-1167 minimal proxies: one PUSH20, the implementation address.

Input: arrival_replay JSON (families_detail with member addresses and the
byte offsets of the hindsight variant PUSHes). Output: per-family coverage
JSON plus a summary on stdout. Responses are cached under --cache.
"""
import argparse, json, sys, time, urllib.request, urllib.error
from pathlib import Path

ap = argparse.ArgumentParser()
ap.add_argument("replay_json")
ap.add_argument("--chain-id", type=int, default=8453)
ap.add_argument("--cache", default=str(Path(__file__).resolve().parent / "sourcify_cache"))
ap.add_argument("--out", required=True)
ap.add_argument("--max-addresses", type=int, default=3, help="member addresses tried per family")
ap.add_argument("--sleep", type=float, default=0.25)
args = ap.parse_args()

cache = Path(args.cache); cache.mkdir(parents=True, exist_ok=True)
API = "https://sourcify.dev/server/v2/contract/{chain}/{addr}?fields=runtimeBytecode,compilation"

def fetch(addr):
    f = cache / f"{args.chain_id}_{addr}.json"
    if f.exists():
        return json.loads(f.read_text())
    req = urllib.request.Request(API.format(chain=args.chain_id, addr=addr),
                                 headers={"User-Agent": "skelot-descriptor-coverage/1"})
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            d = json.load(r)
    except urllib.error.HTTPError as e:
        if e.code == 404:
            d = {"_status": 404}
        else:
            raise
    time.sleep(args.sleep)
    f.write_text(json.dumps(d))
    return d

replay = json.load(open(args.replay_json))
fams = replay["families_detail"]
rows = []
n_requests = 0
for i, fam in enumerate(fams):
    var = fam["variant_pushes"]
    var_set = {(v["byte_offset"], v["width"]) for v in var}
    row = {"skel_hash": fam["skel_hash"], "size": fam["size"], "hindsight_variants": len(var),
           "eip1167": fam["eip1167"], "verified": False, "address": None,
           "immutable_positions": 0, "solc_covered": 0, "solc_superset": 0,
           "clone_covered": 0, "no_address": False}
    addrs = [a for m in fam["members"] for a in m["addresses"]][: args.max_addresses]
    if not addrs:
        row["no_address"] = True
    for addr in addrs:
        d = fetch(addr); n_requests += 1
        if d.get("_status") == 404 or "runtimeBytecode" not in d:
            continue
        refs = d["runtimeBytecode"].get("immutableReferences") or {}
        imm = {(r["start"] - 1, r["length"]) for lst in refs.values() for r in lst}
        row.update(verified=True, address=addr, immutable_positions=len(imm),
                   solc_covered=len(var_set & imm), solc_superset=len(imm - var_set),
                   compiler=d.get("compilation", {}).get("compilerVersion"))
        break
    if fam["eip1167"]:
        row["clone_covered"] = len(var_set)  # the single PUSH20
    rows.append(row)
    if (i + 1) % 50 == 0:
        print(f"{i+1}/{len(fams)} families, {n_requests} requests", file=sys.stderr)

json.dump({"chain_id": args.chain_id, "families": rows}, open(args.out, "w"), indent=1)

def pct(a, b): return f"{a}/{b} = {100*a/b:.1f}%" if b else "n/a"
F = len(rows); M = sum(r["size"] for r in rows)
V = sum(r["hindsight_variants"] for r in rows)
verified = [r for r in rows if r["verified"]]
noaddr = [r for r in rows if r["no_address"]]
full_solc = [r for r in rows if r["verified"] and r["solc_covered"] == r["hindsight_variants"]]
full_clone = [r for r in rows if r["eip1167"]]
full_any = [r for r in rows if r in full_solc or r in full_clone]
print(f"families {F}, members {M}, hindsight variant positions {V}")
print(f"no address in snapshots: {pct(len(noaddr), F)}")
print(f"verified on Sourcify:    {pct(len(verified), F)}  (members {pct(sum(r['size'] for r in verified), M)})")
print(f"positions covered by immutableReferences (verified families): "
      f"{pct(sum(r['solc_covered'] for r in verified), sum(r['hindsight_variants'] for r in verified))}")
print(f"immutable positions that never vary in the window (superset): {sum(r['solc_superset'] for r in verified)}")
print(f"families fully classified at first member:")
print(f"  solc only   {pct(len(full_solc), F)}  members {pct(sum(r['size'] for r in full_solc), M)}")
print(f"  clone only  {pct(len(full_clone), F)}  members {pct(sum(r['size'] for r in full_clone), M)}")
print(f"  either      {pct(len(full_any), F)}  members {pct(sum(r['size'] for r in full_any), M)}")
part = [r for r in verified if 0 < r["solc_covered"] < r["hindsight_variants"]]
print(f"verified but only partly covered: {len(part)} families; "
      f"uncovered positions there: {sum(r['hindsight_variants']-r['solc_covered'] for r in part)}")
