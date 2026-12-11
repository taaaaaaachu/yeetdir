# /// script
# requires-python = ">=3.10"
# dependencies = ["resvg-py", "pillow"]
# ///
"""yeetdir.svg から、exe に埋め込む yeetdir.ico を作る。

小さいサイズでもつぶれないよう、縮小ではなくサイズごとに SVG から描き出す。

使い方: uv run make_ico.py
"""
import io
from pathlib import Path

import resvg_py
from PIL import Image

HERE = Path(__file__).parent
# 右クリックメニュー(100%〜200%)、エクスプローラーの一覧・大アイコンで使われるサイズ
SIZES = [16, 20, 24, 32, 40, 48, 64, 256]


def render(svg: str, size: int) -> Image.Image:
    data = resvg_py.svg_to_bytes(svg_string=svg, width=size, height=size)
    return Image.open(io.BytesIO(bytes(data))).convert("RGBA")


def main() -> None:
    svg = (HERE / "yeetdir.svg").read_text(encoding="utf-8")
    images = [render(svg, s) for s in SIZES]
    largest = images[-1]
    largest.save(
        HERE / "yeetdir.ico",
        format="ICO",
        sizes=[(s, s) for s in SIZES],
        append_images=images[:-1],
    )


if __name__ == "__main__":
    main()
