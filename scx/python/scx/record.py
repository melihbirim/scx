"""Record a Playwright page to an SCX sequence, one frame per screen change.

    from scx.record import Recorder

    with Recorder(page, "run.scxq") as rec:      # a Chromium page, Playwright sync API
        ...                                      # drive the page
    rec.frames, rec.times                        # frames stored, seconds since start

Frames come from Chrome's screencast (CDP Page.startScreencast, PNG): the browser sends a frame
when the picture changes. A frame equal to the last stored one is dropped; the rest are coded
against the previous one, bit-exact. `max_fps` caps the rate (default 5): when changes come
faster, the recording holds the picture that was on screen each time a frame is due, as a camera
at that rate would see it. Frame times go next to the file as run.scxq.json.

The recording is written on exit, also when the block raised: a failed run is the one to keep.
After a kill, scx.recover("run.scxq.part", "run.scxq") saves the frames, but not their times.
Playwright delivers frames only while one of its calls runs, so wait with page.wait_for_timeout(),
not time.sleep(). stop() adds the screen as it is at that moment.
Needs Pillow (to read the PNG frames): pip install "scx-codec[pillow]".
"""
from __future__ import annotations

import base64
import io
import json
import os
import time
from typing import Callable, Optional, Union

import numpy as np

from . import SequenceWriter

__all__ = ["Recorder"]


class Recorder:
    """page: a Chromium page (Playwright sync API). key_interval, level, threads: as SequenceWriter.
    max_fps=None stores every changed frame. Afterwards: frames, times, received (pictures the
    browser sent), skipped (pictures of another size, after a viewport change)."""

    def __init__(self, page, path: Union[str, os.PathLike], key_interval: int = 60, level: int = 5, threads: int = 1,
                 max_fps: Optional[float] = 5.0, clock: Callable[[], float] = time.monotonic):
        if max_fps is not None and max_fps <= 0:
            raise ValueError("max_fps must be > 0 or None")
        self.page, self.path = page, os.path.abspath(path)  # the block may change the working directory
        self._gap = 0.0 if max_fps is None else 1.0 / max_fps
        self._clock = clock
        self._writer = SequenceWriter(self.path, key_interval=key_interval, level=level, threads=threads)
        self._cdp = None
        self._t0 = 0.0
        self._stamp0: Optional[float] = None  # browser time at the start
        self._seen = 0.0  # time of the newest frame
        self._last: Optional[np.ndarray] = None
        self._pending: Optional[tuple] = None  # (time, frame) held back by max_fps
        self._failed: Optional[Exception] = None  # the first frame that could not be written
        self.times: list = []
        self.skipped = 0
        self.received = 0

    @property
    def frames(self) -> int:
        return len(self.times)

    def start(self) -> "Recorder":
        try:
            from PIL import Image  # noqa: F401
        except ImportError as e:
            raise ImportError('scx.record needs Pillow: pip install "scx-codec[pillow]"') from e
        self._t0 = self._clock()
        self._cdp = self.page.context.new_cdp_session(self.page)
        self._cdp.on("Page.screencastFrame", self._on_frame)
        self._cdp.send("Page.startScreencast", {"format": "png", "everyNthFrame": 1})
        return self

    def _store(self, t: float, frame: np.ndarray) -> None:
        try:
            self._writer.add(frame)
        except Exception as e:
            self._failed = self._failed or e  # Playwright may only print it: stop() raises it again
            raise
        self.times.append(round(t, 3))
        self._last = frame

    def _on_frame(self, params: dict) -> None:
        if self._cdp is None:
            return
        # Chrome sends the next frame only after this one is acknowledged
        self._cdp.send("Page.screencastFrameAck", {"sessionId": params["sessionId"]})
        # the browser's own frame time when it gives one: this handler can run late
        t = self._clock() - self._t0
        stamp = (params.get("metadata") or {}).get("timestamp")
        if stamp:
            if self._stamp0 is None:
                self._stamp0 = stamp - t
            t = stamp - self._stamp0
        self._add(t, params["data"])

    def _add(self, t: float, png_base64: str) -> None:
        from PIL import Image

        t = self._seen = max(t, self._seen)
        frame = np.asarray(Image.open(io.BytesIO(base64.b64decode(png_base64))).convert("RGB"))
        self.received += 1
        if self._last is not None and frame.shape != self._last.shape:
            self.skipped += 1
            return
        # a frame is due: the held-back picture is the one that was on screen at that moment
        if self._pending is not None and t >= self.times[-1] + self._gap:
            self._flush()
        if self._last is not None and np.array_equal(frame, self._last):
            self._pending = None  # the picture is back to the stored one
            return
        if self._last is None or t >= self.times[-1] + self._gap:
            self._store(t, frame)
        else:
            self._pending = (t, frame)

    def _flush(self) -> None:
        if self._pending is not None:
            t, frame = self._pending
            self._pending = None
            self._store(max(t, self.times[-1] + self._gap), frame)

    def stop(self) -> None:
        """Take a last picture, stop the screencast and write the recording (and its .json of
        frame times). Raises the error of a frame that could not be written, after writing the others."""
        if self._writer._done or (self._cdp is None and not self.times):
            return
        if self._cdp is not None:  # else a stop() that could not write the file is called again
            try:
                # the screen as it is now: a change made just before stop() may not have been sent yet
                shot = self._cdp.send("Page.captureScreenshot", {"format": "png"})
                if shot and shot.get("data"):
                    self._add(self._clock() - self._t0, shot["data"])
                self._cdp.send("Page.stopScreencast")
            except Exception:
                pass  # the page or browser is already gone; what was captured is still written
            cdp, self._cdp = self._cdp, None
            try:
                cdp.detach()
            except Exception:
                pass
        try:
            self._flush()
        except Exception:
            pass  # raised below, after the other frames are written
        if self.times:
            self._writer._finish(False)
            shape = self._last.shape
            meta = {"width": shape[1], "height": shape[0], "frames": len(self.times), "times": self.times}
            with open(self.path + ".json", "w") as f:
                json.dump(meta, f)
        else:
            self._writer.close()
        if self._failed is not None:
            raise self._failed

    def __enter__(self) -> "Recorder":
        return self.start()

    def __exit__(self, *_) -> None:
        self.stop()
