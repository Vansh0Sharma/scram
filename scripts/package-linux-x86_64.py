#!/usr/bin/env python3
"""Build with Rust and Python 3.11+. Pass --zig for cross-compilation.

For the Apple Silicon build, install the x86_64-unknown-linux-gnu target
with rustup and put cargo-zigbuild 0.25.1 and Zig 0.14.1 on PATH.
"""
import argparse
import gzip
import hashlib
import subprocess
import tarfile
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-unknown-linux-gnu"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zig", action="store_true", help="cross-build for glibc 2.36")
    args = parser.parse_args()
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"]
    name = f"scram-{version}-linux-x86_64"
    build = "zigbuild" if args.zig else "build"
    target = TARGET + ".2.36" if args.zig else TARGET
    subprocess.run(["cargo", build, "--release", "--locked", "--target", target,
                    "--target-dir", "target"], cwd=ROOT, check=True)
    binary = ROOT / "target" / TARGET / "release" / "scram"
    output = ROOT / "target/distribution"
    output.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as work:
        path = Path(work) / f"{name}.tar.gz"
        with gzip.GzipFile(str(path), "wb", mtime=0) as compressed:
            with tarfile.open(fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT) as archive:
                for src, dest in [(binary, "scram"), (ROOT / "LICENSE", "LICENSE"),
                                  (ROOT / "packaging/INSTALL-linux.md", "INSTALL.md")]:
                    info = tarfile.TarInfo(f"{name}/{dest}")
                    info.size = src.stat().st_size
                    info.mode = 0o755 if src == binary else 0o644
                    with src.open("rb") as data:
                        archive.addfile(info, data)
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        checksum = path.with_name(path.name + ".sha256")
        checksum.write_text(f"{digest}  {path.name}\n")
        for asset in (path, checksum):
            print(asset.replace(output / asset.name))


if __name__ == "__main__":
    main()
