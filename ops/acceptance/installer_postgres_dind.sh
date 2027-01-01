#!/bin/bash
# Installer stage 7 against real Docker (issue #2363): an installer rerun
# replaces the PostgreSQL container only after a bank backup, a rollback tag
# and equal image facts, and a rerun that would not replace it touches
# nothing.
#
# A manual check for a Linux dev machine with Docker, sudo and network access,
# not a CI job. Each image store (classic, containerd) runs in its own
# throwaway docker:dind daemon, so no shared image store, bank or stack is
# touched; the daemon and its volumes are removed at the end. It uses this
# checkout's ops/Dockerfile.pg, ops/docker-compose.yml and ops/backup.sh in a
# scratch copy, with a busybox stand-in for the daemon.
#
#   ops/acceptance/installer_postgres_dind.sh <checkout> <native client binary> [classic|containerd]...
#
# BASELINE=1 runs the installers' previous stage 7 (`docker compose up -d
# --build`) instead of `installer postgres`: its stale-base case must FAIL
# (the container is replaced with no backup), which is how the test was
# watched red. Prints PASS/FAIL per check; exits 1 when any check failed.
set -u
# None of the caller's own PSEUDOLIFE_ settings reach this run: ops/backup.sh
# copies its dumps to PSEUDOLIFE_BACKUP_MIRROR and rotates them by
# PSEUDOLIFE_BACKUP_MIRROR_KEEP, and the client reads other PSEUDOLIFE_
# settings. This runs before the script exports its own PSEUDOLIFE_MCP_DATA_DIR
# per store. Other variables (DOCKER_CONTEXT, DOCKER_CONFIG, COMPOSE_*) are
# not cleared; DOCKER_HOST is set per store to the throwaway daemon.
while IFS= read -r var; do unset "$var"; done < <(compgen -e | grep '^PSEUDOLIFE_')
checkout=$(cd "$1" && pwd) || exit 2
binary=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
shift 2
stores=("$@")
[ ${#stores[@]} -gt 0 ] || stores=(classic containerd)
DIND=docker:29-dind
# W230's stale base: a host whose local base tag names another image than
# the one the checkout's build pulls. The stand-in is the shipped base with
# one label added, built inside each throwaway daemon, so it has its own image
# id but the shipped base's OS, C library, ICU and PostgreSQL, and no other
# PostgreSQL image is pulled.
BASE=$(sed -n 's/^FROM \([^ @]*\).*/\1/p' "$checkout/ops/Dockerfile.pg" | head -n 1)
STALE=pseudolife-acceptance/stale-base:local
STALE_LABEL="stale base stand-in"
PG=pseudolife-mcp-postgres
failed=0
# The dind image is the one thing this script adds to the host's own image
# store; it goes again at the end unless the host had it already.
had_dind=$(sudo docker image inspect "$DIND" >/dev/null 2>&1 && echo yes || echo no)
pass() { echo "PASS $store: $*"; }
fail() {
    echo "FAIL $store: $*"
    failed=1
    [ -f "${work:-}/stage.log" ] && tail -n 5 "$work/stage.log" | sed 's/^/      /'
}
check() { local what=$1; shift; if "$@"; then pass "$what"; else fail "$what"; fi; }

for store in "${stores[@]}"; do
    work=$(mktemp -d "/tmp/installer-pg-dind-$store.XXXXXX")
    name="installer-pg-dind-$store-$$"
    snap=$([ "$store" = containerd ] && echo true || echo false)
    printf '{"features":{"containerd-snapshotter":%s}}\n' "$snap" >"$work/daemon.json"
    mkdir -p "$work/run" "$work/data" "$work/co/ops"
    cp "$checkout/ops/Dockerfile.pg" "$checkout/ops/docker-compose.yml" "$checkout/ops/backup.sh" "$work/co/ops/"
    printf 'POSTGRES_PASSWORD=acceptance\n' >"$work/co/ops/.env"
    cat >"$work/co/ops/docker-compose.override.yml" <<'YAML'
services:
  pseudolife-daemon:
    image: busybox:1.36
    entrypoint: ["sleep"]
    command: ["infinity"]
    healthcheck: {disable: true}
  pseudolife-extractor:
    profiles: ["disabled"]
YAML
    echo "########## $store ($DIND, $work)"
    sudo docker run -d --privileged --name "$name" -v "$work/run:/var/run" \
        -v "$work/daemon.json:/etc/docker/daemon.json:ro" "$DIND" >/dev/null || { fail "dind start"; continue; }
    for _ in $(seq 60); do sudo docker exec "$name" docker info >/dev/null 2>&1 && break; sleep 2; done
    sudo docker exec "$name" chmod 666 /var/run/docker.sock
    export DOCKER_HOST="unix://$work/run/docker.sock" PSEUDOLIFE_MCP_DATA_DIR="$work/data"
    docker info --format "store: {{.Driver}}" 2>/dev/null
    # The bank and state volumes are external: the installer creates them.
    docker volume create pseudolife-mcp-bank >/dev/null
    docker volume create pseudolife-mcp-state >/dev/null
    docker pull -q busybox:1.36 >/dev/null
    docker pull -q "$BASE" >/dev/null
    printf 'FROM %s\nLABEL org.pseudolife.acceptance="%s"\n' "$BASE" "$STALE_LABEL" |
        docker build -q -t "$STALE" - >/dev/null
    image_id() { docker image inspect -f '{{.Id}}' "$1" 2>/dev/null; }
    stand_in() {  # its own image id (not the shipped base's) and its label
        local stale real
        stale=$(image_id "$STALE") && real=$(image_id "$BASE") && [ -n "$stale" ] && [ "$stale" != "$real" ] &&
            [ "$(docker image inspect -f '{{index .Config.Labels "org.pseudolife.acceptance"}}' "$STALE")" = "$STALE_LABEL" ]
    }
    check "stale stand-in: its own image id, and the label" stand_in
    docker tag "$STALE" "$BASE"
    co="$work/co"
    compose=(-p pseudolife-mcp --env-file "$co/ops/.env" -f "$co/ops/docker-compose.yml" -f "$co/ops/docker-compose.override.yml")
    stage() {  # one installer stage 7; its output in $work/stage.log
        if [ -n "${BASELINE:-}" ]; then
            docker compose "${compose[@]}" up -d "--$1" >"$work/stage.log" 2>&1
        else
            [ "$1" = build ] && plan=build || plan=start
            "$binary" installer postgres --plan "$plan" --repo "$co" --env-file "$co/ops/.env" \
                --override "$co/ops/docker-compose.override.yml" >"$work/stage.log" 2>&1
        fi
    }
    pg_id() { docker inspect -f '{{.Id}}' "$PG" 2>/dev/null; }
    pg_image() { docker inspect -f '{{.Image}}' "$PG" 2>/dev/null; }
    dumps() { find "$co/data/backups" -name 'pseudolife_memory-*.sql.gz' 2>/dev/null | wc -l; }
    healthy() {
        for _ in $(seq 60); do
            [ "$(docker inspect -f '{{.State.Health.Status}}' "$PG" 2>/dev/null)" = healthy ] && return 0
            sleep 2
        done
        return 1
    }
    row() { docker exec "$PG" psql -U pseudolife -d pseudolife_memory -tAc 'select x from acceptance' 2>/dev/null | tr -d '[:space:]'; }
    said() { grep -q "$1" "$work/stage.log"; }

    # 1. A fresh install starts the whole stack, as before.
    stage build; code=$?
    check "fresh install exits 0" [ "$code" = 0 ]
    check "fresh install starts PostgreSQL" healthy
    docker exec "$PG" psql -U pseudolife -d pseudolife_memory -qc 'create table acceptance(x int); insert into acceptance values (42)' >/dev/null
    first=$(pg_id)

    # 2. A rerun with nothing changed keeps the container and takes no backup.
    stage build; code=$?
    check "unchanged rerun exits 0" [ "$code" = 0 ]
    check "unchanged rerun keeps the container" [ "$(pg_id)" = "$first" ]
    check "unchanged rerun takes no backup" [ "$(dumps)" = 0 ]
    check "unchanged rerun: the keep tag names the running image" \
        [ "$(docker image inspect -f '{{.Id}}' pseudolife-pg:18-installer-running)" = "$(pg_image)" ]

    # 3. W230's stale base: the local base tag names the stand-in, not the
    #    shipped base the checkout's build pulls, so the build gives
    #    PostgreSQL a new image that Compose would move to.
    #    First an older installer's build moves the running image's last
    #    name, as on a host this fix has not run on yet: the containerd store
    #    drops an image a build moves its last name off, and the installer
    #    must then keep a copy of the container.
    docker tag "$(pg_image)" pseudolife-pg:18
    docker image rm pseudolife-pg:18-installer-running >/dev/null
    docker compose "${compose[@]}" build pseudolife-pg >/dev/null 2>&1
    if docker image inspect "$(pg_image)" >/dev/null 2>&1; then
        echo "note $store: the running image is still on this store by id"
    else
        echo "note $store: the running image is gone by id (containerd drops it)"
    fi
    docker pull -q "$BASE" >/dev/null
    old_image=$(pg_image)
    if [ "$store" = containerd ]; then
        # M9: a file outside the volumes (a dump left behind) refuses a copy.
        docker exec "$PG" sh -c 'echo leftover >/tmp/pl_backup-acceptance.sql.gz'
        stage build; code=$?
        check "stale base, leftover file: refused" [ "$code" = 1 ]
        check "stale base, leftover file: says why" said "could be bank data, so it made no copy"
        check "stale base, leftover file: no copy kept" [ -z "$(docker image ls -q pseudolife-pg:18-installer-running)" ]
        check "stale base, leftover file: container kept" [ "$(pg_id)" = "$first" ]
        docker exec "$PG" rm -f /tmp/pl_backup-acceptance.sql.gz
    fi
    stage build; code=$?
    check "stale base: exits 0" [ "$code" = 0 ]
    check "stale base: backup taken" [ "$(dumps)" = 1 ]
    rollback=$(docker image ls --format '{{.Repository}}:{{.Tag}}' | grep 'pseudolife-pg:18-pre-install-' | head -n 1)
    kept_by() { [ -n "$1" ] && [ "$(docker image inspect -f '{{.Id}}' "$1")" = "$(docker image inspect -f '{{.Id}}' pseudolife-pg:18-installer-running)" ]; }
    check "stale base: rollback tag names the kept previous image" kept_by "$rollback"
    check "stale base: replaced on the same cluster" [ "$(pg_id)" != "$first" ]
    moved() { local now; now=$(pg_image); [ -n "$now" ] && [ "$now" != "$old_image" ] && [ "$(image_id pseudolife-pg:18)" = "$now" ]; }
    check "stale base: pseudolife-pg:18 names the new build PostgreSQL runs" moved
    check "stale base: bank kept" [ "$(row)" = 42 ]
    if [ "$store" = containerd ]; then
        check "stale base: a copy of the container was kept for rollback" said "keeping a copy of its container"
    fi
    [ -z "${BASELINE:-}" ] || { echo "BASELINE: stop after the stale-base case"; sudo docker rm -f -v "$name" >/dev/null; sudo rm -rf "$work"; continue; }
    second=$(pg_id)

    # 4. A start plan on the same images keeps it too.
    stage start; code=$?
    check "start rerun exits 0" [ "$code" = 0 ]
    check "start rerun keeps the container" [ "$(pg_id)" = "$second" ]
    check "start rerun takes no backup" [ "$(dumps)" = 1 ]

    # 5. Different image facts refuse the whole stage, twice the same way.
    cp "$co/ops/Dockerfile.pg" "$work/Dockerfile.pg.kept"
    printf '%s\n' "RUN sed -i 's/^VERSION_ID=.*/VERSION_ID=\"99\"/' /usr/lib/os-release" >>"$co/ops/Dockerfile.pg"
    for attempt in 1 2; do
        stage build; code=$?
        check "facts differ ($attempt): refused" [ "$code" = 1 ]
        check "facts differ ($attempt): says the migration" said "issue #2225"
        check "facts differ ($attempt): container kept" [ "$(pg_id)" = "$second" ]
        check "facts differ ($attempt): tag back on the running image" \
            [ "$(docker image inspect -f '{{.Id}}' pseudolife-pg:18)" = "$(pg_image)" ]
        check "facts differ ($attempt): no backup" [ "$(dumps)" = 1 ]
    done
    cp "$work/Dockerfile.pg.kept" "$co/ops/Dockerfile.pg"

    # 6. A failed backup refuses, twice the same way.
    printf 'LABEL acceptance=one\n' >>"$co/ops/Dockerfile.pg"
    cp "$co/ops/backup.sh" "$work/backup.sh.kept"
    printf '#!/bin/bash\necho "acceptance: backup refused" >&2\nexit 1\n' >"$co/ops/backup.sh"
    for attempt in 1 2; do
        stage build; code=$?
        check "backup fails ($attempt): refused" [ "$code" = 1 ]
        check "backup fails ($attempt): container kept" [ "$(pg_id)" = "$second" ]
        check "backup fails ($attempt): tag back on the running image" \
            [ "$(docker image inspect -f '{{.Id}}' pseudolife-pg:18)" = "$(pg_image)" ]
    done
    cp "$work/backup.sh.kept" "$co/ops/backup.sh"

    # 7. The daemon container is gone and PostgreSQL would be replaced: the
    #    rerun creates its container (not started), backs up, moves
    #    PostgreSQL, then starts the rest.
    docker rm -f pseudolife-mcp-daemon >/dev/null
    stage build; code=$?
    check "no daemon: exits 0" [ "$code" = 0 ]
    check "no daemon: daemon back" [ "$(docker inspect -f '{{.State.Running}}' pseudolife-mcp-daemon 2>/dev/null)" = true ]
    check "no daemon: backup taken" [ "$(dumps)" = 2 ]
    check "no daemon: replaced" [ "$(pg_id)" != "$second" ]
    check "no daemon: bank kept" [ "$(row)" = 42 ]
    third=$(pg_id)

    # 8. A changed definition (an override's setting) is moved the same way.
    cat >>"$co/ops/docker-compose.override.yml" <<'YAML'
  pseudolife-pg:
    environment:
      ACCEPTANCE: "1"
YAML
    stage start; code=$?
    check "definition changed: exits 0" [ "$code" = 0 ]
    check "definition changed: backup taken" [ "$(dumps)" = 3 ]
    check "definition changed: replaced" [ "$(pg_id)" != "$third" ]
    check "definition changed: bank kept" [ "$(row)" = 42 ]

    # 9. An install that stopped after PostgreSQL's container was created and
    #    before it was started (issue #2867): a rerun starts that container.
    docker rm -f "$PG" >/dev/null
    docker compose "${compose[@]}" create pseudolife-pg >/dev/null 2>&1
    fourth=$(pg_id)
    check "halted install: created, not started" [ "$(docker inspect -f '{{.State.Status}}' "$PG" 2>/dev/null)" = created ]
    stage start; code=$?
    check "halted install: a rerun exits 0" [ "$code" = 0 ]
    check "halted install: PostgreSQL serves" healthy
    check "halted install: the same container" [ "$(pg_id)" = "$fourth" ]
    check "halted install: bank kept" [ "$(row)" = 42 ]

    unset DOCKER_HOST PSEUDOLIFE_MCP_DATA_DIR
    sudo docker rm -f -v "$name" >/dev/null && echo "removed the $store dind daemon"
    sudo rm -rf "$work"
done
if [ "$had_dind" = no ]; then sudo docker image rm "$DIND" >/dev/null 2>&1 && echo "removed $DIND"; fi
[ "$failed" = 0 ] && echo "ALL PASS" || echo "SOME FAILED"
exit "$failed"
