#!/usr/bin/env bash
set -euo pipefail
action=$1 owner_exe=$2
shift 2
native=$1 kind=$2 env_file=$3 name=$4 replace=$5 port=$6 host=$7 timeout=$8 count=$9
shift 9
serve=("${@:1:count}")
shift "$count"
# An IPv6 literal is bracketed in a URL.
url_host=$host
if [[ $host == *:* && $host != \[* ]]; then url_host="[$host]"; fi
unit_dir="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
unit="$unit_dir/$name"
wants="$unit_dir/default.target.wants/$name"
unit_quote() {
    local value="$1"
    value="${value//\\/\\\\}"; value="${value//\"/\\\"}"
    value="${value//%/%%}"; value="${value//$/\$\$}"
    printf '"%s"' "$value"
}
# The ExecStart line this script writes for program $1 and the serve words.
exec_line() {
    local word
    printf 'ExecStart='
    unit_quote "$1"
    for word in "${serve[@]}"; do printf ' '; unit_quote "$word"; done
}
if [ "$action" = remove ]; then
    [ -e "$unit" ] || [ -L "$unit" ] || exit 0
    if ! command -v systemctl >/dev/null; then
        echo "systemctl unavailable; skipping removal of $name"
        exit 0
    fi
    if ! systemctl --user show-environment >/dev/null 2>&1; then
        echo "systemd user manager unavailable; skipping removal of $name"
        exit 0
    fi
    systemctl --user disable --now "$name" 2>/dev/null || true
    rm -f -- "$unit"
    systemctl --user daemon-reload
    echo "Removed $name"
    exit 0
fi
for tool in systemctl ss curl cmp mktemp cp; do
    command -v "$tool" >/dev/null || { echo "native autostart requires $tool" >&2; exit 1; }
done
systemctl --user show-environment >/dev/null || { echo 'systemd user manager unavailable' >&2; exit 1; }
# A restart reports a masked unit itself (below).
if [ "$action" != restart ] && [ "$action" != restart-check ] && [ "$(systemctl --user show "$name" --property LoadState --value 2>/dev/null || true)" = masked ]; then
    echo "unit $name is masked; run: systemctl --user unmask $name" >&2
    exit 1
fi
# A waiting launcher and its runtime child belong to the same service cgroup.
owned_by_unit() {
    local process_id=$1 hierarchy controllers group
    [ -n "$unit_group" ] && [ "$unit_group" != / ] || return 1
    [ -r "/proc/$process_id/cgroup" ] || return 1
    while IFS=: read -r hierarchy controllers group; do
        if [[ "$group" = "$unit_group" || "$group" = "$unit_group/"* ]]; then return 0; fi
    done < "/proc/$process_id/cgroup"
    return 1
}
socket_pids() { grep -oE 'pid=[0-9]+' <<< "$1" | cut -d= -f2 | sort -u || true; }
unit_group="$(systemctl --user show "$name" --property ControlGroup --value 2>/dev/null || true)"
# This user's process running `extractor-shim <kind> --env-file <this file>`.
same_settings() {
    local process_id=$1 i file
    local -a argv
    [ -O "/proc/$process_id" ] || return 1
    mapfile -d '' argv < "/proc/$process_id/cmdline" 2>/dev/null || return 1
    for ((i = 0; i + 3 < ${#argv[@]}; i++)); do
        [ "${argv[i]}" = extractor-shim ] && [ "${argv[i+1]}" = "$kind" ] && [ "${argv[i+2]}" = --env-file ] || continue
        file=${argv[i+3]}
        [[ $file = /* ]] || file="/proc/$process_id/cwd/$file"
        [ "$(readlink -f -- "$file" 2>/dev/null || true)" = "$(readlink -f -- "$env_file")" ] && return 0
    done
    return 1
}
if [ "$action" = restart ] || [ "$action" = restart-check ]; then
    # Restart, never re-register: the running shim moves to the runtime its
    # launcher now starts ($1, the image the update installed) and nothing
    # else changes (no settings write, no unit edit, no enabling). Only the
    # unit's own cgroup is this registration's: a shim with the same
    # settings started by hand is reported and never stopped. A unit that
    # is not running is left alone: its next start runs that runtime.
    # restart-check decides without changing anything. Exit 4: the shim
    # was stopped and is not serving.
    expected="$(readlink -f -- "$1")"
    native_image="$(readlink -f -- "$native")"
    runtimes="$(dirname -- "$(dirname -- "$expected")")"
    if [ "$(systemctl --user show "$name" --property ActiveState --value)" != active ]; then
        # A shim with these settings outside the unit holds its port: name
        # the process that listens, else the first one found.
        for pid in $(socket_pids "$(ss -H -ltnp "sport = :$port" 2>/dev/null || true)"); do
            if same_settings "$pid"; then
                echo "unowned $pid"
                exit 0
            fi
        done
        for proc in /proc/[0-9]*; do
            if same_settings "${proc#/proc/}"; then
                echo "unowned ${proc#/proc/}"
                exit 0
            fi
        done
        echo not-running
        exit 0
    fi
    # Only images this client installs decide: an older numbered runtime,
    # or a launcher or runtime file replaced since its process started.
    stale=0 seen=0
    for proc in /proc/[0-9]*; do
        pid=${proc#/proc/}
        owned_by_unit "$pid" || continue
        image="$(readlink "$proc/exe" 2>/dev/null || true)"
        case "$image" in
            "$expected" | "$native_image") seen=1 ;;
            "$runtimes"/* | "$native_image"\ * | "$expected"\ *) seen=1 stale=1 ;;
        esac
    done
    # An active unit none of whose processes could be read is not current.
    if [ "$seen" = 0 ]; then
        echo "unit $name is active, but no process of it running $native_image or a runtime beside $expected could be read; nothing was stopped; rerun the command" >&2
        exit 1
    fi
    if [ "$stale" = 0 ]; then
        echo current
        exit 0
    fi
    # A masked unit cannot start again, so stopping its shim would leave it down.
    if [ "$(systemctl --user show "$name" --property LoadState --value)" = masked ]; then
        echo disabled
        exit 0
    fi
    if [ "$action" = restart-check ]; then
        echo stale
        exit 0
    fi
    # The definition systemd would start must be the one the update read.
    if [ "$(systemctl --user show "$name" --property NeedDaemonReload --value)" != no ]; then
        echo "the unit file of $name changed since systemd loaded it, so a restart would run a definition this update did not read; nothing was stopped; run systemctl --user daemon-reload" >&2
        exit 1
    fi
    # systemd stops the whole service cgroup, so the launcher's runtime
    # child and any provider call it runs stop with it. A restart systemd
    # refused before stopping anything leaves the same main process active:
    # that is not a shim left down.
    main_pid="$(systemctl --user show "$name" --property MainPID --value)"
    echo stopping
    if ! systemctl --user restart "$name"; then
        state="$(systemctl --user show "$name" --property ActiveState --value)"
        if [ "$state" = active ] && [ "$(systemctl --user show "$name" --property MainPID --value)" = "$main_pid" ]; then
            echo "systemd refused to restart $name, and its shim still runs; nothing was stopped; inspect journalctl --user -u $name" >&2
            exit 1
        fi
        echo "systemctl --user restart $name failed (unit $state); inspect journalctl --user -u $name" >&2
        exit 4
    fi
    restarted_answer() {
        local pid code
        unit_group="$(systemctl --user show "$name" --property ControlGroup --value)"
        for pid in $(socket_pids "$(ss -H -ltnp "sport = :$port")"); do
            owned_by_unit "$pid" || continue
            [ "$(readlink "/proc/$pid/exe" 2>/dev/null || true)" = "$expected" ] || continue
            # Any HTTP answer: a 503 is a shim whose provider CLI is not ready.
            code="$(curl --silent --output /dev/null --write-out '%{http_code}' --max-time 2 "http://$url_host:$port/health" || true)"
            case "$code" in 2?? | 5??) printf '%s %s\n' "$pid" "$code"; return 0 ;; esac
        done
        return 1
    }
    deadline=$((SECONDS + timeout))
    until answer="$(restarted_answer)"; do
        if [ "$SECONDS" -ge "$deadline" ]; then
            echo "the restarted $kind shim did not answer on $host:$port from $expected within ${timeout}s (unit $(systemctl --user show "$name" --property ActiveState --value)); inspect journalctl --user -u $name" >&2
            exit 4
        fi
        sleep 1
    done
    echo "restarted $answer"
    exit 0
fi
if [ "$action" = repoint ]; then
    # Move a unit that runs a numbered runtime directly ($1) onto the stable
    # launcher ($native): only the program on its ExecStart line changes,
    # and only when that line is exactly the one this script writes for the
    # serve words the update read. Nothing is enabled, started, stopped or
    # restarted and no settings are written; a running shim keeps its
    # runtime until a restart moves it.
    pinned=$1
    if [ -L "$unit" ] || [ ! -f "$unit" ]; then
        echo "unit file $unit is missing or a link; nothing was changed" >&2
        exit 1
    fi
    fragment="$(systemctl --user show "$name" --property FragmentPath --value 2>/dev/null || true)"
    if [ "$fragment" != "$unit" ]; then
        echo "systemd loads $name from ${fragment:-no file}, not $unit; nothing was changed" >&2
        exit 1
    fi
    if [ "$(systemctl --user show "$name" --property NeedDaemonReload --value)" != no ]; then
        echo "the unit file of $name changed since systemd loaded it; nothing was changed; run systemctl --user daemon-reload" >&2
        exit 1
    fi
    old="$(exec_line "$pinned")"
    new="$(exec_line "$native")"
    umask 077
    staged='' backup=''
    trap 'rm -f -- ${staged:+"$staged"} ${backup:+"$backup"}' EXIT
    # The checks, the rewrite and the comparison before the rename all read
    # this one copy, so a unit replaced meanwhile (an install-autostart run
    # by hand during the update) is left as it is, not overwritten.
    backup="$(mktemp)"
    cp -- "$unit" "$backup"
    if [ "$(grep -c '^ExecStart=' "$backup" || true)" != 1 ] || [ "$(grep -cxF -- "$old" "$backup" || true)" != 1 ]; then
        echo "unit $name does not run $pinned with exactly the arguments this update read; nothing was changed" >&2
        exit 1
    fi
    rewrite() { OLD="$old" NEW="$new" awk '$0 == ENVIRON["OLD"] { print ENVIRON["NEW"]; next } { print }' "$backup"; }
    staged="$(mktemp "$unit_dir/.$name.XXXXXX")"
    rewrite > "$staged"
    chmod --reference="$unit" -- "$staged"
    if ! cmp -s -- "$backup" "$unit"; then
        echo "unit file $unit changed while this update rewrote it; nothing was changed" >&2
        exit 1
    fi
    mv -f -- "$staged" "$unit"
    staged=''
    if ! systemctl --user daemon-reload; then
        # Put back only the unit this run wrote.
        if ! rewrite | cmp -s - "$unit"; then
            echo "systemctl --user daemon-reload failed after $unit was moved onto the launcher, and the file changed since, so it was not put back; inspect it and run systemctl --user daemon-reload" >&2
            exit 1
        fi
        if ! cp -- "$backup" "$unit"; then
            echo "systemctl --user daemon-reload failed after $unit was moved onto the launcher, and putting the old file back failed; inspect it and run systemctl --user daemon-reload" >&2
            exit 1
        fi
        systemctl --user daemon-reload || true
        echo "systemctl --user daemon-reload failed, so $unit was put back; nothing was changed" >&2
        exit 1
    fi
    echo repointed
    exit 0
fi
listeners="$(ss -H -ltnp "sport = :$port")"
if [ -n "$listeners" ]; then
    pids="$(socket_pids "$listeners")"
    owned=1
    [ -n "$pids" ] || owned=0
    for pid in $pids; do owned_by_unit "$pid" || owned=0; done
    if [ "$owned" != 1 ]; then
        echo "port $port belongs to another process; choose --port or stop its owner" >&2
        exit 1
    fi
fi
healthy_listener() {
    unit_group="$(systemctl --user show "$name" --property ControlGroup --value)"
    for pid in $(socket_pids "$(ss -H -ltnp "sport = :$port")"); do
        if owned_by_unit "$pid" && [ "$(readlink "/proc/$pid/exe" 2>/dev/null || true)" = "$owner_exe" ] &&
            curl --silent --fail --max-time 2 "http://$url_host:$port/health" >/dev/null &&
            "$owner_exe" extractor-shim verify-settings "$pid" "${serve[@]:1}" >/dev/null 2>&1; then
            return 0
        fi
    done
    return 1
}
umask 077
config_backup="$(mktemp)" unit_backup="$(mktemp)" wants_backup="$(mktemp)" desired="$(mktemp)"
had_config=0 had_unit=0 had_wants=0 was_active=0 mutated=0 link_mutated=0 committed=0
if [ -e "$env_file" ]; then cp -- "$env_file" "$config_backup"; had_config=1; fi
if [ -e "$unit" ]; then cp -- "$unit" "$unit_backup"; had_unit=1; fi
# The generated unit enables only this local link; preserve its exact target,
# including a dangling link, without interpreting static/indirect as enabled.
if [ -e "$wants" ] || [ -L "$wants" ]; then cp -P -- "$wants" "$wants_backup"; had_wants=1; fi
systemctl --user is-active --quiet "$name" && was_active=1
finish() {
    result=$?
    trap - EXIT
    if [ "$result" != 0 ] && [ "$committed" = 0 ]; then
        if [ "$mutated" = 1 ]; then systemctl --user stop "$name" >/dev/null 2>&1 || true; fi
        if [ "$had_config" = 1 ]; then cp -- "$config_backup" "$env_file"; else rm -f -- "$env_file"; fi
        if [ "$mutated" = 1 ]; then
            if [ "$had_unit" = 1 ]; then
                cp -- "$unit_backup" "$unit"
            else rm -f -- "$unit"; fi
        fi
        if [ "$link_mutated" = 1 ]; then
            rm -f -- "$wants"
            if [ "$had_wants" = 1 ]; then cp -P -- "$wants_backup" "$wants"; fi
        fi
        if [ "$mutated" = 1 ] || [ "$link_mutated" = 1 ]; then
            systemctl --user daemon-reload || true
            if [ "$mutated" = 1 ] && [ "$was_active" = 1 ]; then systemctl --user restart "$name" || true; fi
        fi
    fi
    rm -f -- "$config_backup" "$unit_backup" "$wants_backup" "$desired"
    exit "$result"
}
trap finish EXIT
"$native" "$@" >/dev/null
{
    printf '[Unit]\nDescription=Native %s extractor CLI shim\nAfter=network-online.target\n\n[Service]\n' "$kind"
    exec_line "$native"
    printf '\nRestart=on-failure\nRestartSec=60\nStandardOutput=null\nStandardError=journal\n\n[Install]\nWantedBy=default.target\n'
} > "$desired"
unchanged=0
if [ "$had_unit" = 1 ] && cmp -s "$desired" "$unit" && healthy_listener; then
    unchanged=1
    if ! systemctl --user is-enabled --quiet "$name"; then
        link_mutated=1
        systemctl --user enable "$name" >/dev/null
    fi
else
    mkdir -p "$unit_dir"
    mutated=1
    cp -- "$desired" "$unit"
    systemctl --user daemon-reload
    link_mutated=1
    systemctl --user enable "$name"
    systemctl --user restart "$name"
    deadline=$((SECONDS + timeout))
    until healthy_listener; do
        [ "$SECONDS" -lt "$deadline" ] || { echo "native $kind shim failed its health check at $host:$port; inspect journalctl --user -u $name" >&2; exit 1; }
        sleep 1
    done
fi
committed=1
if [ "$replace" = yes ]; then
    if [ "$kind" = claude ]; then sibling=pseudolife-codex-shim.service; else sibling=pseudolife-sonnet-shim.service; fi
    if [ "$sibling" != "$name" ]; then
        systemctl --user disable --now "$sibling" 2>/dev/null || true
        rm -f -- "$unit_dir/$sibling"
        systemctl --user daemon-reload
    fi
fi
if [ "$unchanged" = 0 ]; then
    echo "Registered + started native $kind shim ($host:$port, pid $pid)."
    echo "To reload $env_file: systemctl --user restart $name"
fi
