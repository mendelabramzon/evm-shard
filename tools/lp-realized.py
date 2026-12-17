#!/usr/bin/env python3
"""What real liquidity positions made, day by day, over the last days -- the LP board's evidence beside its model.

For each pool: every position that held liquidity in the window (from the pool's liquidity events over the window and
a look-back before it), each day of it: the fees its liquidity earned there (liquidity x the growth of its range's own
fee counter across the day, read from an archive at the day's first and last block, or at its own changes), and what
the price's move did to it against simply holding the tokens it held at the day's start. Summed by width (half-width
in bp: up to 50, 150, 500, wider), weighted by capital and time: fees and the result after the price's move, in bp of
capital a day, each day, the days the result was above zero, and the positions and capital behind each.

The helpers are lp-check.py's (checked against the node's proved counters and against each other). Positions that live
within one block (JIT) are left out: what a passive position would make is the question.

    lp-realized.py BOARD_JSON OUT_JSON --names a,b,.. [--days 7] [--lookback 30] [--cap 60 (a width)] [--workers 8]
"""
import importlib.util
import json
import os
import sys
import time
from concurrent.futures import ThreadPoolExecutor

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("lc", os.path.join(here, "lp-check.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)

BUCKETS = [(50, "<=50"), (150, "<=150"), (500, "<=500"), (10**9, ">500")]


def bucket(half_bp):
    return next(name for top, name in BUCKETS if half_bp <= top)


def block_at(t, ref_block, ref_time):
    """The first block at or after time `t`, found from a reference block (12 s a slot, missed slots corrected)."""
    n = ref_block - int((ref_time - t) / 12)
    for _ in range(8):
        bt = lc.block_time(n)
        if abs(bt - t) < 12:
            return n if bt >= t else n + 1
        n += int((t - bt) / 12) or (1 if bt < t else -1)
    return n


def positions(pool, look, w0, w1):
    """Each position's stretches of constant liquidity that overlap [w0, w1]: (key, tl, tu, liquidity, from, to) with
    `to` the last block of the stretch (w1 for one alive at the end); stretches within one block left out."""
    if pool["v4"]:
        mods = lc.logs(lc.MANAGER, [lc.V4_MODIFY, pool["key"]], look, w1)
    else:
        mods = lc.logs(pool["key"], [lc.V3_MINT], look, w1) + lc.logs(pool["key"], [lc.V3_BURN], look, w1)
    ev = []
    for lg in mods:
        n, li = int(lg["blockNumber"], 16), int(lg["logIndex"], 16)
        w = lc.words(lg["data"])
        if pool["v4"]:
            ev.append((n, li, (lg["topics"][2], lc.signed(w[0]), lc.signed(w[1]), w[3]), lc.signed(w[2])))
        else:
            tl, tu = lc.signed(lg["topics"][2][2:]), lc.signed(lg["topics"][3][2:])
            d = int(w[1], 16) if lg["topics"][0] == lc.V3_MINT else -int(w[0], 16)
            ev.append((n, li, (lg["topics"][1], tl, tu, ""), d))
    ev.sort()
    by = {}
    for n, li, key, d in ev:
        by.setdefault(key, []).append((n, d))
    out = []
    for key, chg in by.items():
        liq, start = 0, None
        for n, d in chg:
            if liq + d < 0:  # began before the look-back: not known
                liq = 0
                start = None
                continue
            if liq > 0 and start is not None and n - 1 >= start:
                out.append((key, liq, start, n - 1))
            liq += d
            start = n
        if liq > 0 and start is not None:
            out.append((key, liq, start, w1))
    return [(k, k[1], k[2], l, max(a, w0), min(b, w1)) for (k, l, a, b) in out if b >= w0 and a <= w1 and min(b, w1) > max(a, w0)]


def realized(pool, days, lookback, cap, workers, t_end, ref):
    bounds_t = [t_end - k * 86400 for k in range(days, -1, -1)]
    bounds = [block_at(t, *ref) for t in bounds_t]
    w0, w1 = bounds[0], bounds[-1]
    block_secs = (bounds_t[-1] - bounds_t[0]) / max(1, w1 - w0)
    segs = positions(pool, w0 - lookback * 7200, w0, w1)
    # the largest by what they put to work across the window, `cap` of each width (narrow positions are moved often
    # and live short: by capital and time alone the wide ones would crowd them out)
    sq0 = lc.slot0(pool, w0)[0]
    segs.sort(key=lambda s: -lc.usd(pool, *lc.amounts(s[3], sq0, s[1], s[2])) * (s[5] - s[4]))
    kept, per = [], {}
    for sg in segs:
        bk = bucket((sg[2] - sg[1]) / 2)
        if per.get(bk, 0) < cap:
            per[bk] = per.get(bk, 0) + 1
            kept.append(sg)
    segs = kept
    # every (range, block) and every block whose price is needed, read in parallel
    pieces = []
    for (key, tl, tu, liq, a, b) in segs:
        for k in range(days):
            x, y = max(a, bounds[k]), min(b, bounds[k + 1])
            if y > x:
                pieces.append((key, tl, tu, liq, k, x, y))
    need_fg = sorted({(tl, tu, blk) for (_, tl, tu, _, _, x, y) in pieces for blk in (x, y)})
    need_px = sorted({blk for (_, _, _, _, _, x, y) in pieces for blk in (x, y)})
    with ThreadPoolExecutor(workers) as ex:
        list(ex.map(lambda blk: lc.slot0(pool, blk), need_px))
        list(ex.map(lambda r: lc.fg_inside(pool, r[0], r[1], r[2]), need_fg))
    acc = {}  # (bucket, day) -> weight, fee*weight, net*weight, positions, capital*time
    for (key, tl, tu, liq, k, x, y) in pieces:
        g_a, g_b = lc.fg_inside(pool, tl, tu, x), lc.fg_inside(pool, tl, tu, y)
        f0 = liq * ((g_b[0] - g_a[0]) & lc.M256) / lc.Q128
        f1 = liq * ((g_b[1] - g_a[1]) & lc.M256) / lc.Q128
        fees = lc.usd(pool, f0, f1)
        sq_a, sq_b = lc.slot0(pool, x)[0], lc.slot0(pool, y)[0]
        x_a, y_a = lc.amounts(liq, sq_a, tl, tu)
        x_b, y_b = lc.amounts(liq, sq_b, tl, tu)
        pb = (sq_b / 2**96) ** 2
        moved = lc.usd(pool, 0.0, (x_b - x_a) * pb + (y_b - y_a))
        cap_usd = lc.usd(pool, x_a, y_a)
        dur = (y - x) * block_secs
        if cap_usd < 100 or dur < 600:
            continue
        w = cap_usd * dur
        fee_bp = fees / cap_usd / (dur / 86400) * 1e4
        net_bp = (fees + moved) / cap_usd / (dur / 86400) * 1e4
        a = acc.setdefault((bucket((tu - tl) / 2), k), [0.0, 0.0, 0.0, set(), 0.0])
        a[0] += w
        a[1] += fee_bp * w
        a[2] += net_bp * w
        a[3].add(key)
        a[4] += cap_usd * dur / 86400
    out = {}
    for (bk, k), (w, fw, nw, keys, capday) in sorted(acc.items(), key=lambda x: (x[0][0], x[0][1])):
        o = out.setdefault(bk, {"days": [None] * days})
        o["days"][k] = {"day": k, "positions": len(keys), "capital_usd_days": round(capday, 2), "fee_bp_day": round(fw / w, 2), "net_bp_day": round(nw / w, 2)}
    for bk, o in out.items():
        ds = [d for d in o["days"] if d]
        tw = sum(d["capital_usd_days"] for d in ds)
        o["days_with_positions"] = len(ds)
        o["days_positive"] = sum(1 for d in ds if d["net_bp_day"] > 0)
        o["positions"] = max((d["positions"] for d in ds), default=0)
        o["fee_bp_day"] = round(sum(d["fee_bp_day"] * d["capital_usd_days"] for d in ds) / tw, 2) if tw else None
        o["net_bp_day"] = round(sum(d["net_bp_day"] * d["capital_usd_days"] for d in ds) / tw, 2) if tw else None
    return {"key": pool["key"], "name": pool["name"], "from_block": w0, "to_block": w1, "from_time": bounds_t[0], "to_time": bounds_t[-1], "days": days, "positions_read": len(segs), "by_width": out}


def main():
    board_path, out_path = sys.argv[1], sys.argv[2]
    argv = sys.argv[3:]
    opt = lambda k, d: argv[argv.index(k) + 1] if k in argv else d  # noqa: E731
    names = opt("--names", "").split(",")
    days, lookback, cap, workers = int(opt("--days", "7")), int(opt("--lookback", "30")), int(opt("--cap", "60")), int(opt("--workers", "8"))
    board = json.load(open(board_path))
    pools = [p for p in board["pools"] if p["name"] in names]
    head = lc.head() - 2
    ref = (head, lc.block_time(head))
    t_end = ref[1]
    result = {"at": int(time.time()), "to_block": head, "days": days, "lookback_days": lookback, "pools": []}
    for pool in pools:
        t = time.time()
        try:
            r = realized(pool, days, lookback, cap, workers, t_end, ref)
        except Exception as e:  # noqa: BLE001 -- one pool's failure is said, the rest go on
            print(f"{pool['name']}: {e}", flush=True)
            continue
        result["pools"].append(r)
        line = "; ".join(f"{bk}: {o['positions']} pos, fees {o['fee_bp_day']}, net {o['net_bp_day']} bp/day, {o['days_positive']}/{o['days_with_positions']} days up" for bk, o in r["by_width"].items())
        print(f"{pool['name']} ({r['positions_read']} stretches, {time.time() - t:.0f} s; {lc.calls}): {line}", flush=True)
        tmp = out_path + ".tmp"
        json.dump(result, open(tmp, "w"), indent=1)
        os.replace(tmp, out_path)
    print(f"done: {len(result['pools'])} pools; {lc.calls}")


if __name__ == "__main__":
    main()
