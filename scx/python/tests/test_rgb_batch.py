import gc
import unittest

import numpy as np
import scx


class TestRGBBatch(unittest.TestCase):
    def test_group_lifetime_and_parity(self):
        rng = np.random.default_rng(332)
        for w, h in [(32, 32), (37, 39), (101, 88), (13, 17), (513, 49)]:
            for group in (1, 2, 3, 9):
                with self.subTest(width=w, height=h, group=group):
                    x = rng.integers(0, 256, (h, w, 3), dtype=np.uint8)
                    y = x.copy()
                    y[-1, -1] = 0
                    frames = [x, y, x, x[:, ::-1], x.copy(), x.copy(), np.zeros_like(x)]
                    blob = scx.encode_rgb_batch(frames, group=group)
                    with scx.SequenceWriter(group=group) as writer:
                        for frame in frames:
                            writer.add(frame)
                        self.assertEqual(blob, writer.finish())
                    with scx.SequenceReader(blob) as reader:
                        it = reader.iter_grouped()
                        first = next(it)
                        first.fill(255)
                        np.testing.assert_array_equal(reader[0], x)
                        out = list(it)
                    del it, reader, first
                    gc.collect()
                    self.assertEqual(len(out), len(frames) - 1)
                    for actual, expected in zip(out, frames[1:]):
                        np.testing.assert_array_equal(actual, expected)
                    at = blob.find(b"SCH1")
                    self.assertEqual(at > 0, group > 1 and min(w, h) >= 32)
                    if at > 0:
                        damaged = bytearray(blob)
                        damaged[at + 25] ^= 1
                        with self.assertRaises(scx.ScxError):
                            with scx.SequenceReader(bytes(damaged)) as reader:
                                list(reader.iter_grouped())

    def test_few_colours_stay_scx7(self):
        x = np.zeros((300, 400, 3), dtype=np.uint8)
        x[::7, ::5] = 200
        y = x.copy()
        y[50:90, 60:200] = 90
        blob = scx.encode_rgb_batch([x, y, x])
        self.assertNotIn(b"SCH1", blob)
        np.testing.assert_array_equal(scx.SequenceReader(blob)[1], y)

    def test_invalid_inputs(self):
        x = np.zeros((32, 32, 3), dtype=np.uint8)
        for frames in ([], [x, x[:-1]], [x, x[:, :, 0]]):
            with self.assertRaises(ValueError):
                scx.encode_rgb_batch(frames)
