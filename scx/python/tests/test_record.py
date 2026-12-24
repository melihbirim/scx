"""Recorder tests with a stand-in for the Playwright page (no browser needed).
Run: python -m pytest tests"""
import base64
import io
import json
import os
import tempfile

import numpy as np
import pytest

import scx

Image = pytest.importorskip("PIL.Image")
from scx.record import Recorder  # noqa: E402


def ui(t=0, h=90, w=130):
    y, x = np.mgrid[0:h, 0:w]
    img = np.repeat(np.where((x // 6 + y // 9) % 5 == 0, 30, 230).astype(np.uint8)[:, :, None], 3, axis=2)
    img[20:50, 10 + 3 * t:40 + 3 * t] = (np.arange(3) * 50 + t * 37) % 256
    return img


def png(img):
    buf = io.BytesIO()
    Image.fromarray(img).save(buf, "PNG")
    return base64.b64encode(buf.getvalue()).decode()


class FakeCDP:
    def __init__(self):
        self.sent, self.handler = [], None
        self.late = None    # a frame that arrives while the recorder is stopping
        self.screen = None  # what a screenshot shows

    def on(self, name, fn):
        assert name == "Page.screencastFrame"
        self.handler = fn

    def send(self, method, params=None):
        self.sent.append(method)
        if method == "Page.captureScreenshot":
            if self.late is not None:
                self.frame(self.late)
            return {"data": png(self.screen)} if self.screen is not None else None

    def detach(self):
        self.sent.append("detach")

    def frame(self, img):
        self.handler({"sessionId": 1, "data": png(img)})


class FakePage:
    def __init__(self):
        self.cdp = FakeCDP()
        self.context = self

    def new_cdp_session(self, page):
        return self.cdp


def record(steps, late=None, screen=None, **kw):
    """steps: (time, frame) pairs. Returns the recorder, the frames read back, the page, the path."""
    page, now = FakePage(), [0.0]
    path = os.path.join(tempfile.mkdtemp(), "run.scxq")
    with Recorder(page, path, clock=lambda: now[0], **kw) as rec:
        for t, img in steps:
            now[0] = t
            page.cdp.frame(img)
        page.cdp.late, page.cdp.screen = late, screen
    out = [f.copy() for f in scx.SequenceReader(path)] if os.path.exists(path) else []
    return rec, out, page, path


def test_stores_changes_and_drops_repeats():
    a, b, c = ui(0), ui(1), ui(2)
    rec, out, page, path = record([(0, a), (1, a), (2, b), (3, b), (4, c), (5, a)], max_fps=None)
    assert rec.frames == 4 and rec.received == 6 and rec.times == [0, 2, 4, 5]
    assert all(np.array_equal(x, y) for x, y in zip(out, [a, b, c, a])) and len(out) == 4
    meta = json.load(open(path + ".json"))
    assert meta == {"width": 130, "height": 90, "frames": 4, "times": [0, 2, 4, 5]}
    sent = page.cdp.sent
    assert sent[0] == "Page.startScreencast" and sent.count("Page.screencastFrameAck") == 6
    assert sent[-3:] == ["Page.captureScreenshot", "Page.stopScreencast", "detach"]


def test_max_fps_keeps_the_picture_on_screen_when_a_frame_is_due():
    a, b, c, d = ui(0), ui(1), ui(2), ui(3)
    # b is replaced by c before a frame is due at 0.2; c is on screen then, and d comes later
    rec, out, _, _ = record([(0, a), (0.05, b), (0.10, c), (1.0, d)], max_fps=5)
    assert rec.times == [0, 0.2, 1.0] and all(np.array_equal(x, y) for x, y in zip(out, [a, c, d]))
    # steady changes every 0.08 s: stored frames are never closer than 0.2 s
    steps = [(round(0.08 * k, 2), ui(k % 9)) for k in range(26)]
    rec, out, _, _ = record(steps, max_fps=5)
    assert min(np.diff(rec.times)) >= 0.2 - 1e-9 and rec.frames == 12 and np.array_equal(out[-1], steps[-1][1])
    # the recording ends on the last picture, even when it arrived before a frame was due
    rec, out, _, _ = record([(0, a), (0.05, b)], max_fps=5)
    assert rec.times == [0, 0.2] and np.array_equal(out[1], b)
    # a flash that is gone within the gap leaves no frame
    rec, out, _, _ = record([(0, a), (0.05, b), (0.10, a)], max_fps=5)
    assert rec.times == [0] and len(out) == 1


def test_stop_takes_the_screen_as_it_is():
    a, b, c = ui(0), ui(1), ui(2)
    # a frame that arrives during stop() is kept, and so is the last picture of the screen
    rec, out, page, _ = record([(0, a)], late=b, screen=c, max_fps=None)
    assert rec.frames == 3 and all(np.array_equal(x, y) for x, y in zip(out, [a, b, c]))
    assert page.cdp.sent.count("Page.screencastFrameAck") == 2
    # nothing is added when the screen has not changed
    rec, out, page, _ = record([(0, a), (1, b)], screen=b, max_fps=None)
    assert rec.frames == 2 and rec.times == [0, 1] and rec.received == 3
    # a frame after the recorder has stopped is ignored
    page.cdp.frame(c)
    assert rec.frames == 2 and rec.received == 3


def test_other_sizes_are_skipped():
    a, b = ui(0), ui(1)
    rec, out, _, _ = record([(0, a), (1, ui(1, h=80)), (2, b)], max_fps=None)
    assert rec.skipped == 1 and rec.frames == 2 and np.array_equal(out[1], b)


def test_a_frame_that_cannot_be_written_is_an_error_at_the_end():
    page, path = FakePage(), os.path.join(tempfile.mkdtemp(), "missing", "run.scxq")
    with pytest.raises(FileNotFoundError):
        with Recorder(page, path):
            try:
                page.cdp.frame(ui(0))
            except FileNotFoundError:
                pass  # Playwright prints errors of event handlers, and may do no more
    # the frame held back by max_fps can't be written at the end: the others are
    path, now = os.path.join(tempfile.mkdtemp(), "run.scxq"), [0.0]
    with pytest.raises(OSError, match="disk full"):
        with Recorder(page, path, clock=lambda: now[0]) as rec:
            for now[0], t in ((0, 0), (1, 1), (1.05, 2)):
                page.cdp.frame(ui(t))

            def full(_):
                raise OSError("disk full")
            rec._writer.add = full
    assert len(scx.SequenceReader(path)) == 2 and os.path.exists(path + ".json")


def test_written_when_the_block_raises_and_nothing_without_frames():
    page, path = FakePage(), os.path.join(tempfile.mkdtemp(), "run.scxq")
    with pytest.raises(RuntimeError):
        with Recorder(page, path) as rec:
            page.cdp.frame(ui(0))
            raise RuntimeError("the run failed")
    assert rec.frames == 1 and len(scx.SequenceReader(path)) == 1
    rec, out, _, path = record([])
    assert rec.frames == 0 and not os.path.exists(path) and not os.path.exists(path + ".json")
    with pytest.raises(ValueError):
        Recorder(FakePage(), path, max_fps=0)
