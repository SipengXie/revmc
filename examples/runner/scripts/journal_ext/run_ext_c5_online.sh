#!/usr/bin/env bash
# C5: online admission end to end on Base 10K blocks (online_replay):
# descriptor_real policy, background compiles on 15 threads, artifacts
# published at block boundaries, every transaction checked against the
# interpreter. POLICY=widening|conservative runs the other policies.
source "$(dirname "$0")/ext_common.sh"
POLICY=${POLICY:-descriptor_real}
ext_begin "c5_online_$POLICY"

SEED_ARGS=()
if [[ "$POLICY" == descriptor_real ]]; then
    SEED_ARGS=(--seed "$RESULTS/descriptor_seeds_base10k.json")
fi
target/release/online_replay \
    --bench-dir /home/ubuntu/sipeng/bench_data_base \
    --start-block 38004930 --block-count 10000 \
    --skeleton-mode emse --policy "$POLICY" \
    "${SEED_ARGS[@]}" \
    --compile-threads 15 \
    --cache-dir "$PAPER/caches/ext_online_base_$POLICY" \
    --out "$PAPER/data/online_replay_base_${POLICY}_$(ts_now).json"
ext_end
