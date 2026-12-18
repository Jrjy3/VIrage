"""Check a release as a player gets it: unpack the zip and install the wheel, then run
each against the fake port with only Windows on PATH.

python tests/check_package.py [dist]
"""

import hashlib
import json
import os
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

from check_tools import imports
from check_tools import main as check_tools

FAKE_PORT = Path(__file__).resolve().with_name("fake_port.py")
TRACK = """\
[route]
motion = "camera"
start = [100.0, 0.0, 10.0]
end = [140.0, 0.0, 10.0]

[[passes]]
name = "one"
seconds = 8
"""


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check_runner(work, virage, tools):
    """A whole run against the fake port, the built-in tracks and the tools' binaries."""
    work.mkdir(exist_ok=True)
    port, game = work / "port.cmd", work / "game/game.exe"
    port.write_text(f'@"{sys.executable}" "{FAKE_PORT}"\n', encoding="ascii")
    game.parent.mkdir()
    game.touch()
    (work / "track.toml").write_text(TRACK, encoding="utf-8")
    windows = Path(os.environ["SystemRoot"])
    path = [windows / "System32", windows / "System32/WindowsPowerShell/v1.0"]
    environment = {k: v for k, v in os.environ.items() if not k.upper().startswith("PYTHON")}
    environment.update(PATH=os.pathsep.join(map(str, path)), FAKE_PORT_MODE="packaged")
    command = [virage, "--executable", port, "--game", game]
    # The real load sampler runs, but a busy build machine must not fail the check.
    command += ["--track", "track.toml", "--max-background-cpu", "100"]
    command += ["--max-background-gpu", "100"]
    code = subprocess.run(command, cwd=work, env=environment, timeout=180).returncode
    [run] = (work / "runs").iterdir()
    report = json.loads((run / "run.json").read_text(encoding="utf-8"))
    errors = (run / "load.stderr.log").read_text(encoding="utf-8", errors="replace")
    assert code == 0, f"exit code {code}: {report.get('reason')}\n{errors}"
    assert report["status"] == "complete"
    assert report["build"]["virage_dll_sha256"] == digest(tools / "virage.dll")
    log = (run / "victory.log").read_text(encoding="utf-8")
    assert "inherited: '' []" in log, f"the game inherits PyInstaller settings: {log}"

    # The built-in tracks are found wherever it is started: past them, the game is missing.
    command = [virage, "--executable", "absent", "--game", "absent"]
    result = subprocess.run(
        [*command, "--track", "virage-reference"], cwd=work, env=environment, capture_output=True
    )
    assert result.returncode == 2
    assert b"pass 7/7 fast-drive" in result.stdout, result.stderr
    # In a process of its own: Windows cannot delete DLLs this one has loaded.
    subprocess.run([sys.executable, __file__, "--tools", tools], check=True)


def check_headless(dist):
    """The standalone headless DLL for port developers: complete, no UI imports, and an
    INI its runner accepts."""
    [archive] = dist.glob("virage-v*-headless-win-x64.zip")
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temporary:
        with zipfile.ZipFile(archive) as content:
            content.extractall(temporary)
        folder = Path(temporary) / archive.stem
        for line in (folder / "SHA256SUMS.txt").read_text(encoding="utf-8").splitlines():
            expected, name = line.split(maxsplit=1)
            assert digest(folder / name.lstrip("*")) == expected, f"{name}: bad checksum"
        needed = {name.lower() for name in imports((folder / "mods/BenchFlight.asi").read_bytes())}
        assert not needed & {"user32.dll", "gdi32.dll"}, f"headless DLL imports UI: {needed}"
        ini = folder / "mods/BenchFlight.ini"
        result = subprocess.run([folder / "BenchFlightRunner.exe", "check-ini", ini])
        assert result.returncode == 0, "the headless INI has warnings"
        assert list((folder / "mods/routes").glob("*.flight")), "no route in the headless zip"
        for track in ("virage-reference.toml", "zones/jason-house.toml"):
            assert (folder / "mods/tracks" / track).is_file(), (
                f"no tracks/{track} in the headless zip"
            )
        for name in ("virage.h", "virage-patched-ranges.txt"):
            assert (folder / "sdk" / name).is_file(), f"no sdk/{name} in the headless zip"
        assert (folder / "THIRD_PARTY_LICENSES.txt").is_file(), "missing THIRD_PARTY_LICENSES.txt"
    print(f"{archive.name}: OK")


def main(dist):
    for line in (dist / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
        expected, name = line.split("  ")
        assert digest(dist / name) == expected, f"{name} does not match SHA256SUMS"
    [archive] = [p for p in dist.glob("virage-v*-win-x64.zip") if "headless" not in p.name]
    check_headless(dist)
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temporary:
        # A folder with a space and an accent, as players have.
        work = Path(temporary).resolve() / "Jeux vidéo"
        with zipfile.ZipFile(archive) as content:
            content.extractall(work)
        app = work / archive.stem
        manifest = json.loads((app / "manifest.json").read_text(encoding="utf-8"))
        present = {p.relative_to(app).as_posix() for p in app.rglob("*") if p.is_file()}
        assert present == {*manifest["files"], "manifest.json"}, "files differ from the manifest"
        for name, expected in manifest["files"].items():
            assert digest(app / name) == expected, f"{name} does not match the manifest"

        check_runner(work, app / "virage.exe", app / "tools")
        for name in ("virage.h", "virage-patched-ranges.txt"):
            assert (app / "sdk" / name).is_file(), f"no sdk/{name} in the zip"

        # The wheel, installed in an environment of its own.
        [wheel] = dist.glob("*.whl")
        environment = Path(temporary) / "venv"
        python = environment / "Scripts/python.exe"
        subprocess.run(["uv", "venv", "--quiet", environment], check=True)
        subprocess.run(
            ["uv", "pip", "install", "--quiet", "--python", python, wheel.resolve()], check=True
        )
        package = environment / "Lib/site-packages/virage"
        check_runner(
            Path(temporary) / "wheel", environment / "Scripts/virage.exe", package / "tools"
        )
        for tool in ("virage.dll", "BenchFlightRunner.exe"):
            assert digest(package / "tools" / tool) == digest(app / "tools" / tool), tool
        for lic in ("windows-sys.txt", "THIRD_PARTY_LICENSES.txt"):
            assert (app / "licenses" / lic).is_file(), f"zip missing licenses/{lic}"
            assert (package / "licenses" / lic).is_file(), f"wheel missing licenses/{lic}"
            assert digest(package / "licenses" / lic) == digest(app / "licenses" / lic), lic
    print(f"{archive.name}, {wheel.name}: OK")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--tools"]:
        sys.exit(check_tools(Path(sys.argv[2])))
    main(Path(sys.argv[1] if len(sys.argv) > 1 else "dist"))
