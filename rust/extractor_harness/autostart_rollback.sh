#!/usr/bin/env bash
# Mock-only Linux autostart rollback regression; no service manager or CLI runs.
# Usage: bash rust/extractor_harness/autostart_rollback.sh [autostart.sh]
set -euo pipefail

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
autostart=${1:-"$script_dir/../shim/src/extractor_shim/autostart.sh"}
test_root="$(mktemp -d "${TMPDIR:-/tmp}/extractor-autostart-rollback.XXXXXX")"
trap 'rm -rf -- "$test_root"' EXIT
failures=0
cases=0
link_mode=symlink
if ! ln -s missing "$test_root/link-probe" 2>/dev/null || [ ! -L "$test_root/link-probe" ]; then
    link_mode=marker
fi
rm -f -- "$test_root/link-probe"
printf 'Mock enablement entries: %s\n' "$link_mode"

make_link() {
    local target=$1 path=$2
    mkdir -p -- "$(dirname -- "$path")"
    if [ "$link_mode" = symlink ]; then ln -s -- "$target" "$path"
    else printf 'mock symlink -> %s\n' "$target" > "$path"; fi
}

same_entry() {
    if [ -L "$1" ]; then
        [ -L "$2" ] && [ "$(readlink -- "$1")" = "$(readlink -- "$2")" ]
    else
        [ ! -L "$2" ] && cmp -s "$1" "$2"
    fi
}

systemctl() {
    printf '%s\n' "$*" >> "$fixture/commands"
    [ "$1" = --user ] || return 98
    shift
    case "$1" in
        show-environment|daemon-reload) ;;
        show)
            case "$*" in
                *LoadState*) printf '%s\n' "${load_state:-loaded}" ;;
                *ActiveState*) if [ -e "$fixture/active" ]; then printf 'active\n'; else printf 'inactive\n'; fi ;;
                *ControlGroup*) printf '%s\n' "${control_group:-/mock/extractor.service}" ;;
                *NeedDaemonReload*) printf '%s\n' "${reload:-no}" ;;
                *MainPID*) printf '4242\n' ;;
                *) return 98 ;;
            esac
            ;;
        is-active) [ -e "$fixture/active" ] ;;
        is-enabled)
            # systemctl also returns success for static and indirect units.
            case "$enabled" in enabled|static|indirect) return 0 ;; *) return 1 ;; esac
            ;;
        enable)
            # Restoring an older unit enables its own target, leaving any link
            # previously created for the generated unit's default target intact.
            if grep -q '^WantedBy=other.target$' "$unit"; then
                [ -e "$other_wants" ] || [ -L "$other_wants" ] || make_link "../mock-extractor.service" "$other_wants"
            elif grep -q '^WantedBy=default.target$' "$unit"; then
                [ -e "$wants" ] || [ -L "$wants" ] || make_link "../mock-extractor.service" "$wants"
            fi
            ;;
        # A name-wide disable also removes links from other user directories.
        disable) rm -f -- "$wants" "$other_wants" "$runtime_wants" ;;
        stop) rm -f -- "$fixture/active" ;;
        # refuse: systemd refuses before stopping anything; down: it stopped
        # the unit and could not start it again.
        restart)
            case "${fail_restart:-}" in
                refuse) return 1 ;;
                down) rm -f -- "$fixture/active"; return 1 ;;
            esac
            : > "$fixture/active" ;;
        *) return 98 ;;
    esac
}
ss() { printf 'ss\n' >> "$fixture/commands"; }
curl() { printf 'curl\n' >> "$fixture/commands"; return 97; }
sleep() { printf 'unexpected sleep\n' >&2; return 97; }
mock_native() {
    printf 'native %s\n' "$*" >> "$fixture/commands"
    printf 'new mock configuration\n' > "$config"
}

check() {
    if ! "$@"; then
        printf 'FAIL %s: %s\n' "$label" "$*" >&2
        failures=$((failures + 1))
    fi
}

run_case() {
    local had_unit=$1 enabled=$2 active=$3 had_config=$4 local_link=${5:-none}
    local label="unit=$had_unit enabled=$enabled active=$active config=$had_config link=$local_link"
    local fixture="$test_root/case-$cases" config unit wants other_wants runtime_wants vendor_wants result before
    cases=$((cases + 1))
    mkdir -p -- "$fixture/home/.config/systemd/user/default.target.wants" "$fixture/tmp"
    config="$fixture/home/mock-shim.env"
    unit="$fixture/home/.config/systemd/user/mock-extractor.service"
    wants="$fixture/home/.config/systemd/user/default.target.wants/mock-extractor.service"
    other_wants="$fixture/home/.config/systemd/user/other.target.wants/mock-extractor.service"
    runtime_wants="$fixture/runtime/systemd/user/other.target.wants/mock-extractor.service"
    vendor_wants="$fixture/vendor/systemd/user/other.target.wants/mock-extractor.service"
    if [ "$had_config" = 1 ]; then
        printf 'old mock configuration\n' > "$config"
        cp -- "$config" "$fixture/old-config"
    fi
    if [ "$had_unit" = 1 ]; then
        case "$enabled" in
            static) printf 'old mock unit\n' > "$unit" ;;
            indirect) printf 'old mock unit\n[Install]\nAlso=helper.service\n' > "$unit" ;;
            *) printf 'old mock unit\n[Install]\nWantedBy=other.target\n' > "$unit" ;;
        esac
        cp -- "$unit" "$fixture/old-unit"
    fi
    case "$local_link" in
        relative) make_link '../mock-extractor.service' "$wants" ;;
        absolute) make_link "$unit" "$wants" ;;
        dangling) make_link '../old-missing.service' "$wants" ;;
    esac
    if [ "$local_link" != none ]; then cp -P -- "$wants" "$fixture/old-wants"; fi
    # An absent local unit may still have enablement links to a vendor unit;
    # disabled/static/indirect fixtures have only the vendor-provided link.
    if [ "$enabled" = enabled ] || [ "$had_unit" = 0 ]; then
        mkdir -p -- "$fixture/vendor/systemd/user"
        printf 'vendor mock unit\n' > "$fixture/vendor/systemd/user/mock-extractor.service"
        make_link "$fixture/vendor/systemd/user/mock-extractor.service" "$other_wants"
        make_link "$fixture/vendor/systemd/user/mock-extractor.service" "$runtime_wants"
        cp -P -- "$other_wants" "$fixture/old-other-wants"
        cp -P -- "$runtime_wants" "$fixture/old-runtime-wants"
    fi
    make_link '../mock-extractor.service' "$vendor_wants"
    cp -P -- "$vendor_wants" "$fixture/old-vendor-wants"
    if [ "$active" = 1 ]; then : > "$fixture/active"; fi
    before=$failures
    # This subprocess inherits only the mock functions, and all file mutations
    # target its disposable home. Empty ss output forces a health timeout.
    set +e
    (
        set -euo pipefail
        export HOME="$fixture/home" XDG_CONFIG_HOME="$fixture/home/.config" TMPDIR="$fixture/tmp"
        set -- install mock_native mock_native codex "$config" mock-extractor.service no \
            18765 127.0.0.1 0 1 serve mock-configure
        source "$autostart"
    ) > "$fixture/output" 2>&1
    result=$?
    set -e
    check test "$result" -eq 1
    check grep -q 'failed its health check' "$fixture/output"
    check grep -q '^native mock-configure$' "$fixture/commands"
    check grep -q '^--user enable mock-extractor.service$' "$fixture/commands"
    check grep -q '^--user restart mock-extractor.service$' "$fixture/commands"
    check grep -q '^ss$' "$fixture/commands"
    if [ "$had_config" = 1 ]; then check cmp -s "$fixture/old-config" "$config"
    else check test ! -e "$config"; fi
    if [ "$had_unit" = 1 ]; then check cmp -s "$fixture/old-unit" "$unit"
    else check test ! -e "$unit"; fi
    if [ "$local_link" != none ]; then check same_entry "$fixture/old-wants" "$wants"
    else check test ! -e "$wants"; check test ! -L "$wants"; fi
    if [ "$enabled" = enabled ] || [ "$had_unit" = 0 ]; then
        check same_entry "$fixture/old-other-wants" "$other_wants"
        check same_entry "$fixture/old-runtime-wants" "$runtime_wants"
    fi
    check same_entry "$fixture/old-vendor-wants" "$vendor_wants"
    check test "$(grep -c '^--user disable ' "$fixture/commands" || true)" -eq 0
    check test "$(grep -c '^--user enable mock-extractor.service$' "$fixture/commands")" -eq 1
    if [ "$active" = 1 ]; then
        check test -e "$fixture/active"
        check test "$(grep -c '^--user restart mock-extractor.service$' "$fixture/commands")" -eq 2
    else check test ! -e "$fixture/active"; fi
    check test -z "$(find "$fixture/tmp" -type f -print)"
    if [ "$failures" = "$before" ]; then printf 'PASS %s\n' "$label"; fi
}

# The update's restart action (restart-check decides only). The unit's
# ControlGroup is this shell's own cgroup when a case runs a helper, so a
# copy of sleep at a numbered runtime path is a process the unit owns: an
# older runtime (stale) or the one the update installed (current). A
# hand-started shim is a process outside any unit whose argv carries
# extractor-shim codex --env-file <the settings file>.
own_group="$(cut -d: -f3- "/proc/$$/cgroup" | head -n 1)"
# type -P: this script's own sleep() mock would shadow command -v.
sleep_binary="$(type -P sleep)"
python_binary="$(type -P python3)"
restart_case() {
    local action=$1 active=$2 load_state=$3 reload=$4 process=$5 timeout=$6 status=$7 expected=$8 restarts=$9 fail_restart=${10:-}
    local label="$action active=$active load=$load_state reload=$reload process=$process restart-fails=${fail_restart:-no}"
    local fixture="$test_root/case-$cases" config unit result before helper='' control_group=''
    cases=$((cases + 1))
    mkdir -p -- "$fixture/home/.config/systemd/user" "$fixture/tmp" "$fixture/runtimes/000001" "$fixture/runtimes/000002"
    config="$fixture/home/mock-shim.env"
    unit="$fixture/home/.config/systemd/user/mock-extractor.service"
    printf 'mock configuration\n' > "$config"
    printf 'mock unit\n' > "$unit"
    cp -- "$config" "$fixture/old-config"
    cp -- "$unit" "$fixture/old-unit"
    cp -- "$sleep_binary" "$fixture/runtimes/000001/pseudolife-mcp"
    cp -- "$sleep_binary" "$fixture/runtimes/000002/pseudolife-mcp"
    if [ "$active" = 1 ]; then : > "$fixture/active"; fi
    case "$process" in
        stale | current)
            if [ -z "$own_group" ] || [ "$own_group" = / ]; then
                printf 'FAIL %s: this shell has no cgroup of its own (%s)\n' "$label" "$own_group" >&2
                failures=$((failures + 1))
                return
            fi
            control_group=$own_group
            # Detached from this script's output, so a capture never waits on it.
            if [ "$process" = stale ]; then "$fixture/runtimes/000001/pseudolife-mcp" 300 > /dev/null 2>&1 < /dev/null &
            else "$fixture/runtimes/000002/pseudolife-mcp" 300 > /dev/null 2>&1 < /dev/null & fi
            helper=$!
            ;;
        hand)
            # One process whose argv carries the shim's arguments.
            "$python_binary" -c 'import time; time.sleep(300)' extractor-shim codex --env-file "$config" > /dev/null 2>&1 < /dev/null &
            helper=$!
            ;;
    esac
    before=$failures
    set +e
    (
        set -euo pipefail
        export HOME="$fixture/home" XDG_CONFIG_HOME="$fixture/home/.config" TMPDIR="$fixture/tmp"
        set -- "$action" mock_native mock_native codex "$config" mock-extractor.service no \
            18765 127.0.0.1 "$timeout" 0 "$fixture/runtimes/000002/pseudolife-mcp"
        source "$autostart"
    ) > "$fixture/output" 2> "$fixture/error"
    result=$?
    set -e
    if [ -n "$helper" ]; then kill "$helper" 2>/dev/null || true; wait "$helper" 2>/dev/null || true; fi
    [ "$expected" != unowned ] || expected="unowned $helper"
    check test "$result" -eq "$status"
    if [ "$status" = 0 ]; then check test "$(tail -n 1 "$fixture/output")" = "$expected"
    else check grep -q -- "$expected" "$fixture/error"; fi
    check cmp -s "$fixture/old-config" "$config"
    check cmp -s "$fixture/old-unit" "$unit"
    check test "$(grep -c '^--user restart mock-extractor.service$' "$fixture/commands" || true)" -eq "$restarts"
    for verb in stop start enable disable daemon-reload unmask; do
        check test "$(grep -c "^--user $verb" "$fixture/commands" || true)" -eq 0
    done
    check test "$(grep -c '^native' "$fixture/commands" || true)" -eq 0
    if [ "$failures" = "$before" ]; then printf 'PASS %s\n' "$label"
    else sed 's/^/  output: /' "$fixture/output" "$fixture/error" >&2; fi
}
# Left alone: not running (masked too), already current, a shim the unit did
# not start, a masked unit whose shim is older, and a check.
restart_case restart 0 loaded no none 1 0 not-running 0
restart_case restart 0 masked no none 1 0 not-running 0
# Refused, nothing stopped: an active unit none of whose processes could be read.
restart_case restart 1 loaded no none 1 1 'no process of it' 0
restart_case restart 1 loaded no current 1 0 current 0
restart_case restart 0 loaded no hand 1 0 unowned 0
restart_case restart 1 masked no stale 1 0 disabled 0
restart_case restart-check 1 loaded no stale 1 0 stale 0
# Refused before anything stops: a unit file changed since systemd loaded it.
restart_case restart 1 loaded yes stale 1 1 'nothing was stopped; run systemctl --user daemon-reload' 0
# Refused, nothing stopped: systemd refused the restart and the same shim runs.
restart_case restart 1 loaded no stale 1 1 'systemd refused to restart mock-extractor.service' 1 refuse
# Down (exit 4): the unit stopped and did not start, or the restarted shim never answered.
restart_case restart 1 loaded no stale 1 4 'systemctl --user restart mock-extractor.service failed (unit inactive)' 1 down
restart_case restart 1 loaded no stale 0 4 'did not answer on 127.0.0.1:18765' 1

for enabled in enabled disabled static indirect; do
    for active in 0 1; do run_case 1 "$enabled" "$active" 1; done
done
for local_link in relative absolute dangling; do
    for active in 0 1; do run_case 1 enabled "$active" 1 "$local_link"; done
done
run_case 0 absent 0 0
run_case 0 absent 0 1
printf '%s cases, %s failed assertions\n' "$cases" "$failures"
[ "$failures" = 0 ]
