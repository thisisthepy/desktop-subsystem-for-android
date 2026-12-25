"""Tests for host patch 0056: ColorBuffer formats a driver takes only with less, and no abort.

Qualcomm's Adreno X1-85 driver refused RGBA8 as gfxstream asks for it, the renderer found no
memory type for ColorBuffers and stopped itself at every start. The order of the queries is
dsa_color_buffer_formats.h, tested in tests/color_buffer_formats_test.cpp; these check that the
renderer uses it and fails the start with a reason instead."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PATCH = next((HERE / "patches").glob("0056-*.patch"))


def read(path):
    return path.read_text(encoding="utf-8")


def added(patch):
    return "\n".join(l[1:] for l in patch.splitlines()
                     if l.startswith("+") and not l.startswith("+++"))


def removed(patch):
    return "\n".join(l[1:] for l in patch.splitlines()
                     if l.startswith("-") and not l.startswith("---"))


class PatchTests(unittest.TestCase):
    def setUp(self):
        self.patch = read(PATCH)
        self.text = added(self.patch)

    def test_pr3_each_format_is_asked_again_with_less(self):
        self.assertIn("for (int i = 0; i < dsa::kFormatQueryCount; ++i) {", self.text)
        self.assertIn("dsaQueryImageFormat(vk, physdev, info, query.external)", self.text)

    def test_pr3_a_format_taken_without_the_handle_type_is_made_without_it(self):
        self.assertIn("mDeviceInfo.supportsExternalMemoryExport && dsaFormatExportableLocked(vkFormat);",
                      self.text)
        self.assertIn("infoPtr->externalMemoryCompatible = dsaExportable;", self.text)

    def test_nfr5_no_color_buffer_fails_the_start_instead_of_aborting(self):
        self.assertIn('<< "Failed to find memory type for ColorBuffers.";', removed(self.patch))
        self.assertIn("if (!fb->m_emulationVk->initFeatures(std::move(vkEmulationFeatures))) {",
                      self.text)
        self.assertIn("bool initFeatures(Features features);", self.text)

    def test_pr3_the_patch_changes_only_the_emulation_and_its_start(self):
        files = re.findall(r"^diff --git a/(\S+) ", self.patch, flags=re.M)
        self.assertEqual(files, ["host/FrameBuffer.cpp", "host/vulkan/VkCommonOperations.cpp",
                                 "host/vulkan/VkCommonOperations.h"])

    def test_pr3_the_fetch_applies_0056_after_0055(self):
        self.assertIn(" 0055 0056", read(HERE / "host" / "fetch.sh"))
        fetch = read(HERE / "host" / "fetch.ps1")
        self.assertLess(fetch.index('"0055-*.patch"'), fetch.index('"0056-*.patch"'))


if __name__ == "__main__":
    unittest.main()
