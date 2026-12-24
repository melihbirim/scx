# SCX browser recorder

Records a browser page to one file: every screen change, pixel-exact, with its time. Plays back
in any browser.

```sh
pip install playwright pillow numpy && playwright install chromium
pip install ../../python                     # the scx package (or set PYTHONPATH and SCX_LIBRARY)
python record.py https://example.com run.scxq          # use the page; close the window to stop
python record.py https://example.com run.scxq -s 20    # or stop after 20 seconds
```

Playback:

```sh
cargo build --release --target wasm32-unknown-unknown -p scx-wasm   # rustup target add wasm32-unknown-unknown
cp ../../target/wasm32-unknown-unknown/release/scx_wasm.wasm .
python -m http.server 8000 --bind 127.0.0.1
# open http://127.0.0.1:8000/play.html?src=run.scxq   (or pick run.scxq and run.scxq.json in the page)
```

In your own script (Playwright sync API, Chromium):

```python
from scx.record import Recorder

with Recorder(page, "run.scxq"):     # written on exit, also when the block raises
    page.goto("https://example.com")
    page.click("text=More information")
```

How it works:

- Frames come from Chrome's screencast (CDP `Page.startScreencast`, PNG), which sends a frame when
  the picture changes. A frame equal to the last stored one is dropped; a still screen costs nothing.
- `max_fps` (default 5) caps the rate: when changes come faster, the recording holds the picture
  that was on screen each time a frame is due. `stop()` adds the screen as it is at that moment.
- Each frame is coded against the previous one (`SequenceWriter`), with a key frame every 60 frames.
  Frame times go to `run.scxq.json`.
- Playwright delivers frames only while one of its calls runs: wait with `page.wait_for_timeout()`,
  not `time.sleep()`.
- `play.html` decodes with the SCX WebAssembly decoder (`scx.js`, a link to `scx/js/scx.js`): play,
  pause, 1–8× speed, seek to any frame.

Measured on two scripted sessions in headless Chrome. *Streaming chat*: four questions typed,
answers streamed a word at a time, the page scrolled up and down; Chrome sent 1034 frames and 474
were stored (at most 10 a second). *Browsing*: 60 actions (page loads, scrolling, typing, clicks)
over local test pages with text, tables, code and photos; Chrome sent 372 frames and 190 were
stored (at most 5 a second). All methods code the stored frames; the second column of each pair is
the size against SCX.

| Method | Streaming chat, 58 s at 720p | | Browsing, 142 s at 1080p | | Pixel-exact |
|---|---|---|---|---|---|
| **SCX recording** | **0.50 MB** | 1.00× | **4.16 MB** | 1.00× | yes |
| Animated WebP (`scx webpanim`, level 1) | 1.15 MB | 2.29× | 5.04 MB | 1.21× | yes |
| H.264 lossy (x264 veryfast, CRF 23, 4:2:0) | 1.56 MB | 3.10× | 5.35 MB | 1.29× | no |
| Animated WebP (libwebp) | 1.47 MB | 2.91× | 5.64 MB | 1.35× | yes |
| One lossless WebP per frame (libwebp) | 6.92 MB | 14× | 8.16 MB | 1.96× | yes |
| One JPEG per frame (quality 80) | 39.41 MB | 78× | 23.19 MB | 5.57× | no |
| H.264 lossless (x264 medium) | 5.98 MB | 12× | 24.10 MB | 5.79× | yes |
| The PNG frames as Chrome sent them | 53.72 MB | 107× | 35.09 MB | 8.43× | yes |

SCX encode: 9 ms a frame at 720p, 18 ms at 1080p, one thread, before the check of
every frame (+12–43%). The player showed all 190 frames of the browsing file identical to the recorded ones, in order and after seeks. More numbers: REPORT.md.

On real websites the result depends on the page. An agent-style run across eight live sites
(143 s, 236 frames at 720p) records to 10.90 MB: 7.3× smaller than the PNG frames, 2.4× larger than
lossy H.264. On the text sites (Wikipedia, GOV.UK, MDN, Python docs, arXiv) it is 20% smaller
than lossy H.264; on news photos, a map and Hugging Face 3.5× larger.
