// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// What the host renderer lets through of a guest app's YCbCr sampler conversion.
//
// An app samples a video picture (an Android hardware buffer of a YUV format, such as the
// decoder's YV12) through a VkSamplerYcbcrConversion, and ANGLE bakes it into the pipeline as an
// immutable sampler. The app chooses the conversion's chroma filter, chroma sample locations
// and explicit reconstruction from the features the guest reports for the format, which the
// guest takes from the host GPU's features for optimal tiling. The host's YUV ColorBuffers are
// linear (so no driver keeps them compressed), and the app's image is bound to that memory, and
// a driver may offer fewer YCbCr features for linear images. A conversion that asks for one the
// format lacks is not valid, and Intel's Windows driver refuses the pipeline made with it:
// Firefox's GPU process got VK_ERROR_INITIALIZATION_FAILED for its video pipeline and its
// video never started.
//
// So each choice the format does not offer for both tilings is replaced by one it does:
//
//  - A chroma sample location (cosited even or midpoint) the format lacks: the other one.
//  - A linear chroma filter without the linear YCbCr filter feature: nearest.
//  - Forced explicit reconstruction without the forceable feature: not forced.
//  - A sampler whose filters differ from its conversion's chroma filter, on a format without a
//    separate reconstruction filter: the chroma filter. A linear filter on a format that
//    cannot be filtered linearly: nearest.
//
// The values are Vulkan's; the header names them itself so the build machine tests it without
// the Vulkan headers.

#pragma once

#include <cstdint>

namespace dsa {
namespace ycbcr {

inline constexpr uint32_t kFilterNearest = 0;  // VK_FILTER_NEAREST
inline constexpr uint32_t kFilterLinear = 1;   // VK_FILTER_LINEAR
inline constexpr uint32_t kCositedEven = 0;    // VK_CHROMA_LOCATION_COSITED_EVEN
inline constexpr uint32_t kMidpoint = 1;       // VK_CHROMA_LOCATION_MIDPOINT

// VkFormatFeatureFlagBits.
inline constexpr uint32_t kSampledImage = 0x00000001;
inline constexpr uint32_t kSampledImageFilterLinear = 0x00001000;
inline constexpr uint32_t kMidpointChromaSamples = 0x00020000;
inline constexpr uint32_t kConversionLinearFilter = 0x00040000;
inline constexpr uint32_t kSeparateReconstructionFilter = 0x00080000;
inline constexpr uint32_t kExplicitForceable = 0x00200000;
inline constexpr uint32_t kCositedChromaSamples = 0x00800000;

// The features of a format whatever the tiling of the image it is sampled from: what both
// tilings offer. A format that cannot be sampled linear at all keeps its optimal features,
// since its images are then never linear.
inline uint32_t sharedFeatures(uint32_t optimal, uint32_t linear) {
    const uint32_t both = optimal & linear;
    return (both & kSampledImage) ? both : optimal;
}

struct Conversion {
    uint32_t xChromaOffset = kCositedEven;
    uint32_t yChromaOffset = kCositedEven;
    uint32_t chromaFilter = kFilterNearest;
    bool forceExplicitReconstruction = false;
};

inline uint32_t chromaLocation(uint32_t asked, uint32_t features) {
    const bool cosited = features & kCositedChromaSamples;
    const bool midpoint = features & kMidpointChromaSamples;
    if (asked == kCositedEven && !cosited && midpoint) {
        return kMidpoint;
    }
    if (asked == kMidpoint && !midpoint && cosited) {
        return kCositedEven;
    }
    return asked;
}

// The conversion `asked` with each choice `features` does not offer replaced by one it does.
inline Conversion fit(const Conversion& asked, uint32_t features) {
    Conversion fitted = asked;
    fitted.xChromaOffset = chromaLocation(asked.xChromaOffset, features);
    fitted.yChromaOffset = chromaLocation(asked.yChromaOffset, features);
    if (asked.chromaFilter == kFilterLinear && !(features & kConversionLinearFilter)) {
        fitted.chromaFilter = kFilterNearest;
    }
    if (asked.forceExplicitReconstruction && !(features & kExplicitForceable)) {
        fitted.forceExplicitReconstruction = false;
    }
    return fitted;
}

inline bool operator==(const Conversion& a, const Conversion& b) {
    return a.xChromaOffset == b.xChromaOffset && a.yChromaOffset == b.yChromaOffset &&
           a.chromaFilter == b.chromaFilter && a.forceExplicitReconstruction == b.forceExplicitReconstruction;
}

// The min or mag filter of a sampler that uses a conversion whose chroma filter is
// `chromaFilter`, on a format with `features`.
inline uint32_t samplerFilter(uint32_t asked, uint32_t chromaFilter, uint32_t features) {
    uint32_t filter = (features & kSeparateReconstructionFilter) ? asked : chromaFilter;
    if (filter == kFilterLinear && !(features & kSampledImageFilterLinear)) {
        filter = kFilterNearest;
    }
    return filter;
}

}  // namespace ycbcr
}  // namespace dsa
