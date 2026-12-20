"""A failed import of an Android hardware buffer names its cause in the log.

ANGLE turns every Vulkan result of an import into EGL_BAD_PARAMETER, so SurfaceFlinger's abort
("Could not create EGL image, err = (0x300c)") said nothing about which step failed.
"""

import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PATCH = next((HERE.parents[2] / "patches/mesa/guest").glob("0027-*.patch"))


def added_lines(text):
    return [line[1:] for line in text.splitlines() if line.startswith("+") and not line.startswith("+++")]


class ImportFailureLogs(unittest.TestCase):
    def setUp(self):
        self.added = "\n".join(added_lines(PATCH.read_text(encoding="utf-8")))

    def test_pr3_a_missing_render_control_connection_is_logged(self):
        self.assertIn("this thread has no connection to the host renderer", self.added)
        self.assertIn("has no render control encoder", self.added)

    def test_pr3_a_buffer_without_a_color_buffer_fails_its_import_with_a_log(self):
        self.assertIn("has no host ColorBuffer", self.added)
        self.assertIn("VK_ERROR_INVALID_EXTERNAL_HANDLE", self.added)

    def test_pr3_an_import_the_host_refused_is_logged(self):
        self.assertIn("the host refused to import ColorBuffer", self.added)

    def test_pr3_a_failed_color_buffer_memory_type_probe_is_logged(self):
        self.assertIn("cannot make an image to find the ColorBuffer memory type", self.added)


if __name__ == "__main__":
    unittest.main()
