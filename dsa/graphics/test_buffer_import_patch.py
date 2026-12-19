"""Tests for host patch 0055 and guest/mesa 0022: buffers that keep their memory types.

On a device whose host-visible memory may be a grant of the shared graphics memory, the renderer
made every buffer with the host-allocation handle type. Qualcomm's Adreno driver then keeps the
buffer to the few types it imports host memory into, and ANGLE found no type to allocate a
buffer from (VK_ERROR_INCOMPATIBLE_DRIVER). The rule is dsa_buffer_import.h, tested in
tests/buffer_import_test.cpp; these check that the renderer and the guest driver use it."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
HOST_PATCH = next((HERE / "patches").glob("0055-*.patch"))
GUEST_PATCH = next((HERE / "patches" / "guest" / "mesa").glob("0022-*.patch"))


def read(path):
    return path.read_text(encoding="utf-8")


def added(patch):
    return "\n".join(l[1:] for l in patch.splitlines()
                     if l.startswith("+") and not l.startswith("+++"))


class HostPatchTests(unittest.TestCase):
    def setUp(self):
        self.patch = read(HOST_PATCH)
        self.text = added(self.patch)

    def test_pr7_a_sharing_device_makes_each_buffer_by_the_rule(self):
        self.assertIn("return dsaCreateSharingBuffer(device, vk, pCreateInfo, pAllocator, pBuffer);",
                      self.text)
        self.assertIn("choice = dsa::chooseBufferImport(plainReqs.memoryTypeBits,", self.text)

    def test_pr7_the_answer_is_kept_for_each_flags_and_usage(self):
        self.assertIn("deviceInfo->dsaBufferImports[key] = choice;", self.text)
        self.assertIn("const bool keyed = pCreateInfo->pNext == nullptr;", self.text)

    def test_pr7_a_plain_buffer_is_not_offered_a_grants_types(self):
        self.assertEqual(self.text.count("~mBufferInfo["), 2)
        self.assertIn("bufInfo.dsaHiddenTypes = choice.external ? 0 : choice.hiddenTypes;",
                      self.text)

    def test_pr7_a_grant_is_only_ever_a_type_plain_buffers_are_kept_from(self):
        self.assertIn("if (!(importTypes & (1u << allocInfo.memoryTypeIndex))) {", self.text)
        self.assertIn("deviceInfo->dsaImportTypes = hostPointer.memoryTypeBits;", self.text)

    def test_pr7_the_patch_changes_only_the_decoder(self):
        files = re.findall(r"^diff --git a/(\S+) ", self.patch, flags=re.M)
        self.assertEqual(files, ["host/vulkan/VkDecoderGlobalState.cpp",
                                 "host/vulkan/VkDecoderInternalStructs.h"])

    def test_pr7_the_fetch_applies_0055_after_0054(self):
        self.assertIn(" 0054 0055", read(HERE / "host" / "fetch.sh"))
        fetch = read(HERE / "host" / "fetch.ps1")
        self.assertLess(fetch.index('"0054-*.patch"'), fetch.index('"0055-*.patch"'))


class GuestPatchTests(unittest.TestCase):
    def test_pr7_the_device_says_it_maps_the_shared_memory_before_a_buffer(self):
        patch = read(GUEST_PATCH)
        text = added(patch)
        self.assertIn("if (!usingDirectMapping()) askSharedMemory(enc, device);", text)
        files = re.findall(r"^diff --git a/(\S+) ", patch, flags=re.M)
        self.assertEqual(files, ["src/gfxstream/guest/vulkan_enc/ResourceTracker.cpp"])


if __name__ == "__main__":
    unittest.main()
