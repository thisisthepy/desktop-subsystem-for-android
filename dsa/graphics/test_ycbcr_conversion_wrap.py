"""Tests for the host renderer's fitting of a guest app's YCbCr conversions and samplers.

On the owner's PC (build f68e74a64, Intel Arc, Android 17, Firefox) Firefox's GPU process got
VK_ERROR_INITIALIZATION_FAILED for one pipeline with and without its pipeline cache, while the
driver's memory was far below its budget, and its video stayed at 0:00. The rule that fits a
conversion to what the GPU offers for linear and optimal images (dsa_ycbcr_conversion.h) is
tested in C++ (tests/ycbcr_conversion_test.cpp). These check that the renderer's wrapper of
every device's table uses it for both conversion calls and for the samplers made with a
conversion, and forgets a conversion with its device."""

import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


def function(source, signature):
    body = source[source.index(signature):]
    return body[:body.index("\n}\n")]


class YcbcrConversionWrapTests(unittest.TestCase):
    def setUp(self):
        self.memory = (HERE / "host" / "dsa_gfx_memory.cpp").read_text(encoding="utf-8")

    def test_pr3_both_conversion_calls_are_fitted_to_both_tilings(self):
        wrap = function(self.memory, "void wrap_device_table(VkDevice device, VulkanDispatch* dispatch)")
        self.assertIn("dispatch->vkCreateSamplerYcbcrConversion = fitted_create_conversion;", wrap)
        self.assertIn("dispatch->vkCreateSamplerYcbcrConversionKHR = fitted_create_conversion_khr;", wrap)
        self.assertIn("dispatch->vkCreateSampler = fitted_create_sampler;", wrap)
        features = function(self.memory, "uint32_t ycbcr_features(VkFormat format)")
        self.assertIn("dsa::ycbcr::sharedFeatures(properties.optimalTilingFeatures,", features)
        create = function(self.memory, "VkResult create_conversion(")
        self.assertIn("dsa::ycbcr::fit(asked, features)", create)
        self.assertIn("create(device, &changed, callbacks, conversion)", create)

    def test_pr3_a_sampler_of_a_fitted_conversion_takes_filters_its_format_allows(self):
        sampler = function(self.memory, "VKAPI_ATTR VkResult VKAPI_CALL fitted_create_sampler(")
        self.assertIn("VK_STRUCTURE_TYPE_SAMPLER_YCBCR_CONVERSION_INFO", sampler)
        self.assertIn("dsa::ycbcr::samplerFilter(", sampler)
        self.assertIn("return create(device, info, callbacks, sampler);", sampler)

    def test_pr3_a_conversion_is_forgotten_with_its_device(self):
        forget = function(self.memory, "void forget_device(VkDevice device)")
        self.assertIn("it = s_conversions.erase(it);", forget)
        destroy = function(self.memory, "void forget_conversion(VkDevice device, VkSamplerYcbcrConversion conversion)")
        self.assertIn("s_conversions.erase({device, conversion});", destroy)


if __name__ == "__main__":
    unittest.main()
