#!/usr/bin/env bash
# Run from the checkout root on a Linux development guest.
set -euo pipefail
umask 077
ulimit -c 0
repo=$PWD
: "${MODELS:?set MODELS to the provisioned bundle}"
: "${ORT_DYLIB_PATH:?set ORT_DYLIB_PATH to the CPU runtime}"
root=$(mktemp -d "$HOME/profile.XXXXXXXX")
cid=$(sudo -n docker run --pull never --network none --log-driver none -d \
    --ulimit core=0:0 --user 999:999 --cap-drop ALL --security-opt no-new-privileges \
    -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_USER=pseudolife -e POSTGRES_DB=profile \
    pseudolife-pg:18 postgres -p 15436 -c listen_addresses=127.0.0.1)
trap 'sudo -n docker rm -fv "$cid" >/dev/null' EXIT
for i in {1..60}; do
    if sudo -n docker exec "$cid" pg_isready -h 127.0.0.1 -p 15436 -U pseudolife -d profile >/dev/null; then break; fi
    sleep 1
done
sudo -n docker exec "$cid" pg_isready -h 127.0.0.1 -p 15436 -U pseudolife -d profile
pid=$(sudo -n docker inspect -f '{{.State.Pid}}' "$cid")
writer=$(cat /proc/sys/kernel/random/uuid)
echo "$root"
sql() {
    sudo -n docker exec "$cid" psql -X -q -v ON_ERROR_STOP=1 -p 15436 -U pseudolife -d postgres -c "$1"
}
failed=0
cell() {
    mkdir "$root/$1"
    cd "$root/$1"
    sudo -n nsenter -t "$pid" -n --setuid "$(id -u)" --setgid "$(id -g)" \
        env -i PATH=/usr/bin:/bin HOME="$PWD" PROFILE_WRITER="$writer" python3 -B \
        "$repo/rust/daemon/harness/profile_start.py" --bin "$repo/rust/target/release" \
        --models "$MODELS" --runtime "$ORT_DYLIB_PATH" --runs "${RUNS:-8}" --mode "$1" \
        --reranker on > result.json
    cat result.json
    python3 -c 'import json, sys; sys.exit(bool(json.load(open("result.json")).get("failures")))' || failed=1
}
cell prime
sql 'ALTER DATABASE profile RENAME TO profile_template'
for mode in main empty claim; do
    sql 'CREATE DATABASE profile TEMPLATE profile_template'
    sudo -n docker exec -i "$cid" psql -X -qAt -v ON_ERROR_STOP=1 -p 15436 \
        -U pseudolife -d profile > "$root/$mode.sizes" <<'SQL'
SELECT pg_database_size(current_database());
SELECT format('SELECT %L, count(*) FROM %I;', tablename, tablename)
FROM pg_tables WHERE schemaname='public' ORDER BY tablename \gexec
SQL
    cell "$mode"
    sql 'DROP DATABASE profile'
done
exit "$failed"
