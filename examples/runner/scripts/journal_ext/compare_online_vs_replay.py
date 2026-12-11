"""Differential check: online_replay's family compile events against
arrival_replay's simulation of the same policy on the same block range.

Usage: compare_online_vs_replay.py <online.json> <arrival_replay.json> <policy>

Both runs must cover the same --start-block/--block-count. arrival_replay
lists families with at least two members in the range; for each one its
families_detail[].variant_sets.<policy>.compile_events
([{at_member, variant_ordinals}]) must equal online_replay's compile_events
for that family, in order. Online compile events of families the replay
does not list (a seeded family with one member in range, descriptor_real
only) are reported separately. Exit status 1 on any difference.
"""
import json
import sys
from collections import defaultdict

online_path, replay_path, policy = sys.argv[1], sys.argv[2], sys.argv[3]
online = json.load(open(online_path))
replay = json.load(open(replay_path))
for key in ("start_block", "block_count"):
    if online[key] != replay[key]:
        sys.exit(f"range differs: online {key}={online[key]}, replay {key}={replay[key]}")
if online["policy"] != policy:
    sys.exit(f"online run used policy {online['policy']}, not {policy}")

got = defaultdict(list)
for ev in online["compile_events"]:
    got[ev["family"]].append((ev["at_member"], list(ev["variant_ordinals"])))

want = {}
for fam in replay["families_detail"]:
    if "variant_sets" not in fam:
        sys.exit("arrival_replay output has no variant_sets; rebuild arrival_replay with compile_events")
    want[fam["skel_hash"]] = [
        (ev["at_member"], list(ev["variant_ordinals"])) for ev in fam["variant_sets"][policy]["compile_events"]
    ]

mismatched = [f for f in want if want[f] != got.get(f, [])]
extra = sorted(f for f in got if f not in want)
n_want = sum(len(v) for v in want.values())
n_got = sum(len(got[f]) for f in want)
print(f"range {online['start_block']}+{online['block_count']}, policy {policy}")
print(f"replay families {len(want)}, replay compile events {n_want}, online compile events on those families {n_got}")
print(f"families whose event sequence differs: {len(mismatched)}")
for f in mismatched[:10]:
    print(f"  {f}: replay {want[f]}\n  {' ' * len(f)}  online {got.get(f, [])}")
print(f"online-only families (not a replay family in this range): {len(extra)}"
      + (f", {sum(len(got[f]) for f in extra)} compile events" if extra else ""))
if mismatched or (policy != "descriptor_real" and extra):
    sys.exit(1)
print("OK: compile event sequences are identical")
