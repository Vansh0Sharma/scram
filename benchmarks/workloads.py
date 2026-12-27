import fcntl
import json
import os
import pty
import resource
import select
import struct
import subprocess
import sys
import termios
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from correctness import pretrip
from fixtures import fixture, mixed
from lab import Lab, append, clock, size, stop


def selected(a, name):
    return not a.scenario or a.scenario in name


def model_ready(lab):
    deadline = clock() + 90
    while clock() < deadline:
        rows = lab.sql("select status from semantic_runtime")
        if rows and rows[0][0].startswith("active"):
            return
        time.sleep(0.1)
    raise RuntimeError(f"semantic startup: {rows}")


def compare(a, name, tapes, c, n, flags=(), pattern="shared", rate=0, trials=1):
    if not selected(a, name):
        return
    print(name, c, n, flush=True)
    rates = {}
    for trial in range(trials):
        with Lab(a, name, tapes, flags) as lab:
            if "--semantic-model" in flags:
                model_ready(lab)
            prior = pretrip(lab) if pattern == "refusals" else []
            warm = min(200, max(10, c))
            for direct in [False, True] if (trial + a.seed) % 2 else [True, False]:
                rows = lab.batch(
                    f"trial-{trial}-{'direct' if direct else 'proxy'}",
                    n,
                    c,
                    direct,
                    rate,
                    pattern,
                    offset=0,
                    warm=warm,
                )
                rates[direct] = lab.last_rps
                if not direct:
                    lab.validate(prior + rows)
                    append(
                        a.out / "extras.jsonl",
                        {
                            "name": name,
                            "trial": trial,
                            "startup_ms": lab.startup_ms,
                            "semantic_skips": lab.sql(
                                "select reason,sum(count) from semantic_skips group by reason"
                            ),
                        },
                    )
                    if max(r["latency_us"] for r in rows) > 10_000_000:
                        return False
    return rates[False]


def latency(a, quick=False):
    for d in ["openai", "anthropic"]:
        compare(
            a,
            "json-" + d,
            [fixture(d)],
            a.concurrency,
            20 if quick else a.samples,
            trials=1 if quick else a.repetitions,
        )
        if quick:
            continue
        for kb, delay, c, n in [
            (1, 25, 5, 200),
            (10, 0, 1, 250),
            (50, 100, 25, 150),
            (100, 0, 10, 150),
            (500, 500, 50, 100),
            (1024, 0, 10, 60),
        ]:
            compare(
                a,
                f"json-{d}-{kb}KiB-{delay}ms",
                [fixture(d, size=kb * 1024, delay=delay)],
                c,
                n,
            )
    if not quick:
        for label, options in [
            ("prompt", ["--max-prompt-tokens", "1000000"]),
            ("warnings", ["--warn-context-growth", "--warn-tool-retries"]),
        ]:
            compare(a, "json-" + label, [fixture()], a.concurrency, 1000, options)
        if a.model:
            compare(
                a,
                "json-semantic",
                [fixture(text="Review the latest test results.")],
                a.concurrency,
                300,
                ["--semantic-model", a.model],
            )


def streaming(a, quick=False):
    for d in ["openai", "anthropic"]:
        for c in (
            [a.concurrency] if quick else sorted({1, 5, a.concurrency, 25, 50, 100})
        ):
            compare(
                a,
                "sse-" + d + f"-c{c}",
                [fixture(d, deltas=50)],
                c,
                12 if quick else (500 if c == a.concurrency else 120),
                trials=a.repetitions if c == a.concurrency and not quick else 1,
            )
        if not quick:
            for n in [250, 1000, 4000]:
                compare(a, f"sse-{d}-{n}d", [fixture(d, deltas=n)], 5, 20)
            compare(
                a,
                f"sse-{d}-paced",
                [fixture(d, deltas=50, first=25, cadence=8)],
                10,
                30,
            )
            for count in [0, 5]:
                compare(
                    a,
                    f"sse-{d}-tools-{count}",
                    [fixture(d, deltas=count, tools=2, fragment=11)],
                    4,
                    8,
                    pattern="small",
                    flags=["--max-tool-repeats", "32"],
                )


def concurrency(a):
    rates = []
    low, _ = resource.getrlimit(resource.RLIMIT_NOFILE)
    for c in (1, 5, 10, 25, 50, 100, 250, 500):
        if c * 2 + 100 > low or c > a.max_concurrency:
            append(
                a.out / "skips.jsonl",
                {
                    "name": "ramp",
                    "reason": "descriptor or configured limit",
                    "from_c": c,
                },
            )
            break
        info = Path("/proc/meminfo")
        if (
            info.exists()
            and int(info.read_text().split("MemAvailable:")[1].split()[0]) < 1024**2
        ):
            append(
                a.out / "skips.jsonl",
                {"name": "ramp", "reason": "low memory", "from_c": c},
            )
            break
        rate = compare(a, f"ramp-{c}", [fixture()], c, max(1000, c * 4))
        if rate is False:
            append(
                a.out / "skips.jsonl",
                {"name": "ramp", "reason": ">10s tail", "after_c": c},
            )
            break
        if rate:
            rates.append(rate)
        if (
            c >= 100
            and c < 500
            and len(rates) >= 3
            and max(rates[-2:]) < 1.1 * rates[-3]
        ):
            append(
                a.out / "skips.jsonl",
                {"name": "ramp", "reason": "throughput plateau", "after_c": c},
            )
            break
    for pattern in ["many", "repeat", "shared", "refusals"]:
        compare(
            a,
            "mix-" + pattern,
            mixed()
            + (
                [fixture(slot=4, tools=1, mode="json")] if pattern == "refusals" else []
            ),
            min(50, a.max_concurrency),
            500,
            pattern=pattern,
        )
    for rate in [100, 500, 1000, 2500]:
        compare(
            a,
            f"arrival-{rate}",
            [fixture()],
            min(25, a.max_concurrency),
            rate * getattr(a, "arrival_seconds", 3),
            rate=rate,
        )


def dashboard(a):
    with Lab(a, "idle-dashboard", [fixture()]) as lab:
        stop(lab.proxy)
        master, slave = pty.openpty()
        try:
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 26, 110, 0, 0))

            # Attach the PTY after exec. Never run Python preexec_fn in the
            # multithreaded sampler process.
            lab.proxy = subprocess.Popen(
                [
                    sys.executable,
                    "-c",
                    (
                        "import os, sys, fcntl, termios; "
                        "os.setsid(); fcntl.ioctl(0, termios.TIOCSCTTY, 0); "
                        "os.execv(sys.argv[1],sys.argv[1:])"
                    ),
                    a.exe,
                    "serve",
                    "--tui",
                    "--routes",
                    lab.dir / "routes.toml",
                    "--db",
                    lab.db,
                    "--port",
                    "0",
                ],
                env=dict(os.environ, TERM="xterm-256color"),
                stdin=slave,
                stdout=slave,
                stderr=slave,
            )
            screen = b""
            end = clock() + 5
            while clock() < end:
                if select.select([master], [], [], 0.2)[0]:
                    screen += os.read(master, 65536)
                if b"SCRAM" in screen:
                    lab.phase = "idle"
            assert b"SCRAM" in screen
            os.write(master, b"q")
            end = clock() + 12
            while lab.proxy.poll() is None and clock() < end:
                if select.select([master], [], [], 0.2)[0]:
                    os.read(master, 65536)
            assert lab.proxy.wait(1) == 0
        finally:
            os.close(slave)
            os.close(master)


def resources(a):
    dashboard(a)
    for name, f, flags in [
        ("headless", fixture(), []),
        ("large-output", fixture(output=2**20), []),
        ("large-input", fixture(size=2**20), []),
        ("streams", fixture(deltas=250, cadence=1), []),
        ("model", fixture(text="Search checkout logs"), ["--semantic-model", a.model]),
    ]:
        if name == "model" and not a.model:
            continue
        with Lab(a, "resource-" + name, [f], flags) as lab:
            if flags:
                model_ready(lab)
            lab.phase = "idle"
            time.sleep(4)
            rows = []
            for i in range(3):
                rows += lab.batch(f"burst-{i}", 500 if name == "headless" else 60, 20)
                lab.validate(rows)
                lab.phase = f"recovery-{i}"
                time.sleep(3)


def storage(a):
    for pattern in ["single", "medium", "small"]:
        if not selected(a, "storage-" + pattern):
            continue
        ident = "ID0000000000000000"
        tape = fixture(
            mode="json", tools=1, tool_id=ident, args=json.dumps({"q": ident})
        )
        with Lab(a, "storage-" + pattern, [tape], ["--warn-tool-retries"]) as lab:
            rows = []
            for n in (100, 1000, 10000, 100000, 1000000):
                if n > a.storage_max:
                    break
                print("storage", pattern, n, flush=True)

                def cli(command):
                    t = clock()
                    subprocess.run(
                        [a.exe, command, "--db", lab.db, "--session", "s0"],
                        stdout=subprocess.DEVNULL,
                        check=True,
                        timeout=120,
                    )
                    return (clock() - t) * 1000

                while len(rows) < n:
                    rows += lab.batch(
                        f"ingest-{n}", min(n - len(rows), 1000), 10, pattern=pattern
                    )
                lab.validate(rows)
                db = size(lab.db)
                wal = size(str(lab.db) + "-wal")
                keys = lab.sql("select count(*) from retry_seen")[0][0]
                assert keys == n, (keys, n)
                measure = {
                    "name": pattern,
                    "n": n,
                    "db_bytes": db,
                    "wal_bytes": wal,
                    "bytes_per_call": db / n,
                    "retry_keys": keys,
                    "report_ms": cli("report"),
                    "inspect_ms": cli("inspect"),
                }
                if n == 100000 and hasattr(a, "executables"):
                    from probes import reports

                    reports(lab, pattern, n)
                lab.start()
                measure.update(
                    restart_ms=lab.startup_ms,
                    wal_after_restart=size(str(lab.db) + "-wal"),
                )
                lab.validate(rows)
                for readers in [False, True]:
                    with ThreadPoolExecutor(1) as pool:
                        if readers:
                            reader = pool.submit(cli, "report")
                        rows += lab.batch(
                            f"readers-{readers}-{n}", 100, 10, pattern=pattern
                        )
                        if readers:
                            measure["concurrent_report_ms"] = reader.result()
                lab.validate(rows)
                append(a.out / "storage.jsonl", measure)


def diagnostics(a):
    """Change only the simulator socket option in the matched transport control."""
    for dialect in ["openai", "anthropic"]:
        for nodelay in (False, True):
            tape = fixture(dialect, deltas=50)
            tape.update(trace=True, nodelay=nodelay)
            compare(
                a, f"trace-{dialect}-nodelay-{int(nodelay)}", [tape], 10, 500, trials=2
            )
    # Longer direct-only trials distinguish a harness plateau from proxy capacity.
    for c in (1, 5, 10, 25, 50, 100):
        if c > a.max_concurrency or not selected(a, f"control-{c}"):
            continue
        with Lab(a, f"control-{c}", [fixture()]) as lab:
            lab.batch("control", 15000, c, direct=True, warm=c)
            assert not lab.sql("select id from calls")
