"""Tests for handing back the spare pages of the guest's reused transfer buffers: each thread's
stream to the host renderer (patches/gfxstream/guest/0002, on the stream of patches/0001), the
guest Vulkan driver's copy of what a CPU wrote (patches/mesa/guest/0011, on 0008) and the
hwcomposer's (subsystems/dsa/guest/hwcomposer/src/cpu_upload.cpp). Each grew to its largest transfer and
kept it resident for the process's life. The rule is in include/dsx_spare_pages.h, tested by
tests/spare_pages_test.cpp."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
STREAM_PATCH = next((HERE.parents[2] / "patches/gfxstream/guest").glob("0002-*.patch"))
UPLOAD_PATCH = next((HERE.parents[2] / "patches/mesa/guest").glob("0011-*.patch"))
HEADER = HERE.parents[2] / "dsx/hal/graphics/include/dsx_spare_pages.h"
TESTS = HERE / "tests/test.sh"
CMAKE = HERE / "cmake/CMakeLists.txt"
HWC_UPLOAD = HERE.parents[2] / "subsystems/dsa/guest/hwcomposer/src/cpu_upload.cpp"
HWC_STREAM = HERE.parents[2] / "subsystems/dsa/guest/hwcomposer/src/host_stream.cpp"


def added(patch, name):
    """The added lines of one file in a patch."""
    text = patch.read_text(encoding="utf-8")
    for part in re.split(r"^diff --git ", text, flags=re.M):
        if part.startswith(f"a/{name} "):
            return [l[1:] for l in part.splitlines() if l.startswith("+") and not l.startswith("+++")]
    raise AssertionError(f"{patch.name} does not change {name}")


class SparePagesTests(unittest.TestCase):
    def test_nfr1_the_pages_go_back_lazily_and_the_warm_part_stays(self):
        header = HEADER.read_text(encoding="utf-8")
        # MADV_FREE, not MADV_DONTNEED: a transfer written before the kernel reclaims reuses the
        # pages without a fault, so a playing video pays nothing.
        self.assertIn("MADV_FREE", header)
        self.assertNotIn("MADV_DONTNEED", header)
        self.assertIn("kSpareKeepBytes = 256 * 1024", header)

    def test_nfr1_the_stream_hands_back_its_spare_pages_after_each_transfer(self):
        lines = added(STREAM_PATCH, "guest/OpenglSystemCommon/HvSocketStream.cpp")
        self.assertIn('#include "dsx_spare_pages.h"', lines)
        body = "\n".join(lines)
        self.assertLess(body.index("writeFully(buffer_, size)"),
                        body.index("dsx::releaseSparePages(buffer_, size)"))
        # Both guest builds of the stream find the header.
        self.assertIn("${GRAPHICS_INCLUDE_DIR}", CMAKE.read_text(encoding="utf-8"))
        self.assertIn('-I"$include" -c', TESTS.read_text(encoding="utf-8"))

    def test_nfr1_both_upload_copies_hand_back_their_spare_pages_once_the_host_has_them(self):
        lines = added(UPLOAD_PATCH, "src/gfxstream/guest/android/GrallocMinigbm.cpp")
        self.assertIn('#include "dsx_spare_pages.h"', lines)
        self.assertIn("    dsx::releaseSparePages(mUploadStaging.data(), mUploadStaging.size());", lines)
        hwc = HWC_UPLOAD.read_text(encoding="utf-8")
        self.assertIn('#include "dsx_spare_pages.h"', hwc)
        # Its own copy, when the planes went there rather than into the graphics memory the
        # host shares (test_shared_graphics_memory_patch.py).
        self.assertLess(hwc.index("host.uploadColorBuffer(colorBuffer, sent, packed"),
                        hwc.index("dsx::releaseSparePages(mStaging.data(), mStaging.size())"))
        self.assertIn("if (packed == mStaging.data()) {", hwc)

    def test_nfr1_the_hwcomposers_own_stream_hands_back_its_spare_pages_after_each_transfer(self):
        # The hwcomposer's vsock stream to the renderer carries the pictures a CPU wrote, so it
        # grew to the largest of them as the apps' streams did.
        stream = HWC_STREAM.read_text(encoding="utf-8")
        self.assertIn('#include "dsx_spare_pages.h"', stream)
        commit = stream[stream.index("int HostStream::commitBuffer(size_t size) {"):]
        commit = commit[:commit.index("\n}")]
        self.assertLess(commit.index("writeFully(mBuffer, size)"),
                        commit.index("dsx::releaseSparePages(mBuffer, size)"))
        # The image build finds the header.
        self.assertIn("${REPO_DIR}/dsx/hal/graphics/include",
                      (HERE.parents[2] / "subsystems/dsa/guest/hwcomposer/CMakeLists.txt").read_text(encoding="utf-8"))

    def test_nfr1_the_rule_is_tested_on_the_build_machine(self):
        self.assertIn('"$here/spare_pages_test.cpp"', TESTS.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
