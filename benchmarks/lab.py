"""Loopback process supervision and independent reconciliation for Scram v0.1.2."""

import collections
import contextlib
import hashlib
import http.client
import json
import os
import resource
import select
import shutil
import sqlite3
import subprocess
import tempfile
import threading
import time
from pathlib import Path

import validate

ROOT = Path(__file__).resolve().parents[1]
TOOL = ROOT / "benchmarks/target/release/scram-bench"
ARCHIVE = "a66dea1ed8568e963cf8e19cb9a825fa407401fa3b62122563c5222aadc8f1ef"
ELF = "2de09f194ba97d83bf92e2d858a7915e5914361249d5cd93fc0c05abe512d239"
HZ = os.sysconf("SC_CLK_TCK") if Path("/proc/self").is_dir() else 1
clock = time.monotonic


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def binary(path):
    if path:
        return Path(path).resolve()
    base = ROOT / "target/distribution/v0.1.2-native-51993107824"
    name = "scram-0.1.2-linux-x86_64"
    archive = base / (name + ".tar.gz")
    if not archive.exists() or sha(archive) != ARCHIVE:
        raise ValueError(
            f"Supply verified {archive} or --binary (see benchmarks/README.md)"
        )
    exe = ROOT / "target/bench-v012" / name / "scram"
    exe.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        ["tar", "-xzf", archive, "-C", exe.parents[1], name + "/scram"], check=True
    )
    assert sha(exe) == ELF
    return exe


def write(path, data):
    path.write_text(json.dumps(data, indent=2, allow_nan=False) + "\n")


def append(path, data):
    with path.open("a") as file:
        print(json.dumps(data, allow_nan=False, separators=(",", ":")), file=file)


def size(path):
    try:
        return Path(path).stat().st_size
    except FileNotFoundError:
        return 0


def stats(pid):
    p = Path(f"/proc/{pid}")
    if not p.exists():
        return {}
    data = dict(line.split(":", 1) for line in (p / "status").read_text().splitlines())
    fields = (p / "stat").read_text().split()
    fds = list((p / "fd").iterdir())
    return {
        "cpu_s": (int(fields[13]) + int(fields[14])) / HZ,
        "rss_kib": int(data["VmRSS"].split()[0]),
        "peak_kib": int(data["VmHWM"].split()[0]),
        "threads": int(data["Threads"]),
        "fds": len(fds),
        "sockets": sum(
            os.readlink(f).startswith("socket:") for f in fds if f.is_symlink()
        ),
    }


def stop(p):
    if p and p.poll() is None:
        p.terminate()
        try:
            p.wait(timeout=6)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait()


def port(p):
    if not select.select([p.stdout], [], [], 30)[0]:
        raise RuntimeError("Timed out waiting for listener")
    return int(p.stdout.readline().strip().split(b":")[-1])


def request(port, path, body=None, session="s0", node="n0"):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=35)
    conn.request(
        "POST" if body is not None else "GET",
        path,
        body,
        {
            "Content-Type": "application/json",
            "X-Agent-Session": session,
            "X-Agent-Node": node,
        },
    )
    return conn.getresponse()


def routes(up):
    text = '[defaults]\nopenai="chat"\nanthropic="messages"\n'
    for name, dialect in [("chat", "openai"), ("messages", "anthropic")]:
        text += f'''[targets.{name}]
base_url="http://127.0.0.1:{up}"
dialect="{dialect}"
[targets.{name}.models.fixture]
input_usd_per_million="0.15"
output_usd_per_million="0.50"
cache_read_usd_per_million="0.05"
'''
        if name == "messages":
            text += 'cache_write_5m_usd_per_million="0.25"\ncache_write_1h_usd_per_million="0.30"\n'
    return text


class Lab:
    def __init__(self, args, name, fixtures, flags=(), budget="unlimited"):
        self.a, self.name, self.fixtures, self.flags, self.budget = (
            args,
            name,
            fixtures,
            flags,
            budget,
        )
        self.proxy = self.sim = self.client = None
        self.phase = "startup"
        self.end = threading.Event()
        self.sample_error = None
        self.offset = 0
        self.checked = self.last_id = self.settled = 0
        self.counts = collections.Counter()

    def __enter__(self):
        self.temp = tempfile.TemporaryDirectory(dir=self.a.out)
        self.dir = Path(self.temp.name)
        self.db = self.dir / "session.db"
        self.spec = self.dir / "fixtures.json"
        write(self.spec, self.fixtures)
        append(
            self.a.out / "fixtures.jsonl",
            {
                "name": self.name,
                "flags": self.flags,
                "budget": self.budget,
                "sha256": sha(self.spec),
                "fixtures": self.fixtures,
            },
        )
        try:
            self.sim = subprocess.Popen([TOOL, self.spec], stdout=subprocess.PIPE)
            self.up = port(self.sim)
            self.thread = threading.Thread(target=self.monitor, daemon=True)
            self.thread.start()
            self.start()
            return self
        except BaseException:
            self.__exit__()
            raise

    def start(self):
        stop(self.proxy)
        path = self.dir / "routes.toml"
        path.write_text(routes(self.up))
        t = clock()
        with (self.dir / "profile").open("w") as log:
            self.proxy = subprocess.Popen(
                [
                    self.a.exe,
                    "serve",
                    "--db",
                    self.db,
                    "--routes",
                    path,
                    "--port",
                    "0",
                    "--budget",
                    self.budget,
                    *self.flags,
                ],
                stdout=subprocess.PIPE,
                stderr=log if getattr(self.a, "options", None) else None,
                env=dict(os.environ, **getattr(self.a, "options", {})),
            )
        self.port = port(self.proxy)
        self.startup_ms = (clock() - t) * 1000
        self.sample()

    def monitor(self):
        try:
            while not self.end.wait(self.a.interval):
                self.sample()
        except (OSError, ValueError, TypeError) as error:
            self.sample_error = error

    def sample(self):
        for role, p in [
            ("scram", self.proxy),
            ("simulator", self.sim),
            ("client", self.client),
        ]:
            if not p:
                continue
            try:
                row = stats(p.pid)
            except (OSError, KeyError, IndexError):
                continue
            if row:
                append(
                    self.a.out / "resources.jsonl",
                    dict(
                        name=self.name,
                        phase=self.phase,
                        role=role,
                        pid=p.pid,
                        time_s=clock(),
                        db_bytes=size(self.db),
                        wal_bytes=size(str(self.db) + "-wal"),
                        **row,
                    ),
                )

    def __exit__(self, *exc):
        self.end.set()
        if hasattr(self, "thread"):
            self.thread.join()
        for p in [self.client, self.proxy, self.sim]:
            stop(p)
        self.temp.cleanup()
        if not any(exc) and self.sample_error is not None:
            raise self.sample_error

    def sql(self, query, *params):
        with contextlib.closing(
            sqlite3.connect(self.db.as_uri() + "?mode=ro", uri=True, timeout=10)
        ) as conn:
            return conn.execute(query, params).fetchall()

    def count(self):
        return int(request(self.up, "/count").read())

    def batch(
        self,
        phase,
        n,
        c,
        direct=False,
        rate=0,
        pattern="shared",
        offset=None,
        warm=0,
    ):
        if (
            shutil.disk_usage(self.dir).free < 512 * 1024**2
            or size(self.db) > self.a.disk_mb * 1024**2
        ):
            raise RuntimeError("disk safety limit")
        if self.sample_error is not None:
            raise self.sample_error
        self.phase = phase
        job = {
            "n": n,
            "warm": warm,
            "concurrency": c,
            "rate": rate,
            "seed": self.a.seed,
            "pattern": pattern,
            "offset": self.offset if offset is None else offset,
            "port": self.up if direct else self.port,
        }
        before = self.count()
        self.sample()
        cpu = resource.getrusage(resource.RUSAGE_CHILDREN)
        self.client = subprocess.Popen(
            [TOOL, self.spec, json.dumps(job)], stdout=subprocess.PIPE
        )
        raw = self.client.communicate(
            timeout=max(120, n / max(rate, 1) + 60) if rate else 120
        )[0]
        self.sample()
        assert self.client.returncode == 0
        result = json.loads(raw)
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        result["client_cpu_s"] = (
            after.ru_utime + after.ru_stime - cpu.ru_utime - cpu.ru_stime
        )
        self.last_rps = n * 1e6 / result["elapsed_us"]
        rows = result["warmup"] + result["rows"]
        if self.fixtures[0].get("trace"):
            trace = json.loads(request(self.up, "/traces").read())
            emitted = {t["tag"]: t["events_us"] for t in trace}
            assert len(emitted) == len(rows) == len(trace)
            for r in rows:
                r["emission_us"] = emitted[f"ID{r['i'] ^ self.a.seed:016x}"]
                r["first_gap_us"] = (
                    r["epoch_us"]
                    + r["deltas_us"][0]
                    - r["emission_us"][self.fixtures[0]["content"][0]]
                )
                r["marker_gap_us"] = (
                    r["epoch_us"] + r["marker_us"] - r["emission_us"][-1]
                )
                assert min(r["first_gap_us"], r["marker_gap_us"]) >= 0
        hits = self.count() - before
        result.update(
            name=self.name, phase=phase, direct=direct, job=job, dispatches=hits
        )
        append(self.a.out / "raw.jsonl", result)
        validate.batch(result, live=True)
        if not direct:
            self.offset += n + warm
        return rows

    def validate(self, rows, cost=2500000, inputs=10, outputs=2, incremental=False):
        # Independently sum fixture rates (10 * 150000 + 2 * 500000 picos).
        final_n = len(rows)
        if incremental:
            rows = rows[self.checked :]
        accepted = {
            r["call"]: (r["session"], r["node"]) for r in rows if r["status"] == 200
        }
        assert len(accepted) == sum(r["status"] == 200 for r in rows)
        result = self.sql(
            """SELECT id,session,status,json_extract(admission,'$.node'),
            json_extract(admission,'$.http.input'),output_tokens,json_extract(admission,'$.http.cost_picodollars')
            FROM calls WHERE id > ?""",
            self.last_id if incremental else 0,
        )
        assert len(result) == len(accepted), (self.name, len(result), len(accepted))
        for key, s, status, node, inp, out, picos in result:
            assert accepted[key] == (s, node) and (status, inp, out, picos) == (
                "settled",
                inputs,
                outputs,
                cost,
            ), (key, s, node, status, inp, out, picos)
        counts = collections.Counter(accepted.values())
        if incremental:
            self.counts.update(counts)
            self.checked = final_n
            self.settled += len(result)
            self.last_id = max(accepted, default=self.last_id)
            counts = self.counts.copy()
        cumulative = self.settled if incremental else len(result)
        states = self.sql("select id,state from sessions")
        for s, raw in states:
            state = json.loads(raw)
            assert state["open"] == 0
            total = 0
            for node, record in state["nodes"].items():
                n = counts.pop((s, node), 0)
                assert record["calls"] == n and record["usage"] == {
                    "input": n * inputs,
                    "output": n * outputs,
                }
                # Node spend cache is maintained only with optional limits (state.rs).
                if self.budget == "unlimited" or any(
                    flag.endswith("-limit") for flag in self.flags
                ):
                    assert (
                        record.get("spent", 0) * 10**6 + record.get("submicro_picos", 0)
                        == n * cost
                    ), (node, n, cost, record)
                total += n
            ledger = state["ledger"]
            assert (
                ledger["spent"] * 10**6 + ledger.get("submicro_picos", 0)
                == total * cost
            )
        assert not counts
        append(
            self.a.out / "checks.jsonl",
            {
                "name": self.name,
                "settled": cumulative,
                "sessions": len(states),
                "picos": cumulative * cost,
                "at": clock(),
                "db_bytes": size(self.db),
                "wal_bytes": size(str(self.db) + "-wal"),
            },
        )
