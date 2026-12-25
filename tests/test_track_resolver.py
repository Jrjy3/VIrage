"""The Rust track resolver (VIrage-App resolve-track) agrees with track_config.py
on every shipped track: same passes, same settings, same track_sha256 (issue #36)."""

import json
import os
import subprocess
from pathlib import Path

import pytest

from virage.track_config import read_track

ROOT = Path(__file__).resolve().parents[1]
RUNNER_NAME = "VIrage-App.exe" if os.name == "nt" else "VIrage-App"


def find_runner():
    candidates = [os.environ.get("VIRAGE_RUNNER")]
    candidates += [ROOT / "target" / kind / RUNNER_NAME for kind in ("debug", "release")]
    return next((Path(c) for c in candidates if c and Path(c).is_file()), None)


RUNNER = find_runner()
TRACKS = sorted((ROOT / "tracks").rglob("*.toml"))
pytestmark = pytest.mark.skipif(RUNNER is None, reason="build virage-gui first")


def normalized(value):
    """Tuples as lists, numbers as floats: JSON and Python differ only there."""
    if isinstance(value, dict):
        return {key: normalized(item) for key, item in value.items()}
    if isinstance(value, list | tuple):
        return [normalized(item) for item in value]
    if isinstance(value, int | float) and not isinstance(value, bool):
        return float(value)
    return value


@pytest.mark.parametrize("track", TRACKS, ids=lambda p: p.relative_to(ROOT / "tracks").as_posix())
def test_rust_and_python_resolve_the_same_passes(track):
    output = subprocess.run(
        [RUNNER, "resolve-track", track, "--json"], capture_output=True, check=True, text=True
    ).stdout
    rust = json.loads(output)
    python = read_track(track)
    assert rust["schema_version"] == 1
    assert rust["track_sha256"] == python[0].track_sha256
    assert len(rust["passes"]) == len(python)
    for mine, theirs in zip(rust["passes"], python, strict=True):
        expected = vars(theirs) | {
            "part": getattr(theirs, "part", theirs.track),
            "part_sha256": getattr(theirs, "part_sha256", theirs.track_sha256),
        }
        expected.pop("scenario")
        assert normalized(mine) == normalized(expected), theirs.pass_name


def test_an_invalid_track_is_refused(tmp_path):
    bad = tmp_path / "bad.toml"
    bad.write_text('[route]\nstart = [0, 0, 1]\nend = [1, 0, 1]\n[[passes]]\nname = "a"\n')
    result = subprocess.run([RUNNER, "resolve-track", bad], capture_output=True, text=True)
    assert result.returncode == 2
    assert "more than 2 m apart" in result.stderr


def test_a_recorded_camera_path_resolves_the_same(tmp_path):
    # 10.5 s of samples: both round half to even, to 10 s.
    samples = ",\n".join(f"[{t / 2}, {t * 3.0}, 1.5, 20.0, -5.0, 90.0]" for t in range(22))
    track = tmp_path / "recorded.toml"
    track.write_text(
        f'[route]\nmotion = "actor"\n[path]\nsamples = [\n{samples}\n]\n'
        '[[passes]]\nname = "day"\nhour = 9\nhour_changes = [[4, 12]]\nvehicle_density = 0.5\n'
        "fov_deg = 20.5\n"
    )
    rust = json.loads(
        subprocess.run([RUNNER, "resolve-track", track], capture_output=True, check=True).stdout
    )
    [python] = read_track(track)
    expected = vars(python) | {"part": python.track, "part_sha256": python.track_sha256}
    expected.pop("scenario")
    assert normalized(rust["passes"][0]) == normalized(expected)
    assert rust["passes"][0]["seconds"] == 10
