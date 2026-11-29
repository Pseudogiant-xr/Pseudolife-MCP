"""The tunnel row's seed writers, kept from the frozen package's
``tunnel_profiles`` (``Profile``, ``ProfileStore.save`` / ``set_key`` /
``_prepare``, ``private_write`` and the Windows ``_dpapi`` call) when the
Python oracle was retired, so a seeded profile, key or private file has the
bytes and protection the goldens were recorded with: the profile is
``json.dumps(asdict(profile), indent=2)`` in the dataclass's field order, a
private file is an owner-only atomic replace (mode 0600, or on Windows the
current user as owner with a protected owner-only access list), and a key
is ``PLAIN\\0<key>``, or on Windows ``DPAPI\\0`` and its CryptProtectData blob.

These write fixtures into a disposable home and nothing else, so the
writer's refusals (redirected paths, a profile directory that is not
owner-only, field validation) are not kept: every golden was recorded from
seeds that passed them.
"""
from __future__ import annotations

from dataclasses import asdict, dataclass
import json
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
try:
    from rust.harness_support.private_fixture import write_owner_only
    if os.name == "nt":
        from rust.harness_support._windows_fixture_acl import secure_windows_file
finally:
    sys.path.pop(0)


def private_write(path: Path, data: bytes) -> None:
    write_owner_only(Path(path), data)


def _dpapi(data: bytes, *, decrypt: bool = False) -> bytes:
    import ctypes
    from ctypes import wintypes

    class Blob(ctypes.Structure):
        _fields_ = [("size", wintypes.DWORD), ("data", ctypes.POINTER(ctypes.c_ubyte))]

    crypt = ctypes.WinDLL("crypt32", use_last_error=True)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    function = crypt.CryptUnprotectData if decrypt else crypt.CryptProtectData
    function.argtypes = [ctypes.POINTER(Blob), ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p,
                         ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(Blob)]
    function.restype = wintypes.BOOL
    kernel.LocalFree.argtypes = [ctypes.c_void_p]
    buffer = ctypes.create_string_buffer(data)
    source = Blob(len(data), ctypes.cast(buffer, ctypes.POINTER(ctypes.c_ubyte)))
    result = Blob()
    # CRYPTPROTECT_UI_FORBIDDEN, as the frozen writer passed it.
    if not function(ctypes.byref(source), None, None, None, None, 1, ctypes.byref(result)):
        raise OSError("private tunnel key could not be protected or unlocked")
    try:
        return ctypes.string_at(result.data, result.size)
    finally:
        kernel.LocalFree(result.data)


@dataclass(frozen=True)
class Profile:
    name: str
    daemon_url: str
    token_file: str
    tunnel_id: str | None = None
    organization_id: str | None = None
    state: str = "pending"
    consent: bool = False
    autostart_consent: bool = False
    runtime_version: str | None = None
    minimum_catalog: str = "current"
    runtime_key_expires_at: str | None = None
    cloud_verification_file: str | None = None


class ProfileStore:
    def __init__(self, root: str | Path):
        self.root = Path(os.path.abspath(Path(root)))

    def _prepare(self) -> None:
        existed = self.root.exists()
        self.root.mkdir(parents=True, mode=0o700, exist_ok=True)
        if os.name == "nt" and not existed:
            secure_windows_file(self.root)

    def profile_path(self, name: str) -> Path:
        return self.root / (name + ".profile.json")

    def key_path(self, name: str) -> Path:
        return self.root / (name + ".key")

    def save(self, profile: Profile) -> None:
        self._prepare()
        private_write(self.profile_path(profile.name),
                      json.dumps(asdict(profile), indent=2).encode("utf-8"))

    def set_key(self, name: str, key: str) -> None:
        encoded = key.encode("utf-8")
        self._prepare()
        data = b"DPAPI\0" + _dpapi(encoded) if os.name == "nt" else b"PLAIN\0" + encoded
        private_write(self.key_path(name), data)
