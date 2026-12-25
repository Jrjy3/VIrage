"""Run documents, background load and exit codes, on fixed data."""

import io
import json
import queue
import re
from argparse import Namespace

import pytest

from virage import record

TRACK_SHA256 = "ab" * 32


def write_document(path, start, end, valid=True, fps=100.0, frames=800, note=(1, 1)):
    path.parent.mkdir(parents=True, exist_ok=True)
    index, count = note
    document = {
        "notes": [f"pass {index}/{count} of track t (track_sha256 {TRACK_SHA256}): t/p"],
        "valid": valid,
        "invalid_reason": None if valid else "camera left the route",
        "run": {"capture_start_qpc_ns": start, "capture_end_qpc_ns": end},
        "frames": frames,
        "duration_s": (end - start) / 1e9,
        "avg_fps": fps,
    }
    path.write_text(json.dumps(document), encoding="utf-8")


def passes(count):
    return {
        "track": {"sha256": TRACK_SHA256},
        "passes": [{"index": n, "status": "not_run"} for n in range(1, count + 1)],
    }


def test_run_documents_fill_the_passes_in_order(tmp_path):
    series = tmp_path / record.SESSION_DIR
    second = 1_000_000_000
    # Written out of order: pass folders sort by their number.
    late = series / "pass_02_b/run_01.json"
    write_document(late, 20 * second, 28 * second, fps=50.0, frames=400, note=(2, 2))
    write_document(series / "pass_01_a/run_01.json", 10 * second, 18 * second, note=(1, 2))
    report = passes(2)
    # Load above the limits only between the two passes: no pass is contaminated.
    record.read_documents(tmp_path, report, [{"qpc_ns": 19 * second, "overloaded": True}])
    first, second_pass = report["passes"]
    assert (first["status"], second_pass["status"]) == ("complete", "complete")
    assert first["document"] == f"{record.SESSION_DIR}/pass_01_a/run_01.json"
    assert second_pass["summary"]["avg_fps"] == 50.0
    assert report["capture_start_qpc_ns"] == 10 * second
    assert report["capture_end_qpc_ns"] == 28 * second
    assert report["summary"]["fps_mean"] == pytest.approx(1200 / 16)
    assert report["summary"]["fps_mean_of_passes"] == pytest.approx(75)


def test_load_inside_a_pass_contaminates_it(tmp_path):
    write_document(tmp_path / record.SESSION_DIR / "run_01.json", 100, 200)
    report = passes(1)
    record.read_documents(tmp_path, report, [{"qpc_ns": 150, "overloaded": True}])
    assert report["passes"][0]["status"] == "contaminated"
    # The window is half-open: a sample at its end belongs to what follows.
    report = passes(1)
    record.read_documents(tmp_path, report, [{"qpc_ns": 200, "overloaded": True}])
    assert report["passes"][0]["status"] == "complete"


def test_an_invalid_document_fails_its_pass(tmp_path):
    write_document(tmp_path / record.SESSION_DIR / "run_01.json", 100, 200, valid=False)
    report = passes(1)
    record.read_documents(tmp_path, report, [])
    assert report["passes"][0]["status"] == "failed"
    assert report["passes"][0]["invalid_reason"] == "camera left the route"


@pytest.mark.parametrize("note", [(2, 2), (1, 3)])
def test_a_document_of_another_pass_is_a_mismatch(tmp_path, note):
    # Pass 2 of the track in pass 1's place, or pass 1 of a track of three passes.
    write_document(tmp_path / record.SESSION_DIR / "pass_01_a/run_01.json", 1, 2, note=note)
    report = passes(2)
    record.read_documents(tmp_path, report, [])
    assert report["passes"][0]["status"] == "failed"
    assert "expected pass 1/2" in report["passes"][0]["mismatch"]


def test_a_document_without_a_track_note_is_a_mismatch(tmp_path):
    # The DLL flew its own default route instead of the track.
    path = tmp_path / record.SESSION_DIR / "run_01.json"
    write_document(path, 1, 2)
    document = json.loads(path.read_text(encoding="utf-8"))
    del document["notes"]
    path.write_text(json.dumps(document), encoding="utf-8")
    report = passes(1)
    record.read_documents(tmp_path, report, [])
    assert "no track pass" in report["passes"][0]["mismatch"]


def test_a_run_stopped_before_measuring_has_no_figures(tmp_path):
    # world_not_live and the like: no window, zero figures, not valid.
    series = tmp_path / record.SESSION_DIR
    write_document(series / "pass_01_a/run_01.json", 10, 20, note=(1, 2))
    path = series / "pass_02_b/run_01.json"
    write_document(path, 0, 0, valid=False, fps=0.0, frames=0, note=(2, 2))
    document = json.loads(path.read_text(encoding="utf-8"))
    document["run"] = {"capture_start_qpc_ns": None, "capture_end_qpc_ns": None}
    path.write_text(json.dumps(document), encoding="utf-8")
    report = passes(2)
    record.read_documents(tmp_path, report, [{"qpc_ns": 15, "overloaded": False}])
    first, second = report["passes"]
    assert second["status"] == "failed" and "summary" not in second
    assert report["capture_end_qpc_ns"] == 20
    assert "fps_mean_of_passes" not in report["summary"]


def test_no_documents_give_no_summary(tmp_path):
    report = passes(2)
    record.read_documents(tmp_path, report, [])
    assert "summary" not in report
    assert [entry["status"] for entry in report["passes"]] == ["not_run", "not_run"]


@pytest.mark.parametrize("schema", ["virage.idle.sample", "benchflight.idle.sample"])
@pytest.mark.parametrize(("gpu", "overloaded"), [(15, False), (25, True), (None, False)])
def test_background_load_keeps_virage_semantics(schema, gpu, overloaded):
    # One `VIrage-App check-idle --stream` line; the game is already left out.
    line = {
        "schema": schema,
        "background_cpu_pct": 5.0,
        "background_gpu_pct": gpu,
        "invalid_gpu_counters": 1,
        "gpu_status": "ok",
        "process_count": 200,
    }
    monitor = object.__new__(record.LoadMonitor)
    monitor.rows = queue.Queue()
    monitor.rows.put((123, json.dumps(line)))
    monitor.log_file = io.StringIO()
    limits = Namespace(max_background_cpu=15, max_background_gpu=20)
    entry = monitor.sample("session", limits)
    assert entry["overloaded"] is overloaded
    assert entry["qpc_ns"] == 123
    assert entry["background_cpu_percent"] == pytest.approx(5)
    assert entry["background_gpu_busiest_engine_percent"] == (gpu or 0)
    assert entry["invalid_gpu_counters"] == 1
    # Numbers only: no process name reaches load.jsonl.
    assert "top_cpu" not in entry and "top_gpu" not in entry
    assert json.loads(monitor.log_file.getvalue()) == entry


def test_the_game_is_excluded_by_restarting_the_stream(monkeypatch):
    started = []

    class Process:
        stdout = io.StringIO("")

        def __init__(self, command, **_):
            started.append(command)

        def poll(self):
            return 0

    monkeypatch.setattr(record.subprocess, "Popen", Process)
    monitor = record.LoadMonitor(io.StringIO(), None, "VIrage-App.exe")
    monitor.exclude(4242)
    assert started[0][:5] == ["VIrage-App.exe", "check-idle", "--stream", "--timeout", "0"]
    assert "--game-pid" not in started[0]
    assert started[1][-2:] == ["--game-pid", "4242"]
    # Each sample lists what it leaves out.
    monitor.rows = queue.Queue()
    monitor.rows.put((1, '{"background_cpu_pct": 0, "background_gpu_pct": 0}'))
    limits = Namespace(max_background_cpu=15, max_background_gpu=20)
    assert monitor.sample("session", limits)["game_pids"] == [4242]


def test_load_on_another_gpu_than_the_game_s_is_logged_not_judged():
    # A hybrid laptop: the compositor works on the display GPU, the game on the other.
    line = {
        "background_cpu_pct": 5.0,
        "background_gpu_pct": 3.0,
        "background_gpu_other_adapters_pct": 30.0,
        "render_adapter": "luid_0x00000000_0x000142db",
    }
    monitor = object.__new__(record.LoadMonitor)
    monitor.rows = queue.Queue()
    monitor.rows.put((123, json.dumps(line)))
    monitor.log_file = io.StringIO()
    entry = monitor.sample("session", Namespace(max_background_cpu=15, max_background_gpu=20))
    assert entry["overloaded"] is False
    assert entry["background_gpu_busiest_engine_percent"] == 3
    assert entry["background_gpu_other_adapters_percent"] == 30
    assert entry["render_adapter"] == "luid_0x00000000_0x000142db"


def test_windows_own_cpu_load_is_logged_not_judged():
    # Windows pages and compresses memory for the game and presents its frames: check-idle
    # left all of it out already.
    line = {
        "background_cpu_pct": 3.0,
        "windows_system_cpu_pct": 17.0,
        "windows_memory_compression_cpu_pct": 8.0,
        "windows_dwm_cpu_pct": 4.0,
    }
    monitor = object.__new__(record.LoadMonitor)
    monitor.rows = queue.Queue()
    monitor.rows.put((123, json.dumps(line)))
    monitor.log_file = io.StringIO()
    entry = monitor.sample("session", Namespace(max_background_cpu=15, max_background_gpu=20))
    assert entry["overloaded"] is False
    assert entry["background_cpu_percent"] == 3
    assert entry["windows_system_cpu_percent"] == 17
    assert entry["windows_memory_compression_cpu_percent"] == 8
    assert entry["windows_dwm_cpu_percent"] == 4


def test_slow_counters_are_awaited_once(monkeypatch):
    waits = []

    class Rows:
        def get(self, timeout):
            waits.append(timeout)
            if len(waits) == 3:
                raise queue.Empty
            return (1, '{"background_cpu_pct": 0, "background_gpu_pct": 0}')

    monitor = object.__new__(record.LoadMonitor)
    monitor.rows, monitor.log_file = Rows(), io.StringIO()
    limits = Namespace(max_background_cpu=15, max_background_gpu=20, idle_timeout=30)
    monitor.wait_for_idle(limits)
    with pytest.raises(record.RunFailure, match="stopped responding"):
        monitor.sample("session", limits)
    assert waits == [60, 12, 12]


def test_counters_get_longer_while_the_game_starts():
    waits = []

    class Rows:
        def get(self, timeout):
            waits.append(timeout)
            return (1, '{"background_cpu_pct": 0, "background_gpu_pct": 0}')

    monitor = object.__new__(record.LoadMonitor)
    monitor.rows, monitor.log_file = Rows(), io.StringIO()
    limits = Namespace(max_background_cpu=15, max_background_gpu=20)
    monitor.sample("startup", limits)
    monitor.sample("session", limits)
    assert waits == [300, 12]


def test_exit_codes_match_the_documentation():
    text = (record.ROOT / "docs/failures.md").read_text(encoding="utf-8")
    documented = {name: int(code) for code, name in re.findall(r"^\| (\d+) \| `(\w+)`", text, re.M)}
    # The one code documented by its status instead of a failure.code.
    assert documented | {"contaminated": 3} == record.EXIT_CODES
    for code, number in record.EXIT_CODES.items():
        assert record.exit_code({"status": "failed", "failure": {"code": code}}) == number
    assert record.exit_code({"status": "complete"}) == 0
    assert record.exit_code({"status": "contaminated"}) == 3
    assert record.exit_code({"status": "cancelled"}) == 4
