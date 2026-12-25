// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// What the host renderer lets through of a guest app's YCbCr sampler conversion
// (dsa_ycbcr_conversion.h), run on the build machine.

#include "dsa_ycbcr_conversion.h"

#include <cstdio>

static int failures = 0;

#define EXPECT(cond)                                                                \
    do {                                                                            \
        if (!(cond)) {                                                              \
            std::fprintf(stderr, "%s:%d: expected %s\n", __FILE__, __LINE__, #cond); \
            ++failures;                                                             \
        }                                                                           \
    } while (0)

using namespace dsa::ycbcr;

namespace {

// A driver that samples a 4:2:0 format with every YCbCr feature when it is optimal, and
// linear only with cosited chroma and nearest chroma filtering.
constexpr uint32_t kOptimal = kSampledImage | kSampledImageFilterLinear | kMidpointChromaSamples |
                              kCositedChromaSamples | kConversionLinearFilter |
                              kSeparateReconstructionFilter | kExplicitForceable;
constexpr uint32_t kLinear = kSampledImage | kSampledImageFilterLinear | kCositedChromaSamples;

void pr3_a_conversion_asks_only_for_what_both_tilings_offer() {
    const uint32_t features = sharedFeatures(kOptimal, kLinear);
    // What the guest chose from the optimal features.
    Conversion asked;
    asked.xChromaOffset = kMidpoint;
    asked.yChromaOffset = kMidpoint;
    asked.chromaFilter = kFilterLinear;
    asked.forceExplicitReconstruction = true;
    const Conversion fitted = fit(asked, features);
    EXPECT(fitted.xChromaOffset == kCositedEven);
    EXPECT(fitted.yChromaOffset == kCositedEven);
    EXPECT(fitted.chromaFilter == kFilterNearest);
    EXPECT(!fitted.forceExplicitReconstruction);
    // Its sampler's filters follow the chroma filter, as the format has no separate one.
    EXPECT(samplerFilter(kFilterLinear, fitted.chromaFilter, features) == kFilterNearest);
}

void pr3_a_conversion_the_format_offers_is_left_as_it_is() {
    Conversion asked;
    asked.xChromaOffset = kMidpoint;
    asked.yChromaOffset = kCositedEven;
    asked.chromaFilter = kFilterLinear;
    EXPECT(fit(asked, kOptimal) == asked);
    EXPECT(samplerFilter(kFilterLinear, kFilterLinear, kOptimal) == kFilterLinear);
    EXPECT(samplerFilter(kFilterNearest, kFilterLinear, kOptimal) == kFilterNearest);
    // A location the format offers neither way is not changed: there is nothing to give.
    Conversion none;
    none.xChromaOffset = kMidpoint;
    EXPECT(fit(none, kSampledImage).xChromaOffset == kMidpoint);
}

void pr3_a_format_never_sampled_linear_keeps_its_optimal_features() {
    EXPECT(sharedFeatures(kOptimal, 0) == kOptimal);
    EXPECT(sharedFeatures(kOptimal, kLinear) == kLinear);
}

}  // namespace

int main() {
    pr3_a_conversion_asks_only_for_what_both_tilings_offer();
    pr3_a_conversion_the_format_offers_is_left_as_it_is();
    pr3_a_format_never_sampled_linear_keeps_its_optimal_features();
    if (failures != 0) {
        std::fprintf(stderr, "%d failed\n", failures);
        return 1;
    }
    std::printf("ycbcr conversion tests passed\n");
    return 0;
}
