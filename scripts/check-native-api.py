"""Compare the private NSHm's exports to the last recorded application release."""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
BASE = ROOT / "compat" / "v0.1.10"
NATIVE = ROOT / "native"


def package(directory):
    return tomllib.loads((directory / "Cargo.toml").read_text())["package"]


def check(candidate):
    baseline = package(BASE)
    current = package(NATIVE)
    if current["name"] != baseline["name"]:
        raise SystemExit("Native package name changed")
    for directory in ("src", "android"):
        shutil.copytree(NATIVE / directory, candidate / directory)
    shutil.copytree(BASE / "nsh-api", candidate / "nsh-api")
    shutil.copy2(NATIVE / "build.rs", candidate)

    # This private crate follows the app version, which can still equal the
    # release tag. Always test as the next patch on the baseline's line so
    # compat cannot skip the comparison after an app version bump.
    line, patch = baseline["version"].rsplit(".", 1)
    version = f"{line}.{int(patch) + 1}"
    prefix = f'name = "{current["name"]}"\nversion = '
    for filename in ("Cargo.toml", "Cargo.lock"):
        contents = (NATIVE / filename).read_text()
        old = prefix + json.dumps(current["version"])
        if contents.count(old) != 1:
            raise SystemExit(f"Cannot locate package version in {filename}")
        (candidate / filename).write_text(contents.replace(old, prefix + json.dumps(version)))

    # Reuse the dependency resolution from nsh check when available.
    lock = Path(".nsh/rust-describe/Cargo.lock")
    if (ROOT / lock).is_file():
        (candidate / lock).parent.mkdir(parents=True)
        shutil.copy2(ROOT / lock, candidate / lock)

    subprocess.run(["nsh", "compat", "record", candidate], check=True)
    result = subprocess.run([
        "nsh", "compat", "check", candidate, "--baseline", BASE, "--format", "json",
    ], stdout=subprocess.PIPE, text=True)
    print(result.stdout, end="")
    result.check_returncode()
    result = json.loads(result.stdout)
    if result["status"] != "compatible" or result["baseline"] != baseline["version"]:
        raise SystemExit("No successful comparison with the recorded release")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="nsh-music-api-") as directory:
        check(Path(directory))
