"""Build the VIrage DLL (crates/asi), the route scout's DLL (crates/virage, until the
unified DLL records routes) and BenchFlightRunner.exe (crates/gui) into the tools folder
the runner uses."""

import argparse
import os
import shutil
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent


def prepare(root):
    """Build the Rust DLLs into `root`. Cargo rebuilds only what changed, so this runs
    every time."""
    if not shutil.which("cargo"):
        raise ValueError("Install Rust (rustup, x86_64-pc-windows-msvc) and add cargo to PATH")
    root.mkdir(parents=True, exist_ok=True)
    target = root / "rust-target"
    subprocess.run(
        ["cargo", "build", "--release", "--locked"]
        + ["-p", "benchflight-asi", "-p", "virage", "-p", "benchflight-gui"]
        + ["--target-dir", target],
        check=True,
        cwd=ROOT,
    )
    release = target / "release"
    output = root / "virage.dll"
    # The VIrage DLL: it flies the track and writes the run documents.
    shutil.copy2(release / "benchflight.dll", output)
    shutil.copy2(release / "virage.dll", root / "virage-scout.dll")
    # check-idle samples the background load (LoadMonitor in record.py).
    shutil.copy2(release / "BenchFlightRunner.exe", root / "BenchFlightRunner.exe")
    # Tools from before 0.7 (ScriptHook VI and its plugins) are no longer used.
    shutil.rmtree(root / "shvi", ignore_errors=True)
    print(f"VIrage DLL: {output}")
    return output


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tools", type=Path, default=Path("local/tools"))
    args = parser.parse_args()
    if os.name != "nt":
        parser.error("the VIrage DLL is built on Windows")
    try:
        prepare(args.tools.resolve())
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Tool preparation failed: {error}\n")
