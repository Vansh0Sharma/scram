#!/usr/bin/env python3
"""Exercise one locally built archive in a disposable, non-root Linux container."""
import argparse
import fcntl
import json
import os
from pathlib import Path
import re
import select
import shutil
import socket
import statistics
import struct
import subprocess
import tempfile
import termios
import time


def run(*args, fail=None):
    result = subprocess.run(args, capture_output=True, text=True, timeout=45,
                            stdin=subprocess.DEVNULL)
    if fail is None:
        assert result.returncode == 0, (args, result.stderr)
    else:
        assert result.returncode > 0 and fail in result.stderr, (args, result)
        print("Expected failure", result.returncode, result.stderr.strip()[:180])
    return result.stdout


def frame(raw):
    """Replay ratatui's positioned writes, including partial digit updates."""
    rows = [[" "] * 110 for _ in range(26)]
    row = col = 0
    for match in re.finditer(r"\x1b\[([?0-9;]*)([A-Za-z])|([^\x1b]+)", raw.decode()):
        params, op, text = match.groups()
        if op == "H" and ";" in params:
            row, col = (int(n) - 1 for n in params.split(";"))
        elif text:
            for char in text:
                if char.isprintable() and col < 110:
                    rows[row][col] = char
                    col += 1
    return "\n".join("".join(line).rstrip() for line in rows)


def dashboard(command):
    master, slave = os.openpty()
    before = termios.tcgetattr(slave)
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 26, 110, 0, 0))
    raw = bytearray()
    first = None
    sent = False
    start = time.monotonic()
    def controlling_terminal():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    try:
        with subprocess.Popen(["sh", "-c", command], stdin=slave, stdout=slave,
                              stderr=slave, preexec_fn=controlling_terminal) as proc:
            while time.monotonic() - start < 45:
                if select.select([master], [], [], 0.1)[0]:
                    raw.extend(os.read(master, 65536))
                    if first is None and all(x in raw for x in (b"SCRAM", b"Events", b"q quit")):
                        first = time.monotonic() - start
                    if not sent and b"follow-up" in raw:
                        os.write(master, b"q")
                        sent = True
                elif proc.poll() is not None:
                    break
            if proc.poll() is None:
                proc.kill()
            assert proc.wait() == 0 and sent and first, raw[-800:]
        assert before == termios.tcgetattr(slave)
        assert b"\x1b[?25h" in raw and b"\x1b[?1049l" in raw
        screen = frame(raw)
        for item in ("TRIPPED", "BLOCKED", "planner", "researcher", "Input", "Output",
                     "$0.105000", "search_docs", "matching turns [2, 3, 4]"):
            assert item in screen, (item, screen)
        if command.startswith("exec"):
            print(screen)
        print("PTY trip, planner block, q and terminal restoration passed")
        return first
    finally:
        os.close(master)
        os.close(slave)


def failures(bundle):
    routes = bundle / "routes.toml"
    run("scram", "serve", "--routes", "missing.toml", "--db", "x.db", fail="missing.toml")
    Path("invalid.toml").write_text("invalid = [")
    run("scram", "serve", "--routes", "invalid.toml", "--db", "x.db", fail="TOML")
    run("scram", "inspect", "--db", "absent.db", "--session", "demo", fail="absent.db")
    assert not Path("absent.db").exists()
    Path("locked").mkdir(mode=0o500)
    run("scram", "--mock", "--db", "locked/no.db", fail="unable to open")
    run("scram", "--mock", "--tui", fail="terminal")
    serve = ["scram", "serve", "--routes", routes, "--db", "server.db", "--headless"]
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        sock.listen()
        run(*serve, "--port", str(sock.getsockname()[1]), fail="Address already in use")
    for option in ([], ["--semantic-model", "unavailable"]):
        with subprocess.Popen([*serve, "--port", "0", *option], stdout=subprocess.PIPE,
                              text=True) as proc:
            try:
                assert select.select([proc.stdout], [], [], 30)[0]
                line = proc.stdout.readline()
                assert "listening on http://127.0.0.1:" in line, line
                print(line.strip(), option)
            finally:
                proc.terminate()
                proc.wait(timeout=10)


def report():
    args = ["--db", "demo.db", "--session", "demo"]
    md = run("scram", "report", *args)
    print(md)
    data = json.loads(run("scram", "report", *args, "--format", "json"))
    assert data["reason"] == {"ToolLoop": {"node": "researcher", "turns": [2, 3, 4]}}
    assert data["triggering_turn"] == 4
    assert [c["status"] for c in data["calls"]] == ["settled"] * 4
    assert data["settled_microdollars"] == 105000 and data["outstanding_microdollars"] == 0
    assert data["unresolved_calls"] == [] and data["prevention"]["recorded_blocked_requests"] == 1
    blocked, = data["prevention"]["admissions"]
    assert blocked["node"] == "planner" and blocked["after_trip"]
    inspect = run("scram", "inspect", *args)
    assert "settled=$0.105000 outstanding=$0.000000" in inspect and "$0.105000 settled" in md
    print(inspect[:300])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--samples", type=int, default=1)
    args = parser.parse_args()
    assert os.getuid() and not shutil.which("rustc") and not shutil.which("cargo")
    archive = args.archive.resolve()
    name = archive.name
    bundle = Path(name.removesuffix(".tar.gz"))
    version = name.removeprefix("scram-").removesuffix("-linux-x86_64.tar.gz")
    install = f"""sha256sum -c {name}.sha256 &&
        tar -xzf {name} &&
        install -Dm755 {bundle}/scram "$HOME/.local/bin/scram" """
    os.environ["TERM"] = "xterm-256color"
    if args.samples < 1:
        parser.error("--samples must be positive")
    samples = {key: [] for key in ("setup", "version", "frame", "mock", "markdown",
                                    "checksum", "extract", "install")}
    original = os.environ["PATH"]
    with tempfile.TemporaryDirectory() as tmp:
        for i in range(args.samples):
            work = Path(tmp) / str(i)
            work.mkdir()
            os.chdir(work)
            os.environ.update(HOME=str(work), PATH=f"{work}/.local/bin:{original}")
            shutil.copyfile(archive, name)
            shutil.copyfile(str(archive) + ".sha256", name + ".sha256")
            samples["setup"].append(dashboard(install + " && scram --version && scram --mock --tui"))
            start = time.monotonic()
            version_text = run("scram", "--version").strip()
            samples["version"].append(time.monotonic() - start)
            assert version_text == "scram " + version
            print(version_text)
            samples["frame"].append(dashboard("exec scram --mock --tui"))
            start = time.monotonic()
            run("scram", "--mock", "--headless", "--db", "demo.db", "--session", "demo")
            samples["mock"].append(time.monotonic() - start)
            start = time.monotonic()
            run("scram", "report", "--db", "demo.db", "--session", "demo")
            samples["markdown"].append(time.monotonic() - start)
            # Time each step independently in a fresh directory after the full trial.
            with tempfile.TemporaryDirectory(dir=work) as isolated:
                steps = [
                    ("checksum", ["sha256sum", "-c", name + ".sha256"]),
                    ("extract", ["tar", "-xzf", name, "-C", isolated]),
                    ("install", ["install", "-Dm755", Path(isolated) / bundle / "scram",
                                 Path(isolated) / ".local/bin/scram"]),
                ]
                for key, command in steps:
                    start = time.monotonic()
                    run(*command)
                    samples[key].append(time.monotonic() - start)
            if i == 0:
                assert run(bundle / "scram", "--version").strip() == version_text
                for cmd in (["scram"], ["scram", "serve"]):
                    assert "scram serve" in run(*cmd, "--help")
                report()
                failures(bundle)
        # wait4 reports child RSS including the emulator under user-mode QEMU.
        rss = []
        for _ in range(args.samples):
            with subprocess.Popen(["scram", "--mock", "--headless"], stdout=subprocess.DEVNULL) as child:
                _, status, usage = os.wait4(child.pid, 0)
                child.returncode = os.waitstatus_to_exitcode(status)
                assert child.returncode == 0
                rss.append(usage.ru_maxrss)
        print("Headless mock peak RSS (KiB)", rss, "median", statistics.median(rss))
        for key, values in samples.items():
            print(key, values, "median seconds", statistics.median(values))

        os.chdir(tmp)
        for broken in ("missing", "corrupt"):
            Path(broken).mkdir()
            os.chdir(broken)
            os.environ["HOME"] = os.getcwd()
            shutil.copyfile(archive, name)
            if broken == "corrupt":
                with open(name, "ab") as data:
                    data.write(b"corrupt")
                shutil.copyfile(str(archive) + ".sha256", name + ".sha256")
            run("sh", "-c", install, fail="sha256sum")
            assert not bundle.exists() and not Path(".local/bin/scram").exists()
            os.chdir(tmp)
        os.chdir("/")


if __name__ == "__main__":
    main()
