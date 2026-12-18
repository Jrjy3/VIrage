"""Run a local benchmark and record raw frame data, load and external metrics."""

import argparse
import csv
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
from virage.track_config import camera_path_csv, read_track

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


def summarize_intervals(intervals):
    if not intervals:
        return None
    chain = max(intervals, key=lambda key: len(intervals[key]))
    samples = sorted(intervals[chain])

    def percentile(fraction):
        return samples[math.ceil(fraction * len(samples)) - 1]

    return {
        "swap_chain": chain,
        "samples": len(samples),
        "fps_mean": 1000 * len(samples) / sum(samples),
        "frametime_p50_ms": percentile(0.50),
        "frametime_p95_ms": percentile(0.95),
        "frametime_p99_ms": percentile(0.99),
    }


def capture_summary(raw_path, output, windows):
    """Frame intervals inside the passes' measured windows.

    `windows` lists `(pass, phase, begin_ns, end_ns)`. Frames outside every
    window (loading, moving between passes) are left out. An interval counts
    for a pass only when both frames are in that pass, and for a phase only
    when both are in that phase.
    """
    if not raw_path.is_file() or not windows:
        return None
    origin = windows[0][2]
    passes = {}
    phases = {}
    overall = {}
    previous = {}
    with (
        raw_path.open(encoding="ascii", newline="") as data,
        output.open("w", newline="", encoding="ascii") as result,
    ):
        writer = csv.writer(result)
        writer.writerow(
            (
                "elapsed_seconds",
                "qpc_ticks",
                "qpc_hz",
                "swap_chain",
                "frametime_ms",
                "pass",
                "phase",
            )
        )
        for row in csv.DictReader(data):
            try:
                ticks, frequency = int(row["qpc_ticks"]), int(row["qpc_hz"])
                chain = row["swap_chain"]
                if frequency <= 0 or not chain:
                    continue
            except (KeyError, ValueError, TypeError):
                continue
            timestamp = ticks * 1_000_000_000 // frequency
            where = next(
                (
                    (index, phase)
                    for index, phase, begin, end in windows
                    if begin <= timestamp < end
                ),
                None,
            )
            if where is None:
                previous.pop(chain, None)
                continue
            index, phase = where
            last_ticks, last_where = previous.get(chain, (ticks, None))
            previous[chain] = (ticks, where)
            same_pass = last_where is not None and last_where[0] == index
            interval = (
                (ticks - last_ticks) * 1000 / frequency
                if same_pass and ticks > last_ticks
                else None
            )
            writer.writerow(
                ((timestamp - origin) / 1e9, ticks, frequency, chain, interval, index, phase)
            )
            if interval is not None:
                overall.setdefault(chain, []).append(interval)
                passes.setdefault(index, {}).setdefault(chain, []).append(interval)
                if last_where == where:
                    phases.setdefault(index, {}).setdefault(phase, {}).setdefault(chain, []).append(
                        interval
                    )
    summary = summarize_intervals(overall)
    if summary is None:
        return None
    summary["passes"] = {}
    for index in sorted({w[0] for w in windows}):
        names = [phase for i, phase, _, _ in windows if i == index]
        entry = summarize_intervals(passes.get(index, {}))
        if entry:
            entry["phases"] = {
                name: summarize_intervals(phases.get(index, {}).get(name, {})) for name in names
            }
        summary["passes"][index] = entry
    return summary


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
PASS_EVENTS = (
    ("setup", "teleport"),
    ("phase", "warmup"),
    ("phase", "flight"),
    ("checkpoint", "quarter"),
    ("checkpoint", "half"),
    ("checkpoint", "three_quarters"),
    ("finish", "flyover"),
)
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


def expected_events(count):
    """The plugin's events for a session of `count` passes, in order."""
    events = [("anchor", "player")]
    for index in range(1, count + 1):
        events += [("pass", str(index)), *PASS_EVENTS]
    return [*events, ("finish", "session")]


def event_time(event):
    ticks, frequency = event["qpc_ticks"], event["qpc_hz"]
    if not isinstance(ticks, int) or not isinstance(frequency, int) or ticks <= 0 or frequency <= 0:
        raise RunFailure("scenario_mismatch", "Invalid scenario timestamp")
    return ticks * 1_000_000_000 // frequency


def pass_windows(entry, end):
    """`(phase, begin_ns, end_ns)` for each measured quarter of one pass."""
    starts = [
        (event["name"], event_time(event))
        for event in entry["events"]
        if event["event"] in {"phase", "checkpoint"} and event["name"] != "warmup"
    ]
    if entry["id"].startswith("flyover-"):
        starts = [(f"flight_{index}", time) for index, (_, time) in enumerate(starts, 1)]
    return [
        (name, start, next_start)
        for (name, start), next_start in zip(
            starts, [start for _, start in starts[1:]] + [end], strict=False
        )
    ]


def nudge_camera(run):
    """A short right-stick tap left then right (J, L): input the game counts as the player's."""
    with (run / "flight-input.txt").open("a", encoding="ascii") as keys:
        keys.write("J 0.150 0.000\nL 0.150 0.150\n")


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


def wait_for_scenario(game, run, args, passes, monitor, report, port=None):
    """Follow the plugin through every pass. True when background load disturbed a capture.

    `port` gives the port's processes and the one the title runs in (XEL: a child host);
    by default, the process the runner started.
    """
    port = port or SinglePort(game)
    excluded = {game.pid}
    order = expected_events(len(passes))
    event_file = run / "scenario.jsonl"
    frame_file = run / "presents.csv"
    events = report["scenario"]["events"]
    entries = report["passes"]
    current = None
    samples = []
    frame_bytes = 0
    last_frame_change = time.monotonic()
    deadline = time.monotonic() + args.startup_timeout
    waiting_for = "the game to load"
    saves = SaveWatch(run / "victory.log")
    # No key brings the game in: the boot DLL skips the startup screens. A direct start
    # takes no input at all, and its camera-only mode has no gameplay camera to keep awake.
    direct = report["save_mode"] == "direct"
    # The game cuts to its idle camera after ~80 s without player input, and the
    # moves between passes count as none: tap the camera stick all session long,
    # from the moment the save is loaded.
    nudge = (
        None
        if direct
        else min((s.camera_nudge_s for s in passes if s.camera_nudge_s), default=None)
    )
    next_nudge = None
    hook_deadline = time.monotonic() + HOOK_TIMEOUT_SECONDS
    hook_log = run / "virage-loaded.txt"
    while time.monotonic() < deadline:
        if hook_deadline and hook_log.is_file():
            hook_deadline = None
        elif hook_deadline and time.monotonic() >= hook_deadline and game.poll() is None:
            raise RunFailure(
                "hook_not_loaded",
                f"virage.dll did not load into the port: no virage-loaded.txt after "
                f"{HOOK_TIMEOUT_SECONDS} s. If the port loads DLLs from a mods folder, pass "
                "--mods-dir; if it reads a DLL list from another variable, pass "
                "--load-dlls-env.",
            )
        # Read what the plugin wrote before looking at the process, so a crash
        # still leaves the passes that finished before it recorded as such.
        exited = game.poll() is not None
        if event_file.is_file():
            lines = event_file.read_text(encoding="utf-8").rpartition("\n")[0].splitlines()
            for line in lines[len(events) :]:
                event = json.loads(line)
                kind, name = event["event"], event["name"]
                timestamp = event_time(event)
                if kind == "error":
                    events.append(event)
                    if current is not None:
                        entries[current]["events"].append(event)
                    raise RunFailure(
                        "scenario_error", f"The {args.scenario} failed: {name}", event=name
                    )
                expected = (
                    ("setup", "teleport") if (kind, name) == ("setup", "spawn") else (kind, name)
                )
                if len(events) >= len(order) or expected != order[len(events)]:
                    raise RunFailure(
                        "scenario_mismatch", f"Unexpected {args.scenario} event: {kind}/{name}"
                    )
                if events and timestamp <= event_time(events[-1]):
                    raise RunFailure("scenario_mismatch", f"Out-of-order {args.scenario} timestamp")
                events.append(event)
                if kind == "pass":
                    current = int(name) - 1
                    entries[current]["status"] = "running"
                elif current is not None and (kind, name) != ("finish", "session"):
                    entries[current]["events"].append(event)
                label = f"pass {current + 1}/{len(passes)} " if current is not None else ""
                print(f"{args.scenario.capitalize()}: {label}{kind} {name}", flush=True)
                if kind == "anchor" and args.anchor is not None:
                    if math.dist(args.anchor, event["position"]) > args.anchor_radius:
                        raise RunFailure(
                            "scenario_mismatch",
                            f"Save loaded at {event['position']}; expected within "
                            f"{args.anchor_radius:g} m of {args.anchor}",
                        )
                if name == "flight":
                    settings = passes[current]
                    entries[current]["capture_start_qpc_ns"] = timestamp
                    report.setdefault("capture_start_qpc_ns", timestamp)
                    report["status"] = "recording"
                    last_frame_change = time.monotonic()
                    deadline = last_frame_change + settings.seconds + 12
                    waiting_for = f"pass {current + 1} to finish"
                if (kind, name) == ("finish", "flyover"):
                    entry = entries[current]
                    entry["capture_end_qpc_ns"] = timestamp
                    report["capture_end_qpc_ns"] = timestamp
                    windows = pass_windows(entry, timestamp)
                    expected_seconds = passes[current].seconds / len(windows)
                    if any(
                        abs((finish - begin) / 1e9 - expected_seconds) > 1
                        for _, begin, finish in windows
                    ):
                        raise RunFailure(
                            "scenario_mismatch",
                            f"Pass {current + 1}: phase duration outside the 1 s tolerance",
                        )
                    begin = entry["capture_start_qpc_ns"]
                    disturbed = any(
                        sample["overloaded"] and begin <= sample["qpc_ns"] < timestamp
                        for sample in samples
                    )
                    entry["status"] = "contaminated" if disturbed else "complete"
                    deadline = time.monotonic() + PASS_TRANSITION_SECONDS
                    last = current + 1 == len(passes)
                    waiting_for = "the session to end" if last else f"pass {current + 2} to start"
                if (kind, name) == ("finish", "session"):
                    save_report(run / "run.json", report)
                    return any(entry["status"] == "contaminated" for entry in entries)
            save_report(run / "run.json", report)
        if exited:
            if code := GAME_EXIT_FAILURES.get(game.returncode):
                raise RunFailure(
                    code,
                    f"the VIrage DLL ended {args.scenario} with {code} ({game.returncode})",
                    game_exit_code=game.returncode,
                )
            raise RunFailure(
                "game_exited",
                f"Victory exited during {args.scenario} ({game.returncode})",
                game_exit_code=game.returncode,
            )
        if nudge and events:
            now = time.monotonic()
            if next_nudge is None:
                next_nudge = now + nudge
            elif now >= next_nudge:
                nudge_camera(run)
                next_nudge = now + nudge
        if failure := saves.failure():
            report["save_failure"] = failure
            raise RunFailure(
                "save_failed",
                "Victory could not write a game save; the game's save-failed screen "
                f"blocks the run ({failure[:160]}). See docs/troubleshooting.md",
            )
        phase = "capture" if "capture_start_qpc_ns" in report else "startup"
        if phase == "capture":
            try:
                current_bytes = frame_file.stat().st_size
            except FileNotFoundError:
                current_bytes = 0
            now = time.monotonic()
            if current_bytes != frame_bytes:
                frame_bytes = current_bytes
                last_frame_change = now
            elif now - last_frame_change >= 12:
                if passes[current].flight_trace:
                    report["hang_dump"] = write_hang_dump(port.host(), run / "flight-hang.dmp")
                    if "file" in report["hang_dump"]:
                        time.sleep(2)
                        if game.poll() is None:
                            report["hang_dump_followup"] = write_hang_dump(
                                port.host(), run / "flight-hang-followup.dmp"
                            )
                raise RunFailure(
                    "frames_stalled", f"No frames presented for 12 s during {args.scenario}"
                )
        pids = port.pids()
        if set(pids) != excluded:
            # XEL starts its host and shader workers after the launcher: none of them is
            # background load.
            monitor.exclude(*pids)
            excluded = set(pids)
        samples.append(monitor.sample(phase, args))
    raise RunFailure(
        "scenario_timeout" if "capture_start_qpc_ns" in report else "startup_timeout",
        f"{args.scenario.capitalize()} timed out waiting for {waiting_for}; "
        "see scenario.jsonl and victory.log",
    )


class SinglePort:
    """A port that runs the title in the process the runner started."""

    def __init__(self, game):
        self.game = game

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
    return "not needed" if marker.exists() else "none"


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


def write_hang_dump(pid, path):
    import msvcrt
    from ctypes import wintypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    dbghelp = ctypes.WinDLL("Dbghelp", use_last_error=True)
    kernel.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
    dump = dbghelp.MiniDumpWriteDump
    dump.argtypes = (
        wintypes.HANDLE,
        wintypes.DWORD,
        wintypes.HANDLE,
        wintypes.DWORD,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
    )
    dump.restype = wintypes.BOOL
    process = kernel.OpenProcess(0x0450, False, pid)  # QUERY_INFORMATION | VM_READ | DUP_HANDLE
    if not process:
        return {"error": ctypes.get_last_error()}
    try:
        with path.open("wb") as file:
            flags = 0x1004  # MiniDumpWithThreadInfo | MiniDumpWithHandleData
            succeeded = dump(
                process, pid, msvcrt.get_osfhandle(file.fileno()), flags, None, None, None
            )
            error = ctypes.get_last_error()
    finally:
        kernel.CloseHandle(process)
    return {"file": path.name} if succeeded else {"error": error}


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
    present = sorted(path.name for path in mods_dir.iterdir())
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
    # The game is always started with no save, straight into the world, by virage.dll,
    # which then flies the route and records the frames.
    boot_dll = check_file(args.tools.resolve() / "virage.dll")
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
    if mods_dir and (left := sorted(p.name for p in mods_dir.glob("virage*.dll"))):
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
        "schema": 2,
        "id": run.name,
        "status": "starting",
        "requested_seconds": sum(settings.seconds for settings in passes),
        "build": build,
        "limits": {
            "background_cpu_percent": args.max_background_cpu,
            "background_gpu_engine_percent": args.max_background_gpu,
        },
        "frame_source": "virage.dll DXGI Present/Present1 vtable, dominant swap chain",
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
        "scenario": {"expected_anchor": first.anchor, "events": []},
        "passes": [pass_report(index, settings) for index, settings in enumerate(passes, 1)],
    }
    if first.anchor is not None:
        report["scenario"]["expected_anchor_radius_m"] = first.anchor_radius
    if "VICTORY_WINDOW_MAX" in os.environ:
        report["launch"]["window_max"] = os.environ["VICTORY_WINDOW_MAX"]
    report_path = run / "run.json"
    raw_frames = run / "presents.csv"
    wpr_instance = None
    if args.wpr:
        report["diagnostic"] = True
        report["wpr"] = {"status": "pending"}
    report["launch"].update(
        load_dlls_env=load_dlls_env, env_prefix=env_prefixes, subcommand=subcommand
    )
    save_report(report_path, report)
    game = monitor = port = None
    added = []
    xel_stop = run / "xel-stop"
    try:
        environment = {
            key: value
            for key, value in os.environ.items()
            # Settings from an earlier session in this shell must not reach the plugin.
            if not key.upper().startswith("BENCHMARK_")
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
        environment.update(
            VICTORY_GAME_DIR=str(game_exe.parent),
            BENCHMARK_GAME_EXE=str(game_exe),
            BENCHMARK_FRAME_FILE=str(raw_frames),
            BENCHMARK_SCENARIO_STARTUP_TIMEOUT=str(args.startup_timeout),
            BENCHMARK_PASS_COUNT=str(len(passes)),
        )
        for index, settings in enumerate(passes, 1):
            environment.update(pass_environment(index, settings, run))
        # The script camera shows the route from the first frame of each pass; the hidden
        # character only keeps the world streaming around it.
        environment["BENCHMARK_CAMERA_ONLY"] = "1"
        # virage.dll flies the route, or runs the route scout with --scout.
        environment["VIRAGE_FLIGHT"] = "0" if args.scout else "1"
        if args.scout:
            scout_dir = run / "scout"
            scout_dir.mkdir()
            environment.update(VIRAGE_SCOUT="1", BENCHMARK_SCOUT_DIR=str(scout_dir))
            report["mode"] = "scout"
        # The boot DLL (crates/virage) skips the startup screens: no key is needed.
        environment.update(VICTORY_CONTROLS="keyboard", VICTORY_KEYS="")
        for setting in ("VICTORY_KEYS_FROM", "VICTORY_INPUT_REPLAY"):
            environment.pop(setting, None)
        (run / "flight-input.txt").touch()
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
        if any(settings.camera_nudge_s for settings in passes):
            report["scenario"]["camera_nudge_s"] = min(
                settings.camera_nudge_s for settings in passes if settings.camera_nudge_s
            )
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
            add_loader(boot_dll, mods_dir, report)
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
                disturbed = wait_for_scenario(game, run, args, passes, monitor, report, port)
                report["status"] = "contaminated" if disturbed else "complete"
    except KeyboardInterrupt:
        report.update(
            status="cancelled", reason="Interrupted by operator", failure={"code": "cancelled"}
        )
    except (ValueError, OSError, RuntimeError, subprocess.SubprocessError) as error:
        failure = getattr(error, "failure", {"code": "internal"})
        report.update(status="failed", reason=str(error), failure=failure)
    finally:
        if added:
            remove_loader(mods_dir, added, report)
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
        stopped = time.perf_counter_ns()
        for entry in report["passes"]:
            if entry["status"] == "running":
                # The pass the game was in when the session stopped.
                entry["status"] = "cancelled" if report["status"] == "cancelled" else "failed"
                if "failure" in report:
                    report["failure"]["pass"] = entry["index"]
                if "capture_start_qpc_ns" in entry:
                    entry["capture_end_qpc_ns"] = stopped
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
        windows = [
            (entry["index"], phase, begin, end)
            for entry in report["passes"]
            if "capture_end_qpc_ns" in entry
            for phase, begin, end in pass_windows(entry, entry["capture_end_qpc_ns"])
        ]
        if windows:
            report["capture_end_qpc_ns"] = max(end for *_, end in windows)
            try:
                summary = capture_summary(raw_frames, run / "frames.csv", windows)
                if summary:
                    for entry in report["passes"]:
                        if pass_summary := summary["passes"].get(entry["index"]):
                            entry["summary"] = pass_summary
                    del summary["passes"]
                    finished = [entry for entry in report["passes"] if "summary" in entry]
                    if len(finished) == len(report["passes"]) and all(
                        entry["status"] in {"complete", "contaminated"} for entry in finished
                    ):
                        # Every pass counts the same, however many frames it rendered.
                        summary["fps_mean_of_passes"] = sum(
                            entry["summary"]["fps_mean"] for entry in finished
                        ) / len(finished)
                report["summary"] = summary
                if report["status"] in {"complete", "contaminated"}:
                    if not summary:
                        report.update(
                            status="failed",
                            reason="The frame producer did not record frame intervals",
                            failure={"code": "frame_data"},
                        )
                    elif not all(
                        "summary" in entry and all(entry["summary"]["phases"].values())
                        for entry in report["passes"]
                    ):
                        report.update(
                            status="failed",
                            reason="A scenario phase has no frame intervals",
                            failure={"code": "frame_data"},
                        )
            except (OSError, UnicodeError, csv.Error) as error:
                report.update(
                    status="failed",
                    reason=f"Cannot read frame data: {error}",
                    failure={"code": "frame_data"},
                )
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
