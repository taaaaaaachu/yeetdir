"""リサイクルマーク風の3本の矢印(角で折れ曲がる帯 + 矢じり)の SVG パスを計算し、
yeetdir.svg の `<!-- recycle:start -->` から `<!-- recycle:end -->` までを書き換える。

各矢印は三角形の頂点で折れ曲がり、入ってくる辺の後半から出ていく辺の前半までを占める。
矢じりの先と次の矢印の始まりの間に隙間を空け、重ならないようにする。
出ていく側(薄い色)の帯は角を越えて延び、入ってくる側(濃い色)にかぶさる。

使い方: uv run --no-project python recycle_arrows.py yeetdir.svg
"""
import math
import re
import sys
from pathlib import Path

CX, CY = 128.0, 166.0  # マークの中心
R = 56.0  # 帯の中心線の三角形: 中心から頂点まで
W = 22.0  # 帯の幅
CUT = -0.3  # 外側の角を切り落とす位置(中心から R + W*CUT)
IN_FROM = 0.60  # 入ってくる辺のどこから帯を始めるか(辺の長さに対する割合)
SHAFT_TO = 0.29  # 出ていく辺で帯が終わる位置
HEAD_LEN = 0.23  # 矢じりの長さ(辺の長さに対する割合)
HEAD_HALF = 23.0  # 矢じりの付け根の半幅

DARK = ["#005fb8", "#0a6fcc", "#0058aa"]
LIGHT = ["#1a8fe8", "#2b9cf0", "#1584dc"]


def v(a):
    return (CX + R * math.cos(a), CY + R * math.sin(a))


def add(p, q, k=1.0):
    return (p[0] + q[0] * k, p[1] + q[1] * k)


def sub(p, q):
    return (p[0] - q[0], p[1] - q[1])


def unit(p):
    n = math.hypot(*p)
    return (p[0] / n, p[1] / n)


def outward(d):
    # 時計回り(画面座標)に進むとき、中心から離れる側の法線
    return (d[1], -d[0])


def clip(poly, p0, n, side):
    """多角形を、p0 を通り法線 n の直線で切り、side 側(+1 / -1)を残す(Sutherland–Hodgman)。"""
    def f(p):
        return side * ((p[0] - p0[0]) * n[0] + (p[1] - p0[1]) * n[1])

    out = []
    for a, b in zip(poly, poly[1:] + poly[:1]):
        fa, fb = f(a), f(b)
        if fa >= 0:
            out.append(a)
        if (fa >= 0) != (fb >= 0):
            t = fa / (fa - fb)
            out.append((a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t))
    return out


def fmt(pts):
    return "M" + " L".join(f"{x:.2f} {y:.2f}" for x, y in pts) + " Z"


def arrow(i):
    angles = [math.radians(-90 + 120 * k) for k in range(3)]  # 上, 右下, 左下(時計回り)
    vp, v0, vn = v(angles[(i - 1) % 3]), v(angles[i]), v(angles[(i + 1) % 3])
    L = math.dist(v0, vn)
    d_in, d_out = unit(sub(v0, vp)), unit(sub(vn, v0))
    n_in, n_out = outward(d_in), outward(d_out)
    # 帯の外側・内側の線どうしの交点(正三角形なので中心からの距離 R±W)
    u = unit(sub(v0, (CX, CY)))
    # 外側の角は、中心から R + W*CUT の位置で u に垂直に切り落とす
    rc = R + W * CUT
    c = (CX, CY)

    def cut(p0, d):
        t = (rc - ((p0[0] - c[0]) * u[0] + (p0[1] - c[1]) * u[1])) / (d[0] * u[0] + d[1] * u[1])
        return add(p0, d, t)

    out_in = cut(add(v0, n_in, W / 2), d_in)
    out_out = cut(add(v0, n_out, W / 2), d_out)
    mid_cut = add(c, u, rc)
    inner = add((CX, CY), u, R - W)
    p_in = add(vp, d_in, IN_FROM * L)
    p_mid = add(v0, d_out, SHAFT_TO * L)
    tip = add(v0, d_out, (SHAFT_TO + HEAD_LEN) * L)
    # 帯全体(角を切り落とした折れ帯)を一つの多角形にし、出ていく帯の内側の線で濃い側と薄い側に分ける。
    # 薄い側(出ていく帯)は角を越えて延び、濃い側(入ってくる帯)にかぶさる形になる。
    band = [
        add(p_in, n_in, W / 2), out_in, out_out,
        add(p_mid, n_out, W / 2), add(p_mid, n_out, -W / 2),
        inner, add(p_in, n_in, -W / 2),
    ]
    split = add(v0, n_out, -W / 2)  # 出ていく帯の内側の線上の点
    light = clip(band, split, n_out, +1)
    dark = clip(band, split, n_out, -1)
    # 帯と矢じりの継ぎ目に隙間が出ないよう、矢じりの付け根を少し手前から
    base = add(p_mid, d_out, -0.5)
    head = [add(base, n_out, HEAD_HALF), tip, add(base, n_out, -HEAD_HALF)]
    return (
        f'<path fill="{DARK[i]}" d="{fmt(dark)}"/>\n'
        f'    <path fill="{LIGHT[i]}" d="{fmt(light)}"/>\n'
        f'    <path fill="{LIGHT[i]}" d="{fmt(head)}"/>'
    )


def main():
    path = Path(sys.argv[1])
    svg = path.read_text(encoding="utf-8")
    body = "\n    ".join(arrow(i) for i in range(3))
    block = f"<!-- recycle:start -->\n  <g>\n    {body}\n  </g>\n  <!-- recycle:end -->"
    svg, n = re.subn(r"<!-- recycle:start -->.*?<!-- recycle:end -->", block, svg, flags=re.S)
    assert n == 1, "目印が見つからない"
    path.write_text(svg, encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
