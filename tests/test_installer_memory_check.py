"""The native installers' memory check (#1860): Docker's memory, read once the
extractor is final, against the reference points #1860 measured. The default
sidecar on a host the size of the one that crash-looped (4 GiB) is refused
before anything is pulled or started; a sidecar mode the user chose, or an
earlier run recorded, gets a warning; the sizes nobody measured get a note;
an unreadable reading checks nothing. Each case runs the real
extractor-modes block and stage 3 (extractor choice through the check) with a
docker that answers ``docker info`` from the fixture.
"""
import pytest

from tests.installer_fragments import ROOT, _bash_variants
from tests.test_installer_client_only_native import _Shell, _stub
from tests.test_installer_client_only_ps_native import _PowerShell, _output, _q

BEGIN = "# >>> pseudolife-mcp install (managed block — installer rewrites between markers) >>>"
END = "# <<< pseudolife-mcp install <<<"
MIB = 1024 * 1024
GIB = 1024 * MIB
# These readings stand for the hosts #1860 measured. They assume a VM guest
# reports a little under its nominal size (kernel reservations); that offset
# was not measured (the Linux dev box, a container, reports its exact limit),
# which is why the installers round to the nearest GiB.
FOUR_GIB_HOST = 4 * GIB - 200 * MIB
TEN_GIB_HOST = 10 * GIB - 250 * MIB
SIX_GIB_HOST = 6 * GIB - 150 * MIB
TWO_GIB_HOST = 2 * GIB - 100 * MIB


def _text(script):
    return (ROOT / "ops" / script).read_text(encoding="utf-8")


def _between(source, start, end):
    return source[source.index(start):source.index(end)]


def _run(tmp_path, script, *, extractor="", memtotal="", client_only=False, restored=False, staged=False,
         answer=None):
    """Stage 3 with the extractor modes block, up to the disk check, which has
    its own tests; ``answer`` drives the PowerShell menu (interactive), else
    the run is unattended."""
    source = _text(script)
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        modes = _between(source, "# >>> extractor modes >>>", "# <<< extractor modes <<<")
        stage = _between(source, "# -- 3. extractor choice", "# >>> disk check >>>")
        stubs = ("function docker { Add-Content -LiteralPath '" + _q(ps.calls) + "' -Value ('docker|' + ($args -join ' '))\n"
                 "  if ($args[0] -eq 'info') { $env:FAKE_MEMTOTAL } }\n"
                 "function claude { }\nfunction codex { }\n")
        if answer is not None:
            stubs += f"function Read-Host {{ '{answer}' }}\n"
        prelude = (f"$Extractor='{extractor}'\n$ExtractorUrl=''\n$Model=''\n$ShimPort=0\n"
                   f"$ClientOnly=${str(client_only).lower()}\n$interactive=${str(answer is not None).lower()}\n"
                   f"$script:installerRerun=${str(restored).lower()}\n$restoredExtractor=${str(restored).lower()}\n"
                   f"$envFile='{_q(tmp_path / 'absent.env')}'\n$EnvBegin='{BEGIN}'\n$EnvEnd='{END}'\n"
                   + (f"$script:nativeStaged='C:\\fixture\\staged'\n$script:nativeDownloads='{_q(tmp_path / 'downloads')}'\n"
                      if staged else "$script:nativeStaged=$null\n$script:nativeDownloads=$null\n"))
        proc = ps.run(prelude + stubs + modes + stage + '\n"AFTER:$Extractor"\n',
                      extra_env={"FAKE_MEMTOTAL": memtotal})
        return proc, _output(proc), ps.logged()
    variants = _bash_variants()
    if not variants:
        pytest.skip("Bash unavailable")
    shell = _Shell(variants[0], tmp_path)
    _stub(shell.bin / "docker",
          "printf 'docker|%s\\n' \"$*\" >>\"$CALL_LOG\"\n"
          "[ \"$1\" != info ] || printf '%s\\n' \"$FAKE_MEMTOTAL\"\n")
    modes = _between(source, "# >>> extractor modes >>>", "# <<< extractor modes <<<")
    stage = _between(source, "# ── 3. extractor choice", "# >>> disk check >>>")
    prelude = (f"EXTRACTOR='{extractor}'\nEXTRACTOR_URL=''\nMODEL=''\nMODEL_SET=''\nSHIM_PORT=0\n"
               f"CLIENT_ONLY='{'1' if client_only else ''}'\nINSTALLER_UNATTENDED=1\n"
               f"INSTALLER_RERUN='{'1' if restored else ''}'\nrestored_extractor='{'1' if restored else ''}'\n"
               f"env_file='{shell.path(tmp_path / 'absent.env')}'\nENV_BEGIN='{BEGIN}'\nENV_END='{END}'\n"
               + (f"NATIVE_STAGED=/fixture/staged\nnative_dir='{shell.path(tmp_path / 'downloads')}'\n"
                  if staged else "NATIVE_STAGED=''\n"))
    proc = shell.run(prelude + modes + stage + '\necho "AFTER:$EXTRACTOR"\n', strict="set -euo pipefail",
                     extra_env={"FAKE_MEMTOTAL": memtotal})
    return proc, proc.stdout + proc.stderr, shell.logged()


def _flag(script, mode):
    return f"-Extractor {mode}" if script.endswith(".ps1") else f"--extractor {mode}"


SCRIPTS = pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])


@SCRIPTS
@pytest.mark.parametrize("staged", [True, False], ids=["first-install-staged", "nothing-staged"])
def test_the_default_sidecar_on_a_4_gib_host_is_refused_before_anything_starts(tmp_path, script, staged):
    # #1860's own reproduction: an unattended install with no --extractor
    # picks the sidecar by itself. A first install has staged the native
    # client by now, so its refusal says the download is kept.
    proc, output, calls = _run(tmp_path, script, memtotal=str(FOUR_GIB_HOST), staged=staged)
    assert proc.returncode == 2, output
    assert "AFTER:" not in output, output
    assert ("Docker on this host has about 4 GiB of memory, too little for the default extractor mode, sidecar"
            in output), output
    assert "crash-looped on a 4 GiB host and held on a 10 GiB one" in output, output
    for fix in ("claude-only", "openai-only", "endpoint", "sidecar"):
        assert _flag(script, fix) in output, output
    if staged:
        assert "Nothing else was changed: the download in" in output and "is kept for a rerun" in output, output
    else:
        assert output.rstrip().endswith("Nothing was changed."), output
    # The one docker call is the reading: nothing pulled, created or started.
    assert [call for call in calls if call.startswith("docker|")] == ["docker|info --format {{.MemTotal}}"], calls


@SCRIPTS
@pytest.mark.parametrize("extractor,restored", [
    ("sidecar", False), ("claude-fallback", False), ("openai-fallback", False), ("sidecar", True),
], ids=["sidecar-flag", "claude-fallback-flag", "openai-fallback-flag", "recorded-sidecar"])
def test_a_chosen_or_recorded_sidecar_on_a_4_gib_host_goes_on_with_a_warning(tmp_path, script, extractor, restored):
    # Not refused: a host with swap or a lighter sidecar model
    # (docs/guide/dreaming.md) was not measured, the refusal itself names
    # --extractor sidecar as the way through, and a repair rerun of an
    # existing install must not be blocked.
    proc, output, _ = _run(tmp_path, script, extractor=extractor, restored=restored, memtotal=str(FOUR_GIB_HOST))
    assert proc.returncode == 0, output
    assert f"AFTER:{extractor}" in output, output
    assert "Docker on this host has about 4 GiB of memory." in output, output
    assert "Going on, because this mode was chosen" in output, output
    assert _flag(script, "claude-only") in output, output


@SCRIPTS
@pytest.mark.parametrize("extractor,memtotal", [
    ("claude-only", FOUR_GIB_HOST), ("openai-only", FOUR_GIB_HOST), ("sidecar", TEN_GIB_HOST),
    ("sidecar", 64 * GIB),
], ids=["claude-only-4", "openai-only-4", "sidecar-10", "sidecar-64"])
def test_the_measured_healthy_hosts_pass_without_a_word(tmp_path, script, extractor, memtotal):
    # The near misses: the daemon alone held on 4 GiB, the default sidecar on
    # 10 GiB, so neither is refused or noted.
    proc, output, _ = _run(tmp_path, script, extractor=extractor, memtotal=str(memtotal))
    assert proc.returncode == 0, output
    assert f"AFTER:{extractor}" in output, output
    assert "GiB of memory" not in output, output


@SCRIPTS
def test_a_sidecar_host_between_the_measured_sizes_gets_a_note(tmp_path, script):
    proc, output, _ = _run(tmp_path, script, extractor="sidecar", memtotal=str(SIX_GIB_HOST))
    assert proc.returncode == 0, output
    assert "AFTER:sidecar" in output, output
    assert "Note: Docker on this host has about 6 GiB of memory." in output, output
    assert "sizes in between are not measured" in output, output


@SCRIPTS
def test_a_daemon_only_host_under_4_gib_gets_a_note(tmp_path, script):
    proc, output, _ = _run(tmp_path, script, extractor="openai-only", memtotal=str(TWO_GIB_HOST))
    assert proc.returncode == 0, output
    assert "AFTER:openai-only" in output, output
    assert "Note: Docker on this host has about 2 GiB of memory. The daemon alone held on a 4 GiB host" in output


@SCRIPTS
@pytest.mark.parametrize("memtotal", ["", "not a number", "0", "-1", "12345678901234567890123"],
                         ids=["empty", "text", "zero", "negative", "overflow"])
def test_an_unreadable_reading_checks_nothing(tmp_path, script, memtotal):
    # Docker that cannot answer must never block an install.
    proc, output, _ = _run(tmp_path, script, extractor="sidecar", memtotal=memtotal)
    assert proc.returncode == 0, output
    assert "AFTER:sidecar" in output and "GiB of memory" not in output, output


@SCRIPTS
def test_a_client_only_install_reads_no_memory(tmp_path, script):
    proc, output, calls = _run(tmp_path, script, client_only=True, memtotal=str(FOUR_GIB_HOST))
    assert proc.returncode == 0, output
    assert not [call for call in calls if call.startswith("docker|")], calls


@pytest.mark.parametrize("answer,expected", [("", "refused"), ("3", "warned"), ("1", "claude-only")],
                         ids=["enter", "sidecar", "claude-only"])
def test_the_powershell_menu_answer_reaches_the_check(tmp_path, answer, expected):
    # Bash's menu needs a terminal, which these fixtures do not have; it ends
    # in the same block as every other route to the extractor. Enter takes
    # the default, as the unattended run does; "3" chooses the sidecar.
    proc, output, _ = _run(tmp_path, "install-native.ps1", memtotal=str(FOUR_GIB_HOST), answer=answer)
    if expected == "refused":
        assert proc.returncode == 2, output
        assert "too little for the default extractor mode, sidecar" in output and "AFTER:" not in output, output
    elif expected == "warned":
        assert proc.returncode == 0, output
        assert "AFTER:sidecar" in output and "Going on, because this mode was chosen" in output, output
    else:
        assert proc.returncode == 0, output
        assert f"AFTER:{expected}" in output and "GiB of memory" not in output, output
