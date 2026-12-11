#!/usr/bin/env bash
# C3: full eth compile, per-hash and SkelOT arms (7/30 launch template).
# --resume protects against interruption; resumed units carry no timing.
# skelot_compile_bench refuses a second record for the same (scope, mode)
# in --out: a rerun with the same --out panics at the first record. Move
# the old JSON aside first; the artifact cache stays valid for --resume.
source "$(dirname "$0")/ext_common.sh"
ext_begin c3_compile_eth

target/release/skelot_compile_bench \
    --bench-dir /home/ubuntu/sipeng/bench_data_eth \
    --start-block 23000000 --block-count 10000 \
    --mode both --skeleton-mode emse \
    --scope full_10k_emse_eth \
    --cache-dir "$PAPER/caches/stage_b_emse_eth" \
    --threads 16 --resume \
    --out "$PAPER/data/compile_bench_emse_eth.json"
ext_end
