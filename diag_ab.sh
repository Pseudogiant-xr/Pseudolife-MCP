# usage: diag_ab.sh build <label> [cargo args] | test <label> <pytest args>
set -eu
root="$GITHUB_WORKSPACE"; mode="$1"; label="$2"; shift 2
mkdir -p "$root/bins/$label"
bin="$root/bins/$label/pseudolife-stdio"
if [ "$mode" = build ]; then
    dir=debug; case " $* " in *" --release "*) dir=release ;; esac
    start=$(date +%s)
    (cd rust && cargo build --locked -p pseudolife-stdio -j 4 "$@")
    echo "AB build $label $(( $(date +%s) - start ))s"
    cp "rust/target/$dir/pseudolife-stdio" "$bin"
    ls -l "$bin"
    cp "$bin" "$bin-stripped"; strip -S "$bin-stripped" && ls -l "$bin-stripped"
    cp "$bin" "$bin-bare"; { strip "$bin-bare" || strip -x "$bin-bare"; } && ls -l "$bin-bare"
    time shasum -a 256 "$bin"
    exit 0
fi
export PSEUDOLIFE_NATIVE_TEST_BINARY="$bin" PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED=1 PSEUDOLIFE_SUITE_LOCK=off DIAG_LOG="$root/diag-$label.jsonl"
status=0
python -m pytest -p tests.diag_w262 "$@" -q -rs --durations=15 || status=$?
echo "AB test $label exit $status"
sed "s/^/DIAG $label /" "$DIAG_LOG"
exit $status
