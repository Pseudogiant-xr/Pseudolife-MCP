"""What the native installers promise about the checkout they ran from.

The configuration authority checks (a second clone, a lost or replaced
bearer, the original env file) are the native Docker ownership check's,
tested in rust/shim/src/cli/installer/preflight_tests.rs.
"""
import pytest

from tests.installer_fragments import ROOT, _bash_variants
from tests.test_installer_client_only_native import _Shell
from tests.test_installer_client_only_ps_native import _PowerShell, _output


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("client_only", [False, True])
def test_epilogue_only_promises_checkout_independence_for_clients(tmp_path, script, client_only):
    source = (ROOT / "ops" / script).read_text(encoding="utf-8")
    code = source.split("# >>> update line >>>\n", 1)[1].split("# <<< update line <<<", 1)[0]
    if script.endswith(".ps1"):
        proc = _PowerShell(tmp_path).run(code + f"\nWrite-UpdateLine -ClientOnly:${str(client_only).lower()}\n")
        output = _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        proc = _Shell(variants[0], tmp_path).run(f"CLIENT_ONLY='{'1' if client_only else ''}'\n" + code + "\nprint_update_line\n")
        output = proc.stdout + proc.stderr
    assert proc.returncode == 0, output
    if client_only:
        assert "no checkout needed" in output
    else:
        assert "no checkout needed" not in output
        assert "Keep this checkout" in output and "ops/.env" in output
