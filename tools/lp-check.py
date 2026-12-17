#!/usr/bin/env python3
"""What real liquidity positions earned, set against the LP board's ceiling for the same width.

The board (evm-shard lp) prices a position of each width from the pool's GLOBAL fee counters, credited for every block
that ends with the price inside the position's band, re-centred at the first block out of it. A real position earns
only its range's INSIDE growth: the swaps that happen while the price is inside it. Where a pool's price swings out
and back within a block, or a large swap is met by liquidity added for it alone (JIT), the two differ. This reads the
real positions of the board's top pools and says what each one earned:

  * the positions: every liquidity event of the pool in the last --days (v4 ModifyLiquidity by pool id; v3 Mint/Burn),
    each position's liquidity through the board's window;
  * a position that lived across blocks: liquidity x (fee growth inside its range at the end - at the start) / 2^128,
    the inside growth read at those blocks from an archive node (v4 StateView.getFeeGrowthInside, v3 the pool's ticks);
  * a position added and taken away in one block (JIT): its share of each swap between the two, from the Swap events;
  * its capital (the tokens its liquidity is worth at the window's price), its time in range (the pool's tick after
    each swap), and its fees in dollars a day as basis points of that capital -- all, and while in range;
  * the board's fee rate for the nearest width beside it.

The archive's word is checked against the node's own proofs: the pools' global fee counters at the block the board
read them, which evm-shard proved, must be the archive's at that block. Public endpoints only (rate limited, no keys):
state from those that serve old blocks, logs from those that allow wide ranges.

    lp-check.py BOARD_JSON OUT_DIR [--pools 10 | --names a,b,..] [--days 3] [--window board|24h]
"""
import json
import math
import os
import random
import sys
import time
import urllib.request

# ---------------------------------------------------------------------------------------------- keccak-256 (FIPS-202
# Keccak with the original 0x01 padding, as Ethereum uses it)
_RC = [0x0000000000000001, 0x0000000000008082, 0x800000000000808A, 0x8000000080008000, 0x000000000000808B, 0x0000000080000001,
       0x8000000080008081, 0x8000000000008009, 0x000000000000008A, 0x0000000000000088, 0x0000000080008009, 0x000000008000000A,
       0x000000008000808B, 0x800000000000008B, 0x8000000000008089, 0x8000000000008003, 0x8000000000008002, 0x8000000000000080,
       0x000000000000800A, 0x800000008000000A, 0x8000000080008081, 0x8000000000008080, 0x0000000080000001, 0x8000000080008008]
_ROT = [[0, 36, 3, 41, 18], [1, 44, 10, 45, 2], [62, 6, 43, 15, 61], [28, 55, 25, 21, 56], [27, 20, 39, 8, 14]]
_M = (1 << 64) - 1


def _f(a):
    for rc in _RC:
        c = [a[x][0] ^ a[x][1] ^ a[x][2] ^ a[x][3] ^ a[x][4] for x in range(5)]
        d = [c[(x - 1) % 5] ^ (((c[(x + 1) % 5] << 1) | (c[(x + 1) % 5] >> 63)) & _M) for x in range(5)]
        a = [[a[x][y] ^ d[x] for y in range(5)] for x in range(5)]
        b = [[0] * 5 for _ in range(5)]
        for x in range(5):
            for y in range(5):
                r = _ROT[x][y]
                b[y][(2 * x + 3 * y) % 5] = ((a[x][y] << r) | (a[x][y] >> (64 - r))) & _M if r else a[x][y]
        a = [[b[x][y] ^ ((~b[(x + 1) % 5][y]) & b[(x + 2) % 5][y]) for y in range(5)] for x in range(5)]
        a[0][0] ^= rc
    return a


def keccak256(data: bytes) -> bytes:
    rate = 136
    p = bytearray(data) + b"\x01" + b"\x00" * ((-len(data) - 2) % rate) + b"\x80"
    if len(p) % rate:
        raise AssertionError
    a = [[0] * 5 for _ in range(5)]
    for off in range(0, len(p), rate):
        block = p[off:off + rate]
        for i in range(rate // 8):
            a[i % 5][i // 5] ^= int.from_bytes(block[8 * i:8 * i + 8], "little")
        a = _f(a)
    return b"".join(a[i % 5][i // 5].to_bytes(8, "little") for i in range(4))


assert keccak256(b"").hex() == "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"


def sig(text):
    return "0x" + keccak256(text.encode()).hex()


def sel(text):
    return keccak256(text.encode())[:4].hex()


# ---------------------------------------------------------------------------------------------------- the network
STATE = ["https://eth.drpc.org", "https://1rpc.io/eth", "https://eth-mainnet.public.blastapi.io", "https://cloudflare-eth.com",
         "https://gateway.tenderly.co/public/mainnet"]
LOGS = [("https://rpc.mevblocker.io", 9000), ("https://rpc.flashbots.net", 1900), ("https://gateway.tenderly.co/public/mainnet", 1400)]
UA = {"Content-Type": "application/json", "User-Agent": "evm-shard-research"}
calls = {"state": 0, "logs": 0, "checked": 0}


def post(url, body, timeout=40):
    req = urllib.request.Request(url, data=json.dumps(body).encode(), headers=UA)
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read())


def state(method, params, check=0.05):
    """A state call at an old block, from the archive endpoints in turn; now and then the same asked of another and
    the two compared (a mismatch stops everything)."""
    errs = []
    order = random.sample(STATE, len(STATE))
    for url in order:
        try:
            r = post(url, {"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
            if "result" in r and r["result"] is not None:
                calls["state"] += 1
                if random.random() < check:
                    for other in order:
                        if other == url:
                            continue
                        try:
                            r2 = post(other, {"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
                        except Exception:
                            continue
                        if "result" in r2:
                            calls["checked"] += 1
                            if r2["result"] != r["result"]:
                                sys.exit(f"two archives disagree: {method} {params}: {url} {r['result']} / {other} {r2['result']}")
                            break
                return r["result"]
            errs.append((url, str(r.get("error"))[:120]))
        except Exception as e:  # noqa: BLE001 -- another endpoint is asked
            errs.append((url, str(e)[:120]))
        time.sleep(0.15)
    raise RuntimeError(f"{method}: no endpoint answered: {errs}")


def call(to, data, block):
    return state("eth_call", [{"to": to, "data": "0x" + data}, hex(block)])


def logs(address, topics, frm, to):
    """Every log of `address` with `topics` from `frm` to `to`, in ranges each endpoint allows."""
    out, at = [], frm
    while at <= to:
        for url, span in LOGS:
            end = min(to, at + span - 1)
            try:
                r = post(url, {"jsonrpc": "2.0", "id": 1, "method": "eth_getLogs", "params": [{"address": address, "fromBlock": hex(at), "toBlock": hex(end), "topics": topics}]}, timeout=60)
            except Exception:  # noqa: BLE001
                continue
            if "result" in r:
                calls["logs"] += 1
                out.extend(r["result"])
                at = end + 1
                break
        else:
            time.sleep(2)
    return out


def any_endpoint(method, params):
    """A call any endpoint may answer, asked of each in turn until one does."""
    for _ in range(5):
        for url in [u for u, _ in LOGS] + STATE:
            try:
                r = post(url, {"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
                if r.get("result") is not None:
                    return r["result"]
            except Exception:  # noqa: BLE001 -- the next is asked
                continue
        time.sleep(3)
    raise RuntimeError(f"{method}: no endpoint answered")


def head():
    return int(any_endpoint("eth_blockNumber", []), 16)


def block_time(n):
    return int(any_endpoint("eth_getBlockByNumber", [hex(n), False])["timestamp"], 16)


# ------------------------------------------------------------------------------------------------------ the pools
MANAGER = "0x000000000004444c5dc75cb358380d2e3de08a90"
STATE_VIEW = "0x7ffe42c4a5deea5b0fec41c94c136cf115597227"
V4_MODIFY = sig("ModifyLiquidity(bytes32,address,int24,int24,int256,bytes32)")
V4_SWAP = sig("Swap(bytes32,address,int128,int128,uint160,uint128,int24,uint24)")
V3_MINT = sig("Mint(address,address,int24,int24,uint128,uint256,uint256)")
V3_BURN = sig("Burn(address,int24,int24,uint128,uint256,uint256)")
V3_SWAP = sig("Swap(address,address,int256,int256,uint160,uint128,int24)")
Q128 = 1 << 128
M256 = (1 << 256) - 1


def word(x):
    return (x & M256).to_bytes(32, "big").hex()


def signed(h, bits=256):
    v = int(h, 16)
    return v - (1 << bits) if v >> (bits - 1) else v


def words(data):
    d = data[2:] if data.startswith("0x") else data
    return [d[i:i + 64] for i in range(0, len(d), 64)]


_inside = {}


def fg_inside(pool, tl, tu, block):
    """The fee growth inside [tl, tu) at the end of `block` (both tokens, X128)."""
    k = (pool["key"], tl, tu, block)
    if k not in _inside:
        _inside[k] = _fg_inside(pool, tl, tu, block)
    return _inside[k]


_glob, _ticks = {}, {}


def _tick_outside(pool, t, block):
    """A v3 tick's fee growth outside (both tokens) at a block; read once."""
    k = (pool["key"], t, block)
    if k not in _ticks:
        w = words(call(pool["key"], sel("ticks(int24)") + word(t), block))
        _ticks[k] = (int(w[2], 16), int(w[3], 16))
    return _ticks[k]


def _fg_inside(pool, tl, tu, block):
    if pool["v4"]:
        w = words(call(STATE_VIEW, sel("getFeeGrowthInside(bytes32,int24,int24)") + pool["key"][2:] + word(tl) + word(tu), block))
        return int(w[0], 16), int(w[1], 16)
    gk = (pool["key"], block)
    if gk not in _glob:
        _glob[gk] = (int(call(pool["key"], sel("feeGrowthGlobal0X128()"), block), 16), int(call(pool["key"], sel("feeGrowthGlobal1X128()"), block), 16))
    g0, g1 = _glob[gk]
    tick = slot0(pool, block)[1]
    o = [list(_tick_outside(pool, tl, block)), list(_tick_outside(pool, tu, block))]
    res = []
    for k, g in enumerate((g0, g1)):
        below = o[0][k] if tick >= tl else g - o[0][k]
        above = o[1][k] if tick < tu else g - o[1][k]
        res.append((g - below - above) & M256)
    return res[0], res[1]


_slot0 = {}


def slot0(pool, block):
    k = (pool["key"], block)
    if k not in _slot0:
        if pool["v4"]:
            w = words(call(STATE_VIEW, sel("getSlot0(bytes32)") + pool["key"][2:], block))
        else:
            w = words(call(pool["key"], sel("slot0()"), block))
        _slot0[k] = (int(w[0], 16), signed(w[1]))
    return _slot0[k]


def globals_at(pool, block):
    if pool["v4"]:
        w = words(call(STATE_VIEW, sel("getFeeGrowthGlobals(bytes32)") + pool["key"][2:], block))
        return int(w[0], 16), int(w[1], 16)
    return int(call(pool["key"], sel("feeGrowthGlobal0X128()"), block), 16), int(call(pool["key"], sel("feeGrowthGlobal1X128()"), block), 16)


def lp_part(pool, fee, zero_for_one):
    """The part of a swap's (gross) input its LPs keep: v4's swap fee less the protocol's pips (swapFee = p + l -
    p*l/1e6, the LPs keep l - p*l/1e6 = swapFee - p); v3's fee less the protocol's 1/n."""
    pf = pool.get("protocol_fee") or 0
    if pool["v4"]:
        p = (pf & 0xFFF) if zero_for_one else (pf >> 12) & 0xFFF
        return max(fee - p, 0) / 1e6
    n = (pf & 0xF) if zero_for_one else (pf >> 4) & 0xF
    return fee / 1e6 * (1 - (1 / n if n else 0))


def in_band(pool, s0, s1, lo, hi, fee):
    """What a unit of liquidity in [lo, hi] (square-root prices, raw units) earns from one swap that moved the price
    from s0 to s1: the swap's part inside the band, at the LPs' fee. Within a band the liquidity is the pool's own and
    constant, and a unit of it takes L*d(sqrt P) of token1 (price up) or L*d(1/sqrt P) of token0 (down) -- the net
    input; the gross is net / (1 - fee), of which the LPs keep their part. (token0, token1) per unit of liquidity."""
    a, b = min(max(s0, lo), hi), min(max(s1, lo), hi)
    if a == b:
        return 0.0, 0.0
    up = b > a
    keep = lp_part(pool, fee, not up) / (1 - fee / 1e6)
    return (0.0, (b - a) * keep) if up else ((1 / b - 1 / a) * keep, 0.0)


def bands(pool, sw, s_start, w0, w1, block_secs):
    """The board's positions -- each width centred on the price at a block's end, moved to the price at the first
    block that ends outside it -- with each swap's part inside the band, not the pool's whole fee growth: their fees
    in basis points a day of what the band is worth, and the share of the time they were where the swaps paid."""
    widths = [1, 5, 10, 25, 50, 100, 500, "full"]
    t1 = pool["token1"]
    out = {}
    for w in widths:
        r = 1e9 if w == "full" else math.sqrt(1 + w / 1e4)
        c = s_start
        lo, hi = (1e-30, 1e30) if w == "full" else (c / r, c * r)
        value_secs, fee_value, s, last_n, moves = 0.0, 0.0, s_start, w0, 0
        ends = {}
        for (n, li, tick, liq, i0, i1, fee, s1) in sw:
            ends[n] = s1
        for (n, li, tick, liq, i0, i1, fee, s1) in sw:
            if n > last_n:
                # the blocks since the last swap: the band is worth (per unit of liquidity, token1) what it is at its centre
                v = 2 * c if w == "full" else 2 * c * (1 - 1 / r)
                value_secs += v * (n - last_n) * block_secs
                last_n = n
            f0, f1 = in_band(pool, s, s1, lo, hi, fee)
            fee_value += f0 * s1 * s1 + f1
            s = s1
            # the block's end: outside the band, it is moved there
            if w != "full" and ends.get(n) == s1 and not (lo <= s1 <= hi):
                c, lo, hi, moves = s1, s1 / r, s1 * r, moves + 1
        v = 2 * c if w == "full" else 2 * c * (1 - 1 / r)
        value_secs += v * (w1 - last_n) * block_secs
        out[w] = {"fee_bp_day": fee_value / value_secs * 86400 * 1e4 if value_secs > 0 else None, "moves": moves}
    return out


def amounts(liq, sqrt_x96, tl, tu):
    """The tokens (raw units) a position's liquidity is worth at the price."""
    s, sa, sb = sqrt_x96 / 2**96, 1.0001 ** (tl / 2), 1.0001 ** (tu / 2)
    if s <= sa:
        return liq * (sb - sa) / (sa * sb), 0.0
    if s >= sb:
        return 0.0, liq * (sb - sa)
    return liq * (sb - s) / (s * sb), liq * (s - sa)


def usd(pool, a0, a1):
    t0, t1 = pool["token0"], pool["token1"]
    return a0 / 10 ** t0["decimals"] * (t0.get("usd") or 0) + a1 / 10 ** t1["decimals"] * (t1.get("usd") or 0)


def board_net(pool, half_bp):
    """The board's fees less loss (bp a day) for the width nearest `half_bp`."""
    bands = (pool.get("h24") or {}).get("bands") or []
    best = None
    for b in bands:
        w = b.get("half_width_bp")
        w = 1e9 if w == "full" else float(w)
        d = abs(math.log(max(half_bp, 0.5) / w)) if w < 1e9 else (0 if half_bp > 2000 else 1e9)
        if best is None or d < best[0]:
            best = (d, b)
    return best[1].get("net_bp_day") if best else None


def board_rate(pool, half_bp):
    """The board's fee rate (bp a day) for the width nearest `half_bp`, and that width."""
    bands = (pool.get("h24") or {}).get("bands") or []
    best = None
    for b in bands:
        w = b.get("half_width_bp")
        w = 1e9 if w == "full" else float(w)
        d = abs(math.log(max(half_bp, 0.5) / w)) if w < 1e9 else (0 if half_bp > 2000 else 1e9)
        if best is None or d < best[0]:
            best = (d, b)
    return (best[1].get("fee_bp_day"), best[1].get("half_width_bp")) if best else (None, None)


# ------------------------------------------------------------------------------------------------------ the check
def check(pool, w0, w1, t0, t1, days, cap=250):
    secs = max(1, t1 - t0)
    block_secs = secs / max(1, w1 - w0)
    look = w1 - int(days * 86400 / 12)
    # 1. the events: liquidity over the look-back, swaps over the window
    if pool["v4"]:
        mods = logs(MANAGER, [V4_MODIFY, pool["key"]], look, w1)
        swaps = logs(MANAGER, [V4_SWAP, pool["key"]], w0, w1)
    else:
        mods = logs(pool["key"], [V3_MINT], look, w1) + logs(pool["key"], [V3_BURN], look, w1)
        swaps = logs(pool["key"], [V3_SWAP], w0, w1)
    ev = []
    for lg in mods:
        n, li = int(lg["blockNumber"], 16), int(lg["logIndex"], 16)
        w = words(lg["data"])
        if pool["v4"]:
            key = (lg["topics"][2], signed(w[0]), signed(w[1]), w[3])
            ev.append((n, li, key, signed(w[2])))
        else:
            tl, tu = signed(lg["topics"][2][2:]), signed(lg["topics"][3][2:])
            if lg["topics"][0] == V3_MINT:
                ev.append((n, li, (lg["topics"][1], tl, tu, ""), int(w[1], 16)))
            else:
                ev.append((n, li, (lg["topics"][1], tl, tu, ""), -int(w[0], 16)))
    ev.sort()
    sw = []
    for lg in swaps:
        n, li = int(lg["blockNumber"], 16), int(lg["logIndex"], 16)
        w = words(lg["data"])
        a0, a1 = signed(w[0]), signed(w[1])
        if pool["v4"]:
            # amount0, amount1, sqrtPriceX96, liquidity, tick, fee; the swapper's side: what went in is negative
            liq, tick, fee = int(w[3], 16), signed(w[4]), int(w[5], 16)
            inn0, inn1 = (-a0 if a0 < 0 else 0), (-a1 if a1 < 0 else 0)
        else:
            fee, liq, tick = pool["fee"], int(w[3], 16), signed(w[4])
            inn0, inn1 = (a0 if a0 > 0 else 0), (a1 if a1 > 0 else 0)
        sw.append((n, li, tick, liq, inn0, inn1, fee, int(w[2], 16) / 2**96))
    sw.sort()
    # 2. each position's liquidity through the window: segments of constant liquidity
    by = {}
    for n, li, key, d in ev:
        by.setdefault(key, []).append((n, li, d))
    positions = []
    for key, chg in by.items():
        liq, segs, start = 0, [], None
        # liquidity before the look-back is not known: a position whose first event takes liquidity away began before
        before = 0
        for n, li, d in chg:
            if liq + d < 0:
                before += -(liq + d)
                liq = 0
                continue
            if liq > 0:
                segs.append((start, (n, li), liq))
            liq += d
            start = (n, li)
        if liq > 0:
            segs.append((start, (w1 + 1, 0), liq))
        for (s, e, l) in segs:
            if e[0] < w0 or s[0] > w1:
                continue
            positions.append({"owner": key[0][-40:], "tl": key[1], "tu": key[2], "salt": key[3], "liq": l, "from": s, "to": e, "unknown_before": before})
    # 3. fees: across blocks by inside growth; within one block by the swaps between. The biggest stretches first,
    #    `cap` of each kind at the most (the archive answers a few calls a second)
    lp_frac = lambda fee, zfo: lp_part(pool, fee, zfo)  # noqa: E731

    jits = [p for p in positions if p["from"][0] == p["to"][0]]
    longs = [p for p in positions if p["from"][0] != p["to"][0]]
    positions = sorted(longs, key=lambda p: -p["liq"])[:cap] + sorted(jits, key=lambda p: -p["liq"])[:cap]
    rows = []
    for p in positions:
        # across blocks: from the end of the block it took this liquidity to the end of the block before it changed
        a, b = max(p["from"][0], w0), min(p["to"][0] - 1, w1)
        same_block = p["from"][0] == p["to"][0]
        if same_block:
            n = p["from"][0]
            f0 = f1 = 0.0
            for (sn, sli, tick, liq, i0, i1, fee, _) in sw:
                if sn == n and p["from"][1] < sli < p["to"][1] and p["tl"] <= tick < p["tu"] and liq > 0:
                    share = p["liq"] / liq
                    f0 += i0 * lp_frac(fee, True) * share
                    f1 += i1 * lp_frac(fee, False) * share
            sq = slot0(pool, n - 1)[0]
            cap = usd(pool, *amounts(p["liq"], sq, p["tl"], p["tu"]))
            life = block_secs
        else:
            if b <= a:
                continue
            g_a, g_b = fg_inside(pool, p["tl"], p["tu"], a), fg_inside(pool, p["tl"], p["tu"], b)
            f0 = p["liq"] * ((g_b[0] - g_a[0]) & M256) / Q128
            f1 = p["liq"] * ((g_b[1] - g_a[1]) & M256) / Q128
            sq = slot0(pool, a)[0]
            cap = usd(pool, *amounts(p["liq"], sq, p["tl"], p["tu"]))
            life = (b - a) * block_secs
        fees = usd(pool, f0, f1)
        # against holding: the tokens it held at the start, valued at the end's price, beside what it holds at the end
        # (both at that price, in token1, then dollars): what the price's move cost it
        il = None
        if not same_block:
            sq_b = slot0(pool, b)[0]
            pb = (sq_b / 2**96) ** 2
            x_a, y_a = amounts(p["liq"], sq, p["tl"], p["tu"])
            x_b, y_b = amounts(p["liq"], sq_b, p["tl"], p["tu"])
            il = usd(pool, 0.0, (x_b - x_a) * pb + (y_b - y_a))
        # the same by the swaps inside its range, a check of in_band (not for one-block positions)
        by_swaps = None
        if not same_block:
            lo, hi = 1.0001 ** (p["tl"] / 2), 1.0001 ** (p["tu"] / 2)
            s, g0, g1 = slot0(pool, a)[0] / 2**96, 0.0, 0.0
            for (sn, sli, tick, liq, i0, i1, fee, s1) in sw:
                if sn <= a or sn > b:
                    continue
                d0, d1 = in_band(pool, s, s1, lo, hi, fee)
                g0, g1, s = g0 + d0, g1 + d1, s1
            by_swaps = usd(pool, g0 * p["liq"], g1 * p["liq"])
        # time in range: the pool's tick at the end of the first block, then after each swap until the next
        inr, last_n, last_tick = 0.0, a, slot0(pool, a)[1] if not same_block else None
        if not same_block:
            for (sn, sli, tick, liq, i0, i1, fee, _) in sw:
                if sn <= a or sn > b:
                    continue
                if last_tick is not None and p["tl"] <= last_tick < p["tu"]:
                    inr += (sn - last_n) * block_secs
                last_n, last_tick = sn, tick
            if last_tick is not None and p["tl"] <= last_tick < p["tu"]:
                inr += (b - last_n) * block_secs
        else:
            inr = life
        half_bp = (p["tu"] - p["tl"]) / 2 * 1.0  # a tick is ~1 bp
        rate, bw = board_rate(pool, half_bp)
        rows.append({**p, "from": list(p["from"]), "to": list(p["to"]), "jit": same_block, "capital_usd": cap, "fees_usd": fees, "fees_by_swaps_usd": by_swaps, "life_s": life, "in_range_s": inr,
                     "vs_hold_usd": il, "net_bp_day": (fees + il) / cap / (life / 86400) * 1e4 if il is not None and cap > 0 and life > 0 else None,
                     "bp_day": fees / cap / (life / 86400) * 1e4 if cap > 0 and life > 0 else None,
                     "bp_day_in_range": fees / cap / (inr / 86400) * 1e4 if cap > 0 and inr > 0 else None,
                     "half_bp": half_bp, "board_bp_day": rate, "board_width": bw, "board_net_bp_day": board_net(pool, half_bp)})
    # the pool's own fees in the window, swap by swap; and the board's widths with each swap's part inside the band
    real = 0.0
    for (n, li, tick, liq, i0, i1, fee, s1) in sw:
        real += usd(pool, i0 * lp_part(pool, fee, True), i1 * lp_part(pool, fee, False))
    return rows, len(sw), sum(1 for r in rows if r["jit"]), real, bands(pool, sw, slot0(pool, w0)[0] / 2**96, w0, w1, block_secs)


def main():
    board_path, out = sys.argv[1], sys.argv[2]
    argv = sys.argv[3:]
    opt = lambda k, d: argv[argv.index(k) + 1] if k in argv else d  # noqa: E731
    top, days, window = int(opt("--pools", "10")), float(opt("--days", "3")), opt("--window", "board")
    os.makedirs(out, exist_ok=True)
    board = json.load(open(board_path))
    pools = [p for p in board["pools"] if ((p.get("h24") or {}).get("best") or {}).get("usd_day") is not None]
    pools.sort(key=lambda p: -p["h24"]["best"]["usd_day"])
    names = opt("--names", "")
    pools = [p for p in board["pools"] if p["name"] in names.split(",")] if names else pools[:top]
    w1 = board["block"]
    t1 = board["at"]
    if window == "24h":
        t0 = t1 - 86400
    else:
        t0 = board["since"]
    w0 = w1 - int((t1 - t0) / 12)
    # the block whose time is the window's start (blocks are 12 s apart but for missed slots)
    for _ in range(6):
        bt = block_time(w0)
        if abs(bt - t0) < 13:
            break
        w0 += int((t0 - bt) / 12)
    t0, t1 = block_time(w0), block_time(w1)
    print(f"window: blocks {w0}..{w1} ({(t1 - t0) / 3600:.2f} h); positions from {days} days of liquidity events; {len(pools)} pools", flush=True)
    report = []
    for pool in pools:
        # the archive set against the node's own proofs: the global counters at the block the board read them
        c = pool.get("counters") or {}
        verdict = "not checked"
        if c.get("block"):
            g = globals_at(pool, c["block"])
            want = (int(c["fee_growth0"], 16), int(c["fee_growth1"], 16))
            verdict = "the archive's = the node's proved counters" if g == want else f"DIFFERS from the node's proved counters: {g} vs {want}"
        t_start = time.time()
        rows, n_swaps, n_jit, real_fees, inside = check(pool, w0, w1, t0, t1, days)
        cap = sum(r["capital_usd"] for r in rows if not r["jit"])
        fees = sum(r["fees_usd"] for r in rows)
        jit_fees = sum(r["fees_usd"] for r in rows if r["jit"])
        best = pool["h24"]["best"]
        rec = {"name": pool["name"], "key": pool["key"], "check": verdict, "swaps": n_swaps, "positions": len(rows), "jit": n_jit, "fees_usd": fees, "jit_fees_usd": jit_fees,
               "pool_fees_by_swaps_usd": real_fees, "board_fees_usd": pool["h24"].get("fees_usd"), "board_best": best, "bands_by_swaps": inside,
               "board_bands": {str(b.get("half_width_bp")): b.get("fee_bp_day") for b in pool["h24"].get("bands") or []}, "rows": rows, "secs": time.time() - t_start}
        report.append(rec)
        print(f"\n{pool['name']} ({verdict}; {n_swaps} swaps, {len(rows)} position stretches, {n_jit} added and taken away in one block; {calls})", flush=True)
        print(f"  board: best ±{best['half_width_bp']} bp: fees {best['fee_bp_day']:.1f} bp/day, ${best['usd_day']:.0f}/day on ${board['size_usd']:.0f}; pool fees ${pool['h24'].get('fees_usd') or 0:.0f} in the window")
        print(f"  the pool's LPs earned ${real_fees:,.2f} in the window by its swaps (the board says ${pool['h24'].get('fees_usd') or 0:,.2f})")
        print("  fee bp/day by width -- the board / each swap's part inside the band (moves):")
        for w, v in inside.items():
            bb = rec["board_bands"].get(str(w))
            ours = v["fee_bp_day"]
            board_s = "-" if bb is None else f"{bb:,.1f}"
            ours_s = "-" if ours is None else f"{ours:,.2f}"
            print(f"    ±{w}: {board_s:>12} / {ours_s:>10} ({v['moves']} moves)")
        print(f"  real positions: ${fees:.2f} of fees found (JIT ${jit_fees:.2f}), on ${cap:,.0f} of capital across blocks")
        for r in sorted(rows, key=lambda r: -r["fees_usd"])[:12]:
            fmt = lambda x: "-" if x is None else f"{x:,.1f}"  # noqa: E731
            bs = "" if r["fees_by_swaps_usd"] is None else f" (by swaps ${r['fees_by_swaps_usd']:,.2f})"
            if r.get("vs_hold_usd") is not None:
                bs += f", the price's move ${r['vs_hold_usd']:,.2f}: net {fmt(r['net_bp_day'])} bp/day"
            print(f"   {'JIT ' if r['jit'] else ''}{r['owner'][:8]} ±{r['half_bp']:.0f} bp  ${r['capital_usd']:,.0f}  fees ${r['fees_usd']:,.2f}{bs}  {fmt(r['bp_day'])} bp/day ({fmt(r['bp_day_in_range'])} in range, {r['in_range_s'] / max(1, r['life_s']):.0%} of {r['life_s'] / 3600:.1f} h)  board ±{r['board_width']}: fees {fmt(r['board_bp_day'])}, net {fmt(r['board_net_bp_day'])}")
        # the capital-weighted net of the positions that lived across blocks, beside the board's
        multi = [r for r in rows if not r["jit"] and r.get("net_bp_day") is not None and r["capital_usd"] > 100 and r["life_s"] > 1800]
        if multi:
            w = sum(r["capital_usd"] * r["life_s"] for r in multi)
            net = sum(r["net_bp_day"] * r["capital_usd"] * r["life_s"] for r in multi) / w
            fee = sum(r["bp_day"] * r["capital_usd"] * r["life_s"] for r in multi) / w
            print(f"  positions across blocks (over $100, over half an hour; {len(multi)}): fees {fee:,.1f} bp/day, after the price's move {net:,.1f} bp/day, weighted by capital and time")
        json.dump(report, open(os.path.join(out, "lp-check.json"), "w"), indent=1, default=str)
    print(f"\ncalls: {calls}")


if __name__ == "__main__":
    main()
