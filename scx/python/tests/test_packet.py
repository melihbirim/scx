"""Stream packets (SCXP). Run: python -m pytest tests"""
import random
from pathlib import Path

import numpy as np
import pytest

import scx
from scx import PacketStatus as S

from test_scx import ui

VECTORS = Path(__file__).resolve().parents[2] / "scx-core" / "tests" / "packet_vectors.txt"


def test_vectors():
    """The scripted session every implementation must agree on (scx-core/tests/packet.rs)."""
    if not VECTORS.exists():  # tests run from an installed copy, without the repository
        pytest.skip("no packet_vectors.txt")
    lines = VECTORS.read_text().splitlines()
    assert len(lines) == 19
    with scx.PacketDecoder(max_pixels=4096) as dec:
        for k, line in enumerate(lines):
            want, packet, *px = line.split(" ")
            st = dec.push(bytes.fromhex(packet))
            assert st.name == want, k
            if st == S.OK:
                f, i = dec.frame(), dec.frame_info()
                assert f.shape == (i.height, i.width, i.channels)
                # the same bytes as the Rust decoder: re-encoded as a key frame, the pixel checksum in the header matches
                with scx.PacketEncoder(0) as e:
                    assert e.encode(f)[48:56] == bytes.fromhex(px[0])[::-1], k


def test_lossy_network_never_shows_a_wrong_frame():
    rnd = random.Random(1)
    frames = [ui(t=t % 30) for t in range(150)]
    for loss in (1, 5, 10, 20):
        with scx.PacketEncoder(stream_id=9, key_interval=12) as enc, scx.PacketDecoder(stream_id=9) as dec:
            ok = 0
            for k, f in enumerate(frames):
                p = enc.encode(f, key=dec.needs_keyframe and k % 3 == 0)
                st, info = scx.packet_info(p)
                assert st == S.OK and (info.stream_id, info.seq, info.width, info.height, info.channels) == (9, k, 130, 90, 3)
                assert info.key == enc.last_was_key and info.payload_len == len(p) - 60
                roll = rnd.randrange(100)
                if roll < loss:
                    continue
                if roll < loss + 5:  # damaged
                    bad = bytearray(p)
                    bad[rnd.randrange(len(p))] ^= 1 << rnd.randrange(8)
                    assert dec.push(bad) in (S.CORRUPT_PACKET, S.UNSUPPORTED_VERSION)
                    continue
                st = dec.push(p)
                assert st in (S.OK, S.NEED_KEYFRAME)
                assert dec.push(p) == S.DUPLICATE
                if st == S.OK:
                    ok += 1
                    assert dec.frame_info().seq == k and np.array_equal(dec.frame(), f)
            assert ok > 20


def test_reference_is_the_decoders_own():
    with scx.PacketEncoder(1) as enc, scx.PacketDecoder() as dec:
        assert dec.frame() is None and dec.needs_keyframe
        assert dec.push(enc.encode(ui(t=0))) == S.OK
        dec.frame()[:] = 0  # the caller's copy: scribbling on it changes nothing
        assert dec.push(enc.encode(ui(t=1))) == S.OK and not enc.last_was_key
        assert np.array_equal(dec.frame(), ui(t=1))
        # a new shape is a key frame; another stream's delta is refused
        assert dec.push(enc.encode(ui(ch=1))) == S.OK and enc.last_was_key
        assert dec.frame().shape == (90, 130)
        with scx.PacketEncoder(2) as other:
            other.encode(ui())
            assert dec.push(other.encode(ui(t=1))) == S.WRONG_STREAM
        assert dec.push(b"SCXP") == S.CORRUPT_PACKET
