"""Build the release: virage.exe with its tools, the wheel, the sources and checksums."""

import argparse
import hashlib
import importlib.metadata
import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

from prepare_tools import prepare
from virage.track_config import read_track

ROOT = Path(__file__).resolve().parent


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def git(*arguments):
    return subprocess.check_output(["git", "-C", ROOT, *arguments], text=True, encoding="utf-8")


def fill(template, output, **values):
    text = (ROOT / "packaging" / template).read_text(encoding="utf-8")
    for name, value in values.items():
        text = text.replace(f"@{name}@", value)
    output.write_text(text, encoding="utf-8", newline="\r\n")


def copy_licenses(output):
    """Every license a binary distribution must carry. A missing one stops the build."""
    output.mkdir()
    files = {
        "VIrage": ROOT / "LICENSE",
        "Python": Path(sys.base_prefix) / "LICENSE.txt",
        # Compiled into virage.dll (Cargo.lock), MIT. Every Rust crate of virage.dll
        # and BenchFlightRunner.exe is also listed in THIRD_PARTY_LICENSES.txt (#104).
        "windows-sys": ROOT / "packaging/windows-sys-LICENSE.txt",
        # Compiled into BenchFlightRunner.exe (Cargo.lock): linked Rust crate notices.
        "THIRD_PARTY_LICENSES": ROOT / "THIRD_PARTY_LICENSES.txt",
    }
    [files["PyInstaller"]] = [
        file.locate()
        for file in importlib.metadata.files("pyinstaller")
        if file.name == "COPYING.txt"
    ]
    files["libffi"] = ROOT / "packaging/libffi-LICENSE.txt"
    for name, source in files.items():
        shutil.copyfile(source, output / f"{name}.txt")


def package_headless(work, version):
    """The headless BenchFlight.asi for port developers, built and checked (privacy, PE
    imports and exports) by tools/package.ps1 -Headless, as a zip of its own."""
    subprocess.run(
        ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass"]
        + ["-File", ROOT / "tools/package.ps1", "-Headless"],
        check=True,
        cwd=ROOT,
        # Started from PowerShell 7 (as on CI), Windows PowerShell would inherit its module
        # path and miss its own modules (Get-FileHash); without it, it builds its own.
        env={k: v for k, v in os.environ.items() if k.upper() != "PSMODULEPATH"},
    )
    [built] = (ROOT / "dist").glob("BenchFlight-*-headless")
    folder = work / f"virage-v{version}-headless-win-x64"
    shutil.move(built, folder)
    return folder


def package(output):
    version = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"][
        "version"
    ]
    name = f"virage-v{version}"
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output, prefix="package-") as temporary:
        work = Path(temporary)
        sources = work / f"{name}-source"
        sources.mkdir()
        prepare(work / "tools")
        shutil.rmtree(work / "tools" / "rust-target")
        subprocess.run(
            [sys.executable, "-m", "PyInstaller", "--onedir", "--console", "--noupx"]
            + ["--noconfirm", "--log-level", "WARN", "--name", "virage"]
            + ["--distpath", work / "dist", "--workpath", work / "build", "--specpath", work]
            # Optional modules the runner does without; they bring OpenSSL and others along.
            + [f"--exclude-module={module}" for module in ("_hashlib", "_ssl", "_bz2", "_lzma")]
            + [ROOT / "record.py"],
            check=True,
        )

        app = work / f"{name}-win-x64"
        (work / "dist/virage").rename(app)
        shutil.copytree(work / "tools", app / "tools")
        shutil.copytree(ROOT / "tracks", app / "tracks")
        # For port developers: the hand-off header and the title ranges the DLL writes.
        shutil.copytree(ROOT / "sdk", app / "sdk")
        fill("README.txt", app / "README.txt", VERSION=version)
        copy_licenses(app / "licenses")
        manifest = {
            "schema": 1,
            "version": version,
            "commit": git("rev-parse", "HEAD").strip(),
            "modified": bool(git("status", "--porcelain").strip()),
            "tracks": {
                path.stem: read_track(path)[0].track_sha256
                for path in sorted((app / "tracks").glob("*.toml"))
            },
            "files": {
                path.relative_to(app).as_posix(): digest(path)
                for path in sorted(app.rglob("*"))
                if path.is_file()
            },
        }
        (app / "manifest.json").write_text(
            json.dumps(manifest, indent=2) + "\n", encoding="utf-8", newline="\n"
        )

        # The wheel carries the same tools and licenses as the zip.
        subprocess.run(
            ["uv", "build", "--wheel", "--out-dir", work / "wheel", ROOT],
            env=os.environ | {"VIRAGE_BUNDLE": str(app)},
            check=True,
        )
        [wheel] = (work / "wheel").glob("*.whl")

        # The working files rather than a commit: what was built, whatever its state.
        listed = git("ls-files", "-z", "--cached", "--others", "--exclude-standard").split("\0")
        for file in filter(None, listed):
            if (ROOT / file).is_file():
                target = sources / "virage" / file
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(ROOT / file, target)
        fill("SOURCE.txt", sources / "README.txt", VERSION=version)

        headless = package_headless(work, version)
        archives = [
            Path(shutil.make_archive(output / folder.name, "zip", work, folder.name))
            for folder in (app, headless, sources)
        ]
        archives.append(Path(shutil.copy2(wheel, output)))
    (output / "SHA256SUMS").write_text(
        "".join(f"{digest(path)}  {path.name}\n" for path in archives),
        encoding="utf-8",
        newline="\n",
    )
    for path in archives:
        print(f"{path} ({path.stat().st_size / 1e6:.1f} MB)")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=Path("dist"))
    args = parser.parse_args()
    try:
        package(args.output.resolve())
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Packaging failed: {error}\n")
