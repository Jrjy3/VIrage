"""Tracks: the built-in ones load, invalid ones are refused, hashes stay put."""

import pytest
from conftest import PASSES, ROUTE

from virage.record import ROOT, TRACKS, pass_report
from virage.track_config import camera_path_csv, read_camera_path, read_track

BUILT_IN = sorted(TRACKS.rglob("*.toml"))

# Results are only comparable under the same hash. If this test fails because the
# reference changed on purpose, update the value and say in the release notes that
# earlier results cannot be compared.
REFERENCE_SHA256 = "8bb86e64be52d571f7046cf4dd6a2768a941fc51b1c5cd8e7c871d387b84d2e4"


@pytest.mark.parametrize("path", BUILT_IN, ids=lambda p: p.relative_to(ROOT).as_posix())
def test_built_in_track_loads(path):
    assert b"\r" not in path.read_bytes(), "CRLF changes track.sha256; see .gitattributes"
    assert read_track(path)


def test_reference_is_unchanged():
    passes = read_track(TRACKS / "virage-reference.toml")
    assert [p.part for p in passes] == [
        "abismo-key-road",
        "vice-city-downtown-1",
        "atlantic-coast",
        "port-gellhorn-road",
        "jason-house",
        "fast-drive",
        "fast-drive",
    ]
    assert [p.seconds for p in passes if p.part == "fast-drive"] == [206, 140]
    assert {p.flight_motion for p in passes} == {"camera"}
    assert {p.track_sha256 for p in passes} == {REFERENCE_SHA256}


def test_valid_track(write_track):
    passes = read_track(write_track())
    assert [(p.pass_name, p.seconds) for p in passes] == [("one", 8), ("two", 8)]


def test_speed_sets_the_duration(write_track):
    [entry] = read_track(write_track(ROUTE + '[[passes]]\nname = "one"\nspeed_mps = 4\n'))
    assert entry.seconds == 10


@pytest.mark.parametrize(
    ("text", "message"),
    [
        (ROUTE, "at least one"),
        (ROUTE + '[[passes]]\nname = "one"\nsecond = 8\n', "Unknown pass setting"),
        (ROUTE + '[[passes]]\nname = "one"\nseconds = 7\n', "seconds must be in"),
        (ROUTE + '[[passes]]\nname = "one"\nseconds = 8\nspeed_mps = 4\n', "choose either"),
        (ROUTE + '[[passes]]\nname = "one"\nhour = 24\n', "hour must be in"),
        (ROUTE + '[[passes]]\nname = "one"\nfov_deg = 9.9\n', "one.fov_deg must be in"),
        (ROUTE + PASSES.replace("two", "one"), "distinct"),
        (ROUTE.replace("camera", "boat") + PASSES, "route.motion"),
        (ROUTE.replace("140.0", "101.0") + PASSES, "more than 2 m"),
        (ROUTE + PASSES + '[environment]\nVICTORY_KEYS = "x"\n', "reserved"),
    ],
)
def test_invalid_track_is_refused(write_track, text, message):
    with pytest.raises(ValueError, match=message):
        read_track(write_track(text))


def test_composite_hash_covers_its_parts(write_track):
    write_track(name="zones/part.toml")
    top = write_track('[[include]]\ntrack = "zones/part"\npasses = ["two"]\n', "top.toml")
    [before] = read_track(top)
    assert (before.track, before.part, before.pass_name) == ("top", "part", "two")
    write_track(ROUTE.replace("140.0", "141.0") + PASSES, "zones/part.toml")
    [after] = read_track(top)
    assert after.track_sha256 != before.track_sha256


def test_track_cannot_include_itself(write_track):
    with pytest.raises(ValueError, match="includes itself"):
        read_track(write_track('[[include]]\ntrack = "sample"\n'))


def test_field_of_view_per_pass_and_by_override(write_track):
    zone = write_track(ROUTE + PASSES.replace('name = "two"', 'name = "two"\nfov_deg = 15'))
    one, two = read_track(zone)
    assert (one.flight_fov, two.flight_fov) == (None, 15)
    assert "fov_deg" not in pass_report(1, one)["route"]
    assert pass_report(2, two)["route"]["fov_deg"] == 15
    top = write_track(
        f'[override]\nfov_deg = 20.5\n[[include]]\ntrack = "{zone.stem}"\n', "top.toml"
    )
    assert [s.flight_fov for s in read_track(top)] == [20.5, 20.5]


def test_camera_path_round_trip():
    samples = [(0.0, 1.5, 2.0, 3.0, -6.0, 90.0), (0.1, 1.6, 2.1, 3.0, -6.0, 91.0)]
    assert read_camera_path(camera_path_csv(samples), "path") == samples


def test_speed_mps_on_a_stationary_path_is_refused(write_track):
    """Rust and Python agree: a pass that does not move cannot be given a speed."""
    text = (
        '[route]\nmotion = "camera"\n'
        '[[passes]]\nname = "a"\nspeed_mps = 0\n'
        "[path]\nsamples = [[0, 1, 2, 3, 0, 0], [5, 1, 2, 3, 0, 90]]\n"
    )
    with pytest.raises(ValueError, match="moves"):
        read_track(write_track(text))
