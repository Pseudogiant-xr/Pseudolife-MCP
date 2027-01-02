"""Guards for the Claude Code plugin and its in-repo marketplace.

The plugin (``plugin/``) and marketplace manifest (``.claude-plugin/``)
duplicate content that lives elsewhere in the repo — the memory-loop
instruction block, the /dream command, the package version. Each copy gets a
sync guard here so a drift is a RED, not a support ticket
(spec: docs/superpowers/specs/2026-07-16-claude-code-plugin-design.md).
"""
from __future__ import annotations

import json
import re
from pathlib import Path

from rust.ci import release_version
from tests.rust_consts import int_const, str_const

ROOT = Path(__file__).resolve().parents[1]


def _strip_leading_html_comment(text: str) -> str:
    """Drop the '<!-- copy me -->' header the examples/ files carry."""
    return re.sub(r"^\s*<!--.*?-->\s*", "", text, flags=re.S)


def _read(rel: str) -> str:
    return (ROOT / rel).read_text(encoding="utf-8")


def _assert_curl_fits_hook_budget(script: str, hook_groups: list) -> None:
    """The curl retry schedule must finish inside the hooks.json timeout —
    otherwise the harness kills the hook before the ``||`` fallback runs and
    the session gets NO message at all (the 'installed but silent' state).
    Worst case: every attempt runs to --max-time, plus the --retry-delay
    sleeps between attempts, plus 1s margin for bash/curl spawn."""
    max_time = int(re.search(r"--max-time\s+(\d+)", script).group(1))
    retries = int(re.search(r"--retry\s+(\d+)", script).group(1))
    delay = int(re.search(r"--retry-delay\s+(\d+)", script).group(1))
    budget = min(h["timeout"] for g in hook_groups for h in g["hooks"])
    worst = (retries + 1) * max_time + retries * delay
    assert worst + 1 <= budget, (
        f"curl worst case {worst}s + 1s spawn margin exceeds the "
        f"hooks.json timeout of {budget}s")


# ── manifests ───────────────────────────────────────────────────────────────

def test_marketplace_manifest_points_at_plugin_dir():
    mp = json.loads(_read(".claude-plugin/marketplace.json"))
    assert mp["name"] == "pseudolife-mcp"
    assert mp["owner"]["name"]
    entries = {p["name"]: p for p in mp["plugins"]}
    entry = entries["pseudolife-memory"]
    assert entry["source"] == "./plugin"
    # the registry description cap taught us short descriptions travel best
    assert len(entry.get("description", "")) <= 200


MARKETPLACE_URL = "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git"


def test_every_marketplace_add_uses_the_https_url():
    """Claude Code records an owner/repo shorthand as a `github` source and
    refreshes it over SSH, so on a host with no GitHub key or known_hosts
    entry every later `marketplace update` failed and plugin updates stopped
    (homelab box, 2026-10-04). The repo is public: every place that tells a
    user, or the installer, to add the marketplace names the HTTPS git URL.
    CHANGELOG.md and dated design specs are history and keep what they said."""
    paths = [ROOT / "README.md", ROOT / "plugin" / "README.md",
             ROOT / "llms.txt", ROOT / "llms-full.txt",
             ROOT / "ops" / "install-native.sh", ROOT / "ops" / "install-native.ps1"]
    for folder in ("docs/guide", "docs/i18n", "examples"):
        paths += sorted((ROOT / folder).rglob("*.md"))
    seen = 0
    for path in paths:
        text = path.read_text(encoding="utf-8")
        for match in re.finditer(r"(?<!codex )plugin marketplace add\s+(\S+)", text):
            source = match.group(1).strip("\"'`")
            if source.startswith("$"):
                continue  # an installer's variable, pinned below
            seen += 1
            assert source == MARKETPLACE_URL, (
                f"{path.relative_to(ROOT)}: `marketplace add {source}` — use {MARKETPLACE_URL}")
    assert seen >= 4, "regex sanity: the plugin README and three guide pages carry it"
    assert f'CLAUDE_PLUGIN_MARKETPLACE_SOURCE="{MARKETPLACE_URL}"' in _read("ops/install-native.sh")
    assert f'$claudePluginMarketplaceSource = "{MARKETPLACE_URL}"' in _read("ops/install-native.ps1")


def test_plugin_manifest_carries_no_version():
    """Claude Code keys its plugin cache folder by the manifest version, and
    with none it uses the marketplace commit instead. A pinned version made
    every plugin change on master land on the SAME folder the running
    sessions use: `claude plugin update` answered "already at the latest
    version", and replacing the folder in place failed with EPERM while a
    session ran its hooks, after the updater had already uninstalled the
    plugin (2026-09-30). Without a version each commit installs beside the
    last, so an update never touches what a session loaded."""
    manifest = json.loads(_read("plugin/.claude-plugin/plugin.json"))
    assert manifest["name"] == "pseudolife-memory"
    assert "version" not in manifest
    mp = json.loads(_read(".claude-plugin/marketplace.json"))
    assert all("version" not in p for p in mp["plugins"])


def test_plugin_release_matches_the_native_release():
    """The release the hooks report to the daemon (the version handshake)
    lives beside the manifest, not in it. The release version-cut touches
    this file (.claude/skills/release-procedure/SKILL.md), and it is pinned
    to the release version."""
    release = json.loads(_read("plugin/release.json"))
    assert release == {"version": _release_version()}


def test_plugin_tree_ships_no_top_level_dot_entry_but_its_manifest():
    """Claude Code keeps its bookkeeping in a cache folder's top-level dot
    entries (.in_use, .orphaned_at, ...), and the updater skips them when it
    compares the cache with the marketplace clone. That hides nothing only
    while the plugin itself ships no other top-level dot entry."""
    assert sorted(p.name for p in (ROOT / "plugin").iterdir() if p.name.startswith(".")) == [".claude-plugin"]


# What the daemon serves at session start and per turn, and its tool tiers,
# read from the native source (rust/daemon/src/).
_DAEMON = ROOT / "rust" / "daemon" / "src"


def _session_hook(name: str) -> str:
    return str_const(name, _DAEMON / "session_hook.rs")


def _tool_tiers() -> dict[str, str]:
    return json.loads(_read("rust/daemon/src/mcp/tiers.json"))


def _checkin_text() -> str:
    return str_const("CHECKIN_TEXT", _DAEMON / "board" / "http.rs")


def _memory_changes_note_tools() -> set[str]:
    """Every tool the per-turn memory-change note can name: the string
    literals of its renderer (``fn render`` in
    rust/daemon/src/memory_changes.rs) and its tail."""
    path = _DAEMON / "memory_changes.rs"
    source = path.read_text(encoding="utf-8")
    start = source.index("\nfn render(")
    render = source[start:source.index("\n}\n", start)]
    assert "MEMORY_CHANGES_TAIL" in render
    literals = " ".join(re.findall(r'"((?:[^"\\]|\\.)*)"', render))
    literals += " " + str_const("MEMORY_CHANGES_TAIL", path)
    return set(re.findall(r"\b((?:memory|document)_[a-z_]+)", literals))


def _release_version() -> str:
    """The release version's native authority, ``[package] version`` in
    rust/shim/Cargo.toml, through its one reader (rust/ci/release_version.py)."""
    return release_version.read(ROOT)


def test_every_version_field_matches_the_native_release():
    """The one drift check the release workflow's guards job also runs
    (``python rust/ci/release_version.py check``): every field a version cut
    writes equals the release version, and the first that differs is
    named."""
    assert release_version.check(ROOT) == _release_version()


def test_compose_image_tags_match_the_native_release():
    """The compose daemon image tag (`ops/docker-compose.yml`) calls itself
    the deploy source of truth, and a version-field mismatch once burned a
    release number instead of failing before anything uploaded (issue #185).
    Pin both compose files' tags to the release version so a bad version cut
    fails locally, before any workflow runs."""
    release = _release_version()

    compose = _read("ops/docker-compose.yml")
    match = re.search(r"^\s*image:\s*pseudolife-daemon:(\S+)$", compose, re.M)
    assert match, "ops/docker-compose.yml must pin the daemon image tag to a version"
    assert match.group(1) == release

    # The stack-manager file runs the Rust daemon, whose image is published
    # under its release version only: its default tag moves with the cut.
    stack = _read("ops/docker-compose.stack.yml")
    match = re.search(
        r"^\s*image:\s*ghcr\.io/pseudogiant-xr/pseudolife-daemon-rust:\$\{PSEUDOLIFE_IMAGE_TAG:-([^}]+)\}$",
        stack,
        re.M,
    )
    assert match, "ops/docker-compose.stack.yml must default the Rust daemon image tag to a version"
    assert match.group(1) == release

    # PostgreSQL runs this release's own image (issue #2224): the GHCR
    # overlay names it literally, because `pseudolife-mcp update` renders the
    # files an earlier update used under the new release's environment, and
    # the stack file names it literally too, so a manager's stale
    # PSEUDOLIFE_IMAGE_TAG never moves a bank back.
    ghcr = _read("ops/docker-compose.ghcr.yml")
    match = re.search(r"^\s*image:\s*ghcr\.io/pseudogiant-xr/pseudolife-pg:18-(\S+)$", ghcr, re.M)
    assert match, "ops/docker-compose.ghcr.yml must name this release's PostgreSQL image"
    assert match.group(1) == release
    match = re.search(r"^\s*image:\s*ghcr\.io/pseudogiant-xr/pseudolife-pg:18-(\S+)$", stack, re.M)
    assert match, "ops/docker-compose.stack.yml must name this release's PostgreSQL image literally"
    assert match.group(1) == release


def test_no_bundled_compose_file_interpolates_the_postgres_image():
    """`pseudolife-mcp update` decides whether PostgreSQL differs by
    rendering the files its container was created from, under the new
    release's environment (PSEUDOLIFE_IMAGE_TAG is the new release), and
    comparing the hash with the container's label. A variable in the
    PostgreSQL image would make an earlier release's bundle render the new
    tag, so from the second update on the step would stop matching the
    container and leave PostgreSQL behind (issue #2224). Every Compose file
    of the release bundle that defines the PostgreSQL image names it
    literally, and none of its PostgreSQL service reads that variable."""
    import yaml

    from rust.ci.release_assets import BUNDLE_FILES

    named = []
    for name in BUNDLE_FILES:
        if not name.endswith(".yml"):
            continue
        text = _read(f"ops/{name}")
        # Compose's `!reset` tag (the Rust overlay) is not plain YAML.
        document = yaml.safe_load(text.replace("!reset ", ""))
        pg = ((document or {}).get("services") or {}).get("pseudolife-pg") or {}
        # The class: the one variable update sets to the new release, read
        # anywhere in the service (image, labels, environment) changes the
        # hash an earlier bundle renders to.
        assert "PSEUDOLIFE_IMAGE_TAG" not in json.dumps(pg), f"ops/{name}'s PostgreSQL service reads PSEUDOLIFE_IMAGE_TAG"
        if "image" in pg:
            named.append(name)
            assert "$" not in pg["image"], f"ops/{name} interpolates the PostgreSQL image"
    assert "docker-compose.ghcr.yml" in named
    # The stack-manager file too: there the variable is the daemon's, and a
    # manager's stale value would move the bank back to an older release's
    # image with no check and no backup.
    stack = yaml.safe_load(_read("ops/docker-compose.stack.yml"))["services"]["pseudolife-pg"]
    assert "PSEUDOLIFE_IMAGE_TAG" not in json.dumps(stack) and "$" not in stack["image"], stack["image"]


def test_the_native_crates_report_the_release_version():
    """The Rust daemon reports its crate version on /health, and the shims
    compare it with their own: at the crate's default 0.0.0 every shim told
    the user to install release 0.0.0, which does not exist (found by #896's
    activation rehearsal). Both native crates carry the release version, as
    a checkout-built Python daemon reports the last release's, and the cut
    moves them with the rest (release-procedure skill; the oracle selection's
    VERSION_FILES). The shim crate's version is the release version itself;
    this pins the daemon crate and both lock entries to it."""
    release = _release_version()
    lock = _read("rust/Cargo.lock")
    for crate, package in (("daemon", "pseudolife-daemon"), ("shim", "pseudolife-stdio")):
        manifest = _read(f"rust/{crate}/Cargo.toml")
        assert re.search(rf'^name = "{package}"\nversion = "([^"]+)"', manifest, re.M).group(1) \
            == release, f"rust/{crate}/Cargo.toml"
        assert re.search(rf'^name = "{package}"\nversion = "([^"]+)"', lock, re.M).group(1) \
            == release, f"rust/Cargo.lock {package}"


def test_plugin_ships_no_mcp_server():
    """The plugin is the hooks/commands layer only (2026-07-19): MCP transport
    is registered by ops/install.* (stdio shim by default — per-session
    identity) or the README one-liner. A bundled server would sit beside that
    registration and double every session's tool namespace — Claude Code loads
    both with no dedup, and the only off-switch is disabling the whole plugin,
    which would also kill the identity/briefing hooks."""
    assert not (ROOT / "plugin" / ".mcp.json").exists()
    manifest = json.loads(_read("plugin/.claude-plugin/plugin.json"))
    assert "mcpServers" not in manifest


def test_plugin_hook_wiring():
    """SessionStart must curl the hook endpoint via the bundled bash script
    (official-plugin pattern; Git Bash on Windows), and the script must carry
    a daemon-down fallback so 'installed but silent' can't happen."""
    hooks = json.loads(_read("plugin/hooks/hooks.json"))
    groups = hooks["hooks"]["SessionStart"]
    commands = [h["command"] for g in groups for h in g["hooks"]]
    assert any("${CLAUDE_PLUGIN_ROOT}/hooks/session-start.sh" in c
               for c in commands)

    script = _read("plugin/hooks/session-start.sh")
    assert "/api/hook/session-start" in script
    assert "curl" in script and "--max-time" in script
    # A single attempt turns a transient daemon stall (autosave/sweep lock
    # hold) into a false "daemon down" for the whole session — the curl
    # must carry an explicit retry count (plain --retry already classes a
    # timeout as transient; --retry-all-errors is banned below because it
    # breaks option parsing outright on curl < 7.71, common on LTS hosts).
    assert re.search(r"--retry\s+\d+", script), \
        "retry count must be set; retry flags without --retry <n> are no-ops"
    assert "--retry-delay" in script
    # Banned on the command itself (comments may name it to explain why):
    # it breaks option parsing outright on curl < 7.71, common on LTS hosts.
    assert not any("--retry-all-errors" in ln for ln in script.splitlines()
                   if not ln.lstrip().startswith("#"))
    assert "did not answer" in script         # the fallback guidance
    # The fallback must instruct verification, not assert the MCP tools are
    # dead: a hook timeout proves nothing about the separate MCP transport.
    assert "memory_stats" in script
    assert "before treating memory as offline" in script
    assert re.search(r"^exit 0\s*$", script, re.M)  # must never block session start
    _assert_curl_fits_hook_budget(script, [groups[0]])
    # Pin bearer-token forwarding in the actual curl call
    assert '"${AUTH[@]}"' in script
    # Pin query-string construction and forwarding to curl (session_id/source)
    assert '"${URL}/api/hook/session-start${QS}"' in script


def test_plugin_hook_wiring_session_end():
    """SessionEnd must be wired to session-end.sh, mirroring SessionStart's
    group structure, and the script must POST the episode-close call while
    never blocking session end (always exit 0) and honoring the bearer
    token the same way session-start.sh does."""
    hooks = json.loads(_read("plugin/hooks/hooks.json"))
    groups = hooks["hooks"]["SessionEnd"]
    commands = [h["command"] for g in groups for h in g["hooks"]]
    assert any("${CLAUDE_PLUGIN_ROOT}/hooks/session-end.sh" in c
               for c in commands)

    script = _read("plugin/hooks/session-end.sh")
    assert "/api/hook/session-end" in script
    assert "curl" in script and "--max-time" in script
    # Preserve the existing two-second Codex request opportunity and leave
    # one second within its cap for local work. Claude's plugin deadline is
    # independently capped at 1.5 seconds and can stop the script earlier.
    budget = min(h["timeout"] for g in groups for h in g["hooks"])
    budgets = re.findall(r"CURL_BUDGET=\(([^)]*)\)", script)
    assert budgets and '"${CURL_BUDGET[@]}"' in script
    for options in budgets:
        assert "--retry" not in options
        max_time = float(re.search(r"--max-time\s+([\d.]+)", options).group(1))
        assert max_time == 2
        connect_time = re.search(r"--connect-timeout\s+([\d.]+)", options)
        assert connect_time, "SessionEnd must bound connection setup explicitly"
        assert 0 < float(connect_time.group(1)) <= max_time
        assert max_time + 1 <= min(budget, 3)
    # Banned on the command itself (comments may name it to explain why):
    # it breaks option parsing outright on curl < 7.71, common on LTS hosts.
    assert not any("--retry-all-errors" in ln for ln in script.splitlines()
                   if not ln.lstrip().startswith("#"))
    assert "-X POST" in script
    # Pin bearer-token forwarding in the actual curl invocation
    assert '"${AUTH[@]}"' in script
    # Pin session_id in the POST data payload (with shell escaping for -d flag)
    assert r'"{\"session_id\":\"${SID}\"}"' in script
    # Pin the endpoint target
    assert '"${URL}/api/hook/session-end"' in script
    assert re.search(r"^exit 0\s*$", script, re.M)   # must never block session end


def test_plugin_hook_wiring_user_prompt_submit():
    """UserPromptSubmit carries the per-turn memory-change note, not a static
    line (maintainer decision 2026-09-26): user-prompt-submit.sh sources
    session-start.sh in its `memory-changes` mode, which makes one bounded
    request per turn — no retry, so a stalled daemon costs at most about two
    seconds of the hook's budget — and never blocks a turn. The note's
    reminder keeps the recall-before-review clause."""
    MEMORY_CHANGES_TAIL = str_const("MEMORY_CHANGES_TAIL", _DAEMON / "memory_changes.rs")
    hooks = json.loads(_read("plugin/hooks/hooks.json"))
    groups = hooks["hooks"]["UserPromptSubmit"]
    commands = [h["command"] for g in groups for h in g["hooks"]]
    assert any("${CLAUDE_PLUGIN_ROOT}/hooks/user-prompt-submit.sh" in c
               for c in commands)

    wrapper = _read("plugin/hooks/user-prompt-submit.sh")
    assert "set -- memory-changes" in wrapper and "session-start.sh" in wrapper
    assert "curl" not in wrapper and "mid-session discipline" not in wrapper
    assert re.search(r"^exit 0\s*$", wrapper, re.M)   # must never block a turn

    script = _read("plugin/hooks/session-start.sh")
    branch = script[script.index('= memory-changes ]'):script.index('= memory-policy ]')]
    curls = re.findall(r"curl (?:[^\n]*\\\n)*[^\n]*", branch)
    assert len(curls) == 1 and "/api/hook/memory-changes" in curls[0]
    assert "--retry" not in curls[0] and '"${AUTH[@]}"' in curls[0]
    budget = next(h["timeout"] for g in groups for h in g["hooks"]
                  if "user-prompt-submit.sh" in h["command"])
    assert int(re.search(r"--max-time (\d+)", curls[0])[1]) <= budget - 2
    for phrase in ("review", "memory_search", "memory_lesson_search", "compare"):
        assert phrase in MEMORY_CHANGES_TAIL, f"reminder lost: {phrase!r}"


def test_coordination_has_independent_start_and_prompt_handlers():
    hooks = json.loads(_read("plugin/hooks/hooks.json"))["hooks"]
    # SessionStart also runs the separate memory-policy output.
    for event, script, native_event, count in (
            ("SessionStart", "coordination-start.sh", "CoordinationStart", 3),
            ("UserPromptSubmit", "coordination-prompt.sh", "CoordinationPrompt", 2)):
        handlers = [h for group in hooks[event] for h in group["hooks"]]
        assert len(handlers) == count
        assert any(script in h["command"] and native_event in h["commandWindows"]
                   for h in handlers)
    # Every turn: static, offline-safe.
    assert "curl" not in _read("plugin/hooks/coordination-prompt.sh")
    # Session start: one bounded request for the daemon-served check-in,
    # which the daemon serves only where the board works.
    start = _read("plugin/hooks/coordination-start.sh")
    curls = re.findall(r"^curl (?:[^\n]*\\\n)*[^\n]*", start, re.M)
    assert len(curls) == 1 and "/api/hook/coordination-start" in curls[0]
    assert "--retry" not in curls[0]
    max_time = int(re.search(r"--max-time (\d+)", curls[0])[1])
    budget = next(h["timeout"] for group in hooks["SessionStart"] for h in group["hooks"]
                  if "coordination-start.sh" in h["command"])
    assert max_time <= budget - 2  # headroom for the record work before it
    # The record work measures the process identity with `ps -W` on Windows,
    # 1.6-3.5 s a call on a loaded host (2026-09-23): the request and that
    # must both fit, or the check-in is lost (code review of #429).
    assert budget >= max_time + 4
    assert "memory_agents" not in start
    CHECKIN_TEXT = _checkin_text()
    for phrase in ("memory_agents(action=list)", "memory_agents(action=update",
                   "memory_message(action=receive)", "memory_message(action=ack"):
        assert phrase in CHECKIN_TEXT


# ── content sync ────────────────────────────────────────────────────────────

def test_discipline_line_synced_across_installers():
    """The static per-turn discipline line the installers wrote until
    2026-09-26 (when their hook, like the plugin's, became the memory-change
    note) survives in TWO copies as a migration key: install mode and
    --remove-legacy match the exact echo, and ops/setup-codex-hooks.py reads
    the PowerShell copy. A reworded copy would strand every install that
    carries the old echo. Pin: exactly one occurrence per file, identical,
    the lookalike needle inside the line, and the length it shipped with."""
    pat = re.compile(r"(Memory \(PseudoLife\) mid-session discipline:[^'\"\n]*)")
    lines = {}
    for rel in ("ops/install-hook.sh", "ops/install-hook.ps1"):
        found = pat.findall(_read(rel))
        assert len(found) == 1, f"{rel}: expected 1 discipline line, got {len(found)}"
        lines[rel] = found[0]
    assert len(set(lines.values())) == 1, f"discipline line drift: {lines}"
    line = lines["ops/install-hook.sh"]
    assert "mid-session discipline" in line   # --remove-legacy's lookalike needle
    assert len(line) <= 800                   # as shipped (~700 on 2026-08-28)
    for rel in ("plugin/hooks/user-prompt-submit.sh", "plugin/hooks/lifecycle.ps1"):
        assert not pat.search(_read(rel)), f"{rel} still carries the static line"


def test_memory_loop_block_leaves_briefing_headroom():
    """The concise startup core leaves room for the dynamic briefing."""
    HOOK_CONTEXT_MAX_CHARS = int_const("HOOK_CONTEXT_MAX_CHARS", _DAEMON / "session_hook.rs")
    MEMORY_LOOP_BLOCK = _session_hook("MEMORY_LOOP_BLOCK")
    STARTUP_MEMORY_CORE = _session_hook("STARTUP_MEMORY_CORE")
    assert len(STARTUP_MEMORY_CORE) < 2_000
    assert len(STARTUP_MEMORY_CORE) < HOOK_CONTEXT_MAX_CHARS - 2_000
    assert len(MEMORY_LOOP_BLOCK) > len(STARTUP_MEMORY_CORE)


def test_startup_core_carries_the_detailed_blocks_key_rules():
    """Since #364 the SessionStart hook serves STARTUP_MEMORY_CORE, not the
    detailed block, so three of that block's rules are restated in the core
    itself (maintainer decision 2026-09-25): search before asserting a
    "current" value, correct memory-vs-code drift on the spot at the same
    slot, and route verified external facts to memory_world_set (whose own
    description says so only once an agent reads that tool). Its pointer to
    the full guidance must resolve for a pip install, which ships no
    examples/."""
    STARTUP_MEMORY_CORE = _session_hook("STARTUP_MEMORY_CORE")
    text = " ".join(STARTUP_MEMORY_CORE.split())
    assert 'Search before stating a "current" version, number, or benchmark.' in text
    assert "trust the code and correct the memory on the spot" in text
    assert "`memory_fact_set` at the same slot" in text
    assert "Route verified external facts to `memory_world_set`" in text
    url = ("https://github.com/Pseudogiant-xr/Pseudolife-MCP/blob/master/"
           "examples/CLAUDE.memory.md")
    assert url in STARTUP_MEMORY_CORE.splitlines()
    assert (ROOT / url.rsplit("/blob/master/", 1)[1]).is_file()
    assert "in the repository" not in text


def test_memory_loop_block_carries_recall_before_review_trigger():
    """Reviews recall memory FIRST, then compare against the files — codified
    in the served instructions so every install gets the rule (2026-08-28):
    drift found during a review is capture-worthy data in both directions
    (stale memory gets corrected; a memory-vs-file mismatch is review input)."""
    MEMORY_LOOP_BLOCK = _session_hook("MEMORY_LOOP_BLOCK")
    text = " ".join(MEMORY_LOOP_BLOCK.split())
    assert "review code, docs, or a PR" in text
    assert "compare what memory says against the files" in text


def test_memory_loop_block_teaches_entry_correction():
    """The block taught memory_fact_set for a stale slot but nothing for a
    stale stored entry, so a model wanting to correct one had no taught
    path (2026-10-04 review, M10: memory_supersede was called 4 times by
    Claude and 3 by Codex in two months). memory_supersede is full tier,
    which the block says where it names it, and a minimal-tier session
    needs two expands to reach it, so the block says to expand until full."""
    MEMORY_LOOP_BLOCK = _session_hook("MEMORY_LOOP_BLOCK")
    text = " ".join(MEMORY_LOOP_BLOCK.split())
    assert "`memory_supersede` (full tier" in text
    assert "`memory_toolset` until full" in text


def test_memory_loop_block_matches_examples():
    """The daemon serves the standing instructions the CLAUDE.md append used
    to provide; the two sources must stay byte-identical (modulo the
    examples header comment)."""
    MEMORY_LOOP_BLOCK = _session_hook("MEMORY_LOOP_BLOCK")
    examples = _strip_leading_html_comment(_read("examples/CLAUDE.memory.md"))
    assert MEMORY_LOOP_BLOCK.strip() == examples.strip()


def test_memory_loop_block_explains_tier_removal_notices():
    """A resumed session whose stale context carried full-tier tools sees a
    harness notice that several memory tools were REMOVED; a live session
    (2026-08-28) read exactly that as "the memory MCP is offline" and told
    the user so, while the daemon was healthy and every core tool worked.
    The briefing must pre-empt the misread: removed memory tools usually
    mean tier filtering, and one live call settles it."""
    MEMORY_LOOP_BLOCK = _session_hook("MEMORY_LOOP_BLOCK")
    assert "tier filtering" in MEMORY_LOOP_BLOCK
    assert "not an outage" in MEMORY_LOOP_BLOCK


def test_dream_command_reads_the_review_queue_health_block():
    """The judgment session starts from dream status; it must look at the
    review_queue block the status now carries, or a piling-up queue with its
    judge in shadow goes unnoticed by the very session meant to clear it."""
    text = _read("plugin/commands/dream.md")
    assert "`review_queue`" in text and "attention" in text


def test_dream_command_names_no_undo_but_a_backup():
    """Nothing in the daemon reads a graph snapshot back, so an agent that
    takes it for an undo accepts merges and deletions too easily."""
    text = " ".join(_read("plugin/commands/dream.md").split())
    for claim in ("response is the undo file", "is the undo artifact",
                  "step-1 snapshot is the only undo"):
        assert claim not in text
    # The warning stands before the first call that can merge or delete.
    warning = text.index("a merge or a junk deletion cannot be undone")
    assert "`pseudolife-mcp backup`" in text[warning:text.index("1. Call")]


def test_dream_command_asks_for_no_lesson_fold_the_tools_cannot_do():
    """No tool writes lesson text (lessons are distilled from outcomes, and
    the curation judge may pick a survivor but never author replacement
    text), so the step-6 duplicate rule must not ask an agent to fold a
    dropped lesson into its survivor. On 2026-10-16 a triage following it
    could only retire such lessons and lose their point, or leave them. A
    world fact can be rewritten with memory_world_set, so that fold stays."""
    text = _read("plugin/commands/dream.md")
    assert "folding anything the\n     dropped slot added into the survivor first" not in text
    assert "`memory_world_set`" in text
    assert "no tool writes lesson text" in text
    # A world rewrite keeps only what the new call passes, and the listing
    # truncates values: the fold must read both slots in full and re-pass
    # the backing record's citation and freshness, or it would cut the
    # value, drop the quote and reset the stale clock.
    assert "`memory_world_search`" in text
    for field in ("`source_quote`", "`freshness_class`", "`retrieved_at`"):
        assert field in text


def test_plugin_dream_command_matches_examples():
    plugin = _read("plugin/commands/dream.md")
    examples = _strip_leading_html_comment(_read("examples/commands/dream.md"))
    assert plugin.strip() == examples.strip()


# ── tool-surface guards ─────────────────────────────────────────────────────

def _referenced_tools(text: str) -> set[str]:
    """Backticked tool mentions, e.g. `memory_search(...)` → memory_search.
    Deliberately skips `mcp__pseudolife-memory__*` (prefix, not a tool)."""
    return set(re.findall(r"`((?:memory|document)_[a-z_]+)", text))


def test_instruction_blocks_reference_only_core_visible_tools():
    """The standing instructions are injected into EVERY session; a tool they
    name must exist and stay visible if PSEUDOLIFE_MCP_TOOLSET=core ever
    flips on (the 2026-07-10 tool-cost review's pending lever) — otherwise
    the block tells the model to call tools its tools/list doesn't carry."""
    _TOOL_TIERS = _tool_tiers()
    MEMORY_LOOP_BLOCK = _session_hook("MEMORY_LOOP_BLOCK")
    ONBOARDING_BLOCK = _session_hook("ONBOARDING_BLOCK")
    STARTUP_MEMORY_CORE = _session_hook("STARTUP_MEMORY_CORE")
    # The per-turn memory-change note: same visibility bar, every tool any
    # of its lines can name.
    ups = _memory_changes_note_tools()
    assert {"memory_search", "memory_lesson_search", "memory_outcome"} <= ups
    # STARTUP_MEMORY_CORE is what SessionStart actually serves since #364.
    referenced = (_referenced_tools(MEMORY_LOOP_BLOCK)
                  | _referenced_tools(ONBOARDING_BLOCK)
                  | _referenced_tools(STARTUP_MEMORY_CORE)
                  | set(ups))
    assert len(referenced) >= 10          # regex sanity — the block names many

    unknown = referenced - set(_TOOL_TIERS)
    assert not unknown, f"instruction blocks name unregistered tools: {unknown}"

    # A full-tier tool may appear only with "(full tier" beside every
    # mention, so a core session is told the tool is hidden rather than
    # sent to call it bare (2026-10-04 review, M10: the blocks never named
    # memory_supersede, leaving a stale entry with no taught correction).
    blocks = " ".join(" ".join((MEMORY_LOOP_BLOCK, ONBOARDING_BLOCK,
                                STARTUP_MEMORY_CORE)).split())
    hidden_at_core = {
        t for t in referenced if _TOOL_TIERS[t] == "full"
        and (t in ups or re.search(rf"`{t}\b(?![^`]*`\s*\(full tier)", blocks))}
    assert not hidden_at_core, (
        f"instruction blocks name full-tier tools hidden at core: "
        f"{hidden_at_core} — promote them, mark each mention (full tier), "
        f"or drop the mention")


def test_plugin_commands_reference_only_real_tools():
    """Commands are on-demand (a session can expand its tier first), so
    existence is the bar here, not core visibility."""
    _TOOL_TIERS = _tool_tiers()
    for rel in ("plugin/commands/dream.md", "plugin/commands/memory-status.md"):
        referenced = _referenced_tools(_read(rel))
        assert referenced, f"{rel}: regex found no tool mentions"
        unknown = referenced - set(_TOOL_TIERS)
        assert not unknown, f"{rel} names unregistered tools: {unknown}"


def test_plugin_commands_say_how_to_reach_hidden_tools():
    """The compose default tier is core, and both commands call full-tier
    tools (memory_dream, memory_graph_review, memory_forget). Sessions
    running them searched for those tools, found nothing and gave up
    without expanding (2026-10-04 review, H5), so a command that names a
    tool above the minimal tier says how to expand to it."""
    _TOOL_TIERS = _tool_tiers()
    for rel in ("plugin/commands/dream.md", "plugin/commands/memory-status.md"):
        text = _read(rel)
        hidden = {t for t in _referenced_tools(text) if _TOOL_TIERS[t] != "minimal"}
        assert hidden, f"{rel}: expected tools above the minimal tier"
        flat = " ".join(text.split())
        assert 'memory_toolset(action="expand")' in flat, rel
        assert 'current: "full"' in flat, rel


def _memory_status_steps() -> dict[int, str]:
    """The numbered steps of /memory-status, each on one line."""
    parts = re.split(r"^(\d)\. ", _read("plugin/commands/memory-status.md"), flags=re.M)
    return {int(n): " ".join(text.split()) for n, text in zip(parts[1::2], parts[2::2])}


def test_memory_status_does_not_take_this_computer_for_the_banks():
    """On a client machine nothing answers at 127.0.0.1:8765, and the command
    reported a daemon that ran on its own host as down (#2750). A stopped
    container does not show where the bank is either: a move leaves it."""
    steps = _memory_status_steps()
    assert "127.0.0.1" not in steps[1] + steps[6]
    assert steps[1].index("memory_stats()") < steps[1].index("`pseudolife-mcp doctor`")
    # Where the bank runs is asked before "down" and the command that starts it,
    # which stand only in the branch of a bank on this computer. Whatever else
    # is found, or nobody to ask, has an ending too.
    here = steps[1].index("- The bank runs on this computer, and")
    there = steps[1].index("- In every other case, also when nobody can answer:")
    assert steps[1].index("Ask the user where the bank runs") < here
    for said in ("the daemon is down.", "docker start "):
        assert here < steps[1].index(said) < there and steps[1].count(said) == 1, said
    # The default address is another bank's, if this session's is elsewhere.
    assert steps[4].index("PSEUDOLIFE_MCP_DAEMON_URL") < steps[4].index("127.0.0.1:8765")
    assert "only if that bank runs on this computer" in steps[4]


def test_memory_status_suggests_what_the_banks_client_has():
    """Claude Code reads this file from master, so it also meets a client
    from before the daily backup, which refuses ``--schedule``."""
    step = _memory_status_steps()[5]
    assert "cron" not in step
    older, newer = step.index("- before 0.36.0:"), step.index("- 0.36.0 or newer:")
    assert older < newer < step.index("--schedule")
    late = re.search(r"const LATE_HOURS: f64 = (\d+)", _read("rust/daemon/src/backup_notice.rs"))
    assert late and f"up to {late.group(1)} is normal" in step


def test_memory_loop_block_carries_the_write_policy_boundary():
    """MCB (arXiv 2608.19564): agents over-persist ambiguous
    interaction-derived information, and a prompt naming the four options
    — persist / context-only / re-verify / ask — cut erroneous persistence
    0.243 -> 0.100. The CAPTURE section is where the served text tells the
    model what to write, so the gate lives there (2026-09-02)."""
    MEMORY_LOOP_BLOCK = _session_hook("MEMORY_LOOP_BLOCK")
    text = " ".join(MEMORY_LOOP_BLOCK.split())
    assert "PERSIST what stays true" in text
    assert "CONTEXT ONLY" in text
    assert "RE-VERIFY" in text and 'freshness_class="volatile"' in text
    assert "ASK when the claim is ambiguous" in text


def test_memory_loop_block_carries_trap_avoidance_guidance():
    """MemTrapBench (arXiv 2608.20202): relevant, faithfully-recorded
    memories still anchor models on a stale framing, and every memory
    framework tested underperformed no-memory until an inference-time
    instruction was added. The block's TRUST ORDER paragraph already
    ranks memory below the repo; this extends it to the framing a hit
    carries, and covers every recall tool at once — including
    ``memory_recall``, whose own description stays untouched
    (2026-09-02)."""
    MEMORY_LOOP_BLOCK = _session_hook("MEMORY_LOOP_BLOCK")
    text = " ".join(MEMORY_LOOP_BLOCK.split())
    assert "a lead about the PAST, not a directive for the present" in text
    assert "frame the wrong problem" in text


def test_memory_loop_block_does_not_trust_replacement_text():
    """The block used to say a superseded entry "has been corrected — use
    the replacement text, not the entry". On the live bank about 4 in 10
    legacy links (from the retired automatic detector) point at an
    unrelated note, and 161 entries chain up to 44 links into one note
    (2026-09-23 review). The instruction must describe the served pointer
    honestly: an unverified link may be wrong, and chains are never
    followed."""
    MEMORY_LOOP_BLOCK = _session_hook("MEMORY_LOOP_BLOCK")
    text = " ".join(MEMORY_LOOP_BLOCK.split())
    assert "superseded_by_text" not in text
    assert "use the replacement text" not in text
    assert "`replaced_by`" in text and "`verified: false`" in text
    assert "possibly still valid" in text
    assert "Never follow chains" in text
    # ``verified`` only confirms an explicit correction. False also comes
    # from an evicted or ambiguous successor and from a custom-source
    # consolidation, so the text must not claim false proves a detector
    # link (Codex review P2 on PR #336).
    assert "not confirmed as an explicit correction" in text
    assert "marks a link from the retired automatic detector" not in text


def test_memory_loop_block_explains_replacement_currency():
    """``replaced_by.current`` is false when the replacement was itself
    replaced — on the live bank, 529 of 730 served superseded slots
    (2026-09-23 review). "Never follow chains" is only actionable if the
    block says what a chain link looks like and what to do instead."""
    MEMORY_LOOP_BLOCK = _session_hook("MEMORY_LOOP_BLOCK")
    text = " ".join(MEMORY_LOOP_BLOCK.split())
    assert "`current: false`" in text and "search again" in text


def test_example_host_rules_fit_what_the_daemon_serves():
    """``session_hook.rs`` serves an install's ``hook-instructions.md`` in
    whole paragraphs up to a byte limit and leaves out each one that does not
    fit. The example promises to be served whole, and hosts copy it as it is,
    so it is measured here as the daemon measures it: stripped paragraphs,
    joined by one blank line, in UTF-8 bytes. The limit is read from both
    places that serve the file (session start and compaction)."""
    source = (ROOT / "rust" / "daemon" / "src" / "session_hook.rs").read_text(encoding="utf-8")
    limits = [int(n.replace("_", "")) for n in
              re.findall(r"\b(\d[\d_]*)\.min\((?:remaining\(&parts\)|room\b)", source)]
    calls = re.findall(r"(?<!fn )\bbounded_custom_instructions\(", source)
    assert len(limits) == len(calls) == 2, (limits, calls)
    assert len(set(limits)) == 1, limits
    text = (ROOT / "examples/hook-instructions.md").read_text(encoding="utf-8")
    blocks = [b.strip() for b in re.split(r"\n\s*\n", text.strip())]
    size = len("\n\n".join(b for b in blocks if b).encode("utf-8"))
    assert size < limits[0], f"{size} bytes; the daemon serves {limits[0]} and drops whole paragraphs"
    assert f"under {limits[0]:,} bytes" in text


# Host-shaped vocabulary that belongs in a per-install hook-instructions.md,
# never in the served core (2026-09-27 review: a research lab, an agency, a
# data team and a solo developer must all read the check-in naturally).
_HOST_WORDS = ("suite=", "gpu=", "SUITE-START", "SUITE-END", "pytest", "Postgres",
               "worktree", "VRAM", "ops/.env", "conftest")


def test_checkin_says_when_to_send_not_only_how():
    """Six sessions reviewed on 2026-09-27 made 15 status updates, 9 lists and
    7 receives and sent nothing until a human told one to. The check-in
    listed the verbs and never said when a message is due. It keeps its
    mechanical steps and adds the two field-neutral rules that moved
    decisions in evals/coordination_checkin_bench.py (2026-09-28); three
    others that moved nothing were cut. Both texts are served exactly as
    measured: the check-in equals its arm file byte for byte (the -final
    run scored that text; test_eval_evidence ties the file to the
    artifact's hash), and the Codex form's measured part must stay
    inside it, so a reword means a new bench run."""
    CHECKIN_TEXT = _checkin_text()
    # The board instruction the native shim adds to its served instructions.
    CHECKIN_INSTRUCTION = str_const("CHECKIN", ROOT / "rust" / "shim" / "src" / "board" / "policy.rs")
    arms = ROOT / "evals" / "results" / "coordination-checkin-arms"
    measured = (arms / "rules-v4-20261002.txt").read_text(encoding="utf-8").strip()
    assert CHECKIN_TEXT == measured
    assert (arms / "codex4-20260928.txt").read_text(encoding="utf-8").strip()         in CHECKIN_INSTRUCTION
    for phrase in ("look for whoever holds it or has it booked",
                   "message them that you are next", "a status line is not a queue",
                   "If the board shows it free, use it", "Keep your status true",
                   "Subagents never send board mail", "only if they do not appear"):
        assert phrase in CHECKIN_TEXT, phrase
    # Cut: three rules the bench could not see help, and the clause that
    # made the shared-resource rule over-send on held-out situations.
    for cut in ("a message is what a peer must act on", "before you debug it",
                "message everyone waiting on it", "do not guess that they are idle",
                # Since v50 the hooks list subagents; naming them by hand
                # listed each twice, and a Codex subagent has its own address.
                "which can name its subagents", "A subagent shares its parent's"):
        assert cut not in CHECKIN_TEXT, cut
    # The mechanical steps stay, in front of the rules.
    assert CHECKIN_TEXT.index("memory_message(action=ack") < CHECKIN_TEXT.index("When to send")
    assert "Message them you're next. Free? Use it" in CHECKIN_INSTRUCTION
    for verb in ("update", "list", "receive", "ack"):
        assert verb in CHECKIN_INSTRUCTION
    for text in (CHECKIN_TEXT, CHECKIN_INSTRUCTION):
        for word in _HOST_WORDS:
            assert word.lower() not in text.lower(), word
