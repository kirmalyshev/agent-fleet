# /// script
# requires-python = ">=3.10"
# dependencies = ["playwright"]
# ///
"""Render the README's animated diagrams from diagrams.html into GIFs.

    uv run docs/images/render-diagrams.py            # every figure
    uv run docs/images/render-diagrams.py routing    # one figure, by its id

Needs ffmpeg and a Playwright Chromium (`uvx playwright install chromium`). Each <figure> in
diagrams.html is stepped through one full cycle (its data-cycle, in seconds), one frame every
100 ms, and written to docs/images/<id>.gif with its own palette, looping forever.
"""

import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent
FPS = 10
SCALE = 1.5  # device pixels per CSS pixel: sharp on GitHub, still well under 1 MB a GIF


def gif(frames: Path, out: Path) -> None:
    pattern = str(frames / "%04d.png")
    palette = frames / "palette.png"
    run = ["ffmpeg", "-loglevel", "error", "-y", "-framerate", str(FPS), "-i", pattern]
    subprocess.run([*run, "-vf", "palettegen=stats_mode=diff", str(palette)], check=True)
    subprocess.run(
        [*run, "-i", str(palette), "-lavfi",
         "paletteuse=dither=none:diff_mode=rectangle", "-loop", "0", str(out)],
        check=True,
    )


def main(only: list[str]) -> None:
    if not shutil.which("ffmpeg"):
        sys.exit("render-diagrams: ffmpeg is not on PATH")
    with sync_playwright() as p:
        browser = p.chromium.launch()
        page = browser.new_page(viewport={"width": 800, "height": 600}, device_scale_factor=SCALE)
        page.goto((HERE / "diagrams.html").as_uri() + "?static")
        ids = page.eval_on_selector_all("figure", "fs => fs.map(f => [f.id, +f.dataset.cycle])")
        for fig_id, cycle in ids:
            if only and fig_id not in only:
                continue
            fig = page.locator(f"figure#{fig_id}")
            with tempfile.TemporaryDirectory() as tmp:
                frames = Path(tmp)
                for k in range(round(cycle * FPS)):
                    page.evaluate("([id, t]) => seek(id, t)", [fig_id, k / FPS])
                    fig.screenshot(path=frames / f"{k:04d}.png")
                out = HERE / f"{fig_id}.gif"
                gif(frames, out)
                print(f"{out.name}: {round(cycle * FPS)} frames, {out.stat().st_size // 1024} KiB")
        browser.close()


if __name__ == "__main__":
    main(sys.argv[1:])
