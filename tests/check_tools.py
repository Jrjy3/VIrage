"""Check the tools prepare_tools.py built: virage.dll x64, headless, loadable, with the
ports' entry points, and BenchFlightRunner.exe able to sample the load; neither needs the Visual C++
runtime, which a player's PC may not have.

Run after prepare_tools.py: python tests/check_tools.py [local/tools]
"""

import ctypes
import re
import struct
import subprocess
import sys
from pathlib import Path

# Windows 10 and later ship ucrtbase.dll, not these.
RUNTIME = re.compile(r"(vcruntime|msvcp|concrt|vcomp)\d+.*\.dll|ucrtbased\.dll", re.I)


def imports(data):
    """The DLL names in a PE file's import and delay-import tables."""
    [pe] = struct.unpack_from("<I", data, 0x3C)
    if data[pe : pe + 4] != b"PE\0\0":
        raise ValueError("not a PE file")
    machine, sections = struct.unpack_from("<HH", data, pe + 4)
    [optional_size] = struct.unpack_from("<H", data, pe + 20)
    optional = pe + 24
    if machine != 0x8664 or data[optional : optional + 2] != b"\x0b\x02":
        raise ValueError("not an x64 binary")
    table = [
        struct.unpack_from("<IIII", data, optional + optional_size + 40 * index + 8)
        for index in range(sections)
    ]

    def offset(rva):
        for size, start, raw_size, raw in table:
            if start <= rva < start + max(size, raw_size):
                return rva - start + raw
        raise ValueError(f"address outside every section: {rva:#x}")

    names = []
    # (data directory, descriptor size, position of the name in it)
    for directory, size, position in ((1, 20, 12), (13, 32, 4)):
        [rva] = struct.unpack_from("<I", data, optional + 112 + 8 * directory)
        if not rva:
            continue
        entry = offset(rva)
        while name := struct.unpack_from("<I", data, entry + position)[0]:
            start = offset(name)
            names.append(data[start : data.index(b"\0", start)].decode("ascii"))
            entry += size
    return names


def main(tools):
    errors = []
    for name in ("virage.dll",):
        path = tools.resolve() / name
        try:
            needed = imports(path.read_bytes())
            if runtime := [dll for dll in needed if RUNTIME.fullmatch(dll)]:
                errors.append(f"{name}: needs {', '.join(runtime)}")
            if name == "virage.dll" and (
                ui := {"user32.dll", "gdi32.dll"} & set(map(str.lower, needed))
            ):
                errors.append(f"{name}: the headless DLL imports {', '.join(sorted(ui))}")
            library = ctypes.WinDLL(str(path))
            print(f"{name}: {', '.join(needed)}")
            for entry in (
                "victory_on_title_mapped",
                "kelvaroq_on_title_mapped",
                # The neutral exports of sdk/virage.h (#97, #98).
                "virage_on_title_mapped",
                "virage_expect_title_mapped",
                "virage_set_pre_exit_callback",
            ):
                if not hasattr(library, entry):
                    errors.append(f"{name}: the port's entry point {entry} is missing")
        except (OSError, ValueError, struct.error) as error:
            errors.append(f"{name}: {error}")
    runner = tools.resolve() / "BenchFlightRunner.exe"
    try:
        needed = imports(runner.read_bytes())
        if runtime := [dll for dll in needed if RUNTIME.fullmatch(dll)]:
            errors.append(f"BenchFlightRunner.exe: needs {', '.join(runtime)}")
        print(f"BenchFlightRunner.exe: {', '.join(needed)}")
        # One sample, whatever the load: the counters must open on this PC.
        command = [runner, "check-idle", "--timeout", "0", "--max-cpu", "100", "--max-gpu", "100"]
        result = subprocess.run(command, capture_output=True, timeout=60)
        if result.returncode != 0:
            errors.append(f"BenchFlightRunner.exe check-idle: exit {result.returncode}")
    except (OSError, ValueError, struct.error, subprocess.SubprocessError) as error:
        errors.append(f"BenchFlightRunner.exe: {error}")
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    return bool(errors)


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1] if len(sys.argv) > 1 else "local/tools")))
