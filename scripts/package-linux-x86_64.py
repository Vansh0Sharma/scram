#!/usr/bin/env python3
"""Build with Rust and Python 3.11+. Pass --zig for cross-compilation.

For the Apple Silicon build, install the x86_64-unknown-linux-gnu target
with rustup and put cargo-zigbuild 0.25.1 and Zig 0.14.1 on PATH.
"""
import argparse
import gzip
import hashlib
import json
import os
import shutil
import subprocess
import tarfile
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-unknown-linux-gnu"


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()


def checksum(path):
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    sidecar = path.with_name(path.name + ".sha256")
    sidecar.write_text(f"{digest}  {path.name}\n")
    return sidecar


def source_archive(version, revision, work):
    target = ROOT / "target" / f"source-{version}"
    cmd = ["cargo", "package", "--locked", "--target-dir", target]
    expected = subprocess.check_output([*cmd, "--list"], cwd=ROOT, text=True).splitlines()
    subprocess.run(cmd, check=True, cwd=ROOT)
    name = f"scram-{version}"
    path = work / f"{name}.crate"
    shutil.copyfile(target / "package" / path.name, path)
    with tarfile.open(path) as archive:
        assert sorted(archive.getnames()) == sorted(f"{name}/{f}" for f in expected)
        assert all(m.isfile() for m in archive)
        for file in ("LICENSE", "examples/routes.toml", "examples/prices.toml", "Cargo.lock",
                     "README.md", "scripts/check-sdks.py", "docs/mock-tui.gif"):
            assert archive.extractfile(f"{name}/{file}").read() == (ROOT / file).read_bytes()
        metadata = json.load(archive.extractfile(f"{name}/.cargo_vcs_info.json"))
        assert metadata["git"] == {"sha1": revision}
        assert tomllib.load(archive.extractfile(f"{name}/Cargo.toml"))["package"]["version"] == version
        print(f"Verified {len(expected)} source files at {revision}")
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zig", action="store_true", help="cross-build for glibc 2.36")
    parser.add_argument("--source", action="store_true", help="also verify and package the source")
    args = parser.parse_args()
    if args.source and git("status", "--porcelain"):
        parser.error("source packaging requires a clean checkout")
    revision = git("rev-parse", "HEAD") if args.source else None
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"]
    name = f"scram-{version}-linux-x86_64"
    build = "zigbuild" if args.zig else "build"
    target = TARGET + ".2.36" if args.zig else TARGET
    # Panic locations can otherwise disclose absolute checkout and registry paths.
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).resolve()
    flags = [f"--remap-path-prefix={ROOT}=/scram",
             f"--remap-path-prefix={cargo_home}=/cargo",
             "-Ctarget-cpu=x86-64", "-Cstrip=debuginfo"]
    env = dict(os.environ, CARGO_ENCODED_RUSTFLAGS="\x1f".join(flags))
    subprocess.run(["cargo", build, "--release", "--locked", "--target", target,
                    "--target-dir", "target"], cwd=ROOT, check=True, env=env)
    binary = ROOT / "target" / TARGET / "release" / "scram"
    output = ROOT / "target/distribution" / f"v{version}"
    output.mkdir(exist_ok=True, parents=True)
    with tempfile.TemporaryDirectory(dir=output) as work:
        path = Path(work) / f"{name}.tar.gz"
        with gzip.GzipFile(str(path), "wb", mtime=0) as compressed:
            with tarfile.open(fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT) as archive:
                for src, dest in [(binary, "scram"), (ROOT / "LICENSE", "LICENSE"),
                                  (ROOT / "packaging/INSTALL-linux.md", "INSTALL.md"),
                                  (ROOT / "examples/routes.toml", "routes.toml")]:
                    info = tarfile.TarInfo(f"{name}/{dest}")
                    info.size = src.stat().st_size
                    info.mode = 0o755 if src == binary else 0o644
                    with src.open("rb") as data:
                        archive.addfile(info, data)
        with tarfile.open(path) as archive:
            assert archive.getnames() == [
                f"{name}/{file}" for file in ("scram", "LICENSE", "INSTALL.md", "routes.toml")
            ]
            assert archive.getmembers()[0].mode == 0o755
            data = archive.extractfile(f"{name}/scram").read()
            assert data == binary.read_bytes() and data[:4] == b"\x7fELF" and data[18:20] == b"\x3e\0"
            for prefix in (ROOT, cargo_home, Path.home()):
                if prefix != Path("/") and os.fsencode(str(prefix) + "/") in data:
                    raise ValueError("development path embedded in executable")
        assets = [path]
        if args.source:
            assets.append(source_archive(version, revision, Path(work)))
            assert git("rev-parse", "HEAD") == revision and not git("status", "--porcelain")
        for asset in assets:
            sidecar = checksum(asset)
            print(asset.replace(output / asset.name))
            print(sidecar.replace(output / sidecar.name))


if __name__ == "__main__":
    main()
