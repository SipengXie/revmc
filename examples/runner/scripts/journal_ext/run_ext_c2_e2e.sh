#!/usr/bin/env bash
# C2 end-to-end replay, 8/21 all-variant protocol (--only-mode skeleton,
# every block, one round): split then descriptor_real_final, same day.
# Family frame time = sum of mode_reports[0].per_target[].total_us (R-fam).
# Needs the registries built by run_ext_c2_paired.sh.
source "$(dirname "$0")/ext_common.sh"
ext_begin c2_e2e

PH=$PAPER/caches/stage_b_emse_base_sorted/per_hash
CACHE=$PAPER/caches/ext_policies_base
SPLIT=${SPLIT_LABEL:-split}
DESC=${DESC_LABEL:-descriptor_real_final}

for label in "$SPLIT" "$DESC"; do
    reg=$PAPER/data/skeleton_registry_full_emse_$label.bin
    [[ -f "$reg" ]] || { echo "ABORT: $reg missing; run run_ext_c2_paired.sh first"; exit 1; }
    target/release/skeleton_vs_perhash_bench \
        --bench-dir /home/ubuntu/sipeng/bench_data_base \
        --per-hash-cache "$PH" \
        --skeleton-cache "$CACHE/skelot_emse_$label" \
        --registry "$reg" \
        --variant-sets "$VARIANT_SETS" --variant-label "$label" \
        --skeleton-mode emse --only-mode skeleton \
        --start-block 38004930 --block-count 10000 \
        --sample-every 1 --rounds 1 --warmup 0 \
        --out "$PAPER/data/exec_replay_ext_${label}_$(ts_now).json"
done
ext_end
