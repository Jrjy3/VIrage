"""Unit tests for release packaging helpers (package.py)."""

from pathlib import Path

import pytest

import package


class _FakeDistFile:
    def __init__(self, path: Path):
        self._path = path
        self.name = path.name

    def locate(self) -> Path:
        return self._path


def _stub_pyinstaller_and_python(tmp_path: Path, monkeypatch) -> None:
    fake_prefix = tmp_path / "python"
    fake_prefix.mkdir()
    (fake_prefix / "LICENSE.txt").write_text("PSF license\n", encoding="utf-8")
    fake_copying = tmp_path / "COPYING.txt"
    fake_copying.write_text("PyInstaller license\n", encoding="utf-8")
    monkeypatch.setattr(package.sys, "base_prefix", str(fake_prefix))
    monkeypatch.setattr(
        package.importlib.metadata,
        "files",
        lambda dist: [_FakeDistFile(fake_copying)] if dist == "pyinstaller" else [],
    )


def test_copy_licenses_includes_third_party_rust_notices(tmp_path, monkeypatch):
    _stub_pyinstaller_and_python(tmp_path, monkeypatch)
    out = tmp_path / "licenses"
    package.copy_licenses(out)

    expected = {
        "VIrage.txt",
        "Python.txt",
        "windows-sys.txt",
        "THIRD_PARTY_LICENSES.txt",
        "PyInstaller.txt",
        "libffi.txt",
    }
    assert {p.name for p in out.iterdir()} == expected
    copied = (out / "THIRD_PARTY_LICENSES.txt").read_bytes()
    source = (package.ROOT / "THIRD_PARTY_LICENSES.txt").read_bytes()
    assert copied == source


def test_copy_licenses_fails_when_third_party_notices_missing(tmp_path, monkeypatch):
    _stub_pyinstaller_and_python(tmp_path, monkeypatch)
    fake_root = tmp_path / "repo"
    (fake_root / "packaging").mkdir(parents=True)
    (fake_root / "LICENSE").write_text("GPL-3.0\n", encoding="utf-8")
    (fake_root / "packaging/windows-sys-LICENSE.txt").write_text("MIT\n", encoding="utf-8")
    (fake_root / "packaging/libffi-LICENSE.txt").write_text("MIT\n", encoding="utf-8")
    monkeypatch.setattr(package, "ROOT", fake_root)

    with pytest.raises(FileNotFoundError):
        package.copy_licenses(tmp_path / "licenses")
