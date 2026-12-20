// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// How a guest's buffer is made on a device whose host-visible memory may be a grant of the
// shared graphics memory (patch 0055): with the host-allocation handle type where that costs it
// no memory type, and otherwise plain, offered only types whose memory is never shared. The
// Adreno case is the memory a driver like Qualcomm's for Windows reports: host memory imported
// into the cached type only, and a buffer made for imported memory kept to that type.

#include <cstdint>
#include <cstdio>
#include <initializer_list>

#include "dsx_buffer_import.h"

namespace {

int failures = 0;

void check(bool ok, const char* test, const char* what) {
    if (!ok) {
        std::fprintf(stderr, "%s: %s\n", test, what);
        failures++;
    }
}

constexpr uint32_t kDeviceLocal = 0x1;
constexpr uint32_t kHostVisible = 0x2;
constexpr uint32_t kHostCoherent = 0x4;
constexpr uint32_t kHostCached = 0x8;

// 0: device local; 1: host visible and coherent; 2: host visible, coherent and cached.
const uint32_t kAdrenoTypes[] = {
    kDeviceLocal,
    kDeviceLocal | kHostVisible | kHostCoherent,
    kDeviceLocal | kHostVisible | kHostCoherent | kHostCached,
};

bool offers(const dsx::BufferImportChoice& choice, uint32_t plainBits, uint32_t externalBits,
            uint32_t type) {
    const uint32_t offered = choice.external ? externalBits : plainBits & ~choice.hiddenTypes;
    return offered & (1u << type);
}

void pr7_a_driver_that_keeps_every_type_gets_the_handle_type() {
    const char* test = __func__;
    // NVIDIA, AMD and Intel: the handle type changes nothing.
    const auto choice = dsx::chooseBufferImport(0b111, 0b111, 0b110, kAdrenoTypes, 3);
    check(choice.external, test, "the buffer may be bound to a grant");
    check(choice.hiddenTypes == 0, test, "no type is hidden");
}

void pr7_adreno_buffer_keeps_its_coherent_type_and_is_never_shared() {
    const char* test = __func__;
    // Imported host memory only in the cached type, and a buffer for it kept to that type.
    const uint32_t plain = 0b111, external = 0b100, imports = 0b100;
    const auto choice = dsx::chooseBufferImport(plain, external, imports, kAdrenoTypes, 3);
    check(!choice.external, test, "made plain");
    check(offers(choice, plain, external, 1), test, "the coherent type is offered");
    check(offers(choice, plain, external, 0), test, "the device-local type is offered");
    check(!offers(choice, plain, external, 2), test,
          "the type a grant may be is not offered to a plain buffer");
}

void pr7_a_plain_buffer_is_never_offered_a_type_a_grant_may_be() {
    const char* test = __func__;
    for (uint32_t plain = 1; plain < 8; ++plain) {
        for (uint32_t external = 0; external < 8; ++external) {
            for (uint32_t imports = 0; imports < 8; ++imports) {
                const auto choice =
                    dsx::chooseBufferImport(plain, external, imports, kAdrenoTypes, 3);
                if (choice.external) continue;
                if ((plain & ~choice.hiddenTypes) & imports) {
                    std::fprintf(stderr, "%s: plain %u external %u imports %u\n", test, plain,
                                 external, imports);
                    failures++;
                }
            }
        }
    }
}

void pr7_a_buffer_no_grant_can_back_keeps_all_its_types() {
    const char* test = __func__;
    // The buffer's types take no grant at all.
    const auto choice = dsx::chooseBufferImport(0b011, 0b000, 0b100, kAdrenoTypes, 3);
    check(!choice.external, test, "made plain");
    check(choice.hiddenTypes == 0, test, "nothing hidden");
}

void pr7_when_both_ways_lose_a_type_the_one_keeping_more_flags_wins() {
    const char* test = __func__;
    // Plain loses the cached type to the import, external keeps it and the coherent type's
    // flags through a twin: 3 is a second coherent type that imports nothing.
    const uint32_t types[] = {
        kDeviceLocal,
        kDeviceLocal | kHostVisible | kHostCoherent,
        kDeviceLocal | kHostVisible | kHostCoherent | kHostCached,
        kDeviceLocal | kHostVisible | kHostCoherent,
    };
    const uint32_t plain = 0b1111, external = 0b1101, imports = 0b0110;
    const auto choice = dsx::chooseBufferImport(plain, external, imports, types, 4);
    check(choice.external, test, "external offers every flag set the buffer has");
}

void pr7_on_dozen_no_type_is_granted_and_buffers_keep_their_host_visible_types() {
    const char* test = __func__;
    // Dozen on WARP: 0 device local, 1 host visible and coherent, 2 also cached. It imports
    // host memory into 1 and 2, or cannot say, and a buffer with an external handle type gets
    // only 0. ANGLE needs a host-visible type for every staging buffer.
    for (const uint32_t imports : {0b110u, ~0u}) {
        const uint32_t grants = dsx::grantTypes(imports, 0b001, 0b110);
        check(grants == 0, test, "no type a buffer for imported memory skips is granted");
        const uint32_t plain = 0b111, external = 0b001;
        const auto choice = dsx::chooseBufferImport(plain, external, grants, kAdrenoTypes, 3);
        check(!choice.external, test, "made plain");
        check(offers(choice, plain, external, 1), test, "the coherent type is offered");
        check(offers(choice, plain, external, 2), test, "the cached type is offered");
    }
}

void pr7_adreno_keeps_its_grant_types() {
    const char* test = __func__;
    // A buffer made for imported memory is kept to the cached type, which is the one imported.
    check(dsx::grantTypes(0b100, 0b100, 0b110) == 0b100, test,
          "the cached type is still granted");
    // A driver that keeps every type for such a buffer keeps every import type.
    check(dsx::grantTypes(0b110, 0b111, 0b110) == 0b110, test, "every import type is granted");
    // A driver that cannot say which types it imports into has only host-visible ones granted:
    // the shared memory is host memory the guest maps.
    check(dsx::grantTypes(~0u, 0b111, 0b110) == 0b110, test,
          "no device-local type is granted when the import types are unknown");
}

}  // namespace

int main() {
    pr7_on_dozen_no_type_is_granted_and_buffers_keep_their_host_visible_types();
    pr7_adreno_keeps_its_grant_types();
    pr7_a_driver_that_keeps_every_type_gets_the_handle_type();
    pr7_adreno_buffer_keeps_its_coherent_type_and_is_never_shared();
    pr7_a_plain_buffer_is_never_offered_a_type_a_grant_may_be();
    pr7_a_buffer_no_grant_can_back_keeps_all_its_types();
    pr7_when_both_ways_lose_a_type_the_one_keeping_more_flags_wins();
    if (failures) {
        std::fprintf(stderr, "%d failures\n", failures);
        return 1;
    }
    std::puts("buffer_import_test: ok");
    return 0;
}
