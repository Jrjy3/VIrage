"""Run a local benchmark and record raw frame data, load and external metrics."""

import argparse
import ctypes
import hashlib
import json
import math
import os
import queue
import re
import shutil
import subprocess
import sys
import threading
import time
import tomllib
from datetime import UTC, datetime
from itertools import pairwise
from pathlib import Path
from uuid import uuid4

from virage.inject import (
    inject,
    kill_process,
    pe_identity,
    process_alive,
    process_tree,
    title_code_running,
)
from virage.track_config import camera_path_csv, include_path, read_track

# True in virage.exe, the runner packaged with its own Python.
PACKAGED = getattr(sys, "frozen", False)


def find_root():
    """The folder with tracks/: next to virage.exe, in the
    installed package, or the checkout."""
    if PACKAGED:
        return Path(sys.executable).resolve().parent
    package = Path(__file__).resolve().parent
    return package if (package / "tracks").is_dir() else package.parent


ROOT = find_root()
# Releases come with the tools; in a checkout prepare_tools.py builds them.
DEFAULT_TOOLS = ROOT / "tools" if (ROOT / "tools/virage.dll").is_file() else Path("local/tools")
# Settings the runner gives the port, as VICTORY_<NAME> and KELVAROQ_<NAME>.
# What --title-settings copies into the run's data folder: the game's settings, and the
# profile's settings kept with the player's data (language, display...). No game save.
TITLE_SETTINGS = ("settings.ini", "storage/settings")
PROFILE_SETTINGS = "saves/*/*/SettingsProfileSettings~*"


def title_settings_files(root):
    """What --title-settings takes from `root`, as paths relative to it."""
    names = [Path(name) for name in TITLE_SETTINGS if (root / name).exists()]
    return names + sorted(path.relative_to(root) for path in root.glob(PROFILE_SETTINGS))


PORT_SETTINGS = ("GAME_DIR", "DATA_DIR", "CACHE_DIR", "KEYS", "KEYS_FILE")


# Victory and Kelvaroq read the DLL list and their settings under these names; other ports
# take --load-dlls-env, --env-prefix or --mods-dir (docs/usage.md, "Other ports").
DEFAULT_LOAD_DLLS_ENV = ("VICTORY_LOAD_DLLS", "KELVAROQ_LOAD_DLLS")
DEFAULT_ENV_PREFIXES = ("VICTORY_", "KELVAROQ_")
# MiniXS (larp) reads LARP_* settings and also has a `play` subcommand. Detection and the
# `play` command line come from Androtim's pull request #22.
LARP_LOAD_DLLS_ENV = ("LARP_LOAD_DLLS", "VICTORY_LOAD_DLLS")
LARP_ENV_PREFIXES = ("LARP_", "VICTORY_")
LARP_PLAY_FLAGS = frozenset(
    {
        "--res",
        "--dlss",
        "--framegen",
        "--framegen-ready",
        "--fg-type",
        "--fps",
        "--series-s",
        "--preload",
        "--set",
    }
)


# XEL (#89) runs the title in a child host process, also named xel.exe, of the one the
# runner starts: it reads its settings from the environment (XEL_DATA_ROOT, XEL_STOP_FILE,
# XEL_DXIL_CACHE), takes `run <game>` without --execute, and ends the game itself, after
# draining GPU work and writing its report, once the stop file has content.
XEL_STOP_GRACE_SECONDS = 60
# XEL may prepare shaders for a long time before the title's code runs: 3 h by default.
XEL_PREPARE_SECONDS = 3 * 3600
# What --xel-profile copies from a title folder: prepared pipelines, never saves.
XEL_PROFILE_FOLDERS = ("pipeline-libraries", "cache")


def is_xel_port(executable):
    """True for `xel.exe` and versioned variants (`xel-*`, `xel_*`)."""
    stem = executable.stem.lower()
    return stem == "xel" or stem.startswith(("xel-", "xel_"))


def is_larp_port(executable):
    """True for `MiniXS.exe` / `larp.exe` and versioned variants."""
    stem = executable.stem.lower()
    return stem in {"larp", "minixs"} or stem.startswith(("larp-", "larp_", "minixs-", "minixs_"))


def build_port_command(executable, game_exe, target_args, title_args):
    """Return `(subcommand, argv)` to start the port.

    MiniXS takes `play <game>` when `--arg=play` comes first or a play-only flag
    such as `--res` is given; XEL takes `run <game>`; every other port takes
    `run <game> --execute`.
    """
    args = list(target_args)
    if is_xel_port(executable):
        subcommand, command = "run", [executable, "run", game_exe, *args]
    elif is_larp_port(executable) and (
        (args and args[0] == "play") or any(a.split("=", 1)[0] in LARP_PLAY_FLAGS for a in args)
    ):
        if args and args[0] == "play":
            args = args[1:]
        subcommand, command = "play", [executable, "play", game_exe, *args]
    else:
        subcommand, command = "run", [executable, "run", game_exe, "--execute", *args]
    if title_args:
        command += ["--", *title_args]
    return subcommand, command


def port_log_path(victory_log):
    """Return the separate log `MiniXS.exe play` names on its console (`| Log: <path>`)."""
    try:
        text = victory_log.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    for line in text.splitlines():
        if match := re.search(r"(?:^|\|\s*)Log:\s+(.+\.log)\s*$", line.strip()):
            return Path(match.group(1).strip())
    return None


# virage.dll writes virage-loaded.txt in the run as soon as it loads: without it after this
# long, neither the runner nor the port loaded it.
HOOK_TIMEOUT_SECONDS = 90
TRACKS = ROOT / "tracks"

# Process exit codes and `run.json` `failure.code` values. Hosts rely on them:
# docs/failures.md is the contract, and a published number keeps its meaning.
EXIT_CODES = {
    "internal": 1,
    "usage": 2,
    "contaminated": 3,
    "cancelled": 4,
    "scenario_error": 10,
    "startup_timeout": 11,
    "scenario_timeout": 12,
    "game_exited": 13,
    "frames_stalled": 14,
    "save_failed": 15,
    "host_busy": 16,
    "scenario_mismatch": 17,
    "frame_data": 18,
    "tooling": 19,
    "hook_not_loaded": 20,
    "run_invalid": 21,
    "setup_failed": 22,
}
# Exit codes the in-game DLL ends the game with in harness mode.
GAME_EXIT_FAILURES = {
    EXIT_CODES["run_invalid"]: "run_invalid",
    EXIT_CODES["setup_failed"]: "setup_failed",
}


class RunFailure(RuntimeError):
    """A failure with a stable code; `details` are added to `run.json` `failure`."""

    def __init__(self, code, message, **details):
        super().__init__(message)
        self.failure = {"code": code, **details}


def exit_code(report):
    status = report["status"]
    if status == "complete":
        return 0
    if status == "failed":
        return EXIT_CODES[report.get("failure", {}).get("code", "internal")]
    return EXIT_CODES.get(status, EXIT_CODES["internal"])


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def tree_digest(root):
    entries = [
        (path.relative_to(root).as_posix(), digest(path))
        for path in sorted(root.rglob("*"))
        if path.is_file()
    ]
    if not entries:
        raise ValueError(f"Empty folder: {root}")
    return hashlib.sha256(json.dumps(entries).encode("utf-8")).hexdigest()


def save_report(path, report):
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    temporary.replace(path)


def check_file(path):
    resolved = path.resolve(strict=True)
    if not resolved.is_file():
        raise ValueError(f"Expected a file: {resolved}")
    return resolved


def terminate(process):
    if process and process.poll() is None:
        process.terminate()
        process.wait(timeout=10)


def stop_xel(game, stop_file, known):
    """Ask XEL to end the game (stop file), give it XEL_STOP_GRACE_SECONDS, then end what is
    left of its processes, the host included: ending the launcher alone leaves the host.
    Returns the PIDs that had to be ended."""
    pids = set(known)
    if game.poll() is None:
        pids.update(process_tree(game.pid))
    if game.poll() is None or any(process_alive(pid) for pid in pids):
        stop_file.write_text("stop\n", encoding="utf-8")
        deadline = time.monotonic() + XEL_STOP_GRACE_SECONDS
        while time.monotonic() < deadline and (
            game.poll() is None or any(process_alive(pid) for pid in pids)
        ):
            time.sleep(0.2)
    ended = sorted(pid for pid in pids - {game.pid} if process_alive(pid) and kill_process(pid))
    terminate(game)
    return ended


class SinglePort:
    """A port that runs the title in the process the runner started."""

    def __init__(self, game):
        self.game = game
        self.known = {game.pid}

    def pids(self):
        return [self.game.pid]

    def host(self):
        return self.game.pid


class XelPort:
    """XEL: the launcher, the host process the title runs in, and its shader workers."""

    def __init__(self, game):
        self.game = game
        self.host_pid = None
        self.known = {game.pid}

    def pids(self):
        if self.game.poll() is None:
            self.known.update(process_tree(self.game.pid))
        return sorted(self.known)

    def host(self):
        return self.host_pid or self.game.pid


def isolate_children():
    """Keep PyInstaller's own settings from the game: processes inherit its DLL search
    folder, so the game could load the packaged Python's DLLs instead of its own."""
    ctypes.windll.kernel32.SetDllDirectoryW(None)
    for name in [name for name in os.environ if name.upper().startswith("_PYI_")]:
        del os.environ[name]


class LoadMonitor:
    """Background CPU/GPU load from `BenchFlightRunner check-idle --stream`: native
    Win32/PDH counters that read numbers only, never a process name.

    The stream leaves out the PIDs it starts with, so it runs in two phases: the
    preflight samples the whole host, then `exclude` restarts it without the game."""

    # Windows can take long to start its counters the first time after a boot.
    FIRST_SAMPLE_SECONDS = 60
    SAMPLE_SECONDS = 12
    INTERVAL_MS = 1000
    started = False

    def __init__(self, log_file, errors, runner):
        self.log_file = log_file
        self.errors = errors
        self.runner = runner
        self.start()

    def start(self, *exclude):
        # --timeout 0: the stream runs until it is stopped (its default ends it after 30 s).
        command = [self.runner, "check-idle", "--stream", "--timeout", "0"]
        command += ["--interval-ms", str(self.INTERVAL_MS)]
        for pid in exclude:
            command += ["--exclude-pid", str(pid)]
        self.process = subprocess.Popen(
            command,
            stdout=subprocess.PIPE,
            stderr=self.errors,
            encoding="utf-8",
            errors="replace",
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        self.rows = queue.Queue()
        threading.Thread(target=self.read, args=(self.process, self.rows), daemon=True).start()

    def exclude(self, *pids):
        """Restart the stream so `pids` (the game) count in no total from now on."""
        terminate(self.process)
        self.start(*pids)

    @staticmethod
    def read(process, rows):
        with process.stdout as output:
            for row in output:
                rows.put((time.perf_counter_ns(), row))
        rows.put(None)

    def sample(self, phase, args):
        try:
            received = self.rows.get(
                timeout=self.SAMPLE_SECONDS if self.started else self.FIRST_SAMPLE_SECONDS
            )
        except queue.Empty as error:
            raise RunFailure("tooling", "Windows load counters stopped responding") from error
        if received is None:
            raise RunFailure("tooling", "Windows load counters unavailable; see load.stderr.log")
        self.started = True
        timestamp, line = received
        data = json.loads(line)
        cpu = data["background_cpu_pct"]
        # None when the GPU counters are missing; gpu_status then says why.
        gpu = data.get("background_gpu_pct") or 0
        overloaded = cpu > args.max_background_cpu or gpu > args.max_background_gpu
        entry = {
            "qpc_ns": timestamp,
            "phase": phase,
            "overloaded": overloaded,
            "background_cpu_percent": cpu,
            "background_gpu_busiest_engine_percent": gpu,
            "invalid_gpu_counters": data.get("invalid_gpu_counters", 0),
            "gpu_status": data.get("gpu_status"),
            "vram_other_mib": data.get("vram_other_mib"),
            "ram_other_mib": data.get("ram_other_mib"),
            "process_count": data.get("process_count"),
        }
        self.log_file.write(json.dumps(entry) + "\n")
        self.log_file.flush()
        return entry

    def wait_for_idle(self, args):
        deadline = None
        quiet = 0
        while deadline is None or time.monotonic() < deadline:
            entry = self.sample("preflight", args)
            if deadline is None:
                # Starting the counters does not count as waiting for the PC to be idle.
                deadline = time.monotonic() + args.idle_timeout
            quiet = 0 if entry["overloaded"] else quiet + 1
            if quiet >= 2:
                return
        raise RunFailure("host_busy", "Background CPU/GPU load stayed above limits; see load.jsonl")


FLIGHT_WEATHER = {"sunny": 0x614A1F91, "overcast": 0xBB898D2D, "fog": 0xD61BDE01}
# Longest a pass may take to reach its start and warm up after the previous one ends.
PASS_TRANSITION_SECONDS = 90
# Typical times outside the flights, for the announced duration only: measured on one
# PC at about 30 s to reach the world and 21 s to reach and warm up each pass.
TYPICAL_LOAD_SECONDS = 30
TYPICAL_PASS_SETUP_SECONDS = 21


def expected_duration(passes):
    """What to tell the user before the game starts."""
    flights = sum(settings.seconds for settings in passes)
    total = flights + TYPICAL_LOAD_SECONDS + TYPICAL_PASS_SETUP_SECONDS * len(passes)
    return (
        f"Expected duration: about {max(1, round(total / 60))} min, "
        f"of which {flights // 60} min {flights % 60:02d} s of measured flight"
    )


class SaveWatch:
    """Notices when Victory fails to write a game save.

    The game then shows a "save failed" screen that waits for a button and
    covers the scene, so frames measured from then on are not the flight.
    """

    MARKER = b"xgamesave: game save dir="

    def __init__(self, log):
        self.log = log
        self.offset = 0
        self.rest = b""

    def failure(self):
        try:
            with self.log.open("rb") as file:
                file.seek(self.offset)
                data = self.rest + file.read()
        except OSError:
            return None
        self.offset += len(data) - len(self.rest)
        lines = data.split(b"\n")
        self.rest = lines.pop()
        for line in lines:
            if self.MARKER in line:
                return line[line.index(self.MARKER) :].decode("utf-8", "replace").strip()
        return None


# The series folder the VIrage DLL writes the run documents into, inside the run.
SESSION_DIR = "virage"
# The copy of the track the DLL reads, next to the DLL.
TRACK_COPY = "virage-track"
# The folder of the DLL's log, next to the DLL.
DLL_LOG_DIR = "BenchFlight"
# The note a track's run document carries: which pass of which track it measured.
PASS_NOTE = re.compile(
    r"pass (?P<index>\d+)/(?P<count>\d+) of track .* \(track_sha256 (?P<sha256>[0-9a-f]{64})\)"
)
# Run document values copied into each pass's summary in run.json.
SUMMARY_FIELDS = (
    "frames",
    "duration_s",
    "avg_fps",
    "low_1pct_avg_fps",
    "low_0_1pct_avg_fps",
    "p50_ms",
    "p95_ms",
    "p99_ms",
    "p99_9_ms",
    "hitches_50ms",
    "hitches_100ms",
    "hitches_250ms",
)


def track_files(track):
    """The track and every track it includes, as absolute paths."""
    files, pending = [], [track.resolve()]
    while pending:
        path = pending.pop()
        if path in files:
            continue
        files.append(path)
        source = tomllib.loads(path.read_text(encoding="utf-8"))
        for entry in source.get("include", []):
            pending.append(include_path(path, entry.get("track")))
    return files


def copy_track(track, folder):
    """Copy the track and what it includes into `folder`, keeping their relative places:
    the VIrage DLL reads a track only below its own folder. Returns the copy of `track`."""
    files = track_files(track)
    base = Path(os.path.commonpath([file.parent for file in files]))
    for file in files:
        target = folder / file.relative_to(base)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(file, target)
    return folder / track.resolve().relative_to(base)


def run_documents(series):
    """The run documents the VIrage DLL wrote, in pass order: one folder per pass when the
    track has several, the series folder itself when it has one."""
    if not series.is_dir():
        return []
    return sorted(series.glob("pass_*/run_*.json")) or sorted(series.glob("run_*.json"))


def wait_for_session(game, run, args, passes, monitor, report, port=None):
    """Follow the game until the VIrage DLL ends it after the last pass; returns the
    background load samples taken meanwhile.

    `port` gives the port's processes (XEL: a launcher, a host and shader workers); by
    default, the process the runner started.
    """
    port = port or SinglePort(game)
    excluded = {game.pid}
    series = run / SESSION_DIR
    samples = []
    saves = SaveWatch(run / "victory.log")
    hook_deadline = time.monotonic() + HOOK_TIMEOUT_SECONDS
    # The first pass may wait for the game to load; each next one, for the previous.
    deadline = time.monotonic() + args.startup_timeout
    seen = 0
    while True:
        if hook_deadline and (run / "virage-loaded.txt").is_file():
            hook_deadline = None
        elif hook_deadline and time.monotonic() >= hook_deadline and game.poll() is None:
            raise RunFailure(
                "hook_not_loaded",
                f"the VIrage DLL did not load into the port: no virage-loaded.txt after "
                f"{HOOK_TIMEOUT_SECONDS} s. If the port loads DLLs from a mods folder, pass "
                "--mods-dir; if it reads a DLL list from another variable, pass "
                "--load-dlls-env.",
            )
        exited = game.poll() is not None
        documents = run_documents(series)
        for index in range(seen + 1, len(documents) + 1):
            print(f"Pass {index}/{len(passes)} recorded", flush=True)
            report["status"] = "recording"
        if len(documents) > seen:
            seen = len(documents)
            deadline = time.monotonic()
        budget = PASS_TRANSITION_SECONDS
        if seen < len(passes):
            budget += passes[seen].seconds
        if time.monotonic() >= deadline + budget and not exited:
            waiting = (
                f"pass {seen + 1} of {len(passes)}"
                if seen < len(passes)
                else "the game to end after the last pass"
            )
            raise RunFailure(
                "scenario_timeout" if seen else "startup_timeout",
                f"Timed out waiting for {waiting}; see {SESSION_DIR}/ and victory.log",
            )
        if exited:
            if game.returncode == 0:
                return samples
            if code := GAME_EXIT_FAILURES.get(game.returncode):
                raise RunFailure(
                    code,
                    f"the VIrage DLL ended the run with {code} ({game.returncode})",
                    game_exit_code=game.returncode,
                )
            raise RunFailure(
                "game_exited",
                f"The game exited during the run ({game.returncode})",
                game_exit_code=game.returncode,
            )
        if failure := saves.failure():
            report["save_failure"] = failure
            raise RunFailure(
                "save_failed",
                "Victory could not write a game save; the game's save-failed screen "
                f"blocks the run ({failure[:160]}). See docs/troubleshooting.md",
            )
        pids = port.pids()
        if set(pids) != excluded:
            # XEL starts its host and shader workers after the launcher: none of them is
            # background load.
            monitor.exclude(*pids)
            excluded = set(pids)
        samples.append(monitor.sample("session" if seen else "startup", args))


def document_pass(document):
    """(pass, passes, track SHA-256) from the pass note the VIrage DLL writes in a track's
    run documents, or None when the document is not from a track."""
    for note in document.get("notes") or []:
        if match := PASS_NOTE.match(note):
            return int(match["index"]), int(match["count"]), match["sha256"]
    return None


def read_documents(run, report, samples):
    """Fill each pass of `report` from its run document: window, summary and status. A pass
    with background load in its window is contaminated; one whose document is not that pass
    of the track fails with `mismatch`."""
    count = len(report["passes"])
    for entry, path in zip(report["passes"], run_documents(run / SESSION_DIR), strict=False):
        document = json.loads(path.read_text(encoding="utf-8"))
        expected = (entry["index"], count, report["track"]["sha256"])
        if (found := document_pass(document)) != expected:
            entry.update(
                status="failed",
                document=path.relative_to(run).as_posix(),
                mismatch=f"expected pass {expected[0]}/{count} of track sha256 {expected[2]}, "
                f"the run document has {found or 'no track pass'}",
            )
            continue
        window = document["run"]
        begin, end = window["capture_start_qpc_ns"], window["capture_end_qpc_ns"]
        entry.update(
            document=path.relative_to(run).as_posix(),
            capture_start_qpc_ns=begin,
            capture_end_qpc_ns=end,
            summary={name: document.get(name) for name in SUMMARY_FIELDS},
        )
        if not document.get("valid") or begin is None or end is None:
            # A run stopped before its measurement has no window and its figures are zero.
            del entry["summary"]
            entry.update(
                status="failed",
                invalid_reason=document.get("invalid_reason") or "no measurement window",
            )
            continue
        disturbed = any(
            sample.get("overloaded") and begin <= sample["qpc_ns"] < end for sample in samples
        )
        entry["status"] = "contaminated" if disturbed else "complete"
    finished = [entry for entry in report["passes"] if "summary" in entry]
    if not finished:
        return
    report["capture_start_qpc_ns"] = finished[0]["capture_start_qpc_ns"]
    report["capture_end_qpc_ns"] = finished[-1]["capture_end_qpc_ns"]
    frames = sum(entry["summary"]["frames"] or 0 for entry in finished)
    seconds = sum(entry["summary"]["duration_s"] or 0 for entry in finished)
    summary = {"frames": frames, "duration_s": seconds}
    if seconds:
        summary["fps_mean"] = frames / seconds
    if len(finished) == len(report["passes"]):
        # Every pass counts the same, however many frames it rendered; only when every
        # pass has valid figures.
        summary["fps_mean_of_passes"] = sum(
            entry["summary"]["avg_fps"] or 0 for entry in finished
        ) / len(finished)
    report["summary"] = summary


def inject_when_needed(game, run, dll, game_exe, port=None, wait=HOOK_TIMEOUT_SECONDS):
    """Loads virage.dll into the port unless the port loads it itself; returns how it got in.

    A port that loads it from its DLL list calls it once the title is mapped and before the
    title's code runs (virage-loaded.txt appears). So the runner waits for one of the two:
    that call, or a thread running the title's code, and only injects in the second case.
    Injecting earlier, before the port set the title up, crashed the game deep in a full
    bench (a stack overflow in the fast drive), while the port's own load did not.
    """
    with game_exe.open("rb") as file:
        identity = pe_identity(file.read(0x1000))
    marker = run / "virage-loaded.txt"
    deadline = time.monotonic() + wait
    while time.monotonic() < deadline and game.poll() is None:
        if marker.exists():
            return "port"
        # XEL: the title runs in a child host process; any other port: in `game` itself.
        for pid in port.pids() if isinstance(port, XelPort) else [game.pid]:
            if title_code_running(pid, identity):
                if marker.exists():
                    return "port"
                try:
                    inject(pid, str(dll))
                except OSError as error:
                    raise RunFailure("hook_not_loaded", str(error)) from error
                if isinstance(port, XelPort):
                    port.host_pid = pid
                return "injected"
        time.sleep(0.02 if not isinstance(port, XelPort) else 0.5)
    # The game may also end before this loop looks again: the port loaded the DLL then too.
    return "port" if marker.exists() else "none"


def wait_for_scout(game, run):
    """The route scout: the game stays open until the player closes it."""
    print(
        "Scout: in the game, F9 marks the player's position, M records the camera, N drives; "
        f"lines added to commands.txt place the player. Files: {run / 'scout'}. "
        "Close the game to finish.",
        flush=True,
    )
    deadline = time.monotonic() + HOOK_TIMEOUT_SECONDS
    while game.poll() is None:
        if deadline and (run / "virage-loaded.txt").is_file():
            deadline = None
        elif deadline and time.monotonic() >= deadline:
            raise RunFailure(
                "hook_not_loaded",
                f"virage.dll did not load into the port: no virage-loaded.txt after "
                f"{HOOK_TIMEOUT_SECONDS} s.",
            )
        time.sleep(1)


def run_wpr(instance, *arguments, timeout):
    executable = Path(os.environ["SystemRoot"]) / "System32" / "wpr.exe"
    result = subprocess.run(
        [executable, *arguments, "-instancename", instance],
        capture_output=True,
        text=True,
        errors="replace",
        timeout=timeout,
        creationflags=subprocess.CREATE_NEW_PROCESS_GROUP,
    )
    if result.returncode:
        detail = (result.stdout + result.stderr).strip()
        raise RuntimeError(f"WPR {arguments[0]} failed: {detail or result.returncode}")


def pass_report(index, settings):
    """What run.json says about one pass before it runs."""
    points = [settings.flight_start, *settings.flight_via, settings.flight_end]
    length = sum(math.dist(a, b) for a, b in pairwise(points))
    if settings.flight_path is not None:
        samples = settings.flight_path
        length = sum(math.dist(a[1:4], b[1:4]) for a, b in pairwise(samples))
    route = {
        "start": settings.flight_start,
        "end": settings.flight_end,
        "hour": settings.flight_hour,
        "step_ms": settings.flight_step_ms,
        "motion": settings.flight_motion,
        "target_speed_mps": length / settings.seconds,
    }
    for setting in ("via", "hour_after_half", "weather", "weather_after_half"):
        value = getattr(settings, f"flight_{setting}")
        if value is not None:
            route[setting] = value
    if settings.flight_hour_changes:
        route["hour_changes"] = [list(change) for change in settings.flight_hour_changes]
    if settings.requested_speed_mps is not None:
        route["requested_speed_mps"] = settings.requested_speed_mps
    if settings.densities:
        route.update(settings.densities)
    if settings.flight_motion == "camera":
        route.update(route_tolerance_m=6, checkpoint_tolerance_m=2)
    if settings.flight_path is not None:
        route["path"] = {
            "sha256": hashlib.sha256(camera_path_csv(samples)).hexdigest(),
            "samples": len(samples),
        }
    entry = {
        "index": index,
        "name": settings.pass_name,
        "id": "camera-path-v1"
        if settings.flight_path is not None
        else {"camera": "camera-flyover-v1"}.get(settings.flight_motion, "flyover-v4"),
        "requested_seconds": settings.seconds,
        "route": route,
    }
    if hasattr(settings, "part"):
        entry.update(part=settings.part, part_sha256=settings.part_sha256)
    if settings.camera_nudge_s:
        entry["camera_nudge_s"] = settings.camera_nudge_s
    if settings.flight_trace:
        entry["trace"] = True
    entry.update(status="not_run", events=[])
    return entry


def pass_environment(index, settings, run):
    """The plugin's settings for pass `index`, as BENCHMARK_P<index>_<NAME>. A camera
    path from the track is written to `run` for the plugin to read."""
    values = {
        "SCENARIO_SECONDS": settings.seconds,
        "FLIGHT_START": " ".join(map(str, settings.flight_start)),
        "FLIGHT_END": " ".join(map(str, settings.flight_end)),
        "FLIGHT_TRACE": int(bool(settings.flight_trace)),
        # The plugin still has stationary, from-spawn and game-input routes; tracks keep them off.
        "FLIGHT_STATIONARY": 0,
        "FLIGHT_FROM_SPAWN": 0,
        "FLIGHT_INPUT": 0,
        "FLIGHT_INPUT_REPOSITION": 0,
        "FLIGHT_SMOOTH": int(settings.flight_motion in {"smooth", "camera"}),
        "FLIGHT_ACTOR": 0,
        "FLIGHT_CAMERA": int(settings.flight_motion == "camera"),
        "FLIGHT_HOUR": settings.flight_hour,
        "FLIGHT_HOUR_AFTER_HALF": (
            settings.flight_hour
            if settings.flight_hour_after_half is None
            else settings.flight_hour_after_half
        ),
        "FLIGHT_WEATHER": FLIGHT_WEATHER.get(settings.flight_weather, 0),
        "FLIGHT_WEATHER_AFTER_HALF": FLIGHT_WEATHER.get(settings.flight_weather_after_half, 0),
        "FLIGHT_STEP_MS": settings.flight_step_ms,
    }
    if settings.flight_hour_changes:
        values["FLIGHT_HOUR_CHANGES"] = ";".join(
            f"{round(at * 1000)}:{hour}" for at, hour in settings.flight_hour_changes
        )
    if settings.flight_path is not None:
        path_file = run / f"p{index}-path.csv"
        path_file.write_bytes(camera_path_csv(settings.flight_path))
        values["FLIGHT_PATH"] = str(path_file)
    if settings.flight_via:
        values["FLIGHT_VIA"] = ";".join(" ".join(map(str, point)) for point in settings.flight_via)
    for name in ("pedestrian_density", "vehicle_density"):
        if name in settings.densities:
            values[f"FLIGHT_{name.upper()}"] = round(settings.densities[name] * 1000)
    return {f"BENCHMARK_P{index}_{key}": str(value) for key, value in values.items()}


def add_loader(dll, mods_dir, report):
    """Puts virage.dll in the port's mods folder for this run; nothing else changes."""
    # The track copy is the runner's own: a leftover one stops the run before this.
    present = sorted(path.name for path in mods_dir.iterdir() if path.name != TRACK_COPY)
    target = mods_dir / "virage.dll"
    report["launch"]["mods_dir"] = {"path": str(mods_dir), "present": present, "added": []}
    if present:
        print(
            f"Warning: {mods_dir} also holds {', '.join(present)}; other mods (a trainer, an "
            "overlay) load in the game too and may change the measurement.",
            file=sys.stderr,
            flush=True,
        )
    shutil.copy2(dll, target)
    report["launch"]["mods_dir"]["added"].append(target.name)


def remove_loader(mods_dir, added, report):
    for name in added:
        try:
            if (mods_dir / name).is_dir():
                shutil.rmtree(mods_dir / name)
            else:
                (mods_dir / name).unlink(missing_ok=True)
        except OSError as error:
            message = f"Cannot remove {mods_dir / name}: {error}"
            report.setdefault("cleanup_errors", []).append(message)
            print(message, file=sys.stderr, flush=True)


def record(args, passes):
    """Launch the game once and run every pass of the track in it, in order."""
    executable = check_file(args.executable)
    game_exe = check_file(args.game)
    executable_digest = digest(executable)
    # The game is always started with no save, straight into the world, by the VIrage DLL,
    # which then flies the track and writes a run document per pass. The route scout still
    # comes from the DLL of v0.7 until the unified DLL records routes too (#45).
    boot_dll = check_file(
        args.tools.resolve() / ("virage-scout.dll" if args.scout else "virage.dll")
    )
    runner = check_file(args.tools.resolve() / "BenchFlightRunner.exe")
    build = {
        "executable_sha256": executable_digest,
        "victory_sha256": executable_digest,
        "virage_dll_sha256": digest(boot_dll),
    }
    title_settings = args.title_settings.resolve(strict=True) if args.title_settings else None
    if title_settings and not title_settings_files(title_settings):
        raise ValueError(f"--title-settings: no game or profile settings in {title_settings}")
    larp_port = is_larp_port(executable)
    xel_port = is_xel_port(executable)
    xel_profile = args.xel_profile.resolve(strict=True) if args.xel_profile else None
    if xel_profile and not xel_port:
        raise ValueError("--xel-profile: only for XEL (xel.exe)")
    if xel_profile and not any((xel_profile / name).is_dir() for name in XEL_PROFILE_FOLDERS):
        raise ValueError(
            f"--xel-profile: no {' or '.join(XEL_PROFILE_FOLDERS)} folder in {xel_profile}"
        )
    load_dlls_env = args.load_dlls_env or list(
        LARP_LOAD_DLLS_ENV if larp_port else DEFAULT_LOAD_DLLS_ENV
    )
    env_prefixes = args.env_prefix or list(LARP_ENV_PREFIXES if larp_port else DEFAULT_ENV_PREFIXES)
    subcommand, command = build_port_command(executable, game_exe, args.target_arg, args.title_arg)
    mods_dir = args.mods_dir.resolve(strict=True) if args.mods_dir else None
    if mods_dir and not mods_dir.is_dir():
        raise ValueError(f"--mods-dir: not a folder: {mods_dir}")
    if mods_dir and (
        left := sorted(
            p.name for p in [*mods_dir.glob("virage*.dll"), *mods_dir.glob("virage-track")]
        )
    ):
        raise ValueError(
            f"--mods-dir: {', '.join(left)} left by an earlier run in {mods_dir}; "
            "delete it, with the port closed, then start again"
        )
    output = args.runs.resolve()
    for source in (path for path in (game_exe.parent, title_settings) if path):
        if output.is_relative_to(source):
            raise ValueError(
                "The runs directory must be outside the original game and title data folders"
            )
    first = passes[0]
    run = output / (datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ-") + uuid4().hex[:8])
    run.mkdir(parents=True)
    metrics_dir = run / "metrics"
    metrics_dir.mkdir()
    print(f"Run: {run}", flush=True)
    report = {
        "schema": 3,
        "id": run.name,
        "status": "starting",
        "requested_seconds": sum(settings.seconds for settings in passes),
        "build": build,
        "limits": {
            "background_cpu_percent": args.max_background_cpu,
            "background_gpu_engine_percent": args.max_background_gpu,
        },
        "frame_source": "VIrage DLL: native engine frames at camManager::CommitRenderedFrame, "
        "frame generation excluded; see each pass's run document",
        "launch": {
            "launcher": "victory",
            "args": args.target_arg,
            "victory_args": args.target_arg,
            "title_args": args.title_arg,
            "environment_keys": sorted(first.port_environment),
        },
        "save_mode": "direct",
        "metrics": {"schema": 1, "directory": "metrics", "clock": "qpc_ns"},
        "track": {"name": first.track, "sha256": first.track_sha256},
        "passes": [pass_report(index, settings) for index, settings in enumerate(passes, 1)],
    }
    if "VICTORY_WINDOW_MAX" in os.environ:
        report["launch"]["window_max"] = os.environ["VICTORY_WINDOW_MAX"]
    report_path = run / "run.json"
    wpr_instance = None
    if args.wpr:
        report["diagnostic"] = True
        report["wpr"] = {"status": "pending"}
    report["launch"].update(
        load_dlls_env=load_dlls_env, env_prefix=env_prefixes, subcommand=subcommand
    )
    save_report(report_path, report)
    game = monitor = log_dir = port = None
    added = []
    xel_stop = run / "xel-stop"
    samples = []
    try:
        environment = {
            key: value
            for key, value in os.environ.items()
            # Settings from an earlier session in this shell must not reach the plugin.
            if not key.upper().startswith(("BENCHMARK_", "BENCHFLIGHT_"))
        }
        environment.update(first.port_environment)
        environment.update(BENCHMARK_RUN_DIR=str(run), BENCHMARK_METRICS_DIR=str(metrics_dir))
        # An empty data folder of the run's own: no save or profile of the player's is
        # read, whatever the port keeps elsewhere; the boot DLL keeps the prologue from starting.
        data = run / "data"
        data.mkdir()
        if title_settings:
            copied = []
            for name in title_settings_files(title_settings):
                source, target = title_settings / name, data / title_settings.name / name
                if source.is_dir():
                    shutil.copytree(source, target, dirs_exist_ok=True)
                    copied.append((name.as_posix(), tree_digest(target)))
                else:
                    target.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(source, target)
                    copied.append((name.as_posix(), digest(target)))
            report["title_settings_sha256"] = hashlib.sha256(
                json.dumps(copied).encode("utf-8")
            ).hexdigest()
        environment["VICTORY_DATA_DIR"] = str(data)
        if xel_port:
            # XEL keeps one folder per title under its data root, and ends the game itself
            # once the stop file has content.
            environment.update(XEL_DATA_ROOT=str(data), XEL_STOP_FILE=str(xel_stop))
            if args.cache:
                environment["XEL_DXIL_CACHE"] = str(args.cache.resolve())
            report["launch"]["port"] = "xel"
        if xel_profile:
            copied = []
            for name in XEL_PROFILE_FOLDERS:
                if (xel_profile / name).is_dir():
                    target = data / xel_profile.name / name
                    shutil.copytree(xel_profile / name, target, dirs_exist_ok=True)
                    copied.append((name, tree_digest(target)))
            report["xel_profile_sha256"] = hashlib.sha256(
                json.dumps(copied).encode("utf-8")
            ).hexdigest()
        report["boot_dll_sha256"] = digest(boot_dll)
        run_dll = run / "virage.dll"
        shutil.copy2(boot_dll, run_dll)
        dll_list = str(run_dll)
        environment.update(VICTORY_GAME_DIR=str(game_exe.parent), BENCHMARK_GAME_EXE=str(game_exe))
        if args.scout:
            # The DLL of v0.7 opens the game on the track's first pass, for the scout only.
            scout_dir = run / "scout"
            scout_dir.mkdir()
            environment.update(pass_environment(1, first, run))
            environment.update(
                BENCHMARK_PASS_COUNT="1",
                BENCHMARK_CAMERA_ONLY="1",
                VIRAGE_FLIGHT="0",
                VIRAGE_SCOUT="1",
                BENCHMARK_SCOUT_DIR=str(scout_dir),
            )
            report["mode"] = "scout"
        else:
            # The VIrage DLL reads the track itself, flies every pass in this one game, writes
            # a run document per pass into the run and ends the game with the run's exit code.
            # The DLL reads a track only below its own folder: the run's, or the mods folder.
            dll_root = mods_dir or run
            track = copy_track(args.track_path, dll_root / TRACK_COPY)
            if mods_dir:
                # Removed at the end, whatever happens from here on.
                added.append(TRACK_COPY)
            environment.update(
                BENCHFLIGHT_ROUTE=track.relative_to(dll_root).as_posix(),
                BENCHFLIGHT_SERIES_DIR=str(run / SESSION_DIR),
                BENCHFLIGHT_AUTO="1",
                BENCHFLIGHT_EXIT="1",
                BENCHFLIGHT_RUNS="1",
                BENCHFLIGHT_WARMUP_RUNS="0",
                BENCHFLIGHT_OVERLAY="off",
            )
        # The VIrage DLL skips the startup screens: no key is needed.
        environment.update(VICTORY_CONTROLS="keyboard", VICTORY_KEYS="")
        for setting in ("VICTORY_KEYS_FROM", "VICTORY_INPUT_REPLAY"):
            environment.pop(setting, None)
        for prefix in ("VICTORY", "KELVAROQ", "LARP"):
            environment.pop(f"{prefix}_KEYS_FILE", None)
        if larp_port or "LARP_" in env_prefixes:
            environment.update(LARP_CONTROLS="keyboard", LARP_KEYS="")
            for setting in (
                "LARP_KEYS_FROM",
                "LARP_INPUT_REPLAY",
                "LARP_INPUT_SCRIPT",
                "LARP_PRELOAD",
            ):
                environment.pop(setting, None)
        if args.cache:
            environment["VICTORY_CACHE_DIR"] = str(args.cache.resolve())
        # Kelvaroq's engine takes the same command line and reads the same settings
        # under its own prefix: set them under every prefix, so any such port runs the track.
        for name in PORT_SETTINGS:
            for prefix in env_prefixes:
                if f"VICTORY_{name}" in environment:
                    environment[f"{prefix}{name}"] = environment[f"VICTORY_{name}"]
        for prefix in {*DEFAULT_ENV_PREFIXES, *env_prefixes}:
            environment.pop(f"{prefix}LOAD_DLLS", None)
        for name in load_dlls_env:
            environment[name] = dll_list
        # Every port: the runner loads virage.dll into it after starting it. A port that
        # reads the DLL list loads the same file earlier, from the same path, so the two
        # are one module; with --mods-dir the port loads its own copy instead.
        inject_dll = not args.no_inject and not mods_dir
        if inject_dll:
            environment["BENCHMARK_BOOT_FALLBACK"] = "1"
        report["launch"]["inject"] = inject_dll
        if mods_dir:
            # The DLL writes its log next to it: brought into the run at the end, unless the
            # mods folder had that folder already (the player's own BenchFlight install).
            log_dir = None if (mods_dir / DLL_LOG_DIR).exists() else mods_dir / DLL_LOG_DIR
            add_loader(boot_dll, mods_dir, report)
            report["launch"]["mods_dir"]["added"].extend(added)
            added = report["launch"]["mods_dir"]["added"]
            environment["BENCHMARK_BOOT_FALLBACK"] = "1"
        with (
            (run / "load.jsonl").open("w", encoding="utf-8") as load_log,
            (run / "load.stderr.log").open("wb") as load_errors,
            (run / "victory.log").open("wb") as game_log,
        ):
            monitor = LoadMonitor(load_log, load_errors, runner)
            if not args.scout:
                monitor.wait_for_idle(args)
            if args.wpr:
                instance = f"VIrage-{run.name}"
                try:
                    run_wpr(
                        instance,
                        "-start",
                        "CPU",
                        "-start",
                        "DiskIO",
                        "-start",
                        "FileIO",
                        "-start",
                        "Handle",
                        "-filemode",
                        timeout=30,
                    )
                except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                    report["wpr"] = {"status": "failed", "error": str(error)}
                    raise RunFailure(
                        "tooling",
                        f"{error}\nRun --wpr from a Windows terminal opened as administrator.",
                    ) from error
                wpr_instance = instance
                report["wpr"]["status"] = "recording"
            game = subprocess.Popen(
                command, env=environment, cwd=run, stdout=game_log, stderr=subprocess.STDOUT
            )
            # From here on the game's own load is not background load.
            monitor.exclude(game.pid)
            port = XelPort(game) if xel_port else SinglePort(game)
            if inject_dll:
                report["launch"]["inject"] = inject_when_needed(
                    game,
                    run,
                    run_dll,
                    game_exe,
                    port,
                    HOOK_TIMEOUT_SECONDS + (XEL_PREPARE_SECONDS if xel_port else 0),
                )
                if xel_port and port.host_pid:
                    report["launch"]["host_pid"] = port.host_pid
            if args.scout:
                wait_for_scout(game, run)
                report["status"] = "complete"
            else:
                samples = wait_for_session(game, run, args, passes, monitor, report, port)
                report["status"] = "complete"
    except KeyboardInterrupt:
        report.update(
            status="cancelled", reason="Interrupted by operator", failure={"code": "cancelled"}
        )
    except (ValueError, OSError, RuntimeError, subprocess.SubprocessError) as error:
        failure = getattr(error, "failure", {"code": "internal"})
        report.update(status="failed", reason=str(error), failure=failure)
    finally:
        # First the game: until it is gone, Windows keeps the DLL and its log locked.
        if xel_port and game:
            try:
                if ended := stop_xel(game, xel_stop, port.known if port else ()):
                    report["launch"]["xel_ended_pids"] = ended
            except (OSError, subprocess.SubprocessError) as error:
                report.setdefault("cleanup_errors", []).append(f"Cannot stop XEL: {error}")
        for process in (game, monitor.process if monitor else None):
            try:
                terminate(process)
            except (OSError, subprocess.SubprocessError) as error:
                message = f"Cannot stop PID {process.pid}: {error}"
                report.setdefault("cleanup_errors", []).append(message)
                report.setdefault("reason", message)
                report.setdefault("failure", {"code": "tooling"})
                report["status"] = "failed"
        if added:
            remove_loader(mods_dir, added, report)
        if log_dir and log_dir.is_dir():
            try:
                shutil.move(log_dir, run / DLL_LOG_DIR)
            except OSError as error:
                message = f"Cannot move {log_dir} into the run: {error}"
                report.setdefault("cleanup_errors", []).append(message)
        if wpr_instance:
            trace = run / "diagnostics.etl"
            try:
                run_wpr(wpr_instance, "-stop", trace, "-skipPdbGen", timeout=180)
                if not trace.is_file():
                    raise RuntimeError("WPR finished without writing diagnostics.etl")
                report["wpr"] = {"status": "saved", "file": trace.name}
            except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                report["wpr"] = {"status": "failed", "error": str(error)}
                report.setdefault("reason", str(error))
                report.setdefault("failure", {"code": "tooling"})
                if report["status"] != "cancelled":
                    report["status"] = "failed"
                try:
                    run_wpr(wpr_instance, "-cancel", timeout=30)
                except (OSError, RuntimeError, subprocess.SubprocessError) as cleanup_error:
                    report["wpr"]["cleanup_error"] = str(cleanup_error)
        if not args.scout:
            try:
                read_documents(run, report, samples)
            except (OSError, UnicodeError, ValueError, KeyError, TypeError) as error:
                reason = f"Cannot read the run documents: {error}"
                if report["status"] == "complete":
                    report.update(status="failed", reason=reason, failure={"code": "frame_data"})
                else:
                    # The run had already failed: keep that cause, note this one.
                    report.setdefault("cleanup_errors", []).append(reason)
            if report["status"] in {"failed", "cancelled"}:
                statuses = [entry["status"] for entry in report["passes"]]
                if "failed" in statuses:
                    # A document that is not valid, or not its pass: that pass stopped the run.
                    stopped = report["passes"][statuses.index("failed")]
                elif "not_run" in statuses:
                    # The pass the game was in: the first without a document. Later ones
                    # never started and stay not_run.
                    stopped = report["passes"][statuses.index("not_run")]
                    stopped["status"] = report["status"]
                else:
                    stopped = None
                if stopped and "failure" in report:
                    report["failure"].setdefault("pass", stopped["index"])
            if report["status"] == "complete":
                statuses = [entry["status"] for entry in report["passes"]]
                if mismatch := next(
                    (entry for entry in report["passes"] if "mismatch" in entry), None
                ):
                    report.update(
                        status="failed",
                        reason=f"Pass {mismatch['index']}: {mismatch['mismatch']}",
                        failure={"code": "scenario_mismatch", "pass": mismatch["index"]},
                    )
                elif "not_run" in statuses:
                    report.update(
                        status="failed",
                        reason=f"The VIrage DLL wrote {len(statuses) - statuses.count('not_run')} "
                        f"of {len(statuses)} run documents",
                        failure={"code": "frame_data"},
                    )
                elif "failed" in statuses:
                    failed = statuses.index("failed")
                    report.update(
                        status="failed",
                        reason=f"Pass {failed + 1} is not valid: "
                        f"{report['passes'][failed].get('invalid_reason')}",
                        failure={"code": "run_invalid", "pass": failed + 1},
                    )
                elif "contaminated" in statuses:
                    report["status"] = "contaminated"
        port_log = port_log_path(run / "victory.log")
        if port_log and port_log.is_file() and port_log.resolve().parent != run.resolve():
            try:
                shutil.copy2(port_log, run / port_log.name)
                report["launch"]["port_log"] = port_log.name
            except OSError as error:
                report.setdefault("cleanup_errors", []).append(f"Cannot copy {port_log}: {error}")
        report["finished_utc"] = datetime.now(UTC).isoformat()
        save_report(report_path, report)
    print(f"{report['status']}: {report_path}")
    if report.get("reason"):
        print(report["reason"])
    return exit_code(report)


def main():
    if PACKAGED:
        isolate_children()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--executable",
        "--victory",
        type=Path,
        required=True,
        help="Port executable that runs the game (Victory, the Kelvaroq engine or another)",
    )
    parser.add_argument(
        "--game",
        type=Path,
        required=True,
        help="Main game executable in the original game directory",
    )
    parser.add_argument(
        "--title-settings",
        type=Path,
        help="A title data folder (<data>/<title id>) whose game and profile settings "
        "(settings.ini, storage/settings, profile settings) the run starts with; no save is taken",
    )
    parser.add_argument(
        "--tools",
        type=Path,
        default=DEFAULT_TOOLS,
        help="Folder of the built tools (prepare_tools.py)",
    )
    parser.add_argument(
        "--runs", type=Path, default=Path("runs"), help="Folder the run folders go in"
    )
    parser.add_argument("--cache", type=Path, help="Override Victory's derived data directory")
    parser.add_argument(
        "--arg",
        "--victory-arg",
        dest="target_arg",
        action="append",
        default=[],
        help="Repeat with --arg=VALUE to pass arguments to the executable",
    )
    parser.add_argument(
        "--title-arg", action="append", default=[], help="Repeat with --title-arg=VALUE"
    )
    parser.add_argument("--track", help="Built-in track name or path to a TOML file")
    parser.add_argument("--wpr", action="store_true", help="Record a Windows ETW diagnostic trace")
    parser.add_argument(
        "--load-dlls-env",
        action="append",
        metavar="NAME",
        help="Environment variable the port reads its DLL list from (repeat; default "
        "VICTORY_LOAD_DLLS and KELVAROQ_LOAD_DLLS)",
    )
    parser.add_argument(
        "--env-prefix",
        action="append",
        metavar="PREFIX",
        help="Prefix the port reads its data, cache and key settings under (repeat; default "
        "VICTORY_ and KELVAROQ_)",
    )
    parser.add_argument(
        "--xel-profile",
        type=Path,
        help="XEL: a title folder whose prepared pipelines (pipeline-libraries, cache) are "
        "copied into each run, so every run starts from the same state; never its saves",
    )
    parser.add_argument(
        "--mods-dir",
        type=Path,
        help="Folder whose DLLs the port loads by itself: virage.dll goes there for "
        "the run and is removed after it",
    )
    parser.add_argument(
        "--no-inject",
        action="store_true",
        help="Do not load virage.dll into the port from the runner: rely on the port's DLL "
        "list or --mods-dir alone",
    )
    # Before 0.7 injection was opt-in; it is the default now.
    parser.add_argument("--inject", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument(
        "--scout",
        action="store_true",
        help="Start the game with the route scout instead of a benchmark, to write a track "
        "by playing (docs/scenarios.md); --track is then optional",
    )
    parser.add_argument(
        "--startup-timeout",
        type=int,
        default=300,
        help="Seconds the game may take to reach the first flight event",
    )
    parser.add_argument(
        "--idle-timeout",
        type=int,
        default=30,
        help="Seconds to wait for the PC to be idle before launching",
    )
    parser.add_argument(
        "--max-background-cpu",
        type=float,
        default=15,
        help="Highest total CPU %% from other programs before and during the run",
    )
    parser.add_argument(
        "--max-background-gpu",
        type=float,
        default=20,
        help="Highest busiest-GPU-engine %% from other programs before and during the run",
    )
    args = parser.parse_args()
    if args.track is None and not args.scout:
        parser.error("the following arguments are required: --track")
    if args.scout:
        args.track = args.track or "virage-reference"
    if args.startup_timeout < 1 or args.idle_timeout < 1:
        parser.error("Timeouts must be positive")
    if not all(0 <= value <= 100 for value in (args.max_background_cpu, args.max_background_gpu)):
        parser.error("Load limits must be percentages in [0, 100]")
    track = Path(args.track)
    if track.name == args.track and not track.suffix:
        track = TRACKS / f"{args.track}.toml"
    try:
        passes = read_track(track)
        args.track_path = track.resolve()
        environments = {tuple(sorted(s.port_environment.items())) for s in passes}
        if len(environments) > 1:
            raise ValueError(
                "The included tracks set different [environment] values; "
                "they share one game launch, so set them in the top track"
            )
        # The game is started once, so only the first pass's starting state is checked.
        first = passes[0]
        args.scenario, args.anchor, args.anchor_radius = (
            "flyover",
            first.anchor,
            first.anchor_radius,
        )
        for index, settings in enumerate(passes, 1):
            name = (
                f"{settings.part}/{settings.pass_name}"
                if hasattr(settings, "part")
                else (settings.pass_name)
            )
            print(f"Track {settings.track}: pass {index}/{len(passes)} {name}", flush=True)
        print(expected_duration(passes), flush=True)
        return record(args, passes)
    except (ValueError, OSError, OverflowError) as error:
        parser.exit(EXIT_CODES["usage"], f"{error}\n")


if __name__ == "__main__":
    raise SystemExit(main())
