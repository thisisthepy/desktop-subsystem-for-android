"""Tests for host patch 0059 and guest Mesa patch 0028: a ColorBuffer read that found nothing
is never taken for the drawing.

The renderer answered a DMA read of a ColorBuffer with 0 whatever the read did, and the guest
copied its untouched staging memory, or a stream read's zero-filled pixels, into the buffer a
CPU reads: screencap gave a picture of zeros while the display showed the screen."""

import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
HOST = next((ROOT / "patches" / "gfxstream").glob("0059-*.patch"))
GUEST = next((ROOT / "patches" / "mesa" / "guest").glob("0028-*.patch"))


def read(path):
    return path.read_text(encoding="utf-8")


def added(patch):
    return "\n".join(l[1:] for l in patch.splitlines()
                     if l.startswith("+") and not l.startswith("+++"))


class PatchTests(unittest.TestCase):
    def test_pr3_the_renderer_says_when_a_dma_read_read_nothing(self):
        text = added(read(HOST))
        self.assertIn("bool readColorBuffer(HandleType p_colorbuffer", text)
        self.assertIn("return colorBuffer->readToBytes(", text)
        self.assertIn("return mColorBufferVk->readToBytes(", text)
        self.assertIn(": -2;", text)
        self.assertIn("is not known to the renderer", text)

    def test_pr3_the_guest_keeps_the_buffer_when_the_host_read_nothing(self):
        text = added(read(GUEST))
        self.assertIn("} else if (read != -1) {", text)
        self.assertIn("return -EIO;", text)
        self.assertIn("the device's work did not finish", text)
        self.assertIn("read back a %ux%u buffer for a CPU", text)

    def test_pr3_the_fetch_applies_0059_after_0058(self):
        self.assertIn(" 0058 0059", read(ROOT / "dsx/hal/graphics/renderer" / "fetch.sh"))
        fetch = read(ROOT / "dsx/hal/graphics/renderer" / "fetch.ps1")
        self.assertLess(fetch.index('"0058-*.patch"'), fetch.index('"0059-*.patch"'))


if __name__ == "__main__":
    unittest.main()
