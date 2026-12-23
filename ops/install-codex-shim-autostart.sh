#!/usr/bin/env bash
# Register the Codex extractor shim as a systemd --user service — the
# ChatGPT-plan twin of ops/install-shim-autostart.sh.
#
#   ops/install-codex-shim-autostart.sh                       # port 8086, terra
#   ops/install-codex-shim-autostart.sh --model gpt-6.2-sol   # pick the served model
#
# The unit runs `ops/shim_autostart.py run codex --foreground`, which reads
# the model, port, health TTL, host, CLI path and interpreter from ops/.env
# (PSEUDOLIFE_CODEX_SHIM_*) at every start; the flags here are written into
# that file. Changing a value later is an edit plus
# `python ops/shim_autostart.py restart codex`.
# >>> extractor catalogue: help >>>
#   OpenAI models: gpt-6.1-terra (default), gpt-5.6-luna, gpt-6-sol, gpt-6-luna,
#   gpt-6.1-sol, gpt-6.2-sol, gpt-6.3-astra (the list ops/install.sh offers; the
#   GPT-6 ids were
#   accepted by the Codex CLI on 2026-09-29, gpt-6.1-sol on 2026-11-08 by
#   Codex CLI 0.165.0, and gpt-6.2-sol, gpt-6.1-terra and gpt-6.3-astra on
#   2026-12-23 by Codex CLI 0.179.0; the shim serves gpt-6.1-terra and
#   gpt-6.2-sol for gpt-5.6-terra and gpt-5.6-sol, which OpenAI retires from
#   Codex on 2026-12-23; any other id passes to the shim unchanged)
# <<< extractor catalogue: help <<<
#
# The shim wraps the ChatGPT-plan `codex` CLI as an OpenAI-compatible endpoint
# for the daemon's dream pass. Requires a signed-in CLI (`codex login`).
# Extraction quality is UNMEASURED for Codex-served models — run the
# extractor ladder (`evals/ladder_sweep.py` with the shim as its extractor)
# before trusting one with consolidation. No --prompt-file on purpose: the v2 extraction-prompt
# override is Sonnet-tuned, so the codex shim runs the production prompt
# until a ladder run measures a Codex variant.
#
# --health-ttl default is 1800s (not the shim's own 300s): every /health
# refresh is a real CLI call — metered spend on a free ChatGPT tier
# (300s ≈ 288 calls/day; 1800s ≈ 48 — arithmetic, not a measured quota; no
# free-tier limit has been measured, so revisit if one surfaces). A
# stale-ok window only costs one failed primary attempt before the dream
# falls back.
set -euo pipefail

PORT=8086
# >>> extractor catalogue: default >>>
MODEL="gpt-6.1-terra"
# <<< extractor catalogue: default <<<
HEALTH_TTL=1800
PYTHON_EXE=""
NATIVE_EXE=""
NATIVE_UNIT=""
CODEX_CLI=""
LOG_FILE="$HOME/.pseudolife-mcp/codex-shim.log"

while [ $# -gt 0 ]; do
    case "$1" in
        --native)      NATIVE_EXE="$2"; shift 2 ;;
        --native-unit) NATIVE_UNIT="$2"; shift 2 ;;
        --port)       PORT="$2"; shift 2 ;;
        --model)      MODEL="$2"; shift 2 ;;
        --health-ttl) HEALTH_TTL="$2"; shift 2 ;;
        --python)     PYTHON_EXE="$2"; shift 2 ;;
        --cli)        CODEX_CLI="$2"; shift 2 ;;
        --log-file)   LOG_FILE="$2"; shift 2 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done
# An empty --model (installer passthrough) keeps the default.
# >>> extractor catalogue: empty model >>>
[ -n "$MODEL" ] || MODEL="gpt-6.1-terra"
# <<< extractor catalogue: empty model <<<

repo="$(cd "$(dirname "$0")/.." && pwd)"
# The installed native client registers the shim itself, with no Python
# involved, as the installers use it. With neither --native nor --python it
# is the runner only where no Python is on PATH: a host that has Python keeps
# the Python runner, since switching a registered runner is the user's
# choice, and is told the command that switches it.
native_launcher="${PSEUDOLIFE_SHIM_LAUNCHER:-${XDG_DATA_HOME:-$HOME/.local/share}/pseudolife-mcp/bin/pseudolife-mcp}"
native_found=""
if [ -f "$native_launcher" ] && [ -x "$native_launcher" ] &&
    answer="$("$native_launcher" update --native-capability 2>/dev/null)" &&
    [ "${answer%$'\r'}" = "pseudolife-mcp native-update-v1" ]; then
    native_found=1
fi
host_python="$(command -v python3 || command -v python || true)"
if [ -z "$NATIVE_EXE" ] && [ -z "$PYTHON_EXE" ] && [ -n "$native_found" ]; then
    if [ -z "$host_python" ]; then
        NATIVE_EXE="$native_launcher"
        echo "No Python on PATH; registering through the installed native client $native_launcher."
    else
        printf 'To register through the installed native client instead (no Python needed): %q --native %q\n' "$0" "$native_launcher"
    fi
fi
command -v systemctl >/dev/null 2>&1 || {
    echo "systemctl not found — run the shim manually instead:" >&2
    if [ -n "$NATIVE_EXE" ]; then
        printf -v manual_shim '%q ' "$NATIVE_EXE" extractor-shim codex --repo "$repo" --port "$PORT" --model "$MODEL" --health-ttl "$HEALTH_TTL"
        echo "  ${manual_shim% }" >&2
    elif [ -n "$host_python" ]; then
        echo "  python $repo/evals/codex_shim.py --port $PORT --model $MODEL --health-ttl $HEALTH_TTL" >&2
    else
        echo "  (no Python on PATH and no native client: install the native client with ops/install.sh, then run pseudolife-mcp extractor-shim codex --repo <this checkout>)" >&2
    fi
    exit 1
}

# The shim spawns `codex exec`; a systemd user unit gets a minimal PATH, so
# resolve the CLI now and pin it via --cli (a login shell's PATH additions
# like ~/.local/bin are not visible to the unit).
if [ -z "$CODEX_CLI" ]; then
    CODEX_CLI="$(command -v codex || true)"
fi
[ -n "$CODEX_CLI" ] || {
    echo "codex CLI not found on PATH — install + \`codex login\` first:" >&2
    echo "  https://developers.openai.com/codex/cli/" >&2
    exit 1
}


# Native registration is shipped in the executable; no Python is discovered.
if [ -n "$NATIVE_EXE" ]; then
    NATIVE_EXE="$(command -v "$NATIVE_EXE")"
    bridge_ip="$( { ip -4 addr show docker0 2>/dev/null || true; } | sed -n 's/.*inet \([0-9.]*\).*/\1/p' | head -1)"
    native_args=(extractor-shim install-autostart codex --repo "$repo" --native-exe "$NATIVE_EXE"
        --model "$MODEL" --port "$PORT" --log "$LOG_FILE")
    # The docker bridge, where the daemon container reaches the shim; without
    # one the native client binds its loopback default.
    [ -z "$bridge_ip" ] || native_args+=(--host "$bridge_ip")
    [ -z "$NATIVE_UNIT" ] || native_args+=(--name "$NATIVE_UNIT")
    native_args+=(--health-ttl "$HEALTH_TTL" --cli "$CODEX_CLI")
    exec "$NATIVE_EXE" "${native_args[@]}"
fi

# >>> shim python >>>
# The unit's interpreter runs only standard-library code (the shims and
# ops/shim_autostart.py import nothing else), so any Python 3.10 or newer
# serves: --python names one, else python3 / python on PATH. It is made
# absolute without following a venv's symlink, because a unit has a
# minimal PATH and systemd refuses a relative ExecStart, and checked
# before anything is written. Last among the checks: a missing CLI fails faster.
if [ -z "$PYTHON_EXE" ] && [ -z "$host_python" ]; then
    echo "no python3 on PATH and no native client answered at $native_launcher: install the native client with ops/install.sh, or pass --native <its path>, then re-run." >&2
    exit 1
fi
picked="$(command -v "${PYTHON_EXE:-$host_python}" || true)"
if [ -z "$picked" ] || ! "$picked" -c 'import sys; raise SystemExit(sys.version_info < (3, 10))' >/dev/null 2>&1; then
    echo "shim autostart not registered: ${PYTHON_EXE:-$host_python} is not a runnable Python 3.10 or newer; pass --python <interpreter>, or --native <the native client> to register without Python." >&2
    exit 1
fi
case "$picked" in
    /*) ;;
    *) picked="$(cd "$(dirname "$picked")" && pwd)/$(basename "$picked")" ;;
esac
PYTHON_EXE="$picked"
echo "The unit runs $PYTHON_EXE."
# <<< shim python <<<

# host-gateway routes container->host traffic to the docker bridge IP, so a
# 127.0.0.1 bind is invisible to the daemon container. Bind the bridge IP —
# not 0.0.0.0, which would expose the unauthenticated shim to the LAN. From
# the host, verify with: curl http://$BIND_HOST:$PORT/health
bridge_ip="$( { ip -4 addr show docker0 2>/dev/null || true; } | sed -n 's/.*inet \([0-9.]*\).*/\1/p' | head -1)"
BIND_HOST="${bridge_ip:-172.17.0.1}"

mkdir -p "$(dirname "$LOG_FILE")"
unit_dir="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
mkdir -p "$unit_dir"
unit="$unit_dir/pseudolife-codex-shim.service"

# The values live in ops/.env; the unit's command line names only the runner.
"$PYTHON_EXE" "$repo/ops/shim_autostart.py" config codex --model "$MODEL" --port "$PORT" \
    --health-ttl "$HEALTH_TTL" --host "$BIND_HOST" --cli "$CODEX_CLI" --python "$PYTHON_EXE" --log "$LOG_FILE"
cat > "$unit" <<EOF
[Unit]
Description=Codex extractor CLI shim (dream pass primary; E4B sidecar is fallback)
After=network-online.target

[Service]
ExecStart="$PYTHON_EXE" "$repo/ops/shim_autostart.py" run codex --foreground
WorkingDirectory=$repo
Restart=on-failure
RestartSec=60
StandardOutput=append:$LOG_FILE
StandardError=append:$LOG_FILE

[Install]
WantedBy=default.target
EOF

systemctl --user daemon-reload
systemctl --user enable --now pseudolife-codex-shim.service

echo "Registered + started pseudolife-codex-shim.service ($MODEL, $BIND_HOST:$PORT, health-ttl ${HEALTH_TTL}s, python $PYTHON_EXE, log $LOG_FILE)."
echo "To change the model, port, health TTL or CLI later: edit the PSEUDOLIFE_CODEX_SHIM_* lines in ops/.env, then run: python ops/shim_autostart.py restart codex"
echo "Host-side check: curl http://$BIND_HOST:$PORT/health"
echo "User services start at login; to start at BOOT (before login) run:"
echo "  loginctl enable-linger $USER"
echo "Cutover env for the daemon (ops/.env):"
echo "  PSEUDOLIFE_DREAM_BASE_URL=http://host.docker.internal:$PORT/v1"
echo "  PSEUDOLIFE_DREAM_MODEL=extractor"
echo "  PSEUDOLIFE_DREAM_FALLBACK_BASE_URL=http://pseudolife-extractor:8081/v1"
echo "  PSEUDOLIFE_DREAM_FALLBACK_MODEL=extractor"
echo "  PSEUDOLIFE_DREAM_EXTRACTOR_MODE=auto"
echo "Then redeploy (ops/update.sh) and verify: memory_dream(action=\"status\")"
echo "should show fallback_url set and primary_healthy: true."
