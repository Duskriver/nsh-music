"""Synchronize release versions or check the tag before packaging (Python 3.11+)."""

import argparse
import json
import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
APP = "nsh-app-nsh-music"


def version(value):
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", value):
        raise SystemExit(f"Expected X.Y.Z, got {value!r}")
    return tuple(map(int, value.split(".")))


def prepare(tag, bump):
    manifest = json.loads((ROOT / "nsh.json").read_text())
    current = manifest["version"]
    old = version(current)
    if tag and tag != f"v{current}":
        raise SystemExit(f"Tag {tag!r} does not match v{current}")
    new = bump or current
    if bump and version(new) <= old:
        raise SystemExit(f"Version must be newer than {current}")

    # Only replace the local package, even if a dependency has the same version.
    changes = {}

    def replace(file, prefix, before, after):
        path = ROOT / file
        source = changes.get(path, path.read_text())
        key = prefix + str(before)
        if source.count(key) != 1:
            raise SystemExit(f"{file}: expected exactly one {key!r}")
        changes[path] = source.replace(key, prefix + str(after))

    replace("nsh.json", '  "version": ', f'"{current}"', f'"{new}"')
    build = manifest["build"]
    replace("nsh.json", '  "build": ', build, build + 1)
    replace("nsh.lock", f'"name": "{APP}",\n      "version": ', f'"{current}"', f'"{new}"')
    for file in ("native/Cargo.toml", "native/Cargo.lock"):
        replace(file, f'name = "{APP}"\nversion = ', f'"{current}"', f'"{new}"')

    packages = tomllib.loads(changes[ROOT / "native/Cargo.lock"])["package"]
    core = [p["version"] for p in packages if p["name"] == "nsh-core"]
    if len(core) != 1:
        raise SystemExit(f"native/Cargo.lock: expected one nsh-core version, found {core}")
    cli = core[0]
    if version(manifest["minRuntime"]) > version(cli):
        raise SystemExit(f"nsh.json: minRuntime exceeds the build runtime {cli}")
    # nsh-extra pins nsh-core exactly. Catch drift before CI rebuilds the hosts.
    modules = json.loads(changes[ROOT / "nsh.lock"])["packages"]
    extra = [p["version"] for p in modules if p["name"] == "nsh-extra"]
    if extra != [cli]:
        raise SystemExit(f"nsh.lock: expected nsh-extra {cli} to match nsh-core, found {extra}")
    if bump:
        for path, contents in changes.items():
            path.write_text(contents)
        print(f"Prepared v{new} (build {build + 1})")
    else:
        print(cli)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check", nargs="?", const="", metavar="vX.Y.Z")
    mode.add_argument("--bump", metavar="X.Y.Z")
    args = parser.parse_args()
    prepare(args.check, args.bump)
