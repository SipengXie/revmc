#!/usr/bin/env bash
# C3: full bsc compile, per-hash and SkelOT arms (7/30 launch template).
# --resume protects against interruption; resumed units carry no timing.
# skelot_compile_bench refuses a second record for the same (scope, mode)
# in --out: a rerun with the same --out panics at the first record. Move
# the old JSON aside first; the artifact cache stays valid for --resume.
source "$(dirname "$0")/ext_common.sh"
ext_begin c3_compile_bsc

target/release/skelot_compile_bench \
    --bench-dir /home/ubuntu/sipeng/bench_data_bsc \
    --start-block 95897884 --block-count 10000 \
    --mode both --skeleton-mode emse \
    --scope full_10k_emse_bsc \
    --cache-dir "$PAPER/caches/stage_b_emse_bsc" \
    --threads 16 --resume \
    --out "$PAPER/data/compile_bench_emse_bsc.json"
ext_end
