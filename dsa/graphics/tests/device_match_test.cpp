// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// Which guest physical device is the renderer's (patch 0057): by UUID where both have one, by
// vendor, device ID and name otherwise. Dozen on a Snapdragon X left the renderer without a
// UUID, and the guest saw no device at all.

#include <cstdint>
#include <cstdio>

#include "dsa_device_match.h"

namespace {

int failures = 0;

void check(bool ok, const char* test, const char* what) {
    if (!ok) {
        std::fprintf(stderr, "%s: %s\n", test, what);
        failures++;
    }
}

const uint8_t kUuidA[16] = {1, 2, 3};
const uint8_t kUuidB[16] = {9, 9, 9};
const char* kAdreno = "Microsoft Direct3D12 (Qualcomm(R) Adreno(TM) X1-45 GPU)";

void pr3_a_device_without_a_uuid_is_found_by_its_identity() {
    const char* test = __func__;
    const dsa::DeviceIdentity renderer{0x4d4f4351, 0x36334330, kAdreno, nullptr};
    const dsa::DeviceIdentity same{0x4d4f4351, 0x36334330, kAdreno, kUuidA};
    const dsa::DeviceIdentity warp{0x1414, 0x8c, "Microsoft Direct3D12 (Microsoft Basic Render Driver)",
                                   kUuidB};
    check(dsa::isRendererDevice(renderer, same), test, "the Adreno device is shown");
    check(!dsa::isRendererDevice(renderer, warp), test, "WARP is not");
}

void pr3_the_uuid_decides_where_both_have_one() {
    const char* test = __func__;
    const dsa::DeviceIdentity renderer{1, 2, "GPU", kUuidA};
    check(dsa::isRendererDevice(renderer, {1, 2, "GPU", kUuidA}), test, "same UUID");
    check(!dsa::isRendererDevice(renderer, {1, 2, "GPU", kUuidB}), test, "another UUID");
}

void pr3_a_vulkan_1_1_instance_has_id_properties() {
    const char* test = __func__;
    check(dsa::instanceHasIdProperties((1u << 22) | (1u << 12), false), test, "1.1");
    check(dsa::instanceHasIdProperties((1u << 22) | (2u << 12), false), test, "1.2");
    check(!dsa::instanceHasIdProperties(1u << 22, false), test, "1.0 without extensions");
    check(dsa::instanceHasIdProperties(1u << 22, true), test, "1.0 with an extension");
}

}  // namespace

int main() {
    pr3_a_device_without_a_uuid_is_found_by_its_identity();
    pr3_the_uuid_decides_where_both_have_one();
    pr3_a_vulkan_1_1_instance_has_id_properties();
    if (failures) {
        std::fprintf(stderr, "%d failures\n", failures);
        return 1;
    }
    std::puts("device_match_test: ok");
    return 0;
}
