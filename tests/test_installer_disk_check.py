"""The installers' disk check (issue #2732): what the chosen extractor mode
needs at its peak, against the free space where Docker keeps its data, before
anything is pulled or built. A host with too little is refused with both
numbers and the modes that need less; what is already there is not asked for
again, and an extractor image of an older release is kept; where the need or the free space is not known exactly, the
need is said and the install goes on. Each case runs the installer's real check
with stand-ins for Docker, containerd, ``ps`` and ``df``.
"""
import json
from pathlib import Path
import platform
import re
import shlex
import subprocess
import sys

import pytest

from tests.installer_fragments import ROOT, _bash_variants
from tests.test_installer_client_only_native import _Shell, _stub
from tests.test_installer_client_only_ps_native import _PowerShell, _output, _q

HOST = platform.node()
SCRIPTS = pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
# PowerShell asks the system itself for the free space, so its sizes are
# reached by the need: an absurd one for a full disk, none for an empty one.
FULL, EMPTY = 1, 900
CONTAINERD = "[[driver-type io.containerd.snapshotter.v1]]"
RECIPE = re.search(r'^LABEL pseudolife\.extractor\.recipe="(\d+)"$',
                   (ROOT / "ops/Dockerfile.extractor").read_text(encoding="utf-8"), re.M)[1]


def _between(source, start, end):
    assert source.count(start) == 1, start
    return source[source.index(start):source.index(end)]


def _labels(recipe):
    return json.dumps({"org.example.version": "1", **({"pseudolife.extractor.recipe": recipe} if recipe else {})},
                      separators=(",", ":"))


def _run(tmp_path, script, *, extractor="sidecar", free=EMPTY, has=(), name=HOST, system="Ubuntu 24.04.3 LTS",
         root=None, client_only=False, staged=False, recipe=RECIPE, store=CONTAINERD, override=None, two_disks=False,
         address="/run/containerd/containerd.sock", containerd="/usr/bin/containerd", quote="'", under=None):
    source = (ROOT / "ops" / script).read_text(encoding="utf-8")
    check = _between(source, "# >>> disk check >>>", "# <<< disk check <<<")
    modes = _between(source, "# >>> extractor modes >>>", "# <<< extractor modes <<<")
    data = tmp_path / "docker-data"
    data.mkdir()
    images = tmp_path / "images"
    if two_disks and script.endswith(".ps1"):
        images.symlink_to("/dev/shm")
    else:
        images.mkdir()
    override_file = tmp_path / "docker-compose.override.yml"
    if override is not None:
        override_file.write_text(override, encoding="utf-8")
    root = str(data) if root is None else root
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        if under:
            _stub(tmp_path / "pwsh-under", f'exec {shlex.join([*under, ps.pwsh])} "$@"\n')
            ps.pwsh = str(tmp_path / "pwsh-under")
        if free == FULL:
            check = check.replace("$DiskDaemonGb = 6", "$DiskDaemonGb = 600000").replace(
                "$DiskSidecarGb = 18", "$DiskSidecarGb = 1800000").replace(
                "$DiskSidecarOnceGb = 7", "$DiskSidecarOnceGb = 700000")
        else:
            check = check.replace("$DiskDaemonGb = 6", "$DiskDaemonGb = 0.001").replace(
                "$DiskSidecarGb = 18", "$DiskSidecarGb = 0.002")
        stubs = ("function Step($msg) { Write-Host \"==> $msg\" }\n"
                 "function docker { Add-Content -LiteralPath '" + _q(ps.calls) + "' -Value ('docker|' + ($args -join ' '))\n"
                 "  $global:LASTEXITCODE = 0\n"
                 f"  if ($args[-1] -eq '{{{{.Containerd.Address}}}}') {{ '{address}' }}\n"
                 f"  elseif ($args[0] -eq 'info') {{ '{name}|{system}|{_q(root)}|{store}' }}\n"
                 f"  elseif ('{' '.join(has)}' -split ' ' -cnotcontains $args[0]) {{ $global:LASTEXITCODE = 1 }}\n"
                 f"  else {{ '{_labels(recipe)}' }} }}\n"
                 "Remove-Item Alias:ps -Force -ErrorAction Ignore\n"  # on Windows it hides the function
                 f"function ps {{ '{containerd}' }}\n"
                 f"function containerd {{ 'version = 3'; ('root = {{0}}{_q(images)}{{0}}' -f [char]{ord(quote)}); \"  root = '/of/a/plugin'\" }}\n")
        prelude = (f"$overrideFile='{_q(override_file)}'\n$Extractor='{extractor}'\n$ExtractorUrl=''\n$Model=''\n$ClientOnly=${str(client_only).lower()}\n"
                   + (f"$script:nativeStaged='x'\n$script:nativeDownloads='{_q(tmp_path / 'downloads')}'\n" if staged
                      else "$script:nativeStaged=$null\n$script:nativeDownloads=$null\n"))
        proc = ps.run(prelude + stubs + modes + check + '\n"AFTER$(if ($diskKeepExtractor) { " KEEP" })"\n')
        return proc, _output(proc), ps.logged()
    variants = _bash_variants()
    if not variants:
        pytest.skip("Bash unavailable")
    shell = _Shell(variants[0], tmp_path)
    _stub(shell.bin / "docker",
          "printf 'docker|%s\\n' \"$*\" >>\"$CALL_LOG\"\n"
          "case \"$*\" in *Containerd.Address*) echo \"$FAKE_ADDRESS\"; exit ;; esac\n"
          "case \"$1\" in info) printf '%s\\n' \"$FAKE_INFO\" ;; *) case \" $FAKE_HAS \" in *\" $1 \"*) echo \"$FAKE_RECIPE\" ;; *) exit 1 ;; esac ;; esac\n")
    _stub(shell.bin / "df", "size=1; case \"$FAKE_DISKS $*\" in two*images) size=2 ;; esac\n"
          "printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\\n/dev/x %s 1 %s 1%% /\\n' \"$size\" \"$FAKE_FREE\"\n")
    _stub(shell.bin / "uname", f"echo '{HOST}'\n")
    _stub(shell.bin / "ps", f"echo '{containerd}'\n")
    _stub(shell.bin / "containerd", "printf 'version = 3\\nroot = %s\\n  root = \"/of/a/plugin\"\\n' \"$FAKE_ROOT\"\n")
    prelude = (f"step() {{ echo \"==> $*\"; }}\noverride_file='{shell.path(override_file)}'\nEXTRACTOR='{extractor}'\nEXTRACTOR_URL=''\nMODEL=''\nCLIENT_ONLY='{'1' if client_only else ''}'\n"
               + (f"NATIVE_STAGED=/x\nnative_dir='{shell.path(tmp_path / 'downloads')}'\n" if staged else "NATIVE_STAGED=''\n"))
    where = shell.path(data) if root == str(data) else root
    proc = shell.run(prelude + modes + check + "\necho \"AFTER${DISK_KEEP_EXTRACTOR:+ KEEP}\"\n", strict="set -euo pipefail",
                     extra_env={"FAKE_ADDRESS": address, "FAKE_ROOT": f"{quote}{shell.path(images)}{quote}",
                                "FAKE_DISKS": "two" if two_disks else "one", "FAKE_INFO": f"{name}|{system}|{where}|{store}", "FAKE_HAS": " ".join(has), "FAKE_RECIPE": _labels(recipe),
                                "FAKE_FREE": str(free * 1000**3 // 1024 + 1)})
    return proc, proc.stdout + proc.stderr, shell.logged()


@SCRIPTS
@pytest.mark.parametrize("staged", [True, False], ids=["first-install-staged", "nothing-staged"])
def test_too_little_disk_for_the_sidecar_is_refused_before_anything_is_pulled(tmp_path, script, staged):
    proc, output, calls = _run(tmp_path, script, free=FULL, staged=staged)
    assert proc.returncode == 2 and "AFTER" not in output, output
    needed = "2400000 GB" if script.endswith(".ps1") else "24 GB"
    assert f"Extractor mode sidecar needs about {needed} of free disk while it installs, and " in output, output
    assert "images, where Docker keeps its data." in output, output
    for mode in ("claude-only", "openai-only", "endpoint"):
        assert (f"-Extractor {mode}" if script.endswith(".ps1") else f"--extractor {mode}") in output, output
    assert ("Nothing else was changed: the download in" if staged else "Nothing was changed.") in output, output
    asked = [call for call in calls if call.startswith("docker|")]
    assert asked and all(call.split(" ")[0] == "docker|info" or call.split(" ")[1] == "inspect" for call in asked), calls


@SCRIPTS
def test_too_little_disk_for_the_daemon_alone_names_no_smaller_mode(tmp_path, script):
    proc, output, _ = _run(tmp_path, script, extractor="claude-only", free=FULL)
    assert proc.returncode == 2, output
    # Not 6 GB: the installer's later steps refuse below 8 GiB.
    assert f"Extractor mode claude-only needs about {'600000' if script.endswith('.ps1') else '9'} GB" in output, output
    assert "rerun with a mode" not in output, output


@SCRIPTS
@pytest.mark.parametrize("extractor", ["sidecar", "claude-fallback", "claude-only"])
def test_enough_disk_goes_on_without_a_word(tmp_path, script, extractor):
    proc, output, _ = _run(tmp_path, script, extractor=extractor)
    assert proc.returncode == 0 and output.strip() == "AFTER", output


@SCRIPTS
@pytest.mark.parametrize("extractor, has", [
    ("sidecar", ("container", "image")), ("claude-only", ("container",)),
])
def test_a_rerun_on_a_full_installed_host_is_not_refused(tmp_path, script, extractor, has):
    proc, output, _ = _run(tmp_path, script, extractor=extractor, free=FULL, has=has)
    assert proc.returncode == 0 and output.strip() == "AFTER", output


@SCRIPTS
def test_a_switch_to_the_sidecar_asks_for_the_backup_after_it_too(tmp_path, script):
    """The build keeps what it took, and then the installer backs the bank up
    before it replaces PostgreSQL's container, which asks for 8 GiB more."""
    proc, output, _ = _run(tmp_path, script, free=20, has=("container",))
    if script.endswith(".sh"):
        assert proc.returncode == 2 and "needs about 27 GB of free disk while it installs, and 20 GB are free" in output, output
    (tmp_path / "full").mkdir()
    proc, output, _ = _run(tmp_path / "full", script, free=FULL, has=("container",))
    assert proc.returncode == 2, output
    assert f"needs about {'1800009' if script.endswith('.ps1') else '27'} GB" in output, output
    assert "claude-only" in output, output


@SCRIPTS
def test_dockers_older_image_store_needs_less(tmp_path, script):
    proc, output, _ = _run(tmp_path, script, free=FULL, has=("container",), store="[[Backing Filesystem extfs]]")
    assert proc.returncode == 2, output
    assert f"needs about {'700000' if script.endswith('.ps1') else '9'} GB" in output, output


KEPT = "==> The local extractor stays as it is: "
# What a user's own ops/docker-compose.override.yml may hold.
PORT = "# mine\nservices:\n  pseudolife-daemon:\n    ports: ['192.168.1.20:8765:8765']\n"
MOUNT = "# mine\nservices:\n  pseudolife-extractor:\n    volumes: ['./my.gguf:/models/extractor.gguf:ro']\n"
BUILD = "# mine\nservices:\n  pseudolife-extractor:\n    build:\n      args: {MODEL_URL: 'https://example.com/small.gguf'}\n"
OTHER_BUILD = "# mine\nservices:\n  pseudolife-daemon:\n    build: !reset null\n" + MOUNT.split("services:\n", 1)[1]
MANAGED = ("# pseudolife-mcp install: managed override (sidecar disabled) \u2014 do not edit\n"
           "services:\n  pseudolife-extractor:\n    profiles: [\"disabled\"]\n")


def _documented_mount() -> str:
    """The example in ops/docker-compose.yml, copied with its heading, which
    says "without a rebuild:"."""
    compose = (ROOT / "ops/docker-compose.yml").read_text(encoding="utf-8")
    text = compose.split("    # Swap in a different GGUF", 1)[1].split("    # ops/update.ps1", 1)[0]
    head, example = ("    # Swap in a different GGUF" + text).split("    #\n", 1)
    assert "rebuild:" in head and "pseudolife-extractor:" in example
    return head + "".join(line.removeprefix("    #   ") for line in example.splitlines(keepends=True))


@SCRIPTS
@pytest.mark.parametrize("free", [FULL, EMPTY], ids=["full", "room"])
@pytest.mark.parametrize("override", [None, PORT, MOUNT, MANAGED, _documented_mount(), OTHER_BUILD, BUILD],
                         ids=["no-override", "a-port", "a-mount", "the-installers", "the-documented-mount",
                              "another-services-build", "own-build"])
def test_a_working_extractor_of_an_older_release_is_never_built_again(tmp_path, script, free, override):
    proc, output, _ = _run(tmp_path, script, free=free, has=("container", "image"), recipe="", override=override)
    assert proc.returncode == 0, output
    assert KEPT in output and output.count("==>") == 1 and output.strip().endswith("AFTER KEEP"), output


@SCRIPTS
def test_an_older_image_alone_asks_for_the_daemon_and_names_no_smaller_mode(tmp_path, script):
    proc, output, _ = _run(tmp_path, script, free=FULL, has=("image",), recipe="")
    assert proc.returncode == 2 and KEPT in output, output
    assert f"needs about {'600000' if script.endswith('.ps1') else '9'} GB" in output, output
    assert "rerun with a mode" not in output, output


@SCRIPTS
@pytest.mark.parametrize("extractor", ["sidecar", "claude-only"])
def test_a_rerun_after_an_install_that_broke_off_goes_on(tmp_path, script, extractor):
    """The models' volume is there and no daemon: the download was cut short,
    or the stack was taken down with everything still here."""
    proc, output, _ = _run(tmp_path, script, extractor=extractor, free=FULL, has=("volume",))
    assert proc.returncode == 0 and "AFTER" in output, output
    assert "Part of that may be here already, so the install goes on." in output, output


@SCRIPTS
@pytest.mark.parametrize("override, code", [(BUILD, 0), (MOUNT, 0), (PORT, 2), (MANAGED, 2)],
                         ids=["own-build", "a-mount", "a-port", "the-installers"])
def test_only_an_override_of_the_extractor_makes_the_need_unknown(tmp_path, script, override, code):
    proc, output, _ = _run(tmp_path, script, free=FULL, has=("container",), override=override)
    assert proc.returncode == code, output
    assert ("so the install goes on" in output) == (code == 0), output


@SCRIPTS
@pytest.mark.parametrize("elsewhere", [
    {"system": "Docker Desktop"}, {"name": "another-machine"}, {"root": "/no/such/folder"},
    {"containerd": "/usr/bin/containerd --root /mnt/images"}, {"containerd": ""}, {"address": "/run/k3s/containerd/containerd.sock"},
], ids=["docker-desktop", "remote-docker", "folder-not-here", "containerd-with-options", "no-containerd-process",
        "another-containerd"])
def test_a_docker_that_cannot_be_measured_says_the_need_and_goes_on(tmp_path, script, elsewhere):
    proc, output, _ = _run(tmp_path, script, free=FULL, **elsewhere)
    assert proc.returncode == 0 and "AFTER" in output, output
    assert "GB of free disk in Docker's storage, which cannot be measured from here." in output, output


@SCRIPTS
@pytest.mark.skipif(not Path("/dev/shm").is_dir(), reason="needs a second file system")
def test_images_and_volumes_on_two_disks_are_not_measured(tmp_path, script):
    proc, output, _ = _run(tmp_path, script, free=FULL, two_disks=True)
    assert proc.returncode == 0 and "AFTER" in output, output
    assert "which cannot be measured from here." in output, output


@SCRIPTS
@pytest.mark.parametrize("where", [{"address": "/var/run/docker/containerd/containerd.sock", "containerd": ""}, {"quote": '"'}],
                         ids=["dockers-own", "containerd-1"])
def test_the_disk_of_the_image_store_in_use_is_measured(tmp_path, script, where):
    proc, output, _ = _run(tmp_path, script, free=FULL, **where)
    assert proc.returncode == 2, output
    assert ("docker-data," if "address" in where else "images,") in output, output


DOTTED = "bank.example.com"
# Runs a command on a host of that name, in a Linux namespace of its own.
UNDER_DOTTED = ["unshare", "--user", "--map-root-user", "--uts", sys.executable, "-c",
                f"import os, socket, sys; socket.sethostname('{DOTTED}'); os.execvp(sys.argv[1], sys.argv[1:])"]


@pytest.mark.skipif(sys.platform != "linux", reason="needs a Linux namespace for a host name of its own")
@pytest.mark.parametrize("docker_says, code", [(DOTTED, 2), ("bank", 0), ("bank.example.org", 0)],
                         ids=["this-host", "its-first-part", "another-domain"])
def test_powershell_knows_its_own_host_by_the_whole_name(tmp_path, docker_says, code):
    """.NET's MachineName ends at the first dot, Docker's name does not. The
    installer runs under such a name in a namespace of its own."""
    probe = subprocess.run([*UNDER_DOTTED, "uname", "-n"], capture_output=True, text=True, check=False)
    if probe.returncode and re.search("not permitted|denied|unshare failed", probe.stderr):
        pytest.skip(f"this system refuses a namespace: {probe.stderr.strip().splitlines()[-1]}")
    assert probe.stdout.strip() == DOTTED, probe.stderr
    proc, output, _ = _run(tmp_path, "install-native.ps1", free=FULL, name=docker_says, under=UNDER_DOTTED)
    assert proc.returncode == code, output
    assert ("cannot be measured from here" in output) == (code == 0), output


def test_no_installer_reads_a_shortened_host_name():
    for script in ("install.sh", "install.ps1", "install-native.sh", "install-native.ps1"):
        source = (ROOT / "ops" / script).read_text(encoding="utf-8")
        for name in ("]::MachineName", "COMPUTERNAME", "hostname -s"):
            assert name not in source, (script, name)


@SCRIPTS
def test_a_client_only_install_asks_docker_nothing(tmp_path, script):
    proc, output, calls = _run(tmp_path, script, free=FULL, client_only=True)
    assert proc.returncode == 0 and output.strip() == "AFTER", output
    assert not [call for call in calls if call.startswith("docker|")], calls


def test_both_installers_name_the_same_sizes():
    sh = (ROOT / "ops/install-native.sh").read_text(encoding="utf-8")
    ps = (ROOT / "ops/install-native.ps1").read_text(encoding="utf-8")
    assert f"\nEXTRACTOR_RECIPE={RECIPE}\n" in sh and f'$ExtractorRecipe = "{RECIPE}"' in ps
    for bash, powershell in (("DISK_DAEMON_GB=", "$DiskDaemonGb = "), ("DISK_SIDECAR_GB=", "$DiskSidecarGb = "),
                             ("DISK_SIDECAR_ONCE_GB=", "$DiskSidecarOnceGb = "), ("DISK_LEAST_GB=", "$DiskLeastGb = ")):
        value = sh.split(bash, 1)[1].split("\n", 1)[0]
        assert f"{powershell}{value}\n" in ps.replace("\r\n", "\n"), bash
