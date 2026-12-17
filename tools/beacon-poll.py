#!/usr/bin/env python3
"""A stand-in for a consensus-layer listener where none runs (Hoodi; mainnet before cochain's listener takes
Glamsterdam's topics): a beacon node's API asked for each new slot's block and payload envelope as SSZ, each left in
DIR as block-SLOT.ssz / envelope-SLOT.ssz (written aside, then moved in whole) for `evm-shard feed` to publish on a
ring. An envelope comes after its block (its builder sends it later, or never): asked again for ~12 s.

    beacon-poll.py API DIR        e.g. https://ethereum-hoodi-beacon-api.publicnode.com /out/hoodi-feed
"""
import json
import os
import sys
import time
import urllib.request

api, out = sys.argv[1].rstrip("/"), sys.argv[2]
os.makedirs(out, exist_ok=True)


def get(path, ssz):
    accept = "application/octet-stream" if ssz else "application/json"
    req = urllib.request.Request(api + path, headers={"Accept": accept, "User-Agent": "evm-shard-poll"})
    try:
        with urllib.request.urlopen(req, timeout=10) as r:
            return r.read() if r.status == 200 else None
    except Exception:
        return None


def put(name, data):
    aside = os.path.join(out, "." + name)
    with open(aside, "wb") as f:
        f.write(data)
    os.rename(aside, os.path.join(out, name))


def head():
    raw = get("/eth/v1/beacon/headers/head", False)
    return int(json.loads(raw)["data"]["header"]["message"]["slot"]) if raw else None


last = None
while last is None:
    last = head()
    time.sleep(1)
wanted = {}  # slot -> times its envelope is asked again
while True:
    h = head()
    if h is not None:
        for s in range(last + 1, h + 1):
            b = get(f"/eth/v2/beacon/blocks/{s}", True)
            if b:
                put(f"block-{s}.ssz", b)
                wanted[s] = 12
        last = max(last, h)
    for s in sorted(wanted):
        e = get(f"/eth/v1/beacon/execution_payload_envelopes/{s}", True)
        if e:
            put(f"envelope-{s}.ssz", e)
            del wanted[s]
        else:
            wanted[s] -= 1
            if wanted[s] <= 0:
                del wanted[s]
    time.sleep(1)
