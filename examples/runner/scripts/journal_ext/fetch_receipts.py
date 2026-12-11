#!/usr/bin/env python3
"""Fetch mainnet receipts for a block range and keep status and gasUsed.

Writes TSV rows (block, position, type, status, gasUsed) in block order,
one per transaction, deposits included, for comparison with
skeleton_vs_perhash_bench --outcomes-out. The RPC endpoint comes from the
environment variable named by --rpc-env (never from the command line).
"""
import argparse
import json
import os
import sys
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor


def fetch(url, block):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "eth_getBlockReceipts",
                       "params": [hex(block)]}).encode()
    for attempt in range(8):
        req = urllib.request.Request(url, body, {"Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(req, timeout=60) as r:
                res = json.load(r)
        except (urllib.error.URLError, TimeoutError) as e:
            time.sleep(2 ** attempt)
            last = e
            continue
        if "error" in res:
            time.sleep(2 ** attempt)
            last = res["error"]
            continue
        return block, [(int(x["type"], 16), int(x["status"], 16), int(x["gasUsed"], 16)) for x in res["result"]]
    sys.exit(f"block {block}: {last}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rpc-env", required=True)
    ap.add_argument("--start", type=int, required=True)
    ap.add_argument("--count", type=int, required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--workers", type=int, default=8)
    a = ap.parse_args()
    url = os.environ[a.rpc_env]
    blocks = range(a.start, a.start + a.count)
    with ThreadPoolExecutor(a.workers) as pool, open(a.out + ".tmp", "w") as f:
        for block, rows in pool.map(lambda b: fetch(url, b), blocks):
            for i, (t, ok, gas) in enumerate(rows):
                f.write(f"{block}\t{i}\t{t}\t{ok}\t{gas}\n")
    os.replace(a.out + ".tmp", a.out)


if __name__ == "__main__":
    main()
