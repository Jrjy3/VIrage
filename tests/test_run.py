"""Whole runs of record.py against a fake port: no game, no DLL."""

import json
import subprocess
import sys
import time
from itertools import pairwise
from pathlib import Path
from types import SimpleNamespace

import pytest

from virage import record

FAKE_PORT = Path(__file__).with_name("fake_port.py")


class FakeMonitor:
    """Background load as the test wants it, instead of the PC's own."""

    process = None
    overloaded = False
    interrupt = False

    def __init__(self, log_file, errors, runner):
        pass

    def wait_for_idle(self, args):
        pass

    def exclude(self, *pids):
        self.excluded = pids

    def sample(self, phase, args):
        if self.interrupt:
            raise KeyboardInterrupt
        time.sleep(0.02)
        return {"qpc_ns": time.perf_counter_ns(), "overloaded": self.overloaded}


@pytest.fixture
def launch(tmp_path, monkeypatch, write_track):
    """Run record.py's command line; returns its exit code and run.json."""
    # The fake port is a Python script and virage.dll a text file: nothing to load into it.
    monkeypatch.setattr("virage.record.inject", lambda pid, dll: None)
    files = {
        name: tmp_path / name
        for name in (
            "port/victory.exe",
            "game/game.exe",
            "tools/virage.dll",
            "tools/virage-scout.dll",
            "tools/BenchFlightRunner.exe",
            "title/7952987A/settings.ini",
            "title/7952987A/saves/slot/save.dat",
            "title/7952987A/saves/u/p/SettingsProfileSettings~1",
        )
    }
    for path in files.values():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("revision\npatch\n", encoding="utf-8")
    port = files["port/victory.exe"].resolve()
    real_popen = subprocess.Popen
    games = []
    environments = []
    commands = []

    def popen(command, **options):
        commands.append(command)
        environments.append(options.get("env") or {})
        games.append(real_popen([sys.executable, FAKE_PORT, *command[1:]], **options))
        return games[-1]

    def start(mode, *extra, executable=None):
        monkeypatch.setenv("FAKE_PORT_MODE", mode)
        arguments = {
            "--executable": executable or port,
            "--game": files["game/game.exe"],
            "--tools": tmp_path / "tools",
            "--runs": tmp_path / "runs",
            "--track": write_track(),
        }
        line = [str(part) for pair in arguments.items() for part in pair]
        monkeypatch.setattr(sys, "argv", ["record.py", *line, *extra])
        code = record.main()
        [report] = (tmp_path / "runs").glob("*/run.json")
        assert all(game.poll() is not None for game in games), "the game was left running"
        return code, json.loads(report.read_text(encoding="utf-8"))

    start.environments = environments
    start.commands = commands
    monkeypatch.setattr(record, "LoadMonitor", FakeMonitor)
    monkeypatch.setattr(record.subprocess, "Popen", popen)
    return start


def speed_up_timeouts(monkeypatch, factor):
    clock = SimpleNamespace(
        monotonic=lambda: time.monotonic() * factor,
        perf_counter_ns=time.perf_counter_ns,
        sleep=time.sleep,
    )
    monkeypatch.setattr(record, "time", clock)


def test_complete_run(launch):
    code, report = launch("complete")
    assert (code, report["status"]) == (0, "complete"), report.get("reason")
    assert [entry["status"] for entry in report["passes"]] == ["complete", "complete"]
    assert report["summary"]["fps_mean"] == pytest.approx(100)
    assert report["summary"]["fps_mean_of_passes"] == pytest.approx(100)
    assert len(report["track"]["sha256"]) == 64
    # One folder per pass, from the VIrage DLL's own series.
    assert [entry["document"] for entry in report["passes"]] == [
        f"{record.SESSION_DIR}/pass_01_one/run_01.json",
        f"{record.SESSION_DIR}/pass_02_two/run_01.json",
    ]


def test_title_settings_without_the_save(launch, tmp_path):
    code, report = launch("complete", "--title-settings", str(tmp_path / "title/7952987A"))
    assert (code, report["status"]) == (0, "complete"), report.get("reason")
    assert len(report["title_settings_sha256"]) == 64
    [environment] = launch.environments
    title = Path(environment["VICTORY_DATA_DIR"]) / "7952987A"
    # The settings come along, never the game save next to them.
    assert (title / "settings.ini").is_file()
    assert (title / "saves/u/p/SettingsProfileSettings~1").is_file()
    assert not (title / "saves/slot").exists()


def test_run_starts_directly_with_virage_dll(launch, monkeypatch):
    monkeypatch.setenv("VICTORY_KEYS_FILE", "left over from another session")
    code, report = launch("complete")
    assert (code, report["status"]) == (0, "complete"), report.get("reason")
    assert report["save_mode"] == "direct"
    assert len(report["boot_dll_sha256"]) == 64
    assert report["build"]["virage_dll_sha256"] == report["boot_dll_sha256"]
    assert report["frame_source"].startswith("VIrage DLL: native engine frames")
    [environment] = launch.environments
    run = Path(environment["BENCHMARK_RUN_DIR"])
    # The VIrage DLL alone, into an empty data folder of the run's own.
    assert environment["VICTORY_LOAD_DLLS"] == str(run / "virage.dll")
    assert environment["VICTORY_DATA_DIR"] == environment["KELVAROQ_DATA_DIR"] == str(run / "data")
    # It plays the whole track by itself and ends the game.
    # A copy of the track next to the DLL, which reads tracks only below its own folder.
    assert environment["BENCHFLIGHT_ROUTE"] == "virage-track/sample.toml"
    assert (run / "virage-track/sample.toml").is_file()
    assert environment["BENCHFLIGHT_SERIES_DIR"] == str(run / record.SESSION_DIR)
    assert environment["BENCHFLIGHT_AUTO"] == environment["BENCHFLIGHT_EXIT"] == "1"
    assert (environment["BENCHFLIGHT_RUNS"], environment["BENCHFLIGHT_WARMUP_RUNS"]) == ("1", "0")
    assert environment["BENCHFLIGHT_OVERLAY"] == "off"
    assert not any(key.startswith(("VIRAGE_", "BENCHMARK_P")) for key in environment)
    # No input of any kind reaches the game.
    assert environment["VICTORY_KEYS"] == environment["KELVAROQ_KEYS"] == ""
    assert "VICTORY_KEYS_FILE" not in environment and "KELVAROQ_KEYS_FILE" not in environment


def test_scout_opens_the_game_until_it_closes(launch, tmp_path):
    code, report = launch("scout", "--scout")
    assert (code, report["status"]) == (0, "complete"), report.get("reason")
    assert report["mode"] == "scout"
    [environment] = launch.environments
    run = Path(environment["BENCHMARK_RUN_DIR"])
    # The scout still runs on the DLL of v0.7.
    assert report["build"]["virage_dll_sha256"] == record.digest(
        tmp_path / "tools/virage-scout.dll"
    )
    assert "BENCHFLIGHT_ROUTE" not in environment
    assert environment["VIRAGE_SCOUT"] == "1" and environment["VIRAGE_FLIGHT"] == "0"
    assert environment["BENCHMARK_SCOUT_DIR"] == str(run / "scout")
    assert (run / "scout").is_dir()


def test_background_load_contaminates_the_run(launch, monkeypatch):
    monkeypatch.setattr(FakeMonitor, "overloaded", True)
    code, report = launch("loaded")
    assert (code, report["status"]) == (3, "contaminated"), report.get("reason")


@pytest.mark.parametrize(
    ("mode", "number", "name"),
    [
        ("crash", 13, "game_exited"),
        ("dll_invalid", 21, "run_invalid"),
        ("save_failed", 15, "save_failed"),
        ("no_frames", 18, "frame_data"),
        ("wrong_route", 17, "scenario_mismatch"),
    ],
)
def test_failed_run(launch, mode, number, name):
    code, report = launch(mode)
    assert (code, report["status"]) == (number, "failed"), report.get("reason")
    assert report["failure"]["code"] == name
    if mode == "dll_invalid":
        assert report["failure"]["game_exit_code"] == 21
    if mode == "crash":
        # What finished before the crash stays usable.
        assert report["failure"]["game_exit_code"] == 7
        assert report["failure"]["pass"] == 2
        assert [entry["status"] for entry in report["passes"]] == ["complete", "failed"]
        assert report["passes"][0]["summary"]["avg_fps"] == pytest.approx(100)


THREE_PASSES = """\
[route]
motion = "camera"
start = [100.0, 0.0, 10.0]
end = [140.0, 0.0, 10.0]

[[passes]]
name = "one"
seconds = 8

[[passes]]
name = "two"
seconds = 8

[[passes]]
name = "three"
seconds = 8
"""


@pytest.mark.parametrize(
    ("mode", "number", "name"), [("dll_invalid", 21, "run_invalid"), ("crash", 13, "game_exited")]
)
def test_the_failed_pass_is_the_one_named(launch, write_track, mode, number, name):
    # Pass 2 of 3 stops the track: pass 3 never started.
    code, report = launch(mode, "--track", str(write_track(THREE_PASSES, "three.toml")))
    assert (code, report["failure"]["code"]) == (number, name), report.get("reason")
    assert report["failure"]["pass"] == 2
    assert [entry["status"] for entry in report["passes"]] == ["complete", "failed", "not_run"]


def test_a_torn_document_keeps_the_crash_as_the_cause(launch):
    code, report = launch("torn_crash")
    assert (code, report["failure"]["code"]) == (13, "game_exited"), report.get("reason")
    # Pass 1's document was read; pass 2 is the one the game died in.
    assert report["failure"]["pass"] == 2
    assert [entry["status"] for entry in report["passes"]] == ["complete", "failed"]
    assert any("Cannot read the run documents" in e for e in report["cleanup_errors"])


def test_game_that_never_ends_after_the_last_pass(launch, monkeypatch):
    speed_up_timeouts(monkeypatch, 100)
    code, report = launch("hang_at_exit")
    assert (code, report["failure"]["code"]) == (12, "scenario_timeout"), report["reason"]
    assert "after the last pass" in report["reason"]


def test_pass_that_never_ends(launch, monkeypatch):
    speed_up_timeouts(monkeypatch, 100)
    code, report = launch("stall")
    assert (code, report["failure"]["code"]) == (12, "scenario_timeout"), report["reason"]
    assert [entry["status"] for entry in report["passes"]] == ["complete", "failed"]


def test_game_that_never_starts_the_flight(launch, monkeypatch):
    speed_up_timeouts(monkeypatch, 100)
    code, report = launch("silent", "--startup-timeout", "1")
    assert (code, report["failure"]["code"]) == (11, "startup_timeout"), report["reason"]


def test_interrupted_by_the_operator(launch, monkeypatch):
    monkeypatch.setattr(FakeMonitor, "interrupt", True)
    code, report = launch("silent")
    assert (code, report["status"]) == (4, "cancelled")


def test_default_port_settings(launch):
    code, report = launch("complete")
    assert code == 0, report.get("reason")
    [environment] = launch.environments
    assert environment["VICTORY_LOAD_DLLS"] == environment["KELVAROQ_LOAD_DLLS"]
    assert environment["VICTORY_DATA_DIR"] == environment["KELVAROQ_DATA_DIR"]
    assert report["launch"]["load_dlls_env"] == ["VICTORY_LOAD_DLLS", "KELVAROQ_LOAD_DLLS"]
    assert report["launch"]["env_prefix"] == ["VICTORY_", "KELVAROQ_"]
    assert environment["BENCHMARK_BOOT_FALLBACK"] == "1"


def test_other_port_variables(launch):
    code, report = launch("complete", "--load-dlls-env", "OTHER_DLLS", "--env-prefix", "OTHER_")
    assert code == 0, report.get("reason")
    [environment] = launch.environments
    assert [Path(dll).name for dll in environment["OTHER_DLLS"].split(";")] == ["virage.dll"]
    assert "VICTORY_LOAD_DLLS" not in environment and "KELVAROQ_LOAD_DLLS" not in environment
    assert environment["OTHER_DATA_DIR"] == environment["VICTORY_DATA_DIR"]
    assert "KELVAROQ_DATA_DIR" not in environment


@pytest.mark.parametrize(("mode", "number"), [("complete", 0), ("crash", 13)])
def test_mods_dir_holds_the_loader_for_the_run_only(launch, tmp_path, monkeypatch, mode, number):
    mods = tmp_path / "mods"
    mods.mkdir()
    (mods / "trainer.dll").write_text("theirs", encoding="utf-8")
    monkeypatch.setenv("FAKE_MODS_DIR_CHECK", str(mods / "virage.dll"))
    code, report = launch(mode, "--mods-dir", str(mods))
    assert code == number, report.get("reason")
    [environment] = launch.environments
    assert environment["BENCHMARK_BOOT_FALLBACK"] == "1"
    assert report["launch"]["mods_dir"] == {
        "path": str(mods.resolve()),
        "present": ["trainer.dll"],
        "added": ["virage.dll", "virage-track"],
    }
    assert sorted(path.name for path in mods.iterdir()) == ["trainer.dll"]
    assert (mods / "trainer.dll").read_text(encoding="utf-8") == "theirs"
    # The DLL's log comes along with the run.
    run = Path(environment["BENCHMARK_RUN_DIR"])
    assert (run / "BenchFlight/BenchFlight.log").is_file()


def test_mods_dir_left_over_loader_blocks_the_run(launch, tmp_path):
    mods = tmp_path / "mods"
    mods.mkdir()
    (mods / "virage.dll").write_text("old", encoding="utf-8")
    with pytest.raises(SystemExit) as stopped:
        launch("complete", "--mods-dir", str(mods))
    assert stopped.value.code == 2
    assert (mods / "virage.dll").read_text(encoding="utf-8") == "old"


def test_port_that_never_loads_the_hook(launch, monkeypatch):
    speed_up_timeouts(monkeypatch, 100)
    code, report = launch("no_hook")
    assert (code, report["failure"]["code"]) == (20, "hook_not_loaded"), report["reason"]


def test_unknown_track_is_a_usage_error():
    result = subprocess.run(
        [sys.executable, record.ROOT / "record.py", "--executable", "x", "--game", "x"]
        + ["--track", "no-such-track"],
        capture_output=True,
    )
    assert result.returncode == 2


def test_inject_loads_virage_dll_when_the_port_does_not(launch, monkeypatch, tmp_path):
    calls = []

    def inject(pid, dll):
        calls.append((pid, dll))
        (Path(dll).parent / "virage-loaded.txt").write_text("load-time thread\n")

    monkeypatch.setenv("FAKE_PORT_CALLS", "0")
    monkeypatch.setattr("virage.record.inject", inject)
    monkeypatch.setattr("virage.record.title_code_running", lambda pid, identity: True)
    code, report = launch("complete")
    assert code == 0, report.get("reason")
    [environment] = launch.environments
    # By default the runner loads virage.dll itself, the same file as in the port's list.
    assert environment["VICTORY_LOAD_DLLS"].endswith("virage.dll")
    assert environment["BENCHMARK_BOOT_FALLBACK"] == "1"
    assert report["launch"]["inject"] == "injected"
    [(pid, dll)] = calls
    assert pid > 0 and dll == environment["VICTORY_LOAD_DLLS"]


def test_no_inject_leaves_loading_to_the_port(launch, monkeypatch):
    calls = []
    monkeypatch.setattr("virage.record.inject", lambda pid, dll: calls.append(pid))
    code, report = launch("complete", "--no-inject")
    assert code == 0, report.get("reason")
    assert calls == [] and report["launch"]["inject"] is False


def test_port_that_loads_the_dll_is_not_injected(launch, monkeypatch):
    calls = []
    monkeypatch.setattr("virage.record.inject", lambda pid, dll: calls.append(pid))
    monkeypatch.setattr("virage.record.title_code_running", lambda pid, identity: False)
    code, report = launch("complete")
    assert code == 0, report.get("reason")
    assert calls == [] and report["launch"]["inject"] == "port"


def test_failed_injection_is_hook_not_loaded(launch, monkeypatch):
    def refuse(pid, dll):
        raise OSError("refused")

    monkeypatch.setenv("FAKE_PORT_CALLS", "0")
    monkeypatch.setattr("virage.record.inject", refuse)
    monkeypatch.setattr("virage.record.title_code_running", lambda pid, identity: True)
    code, report = launch("complete")
    assert report["failure"]["code"] == "hook_not_loaded"


# MiniXS support comes from Androtim's pull request #22.
def test_minixs_takes_larp_settings_and_the_run_command(launch, tmp_path, monkeypatch):
    minixs = (tmp_path / "port/MiniXS.exe").resolve()
    minixs.write_text("exe", encoding="utf-8")
    monkeypatch.setenv("LARP_INPUT_SCRIPT", "leftover.txt")
    code, report = launch("complete", executable=minixs)
    assert code == 0, report.get("reason")
    [command] = launch.commands
    [environment] = launch.environments
    assert command[:4] == [minixs, "run", (tmp_path / "game/game.exe").resolve(), "--execute"]
    assert report["launch"]["subcommand"] == "run"
    assert report["launch"]["env_prefix"] == ["LARP_", "VICTORY_"]
    assert environment["LARP_DATA_DIR"] == environment["VICTORY_DATA_DIR"]
    assert (environment["LARP_CONTROLS"], environment["LARP_KEYS"]) == ("keyboard", "")
    assert "LARP_INPUT_SCRIPT" not in environment


def test_minixs_play_command_and_its_log(launch, tmp_path, monkeypatch):
    minixs = (tmp_path / "port/MiniXS.exe").resolve()
    minixs.write_text("exe", encoding="utf-8")
    external_log = tmp_path / "logs/minixs-play.log"
    monkeypatch.setenv("FAKE_PORT_LOG_FILE", str(external_log))
    code, report = launch(
        "complete", "--arg=--res", "--arg=1080p", "--title-arg=-x", executable=minixs
    )
    assert code == 0, report.get("reason")
    [command] = launch.commands
    game = (tmp_path / "game/game.exe").resolve()
    assert command == [minixs, "play", game, "--res", "1080p", "--", "-x"]
    assert report["launch"]["port_log"] == external_log.name
    run = Path(launch.environments[0]["BENCHMARK_RUN_DIR"])
    assert (run / external_log.name).is_file()


def test_collector_contract(launch, tmp_path):
    """docs/collectors.md: the game inherits BENCHMARK_METRICS_DIR, every pass and the
    whole run get a half-open [capture_start_qpc_ns, capture_end_qpc_ns) window."""
    code, report = launch("complete")
    assert code == 0, report.get("reason")
    [run] = (tmp_path / "runs").glob("*/")
    environment = launch.environments[-1]
    assert Path(environment["BENCHMARK_METRICS_DIR"]) == run / "metrics"
    assert (run / "metrics").is_dir()
    assert report["metrics"] == {"schema": 1, "directory": "metrics", "clock": "qpc_ns"}
    windows = [(p["capture_start_qpc_ns"], p["capture_end_qpc_ns"]) for p in report["passes"]]
    assert all(start < end for start, end in windows)
    assert all(end <= start for (_, end), (start, _) in pairwise(windows))
    assert report["capture_start_qpc_ns"] == windows[0][0]
    assert report["capture_end_qpc_ns"] == windows[-1][1]


def test_xel_is_recognised_and_runs_without_execute():
    assert record.is_xel_port(Path("C:/XEL/xel.exe"))
    assert record.is_xel_port(Path("xel-0.4.exe")) and record.is_xel_port(Path("XEL_nightly.exe"))
    assert not record.is_xel_port(Path("victory.exe"))
    assert not record.is_xel_port(Path("xeleration.exe"))
    subcommand, command = record.build_port_command(
        Path("xel.exe"), Path("game.exe"), ["--fullscreen"], ["-title-arg"]
    )
    assert subcommand == "run"
    assert command == [Path("xel.exe"), "run", Path("game.exe"), "--fullscreen", "--", "-title-arg"]


def test_xel_run_sets_its_folders_and_stops_through_the_stop_file(launch, tmp_path):
    xel = tmp_path / "port/xel.exe"
    xel.write_text("xel\n", encoding="utf-8")
    code, report = launch("complete", "--cache", str(tmp_path / "dxil"), executable=xel)
    assert (code, report["status"]) == (0, "complete"), report.get("reason")
    [environment] = launch.environments
    [command] = launch.commands
    assert "--execute" not in command
    run = Path(environment["BENCHMARK_RUN_DIR"])
    assert environment["XEL_DATA_ROOT"] == str(run / "data")
    assert environment["XEL_STOP_FILE"] == str(run / "xel-stop")
    assert environment["XEL_DXIL_CACHE"] == str((tmp_path / "dxil").resolve())
    assert report["launch"]["port"] == "xel"
    # The VIrage DLL ended the game after the last pass: no stop file, nothing killed.
    assert not (run / "xel-stop").exists()
    assert "xel_ended_pids" not in report["launch"]


def test_xel_that_does_not_end_is_stopped_through_the_stop_file(launch, tmp_path, monkeypatch):
    speed_up_timeouts(monkeypatch, 20)
    xel = tmp_path / "port/xel.exe"
    xel.write_text("xel\n", encoding="utf-8")
    code, report = launch("hang_at_exit", executable=xel)
    assert report["failure"]["code"] == "scenario_timeout", report.get("reason")
    run = Path(launch.environments[0]["BENCHMARK_RUN_DIR"])
    # XEL ended the game itself after reading the stop file: nothing had to be killed.
    assert (run / "xel-stop").read_text(encoding="utf-8").strip()
    assert "xel: stop file read" in (run / "victory.log").read_text(encoding="utf-8")
    assert "xel_ended_pids" not in report["launch"]


def test_xel_profile_copies_prepared_pipelines_never_saves(launch, tmp_path):
    xel = tmp_path / "port/xel.exe"
    xel.write_text("xel\n", encoding="utf-8")
    title = tmp_path / "xel-data/7952987A"
    for name in ("pipeline-libraries/lib.bin", "cache/shaders.bin", "saves/slot/save.dat"):
        (title / name).parent.mkdir(parents=True, exist_ok=True)
        (title / name).write_bytes(b"data")
    code, report = launch("complete", "--xel-profile", str(title), executable=xel)
    assert (code, report["status"]) == (0, "complete"), report.get("reason")
    [environment] = launch.environments
    copied = Path(environment["XEL_DATA_ROOT"]) / "7952987A"
    assert (copied / "pipeline-libraries/lib.bin").is_file()
    assert (copied / "cache/shaders.bin").is_file()
    assert not (copied / "saves").exists()
    assert len(report["xel_profile_sha256"]) == 64


def test_xel_profile_is_refused_for_another_port(launch, tmp_path):
    title = tmp_path / "xel-data/7952987A"
    (title / "cache").mkdir(parents=True)
    with pytest.raises(SystemExit):
        launch("complete", "--xel-profile", str(title))
