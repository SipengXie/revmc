#!/usr/bin/env bash
# C5: online end to end from a precompiled hot set (online_replay).
#
# The hot set is chosen on the first SPLIT blocks of the Base 10K window at
# TARGET of their execution time (A8, a8_hot_set_coverage.py); the blocks
# after it are the measured phase. Both systems run twice, once compiling a
# new bytecode outside the hot set in the background and once leaving it on
# the interpreter. Per-hash AOT also runs at SkelOT's own budget, the same
# number of units and the same compile seconds. Artifacts become usable at
# the first block boundary after their compile finishes, from the compile
# time table (COMPILE_MS). Every block is checked against the interpreter.
#
# SPLIT=1000 TARGET=0.99 is the default because it is a setting where hot
# families widen during the measured phase; 5000 / 0.75 widens none.
source "$(dirname "$0")/ext_common.sh"
SPLIT=${SPLIT:-1000}
TARGET=${TARGET:-0.99}
POLICY=${POLICY:-widening}
HOT_DIR=${HOT_DIR:-$PAPER/data/ext_c5_hot_sets_${SPLIT}_${TARGET}}
COMPILE_MS=${COMPILE_MS:-$PAPER/data/ext_c5_compile_ms.json}
ext_begin "c5_online_${POLICY}_${SPLIT}_${TARGET}"

START=38004930
COUNT=10000
SEED_ARGS=()
if [[ "$POLICY" == descriptor_real ]]; then
    SEED_ARGS=(--seed "$RESULTS/descriptor_seeds_base10k.json")
fi

# Hot sets: SkelOT's, and per-hash AOT at the same target, the same number of
# units and the same compile seconds.
python3 -I "$(dirname "$0")/a8_hot_set_coverage.py" \
    --data "$PAPER/data" --results "$RESULTS" \
    --split "$SPLIT" --target "$TARGET" --hot-set-dir "$HOT_DIR" \
    --out "$PAPER/data/ext_c5_a8_${SPLIT}_${TARGET}.json"

# Compile time per unit, for the publication rule. C1 measures the policy
# artifacts; this table carries every unit the run can enqueue, so it is
# built from the batch compile bench of the same machine.
test -f "$COMPILE_MS" || {
    echo "missing $COMPILE_MS: build it from the C1/C3 units files first" >&2
    exit 2
}

run_one() {
    local system=$1 hot=$2 new=$3 label=$4
    target/release/online_replay \
        --bench-dir /home/ubuntu/sipeng/bench_data_base \
        --start-block $START --block-count $COUNT --split-blocks "$SPLIT" \
        --skeleton-mode emse --policy "$POLICY" "${SEED_ARGS[@]}" \
        --system "$system" --hot-set "$hot" --new-bytecode "$new" \
        --compile-ms "$COMPILE_MS" --compile-threads 15 \
        --cache-dir "$PAPER/caches/ext_online_base_${POLICY}" \
        --routes-out "$PAPER/data/ext_c5_routes_${label}_$(ts_now).tsv" \
        --out "$PAPER/data/online_replay_base_${label}_$(ts_now).json"
}

run_one skelot   "$HOT_DIR/skelot.json"                compile     "skelot_compile"
run_one skelot   "$HOT_DIR/skelot.json"                interpreter "skelot_interpreter"
run_one per_hash "$HOT_DIR/per_hash_same_units.json"   compile     "per_hash_units_compile"
run_one per_hash "$HOT_DIR/per_hash_same_units.json"   interpreter "per_hash_units_interpreter"
run_one per_hash "$HOT_DIR/per_hash_same_seconds.json" compile     "per_hash_seconds_compile"
run_one per_hash "$HOT_DIR/per_hash_same_seconds.json" interpreter "per_hash_seconds_interpreter"
run_one per_hash "$HOT_DIR/per_hash_same_target.json"  compile     "per_hash_target_compile"
run_one per_hash "$HOT_DIR/per_hash_same_target.json"  interpreter "per_hash_target_interpreter"

# Execution-time coverage comes from the route dumps and the exclusive-time
# table re-measured on this machine, not from timing inside the run.
ext_end
