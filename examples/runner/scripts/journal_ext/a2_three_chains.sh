#!/usr/bin/env bash
set -euo pipefail
cd ~/sipeng/skelot/revmc
R=~/sipeng/skelot-paper/.planning/journal-extension/results
S=~/sipeng/skelot/revmc/examples/runner/scripts/journal_ext
for spec in "arb 458863320 42161" "bsc 95897884 56" "eth 23000000 1"; do
  set -- $spec
  echo "== $1 replay"
  ./target/release/arrival_replay --bench-dir ~/sipeng/bench_data_$1 --start-block $2 \
      --out $R/arrival_replay_${1}10k.json > $R/arrival_replay_${1}10k.stdout 2> $R/arrival_replay_${1}10k.stderr
  echo "== $1 coverage"
  python3 -I $S/descriptor_coverage.py $R/arrival_replay_${1}10k.json --chain-id $3 \
      --out $R/descriptor_coverage_${1}10k.json > $R/descriptor_coverage_${1}10k.stdout 2> $R/descriptor_coverage_${1}10k.stderr
  echo "== $1 seeds"
  python3 -I $S/descriptor_seeds.py $R/arrival_replay_${1}10k.json $R/descriptor_coverage_${1}10k.json \
      $S/sourcify_cache $R/descriptor_seeds_${1}10k.json --chain-id $3 > $R/descriptor_seeds_${1}10k.stdout
  echo "== $1 seeded replay"
  ./target/release/arrival_replay --bench-dir ~/sipeng/bench_data_$1 --start-block $2 \
      --seed $R/descriptor_seeds_${1}10k.json --out $R/arrival_replay_${1}10k.json \
      > $R/arrival_replay_${1}10k.stdout 2> $R/arrival_replay_${1}10k.stderr
  echo "== $1 done"
done
echo A2_DONE
