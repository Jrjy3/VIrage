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
    release = target / "release"
    output = root / "virage.dll"

    def build(*arguments):
        command = ["cargo", "build", "--release", "--locked", *arguments, "--target-dir", target]
        subprocess.run(command, check=True, cwd=ROOT)

    # The VIrage DLL, headless: the runner never shows its overlay or reads its hotkeys, so
    # it imports no window or drawing API. Copied before the next build, which may build
    # the same file with the interactive features for the runner's own crates.
    build("-p", "benchflight-asi", "--no-default-features")
    shutil.copy2(release / "benchflight.dll", output)
    build("-p", "virage", "-p", "benchflight-gui")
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
