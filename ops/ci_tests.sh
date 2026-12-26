#!/usr/bin/env bash
# Keep the full Linux suite and its exit status while recording runner evidence.
set -euo pipefail

# CI runs the suite in two halves side by side (ci.yml's `test-half`):
# `--half 1` runs the files below, `--half 2` every other test file, so a new
# file needs no entry and none can fall between the halves. Without --half,
# the whole suite. The list balances the time: test_integrate_script.py alone
# is 9 to 16 of the suite's 37 to 55 minutes of tests (batch runs of 24 to 26
# December 2026), and with --dist loadfile a file stays on one worker, so it
# goes first, and the files beside it fill the other worker for about as long.
half_1=(
    tests/test_integrate_script.py
    tests/test_installer_native_client_ps.py
    tests/test_installer_client_only_ps_native.py
    tests/test_installer_extractor_modes_ps_native.py
    tests/test_wsl_suite_launcher.py
    tests/test_installer_bank_question_native.py
)
selection=()
# How long pytest may take (measurements at the timeout below): the whole
# suite, or one half.
bound=50m
if [[ "${1:-}" == --half ]]; then
    bound=24m
    case "${2:-}" in
        1) selection=("${half_1[@]}") ;;
        2) selection=("${half_1[@]/#/--ignore=}") ;;
        *) echo "ci_tests: --half takes 1 or 2, not '${2:-}'" >&2; exit 2 ;;
    esac
    shift 2
fi

mkdir -p ci-results
python - <<'PY' > ci-results/runtime.json
import importlib.metadata
import json
import os
import platform

# Explicit allowlist: never dump the runner environment or connection settings.
print(json.dumps({
    "python": platform.python_version(),
    "cpu_count": os.cpu_count(),
    "environment": {name: os.environ.get(name) for name in (
        "ImageOS", "ImageVersion", "OMP_NUM_THREADS", "MKL_NUM_THREADS",
        "OPENBLAS_NUM_THREADS", "PSEUDOLIFE_REQUIRE_TEST_POSTGRES",
    )},
    # The lane installs the test tooling only (rust/ci/requirements-tests.txt);
    # torch and the model libraries left with the frozen package's install.
    "packages": {name: importlib.metadata.version(name) for name in (
        "pytest", "pytest-xdist", "psycopg", "mcp", "numpy", "scikit-learn",
    )},
}, indent=2))
PY
lscpu > ci-results/cpu.txt
stat -f -c '%T' . /tmp > ci-results/filesystems.txt
snapshot() {
    for path in /proc/pressure/cpu /proc/pressure/io /proc/pressure/memory \
        /sys/fs/cgroup/cpu.max /sys/fs/cgroup/cpu.stat /sys/fs/cgroup/memory.max; do
        if [[ -r "$path" ]]; then
            printf '\n%s\n' "$path"
            cat "$path"
        fi
    done
}
snapshot > ci-results/pressure-before.txt
free -m > ci-results/memory-before.txt
# Five-second samples distinguish sustained CPU work from paging / I/O waits.
vmstat -w 5 > ci-results/vmstat.txt &
monitor_pid=$!
cleanup() {
    kill "$monitor_pid" 2>/dev/null || true
    wait "$monitor_pid" 2>/dev/null || true
}
trap cleanup EXIT

# No pipeline: a failing pytest must remain a failing job. GNU time waits for
# pytest and records its CPU, peak RSS, faults, context switches and exit code.
# `timeout` ends a hung run inside the step (exit 124), so the step log
# survives and the always() diagnostics upload still runs. When the job
# timeout cancelled the hung 2026-09-22 run, GitHub kept neither. SIGABRT,
# not TERM: pytest enables faulthandler in the controller and every xdist
# worker, so each one prints all its thread stacks as it dies, including a
# hang outside any single test. The run uses 2 xdist workers on a 4-CPU
# ubuntu-latest runner, and its time depends on the
# CPU the runner draws. 50 min for the whole suite (issue #1408), which CI no
# longer runs in one piece: it took 29:34 to 30:35 on 2026-11-24/25 (jobs
# 138165166960, 139459508063, 139591914723), so 50 leaves more than 40%.
# 24 min for a half: half 1 is as long as
# test_integrate_script.py, whose slowest of seven batch runs of 24 to 26
# December 2026 took 15.6 min (run 51813211767), and the halves' first
# four hosted runs took 10.1 to 15.3, so 24 leaves more than 40%. Setup
# and the kill grace must still fit inside the job's 30
# (tests/test_hang_diagnostics.py).
# ops/pytest_failure_lines.py prints `FAILED <node id> - <reason>` the moment
# a test fails, so a run killed before its summary still names it, and
# appends each test phase's seconds to ci-results/test-times.tsv, so a
# killed run still says where its time went (--durations prints at the end).
# PSEUDOLIFE_SUITE_PROFILE=1 also loads tests/suite_profile_plugin.py (worker
# timeline, resource and test-server samples, run manifest) into
# ci-results/profile and folds its summary; the selection, workers and exit
# status are unchanged. Off by default until its overhead is measured.
profile=()
case "${PSEUDOLIFE_SUITE_PROFILE:-}" in
    ""|0|off|false|no) ;;
    *)
        export PSEUDOLIFE_SUITE_PROFILE_DIR="$PWD/ci-results/profile"
        profile=(-p tests.suite_profile_plugin)
        ;;
esac
export PSEUDOLIFE_CI_TEST_TIMES="$PWD/ci-results/test-times.tsv"
: > "$PSEUDOLIFE_CI_TEST_TIMES"

set +e
/usr/bin/time -v -o ci-results/process.txt \
    timeout --signal=ABRT --kill-after=60s "$bound" \
    python -m pytest -p ops.pytest_failure_lines ${profile[@]+"${profile[@]}"} -q -n 2 --dist loadfile -ra \
    --durations=50 --durations-min=1 --junitxml=ci-results/junit.xml \
    ${selection[@]+"${selection[@]}"} "$@"
test_status=$?
if (( ${#profile[@]} )) && [[ -f ci-results/profile/manifest.json ]]; then
    python evals/suite_profile_summary.py --profile-dir ci-results/profile \
        --tag ci --out ci-results/profile-summary.json \
        || echo "ci_tests: the profile summary failed" >&2
fi
set -e
free -m > ci-results/memory-after.txt || true
snapshot > ci-results/pressure-after.txt || true
exit "$test_status"
