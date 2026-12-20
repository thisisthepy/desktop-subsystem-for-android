"""Tests for host patch 0058: the driver always gets external image properties to write into.

Android's swapchain asks whether a hardware buffer's format and usage are supported with
VkPhysicalDeviceExternalImageFormatInfo and without VkExternalImageFormatProperties. The
renderer passes the host's own handle type on, and Dozen writes the properties of that handle
type through the missing structure: the renderer ended with an access violation at every boot
animation, and every guest on it lost its device."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
PATCH = next((ROOT / "patches" / "gfxstream").glob("0058-*.patch"))


def read(path):
    return path.read_text(encoding="utf-8")


def added(patch):
    return "\n".join(l[1:] for l in patch.splitlines()
                     if l.startswith("+") and not l.startswith("+++"))


class PatchTests(unittest.TestCase):
    def setUp(self):
        self.patch = read(PATCH)
        self.text = added(self.patch)

    def test_pr3_unasked_external_properties_are_given_to_the_driver(self):
        self.assertIn("!vk_find_struct<VkExternalImageFormatProperties>(pImageFormatProperties)",
                      self.text)
        self.assertIn("pImageFormatProperties->pNext = &dsaUnaskedExternalProps;", self.text)

    def test_pr3_the_callers_chain_is_given_back_on_every_return(self):
        self.assertIn("~DsaRestoreChain() { props->pNext = chain; }", self.text)

    def test_pr3_the_patch_changes_only_the_format_query(self):
        files = re.findall(r"^diff --git a/(\S+) ", self.patch, flags=re.M)
        self.assertEqual(files, ["host/vulkan/VkDecoderGlobalState.cpp"])

    def test_pr3_the_fetch_applies_0058_after_0057(self):
        self.assertIn(" 0057 0058", read(ROOT / "dsx/hal/graphics/renderer" / "fetch.sh"))
        fetch = read(ROOT / "dsx/hal/graphics/renderer" / "fetch.ps1")
        self.assertLess(fetch.index('"0057-*.patch"'), fetch.index('"0058-*.patch"'))


if __name__ == "__main__":
    unittest.main()
