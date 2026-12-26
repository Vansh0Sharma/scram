"""Orchestrate controlled fixture traffic. No external URLs are accepted."""
import argparse
import os
import platform
import resource
import signal
import subprocess
import time
from pathlib import Path

from fixtures import mixed, fixture
from lab import Lab, ROOT, TOOL, binary, clock, request, sha, write, append


def pretrip(lab):
    rows=[]
    f=lab.fixtures[4]
    for _ in range(3):
        response=request(lab.port,f["path"],f["request"],"blocked")
        assert response.status==200 and response.read()==f["events"][0].encode()
        rows.append(dict(status=200,session="blocked",node="n0",call=int(response.headers["x-scram-call-id"])))
    return rows


def soak(a,seconds):
    with Lab(a,"mixed-"+str(seconds),mixed()+[fixture(slot=4,tools=1,mode="json")]) as lab:
        rows=pretrip(lab)
        start=clock()
        while clock()-start<seconds:
            n=min(100,max(1,int((seconds-clock()+0.1)*a.rate)))
            batch=lab.batch("steady",n,a.concurrency,rate=a.rate,pattern="refusals")
            rows.extend(batch)
            lab.validate(rows)
            append(a.out/"stability.jsonl",dict(at=clock()-start,completed=sum(r["status"]==200 for r in batch),
                   refused=sum(r["status"]==429 for r in batch),dispatches=lab.count()))
        lab.phase="cooldown"
        time.sleep(min(seconds,5))
        lab.sample()
        lab.validate(rows)
        write(a.out/"accounting.json",dict(duration_s=seconds,seed_calls=3,settled=sum(r["status"]==200 for r in rows),
              refusals=sum(r["status"]==429 for r in rows),upstream=lab.count()))
        assert lab.count()==sum(r["status"]==200 for r in rows)


def environment(a):
    info={}
    for key in ("cpuinfo","meminfo","sys/kernel/osrelease","self/cgroup"):
        path=Path("/proc")/key
        if path.exists():
            info[key]=path.read_text()[:1024]
    for key in ("cpu.max","memory.max","pids.max"):
        path=Path("/sys/fs/cgroup")/key
        if path.exists():
            info[key]=path.read_text().strip()
    return dict(schema=1,started_utc=time.strftime("%FT%TZ",time.gmtime()),cpu_count=os.cpu_count(),
                os=platform.platform(),libc=platform.libc_ver(),system=info,
                filesystem=subprocess.check_output(["df","-T" if platform.system()=="Linux" else "-h",a.out],text=True),
                file_limit=resource.getrlimit(resource.RLIMIT_NOFILE),
                version=subprocess.check_output([a.exe,"--version"],text=True).strip(),
                sha256=sha(a.exe),tool_sha256=sha(TOOL),
                tooling_commit=subprocess.check_output(["git","rev-parse","HEAD"],cwd=ROOT,text=True).strip(),
                options={k:str(v) for k,v in vars(a).items()})


def main():
    if not __debug__:
        raise RuntimeError("Assertions required")
    parser=argparse.ArgumentParser()
    parser.add_argument("profile",choices=["quick","soak"])
    parser.add_argument("--duration",choices=["5m","30m","2h","24h"],default="5m")
    parser.add_argument("--out",type=Path,default=ROOT/"target"/time.strftime("benchmark-%Y%m%d-%H%M%S"))
    parser.add_argument("--binary")
    parser.add_argument("--seed",type=int,default=1234)
    parser.add_argument("--rate",type=int,default=5)
    parser.add_argument("--concurrency",type=int,default=10)
    parser.add_argument("--interval",type=float,default=.2)
    parser.add_argument("--disk-mb",type=int,default=2048)
    a=parser.parse_args()
    assert 0<a.concurrency<=500 and 0<a.rate<=1000 and a.interval>=.05
    a.out=a.out.resolve()
    a.out.mkdir(parents=True)
    a.exe=binary(a.binary)
    write(a.out/"environment.json",environment(a))
    print(a.profile,a.out,sha(a.exe),flush=True)
    soak(a,2 if a.profile=="quick" else {"5m":300,"30m":1800,"2h":7200,"24h":86400}[a.duration])


if __name__=="__main__":
    signal.signal(signal.SIGTERM,lambda *_: (_ for _ in ()).throw(SystemExit(1)))
    main()
