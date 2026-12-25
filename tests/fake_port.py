"""Stands in for the port, the game and the VIrage DLL: writes what they would write.

The DLL flies every pass of the track, writes a run document per pass and ends the game.
Durations come from the documents' windows, so an 8 s pass is written at once.
"""

import ctypes
import hashlib
import json
import os
import subprocess
import sys
import time
import tomllib
from pathlib import Path

PASS_SECONDS = 8
FPS = 100

mode = os.environ["FAKE_PORT_MODE"]
run = Path(os.environ["BENCHMARK_RUN_DIR"])
second = 1_000_000_000


def wait_to_be_stopped():
    time.sleep(60)
    sys.exit("the runner did not stop the game")


def document(path, start, note, valid=True):
    """A run document as the DLL writes it, with the fields the runner reads."""
    path.parent.mkdir(parents=True, exist_ok=True)
    frames = PASS_SECONDS * FPS
    data = {
        "schema": "virage.run",
        "valid": valid,
        "invalid_reason": None if valid else "camera left the route",
        "run": {
            "capture_start_qpc_ns": start,
            "capture_end_qpc_ns": start + PASS_SECONDS * second,
        },
        "frames": frames,
        "duration_s": float(PASS_SECONDS),
        "avg_fps": float(FPS),
        "p50_ms": 1000 / FPS,
        "notes": ["config: virage.ini not found next to the .asi", note],
    }
    path.write_text(json.dumps(data), encoding="utf-8")


if mode == "no_hook":
    wait_to_be_stopped()
if mode in {"launcher", "restart"}:
    # A launcher in front of the engine: the engine (this script again) runs as its
    # child, and the launcher ends with the engine's exit code. With `restart` the
    # first engine stops after pass 1 and a second one flies the track again.
    children = Path(os.environ["FAKE_PORT_CHILD_FILE"])
    modes = {"launcher": ["loaded"], "restart": ["one_pass", "loaded"]}[mode]
    for engine_mode in modes:
        engine = subprocess.Popen(
            [sys.executable, __file__, *sys.argv[1:]],
            env=dict(os.environ, FAKE_PORT_MODE=engine_mode),
        )
        with children.open("a", encoding="ascii") as file:
            file.write(f"{engine.pid}\n")
        code = engine.wait()
    if os.environ.get("FAKE_PORT_LEFTOVER"):
        # A process of the port that outlives the game.
        subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(60)"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    sys.exit(code)
# What the VIrage DLL writes once it is in the game.
# A port that loads the DLL from its list calls it at once; FAKE_PORT_CALLS=0 plays one
# that does not, so the runner has to load the DLL into it.
if os.environ.get("FAKE_PORT_CALLS") != "0":
    (run / "virage-loaded.txt").write_text("mapped-title call\n", encoding="utf-8")
elif "FAKE_PORT_CHILD_FILE" in os.environ:
    # The DLL flies only once the runner loaded it into this process.
    # (A venv's python.exe runs the script in a child: the runner may name either one.)
    loaded = [run / f"loaded-{pid}" for pid in (os.getpid(), os.getppid())]
    deadline = time.monotonic() + 30
    while not any(path.is_file() for path in loaded):
        assert time.monotonic() < deadline, "virage.dll was not loaded"
        time.sleep(0.02)
if "FAKE_MODS_DIR_CHECK" in os.environ:
    # The mods folder holds the loader while the game runs.
    print("loader present:", os.environ["FAKE_MODS_DIR_CHECK"], flush=True)
    assert Path(os.environ["FAKE_MODS_DIR_CHECK"]).is_file()
if mode == "silent":
    wait_to_be_stopped()
if mode == "save_failed":
    print("xgamesave: game save dir=C:/save: access denied", flush=True)
    wait_to_be_stopped()
if secondary := os.environ.get("FAKE_PORT_LOG_FILE"):
    secondary_path = Path(secondary)
    secondary_path.parent.mkdir(parents=True, exist_ok=True)
    secondary_path.write_text("MiniXS play log\n", encoding="utf-8")
    print(f"MiniXS | Log: {secondary_path}", flush=True)

assert os.environ["VIRAGE_AUTO"] == os.environ["VIRAGE_EXIT"] == "1"
# The DLL reads the track relative to its own folder: the run, or the mods folder, and
# writes its log there.
root = Path(os.environ.get("FAKE_MODS_DIR_CHECK", run / "virage.dll")).parent
(root / "VIrage").mkdir(exist_ok=True)
(root / "VIrage/VIrage.log").write_text("loaded\n", encoding="utf-8")
track_bytes = (root / os.environ["VIRAGE_ROUTE"]).read_bytes()
track = tomllib.loads(track_bytes.decode("utf-8"))
# A plain track's hash is the hash of its bytes; wrong_route plays a DLL that flew another.
sha256 = hashlib.sha256(b"other" if mode == "wrong_route" else track_bytes).hexdigest()
names = [entry["name"] for entry in track.get("passes", [])] or ["route"]
series = Path(os.environ["VIRAGE_SERIES_DIR"])
start = time.perf_counter_ns()
for index, name in enumerate(names, 1):
    if mode == "loaded":
        time.sleep(0.5)  # let the runner sample the load during the pass
    if mode == "crash" and index == 2:
        sys.exit(7)
    if mode == "torn_crash" and index == 2:
        # The game dies while the DLL writes pass 2's document.
        (series / f"pass_02_{name}").mkdir(parents=True)
        (series / f"pass_02_{name}/run_01.json").write_text('{"valid": tr', encoding="utf-8")
        sys.exit(7)
    folder = series / f"pass_{index:02}_{name}" if len(names) > 1 else series
    invalid = mode == "dll_invalid" and index == 2
    if mode != "no_frames":
        note = f"pass {index}/{len(names)} of track sample (track_sha256 {sha256}): sample/{name}"
        document(folder / "run_01.json", start, note, valid=not invalid)
    if invalid:
        sys.exit(21)
    if mode == "stall":
        wait_to_be_stopped()
    if mode == "one_pass":
        time.sleep(1.5)  # let the runner see the document
        sys.exit(0)
    start += (PASS_SECONDS + 1) * second
if mode == "hang_at_exit":
    # Every document written, then the game never ends.
    wait_to_be_stopped()
if mode == "packaged":
    # For tests/check_package.py: what the game would inherit from virage.exe.
    folder = ctypes.create_unicode_buffer(32768)
    ctypes.windll.kernel32.GetDllDirectoryW(len(folder), folder)
    leaked = [name for name in os.environ if name.upper().startswith("_PYI_")]
    print(f"inherited: {folder.value!r} {leaked}", flush=True)
# The DLL ends the game after the last pass (exit_after_run).
sys.exit(0)
