#!/usr/bin/env bash
# C4: Ethereum and BSC execution consistency over all 10K blocks, the
# C-sanity protocol (per-hash vs SkelOT dispatch, every block, one round,
# any mismatch blocks the run). Needs the C3 caches.
# Each chain writes into its own data/ext_c4_<chain>/ directory: without
# --registry the driver saves skeleton_registry_full_emse.bin next to --out,
# which must not overwrite Base's registry in data/.
source "$(dirname "$0")/ext_common.sh"
ext_begin c4_sanity

for spec in "eth 23000000" "bsc 95897884"; do
    read -r chain start <<<"$spec"
    outdir=$PAPER/data/ext_c4_$chain
    mkdir -p "$outdir"
    target/release/skeleton_vs_perhash_bench \
        --bench-dir "/home/ubuntu/sipeng/bench_data_$chain" \
        --per-hash-cache "$PAPER/caches/stage_b_emse_$chain/per_hash" \
        --skeleton-cache "$PAPER/caches/stage_b_emse_$chain/skelot_emse" \
        --skeleton-mode emse --only-mode both \
        --start-block "$start" --block-count 10000 \
        --sample-every 1 --rounds 1 --warmup 0 \
        --out "$outdir/exec_sanity_emse_$chain.json"
done
ext_end
