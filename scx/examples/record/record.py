"""Record a browser session to an SCX file: every screen change, pixel-exact.

    pip install playwright pillow numpy && playwright install chromium
    pip install ../../python                 # the scx package (or set PYTHONPATH and SCX_LIBRARY)
    python record.py https://example.com run.scxq           # use the page; close the window to stop
    python record.py https://example.com run.scxq -s 20     # or stop after 20 seconds
    python record.py URL run.scxq -s 20 --headless          # no window: records what the page does

Play it back with play.html (see README.md).
"""
import argparse
import os
import time

from playwright.sync_api import sync_playwright

from scx.record import Recorder

ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
ap.add_argument("url")
ap.add_argument("out")
ap.add_argument("-s", "--seconds", type=float, help="stop after this long (default: when the window is closed)")
ap.add_argument("--fps", type=float, default=5.0, help="most frames a second to keep (default 5)")
ap.add_argument("--size", default="1280x720", help="page size (default 1280x720)")
ap.add_argument("--headless", action="store_true")
a = ap.parse_args()
if a.headless and a.seconds is None:
    ap.error("--headless needs --seconds")
w, h = map(int, a.size.split("x"))

with sync_playwright() as p:
    browser = p.chromium.launch(headless=a.headless)
    page = browser.new_context(viewport={"width": w, "height": h}).new_page()
    page.goto(a.url)
    t0 = time.monotonic()
    with Recorder(page, a.out, max_fps=a.fps) as rec:
        try:
            # waiting inside Playwright keeps the frames coming; time.sleep() would not
            if a.seconds is None:
                page.wait_for_event("close", timeout=0)
            else:
                page.wait_for_timeout(a.seconds * 1000)
        except Exception:
            pass  # the window or browser was closed
    secs = time.monotonic() - t0
    try:
        browser.close()
    except Exception:
        pass

if rec.frames:
    n = os.path.getsize(a.out)
    print(f"{a.out}: {rec.frames} frames in {secs:.0f} s, {n / 1e6:.2f} MB ({n / rec.frames / 1000:.1f} KB a frame), every frame pixel-exact")
else:
    print("no frames recorded")
