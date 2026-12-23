"""Tests for the host renderer's change to the shaders Intel's Windows driver refuses.

Firefox's video pipeline on an Intel Arc GPU was refused (VK_ERROR_INITIALIZATION_FAILED): its
vertex shader reads the video through a YCbCr sampler and fetches texels of other textures. The
change to the shader (dsx_texel_fetch.h) is tested in C++ (tests/texel_fetch_test.cpp). These
check that the renderer uses it for the shaders of every device on that driver only."""

import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


def function(source, signature):
    body = source[source.index(signature):]
    return body[:body.index("\n}\n")]


class TexelFetchWrapTests(unittest.TestCase):
    def setUp(self):
        self.memory = (HERE.parents[2] / "dsx/hal/graphics/renderer" / "dsx_gfx_memory.cpp").read_text(encoding="utf-8")

    def test_pr3_shaders_are_changed_only_on_the_driver_that_refuses_them(self):
        wrap = function(self.memory, "void wrap_device_table(VkDevice device, VulkanDispatch* dispatch)")
        self.assertIn("if (s_fetch_without_samplers && dispatch->vkCreateShaderModule) {", wrap)
        asks = function(self.memory, "bool refuses_fetch_beside_video(")
        self.assertIn("dsx::texel_fetch::driverNeedsIt(", asks)

    def test_pr3_the_driver_is_known_before_the_first_device_is_wrapped(self):
        install = function(self.memory, "void dsx_gfx_memory_install(void)")
        self.assertLess(install.index("s_fetch_without_samplers = "),
                        install.index("wrap_device_table(emu->getDevice()"))

    def test_nfr5_the_apps_own_shader_is_used_when_the_driver_refuses_the_changed_one(self):
        create = function(self.memory, "VKAPI_ATTR VkResult VKAPI_CALL fetching_create_shader(")
        self.assertIn("return create(device, info, callbacks, shader);", create)


if __name__ == "__main__":
    unittest.main()
