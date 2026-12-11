# Shared setup for the journal-extension C-group run scripts (run_ext_*.sh).
# Sourced, not executed. Each run gets a log under skelot-paper/data/logs/
# with the same header as skelot-paper/scripts/run_stage_c_exec.sh (git sha,
# rustc, llvm, threads, uname, lscpu); all later output is appended to it.
set -euo pipefail

export PATH="$HOME/.cargo/bin:/usr/lib/llvm-21/bin:$PATH"
export LLVM_SYS_210_PREFIX=/usr/lib/llvm-21
export LLVM_SYS_211_PREFIX=/usr/lib/llvm-21

REVMC="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)"
PAPER=/home/ubuntu/sipeng/skelot-paper
RESULTS=$PAPER/.planning/journal-extension/results
VARIANT_SETS=$RESULTS/variant_sets_base10k.json
LOGDIR=$PAPER/data/logs
# Toolchain of the conference-version canon (test plan section 1, C0).
TOOLCHAIN="${TOOLCHAIN:-1.91}"
TS="$(date -u +%Y%m%dT%H%M%SZ)"

ts_now() { date -u +%Y%m%dT%H%M%SZ; }

# ext_begin <run name>: write the log header, mirror all output into the
# log, and build the runner binaries.
ext_begin() {
    LOG="$LOGDIR/ext_$1_$TS.log"
    mkdir -p "$LOGDIR"
    cd "$REVMC"
    local sha
    sha="$(git rev-parse HEAD)"
    if [[ -n "$(git status --porcelain)" ]]; then sha="${sha}-dirty"; fi
    {
        echo "# ext_$1 run ${TS}"
        echo "git_sha: ${sha}"
        echo "rustc: $(rustc +"$TOOLCHAIN" --version)"
        echo "llvm: $(llvm-config-21 --version 2>/dev/null || llvm-config --version)"
        echo "threads: $(nproc)"
        echo "uname: $(uname -a)"
        echo "lscpu (first 6 lines):"
        lscpu | head -6
        echo "---"
    } >>"$LOG"
    exec > >(tee -a "$LOG") 2>&1
    echo "log: $LOG"
    cargo +"$TOOLCHAIN" build --release -p revmc-examples-runner
    START=$(date +%s)
}

ext_end() {
    echo "done in $(($(date +%s) - START))s, log at $LOG"
}

# variant_labels <regex>: comma-separated labels of $VARIANT_SETS matching
# the regex (whole label), sorted.
variant_labels() {
    python3 -I -c 'import json, re, sys
sets = json.load(open(sys.argv[1]))["sets"]
print(",".join(l for l in sorted(sets) if re.fullmatch(sys.argv[2], l)))' "$VARIANT_SETS" "$1"
}
