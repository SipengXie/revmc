#!/usr/bin/env bash
# C2 paired benchmark, RQ3 canon protocol (the 9/09 command with the C1
# caches and per-label registries). Sandwich: split, descriptor_real_final,
# split; the two split runs give the same-day drift.
# Needs run_ext_c1_policies.sh. Builds each label's registry once
# (data/skeleton_registry_full_emse_<label>.bin) before any timed run.
source "$(dirname "$0")/ext_common.sh"
ext_begin c2_paired

PH=$PAPER/caches/stage_b_emse_base_sorted/per_hash
CACHE=$PAPER/caches/ext_policies_base
SPLIT=${SPLIT_LABEL:-split}
DESC=${DESC_LABEL:-descriptor_real_final}

for label in "$SPLIT" "$DESC"; do
    reg=$PAPER/data/skeleton_registry_full_emse_$label.bin
    if [[ -f "$reg" ]]; then
        echo "registry exists: $reg"
        continue
    fi
    target/release/skeleton_vs_perhash_bench \
        --bench-dir /home/ubuntu/sipeng/bench_data_base \
        --per-hash-cache "$PH" \
        --skeleton-cache "$CACHE/skelot_emse_$label" \
        --skeleton-mode emse \
        --variant-sets "$VARIANT_SETS" --variant-label "$label" \
        --build-registry-only \
        --out "$PAPER/data/registry_build_ext_$label.json"
done

for label in "$SPLIT" "$DESC" "$SPLIT"; do
    target/release/skeleton_vs_perhash_bench \
        --bench-dir /home/ubuntu/sipeng/bench_data_base \
        --per-hash-cache "$PH" \
        --skeleton-cache "$CACHE/skelot_emse_$label" \
        --registry "$PAPER/data/skeleton_registry_full_emse_$label.bin" \
        --variant-sets "$VARIANT_SETS" --variant-label "$label" \
        --skeleton-mode emse --only-mode both --sample-every 100 --rounds 5 --warmup 2 --alpha 0.05 \
        --emit-raw-samples \
        --out "$PAPER/data/paired_ext_base_${label}_$(ts_now).json"
done
ext_end
