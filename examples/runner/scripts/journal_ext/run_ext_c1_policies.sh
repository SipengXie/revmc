#!/usr/bin/env bash
# C1: compile the family artifacts of every (family, mask) pair the online
# policies need, from the explicit masks in variant_sets_base10k.json.
# Labels: split (same-day control), descriptor_real_final, and the
# intermediate masks widening_ev<i> / descriptor_real_ev<i>. Singleton
# artifacts do not depend on the mask: they are symlinked from the sorted
# cache into every label directory first (as the 8/21 all-variant launch
# did) so --resume skips them and excludes them from timing records.
# skelot_compile_bench refuses a second record for the same (scope, mode)
# in --out: a rerun with the same --out panics at the first record. Move
# the old JSON aside first; the artifact cache stays valid for --resume.
source "$(dirname "$0")/ext_common.sh"
ext_begin c1_policies

SRC=$PAPER/caches/stage_b_emse_base_sorted/skelot_emse
CACHE=$PAPER/caches/ext_policies_base
LABELS=$(variant_labels 'split|descriptor_real_final|widening_ev[0-9]+|descriptor_real_ev[0-9]+')
echo "labels: $LABELS"
[[ -n "$LABELS" ]] || { echo "ABORT: no labels in $VARIANT_SETS"; exit 1; }

IFS=, read -ra LABEL_ARR <<<"$LABELS"
for label in "${LABEL_ARR[@]}"; do
    dst=$CACHE/skelot_emse_$label
    mkdir -p "$dst"
    n=0
    for f in "$SRC"/*; do
        b=${f##*/}
        case $b in skel_*) continue ;; esac
        ln -sf "$f" "$dst/$b"
        n=$((n + 1))
    done
    echo "linked $n singleton files into $dst"
    if [[ "$n" -ne 18440 ]]; then
        echo "ABORT: expected 18440 singleton links (9220 x .o/.so), got $n"
        exit 1
    fi
done

target/release/skelot_compile_bench \
    --bench-dir /home/ubuntu/sipeng/bench_data_base \
    --start-block 38004930 --block-count 10000 \
    --mode skeleton --skeleton-mode emse \
    --variant-sets "$VARIANT_SETS" --variant-labels "$LABELS" \
    --scope ext_policies_base --resume \
    --cache-dir "$CACHE" \
    --threads 16 \
    --out "$PAPER/data/compile_bench_ext_base_policies.json"

grep -E "skeleton arm|skeleton groups|static-jump|no mask|resume skipped|WARN|failed" "$LOG" | tail -40 || true
ext_end
