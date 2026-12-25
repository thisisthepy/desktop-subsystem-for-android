"""Tests for the guest Vulkan driver reading a coherent twin back at its first map.

include/dsa_memory_types.h gives every host-visible type a coherent twin, a discrete GPU's
uncached device-local host-visible memory included (tested by tests/memory_types_test.cpp).
guest/mesa 0007 read an allocation back at its first map only for a type the host caches, so a
coherent twin of an uncached type would start with a copy that does not hold what the device
wrote. guest/mesa 0023 asks dsa::readBackAtFirstMap instead, which also takes a coherent type.
"""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PATCH_DIR = HERE / "patches/guest/mesa"
PATCH = next(PATCH_DIR.glob("0023-*.patch"))
TRACKER = "src/gfxstream/guest/vulkan_enc/ResourceTracker.cpp"
TRANSFORM = "src/gfxstream/guest/vulkan_enc/goldfish_vk_transform_guest.cpp"


def file_hunks(patch, name):
    """The added and removed lines of one file in a patch."""
    text = patch.read_text(encoding="utf-8")
    for part in re.split(r"^diff --git ", text, flags=re.M):
        if part.startswith(f"a/{name} "):
            lines = part.splitlines()
            return ([l[1:] for l in lines if l.startswith("+") and not l.startswith("+++")],
                    [l[1:] for l in lines if l.startswith("-") and not l.startswith("---")])
    raise AssertionError(f"{patch.name} does not change {name}")


class CoherentTwinFirstMapPatchTests(unittest.TestCase):
    def test_pr3_a_coherent_twin_is_read_back_at_its_first_map(self):
        added, removed = file_hunks(PATCH, TRACKER)
        self.assertIn("                     VK_MEMORY_PROPERTY_HOST_CACHED_BIT;", removed)
        self.assertIn("            readBack = dsa::readBackAtFirstMap(", added)
        self.assertIn("        if (readBack) {", added)

    def test_pr3_the_header_reads_a_coherent_uncached_type_back_at_its_first_map(self):
        header = (HERE / "include/dsa_memory_types.h").read_text(encoding="utf-8")
        self.assertIn("((guestFlags & kMemoryHostCached) || (guestFlags & kMemoryHostCoherent))",
                      header)

    def test_pr3_the_comments_say_an_uncached_type_gets_a_twin(self):
        added, removed = file_hunks(PATCH, TRANSFORM)
        self.assertTrue(any("A type the host does not cache is not read back" in l for l in removed))
        self.assertTrue(any("does not cache gets a twin too" in l for l in added))

    def test_pr3_it_applies_after_the_patches_it_builds_on_and_its_tests_run(self):
        names = sorted(p.name for p in PATCH_DIR.glob("*.patch"))
        # After 0007 (the first map) and 0012 (the twins and dsa_memory_types.h).
        for before in ("0007-", "0012-"):
            self.assertGreater(names.index(PATCH.name),
                               names.index(next(n for n in names if n.startswith(before))))
        gate = (HERE.parent.parent / "scripts/tests/graphics-source.test.sh").read_text(
            encoding="utf-8")
        self.assertIn("uv run dsa/graphics/test_coherent_twin_first_map_patch.py", gate)


if __name__ == "__main__":
    unittest.main()
