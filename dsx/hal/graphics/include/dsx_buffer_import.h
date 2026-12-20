// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// Which memory types a guest's buffer is offered, on a device whose host-visible memory may be
// a grant of the graphics memory shared with the guest.
//
// A grant is imported host memory (VK_EXT_external_memory_host), and a buffer bound to it must
// have been made with that handle type (VkExternalMemoryBufferCreateInfo). The renderer used to
// add the handle type to every buffer of such a device. Most drivers then report the same
// memory types for the buffer as without it. Qualcomm's Adreno driver for Windows imports host
// memory into fewer types than it has, and a buffer made for imported host memory may then
// only use those. ANGLE looks for a type with the flags it wants among the ones the buffer
// reports, finds none, and fails the allocation with VK_ERROR_INCOMPATIBLE_DRIVER (-9), which
// left WebView and every other ANGLE user on the Adreno X1 without buffers.
//
// So each buffer is made the way that loses no memory type:
//
// - With the handle type, the buffer reports the types its driver gives it. It may be bound to
//   a grant, or to memory of any of those types that is not shared.
// - Without it, the buffer must never meet a grant, so it reports its types less the ones the
//   driver imports host memory into: memory of the types it keeps is never shared.
//
// The Vulkan specification makes the memory types of a buffer depend only on its flags, its
// usage and its external handle types, so one answer holds for every buffer made with the same
// flags and usage on a device.
//
// A grant is only of use where a buffer made for imported host memory can be bound to it.
// Dozen (Mesa's Vulkan on Direct3D 12) imports host memory into its host-visible types but
// gives a buffer with any external handle type none of them: it reports only its device-local
// type for it. Every buffer made for a grant then lost every host-visible type, and ANGLE,
// which needs one for its staging buffers, stopped at its start with
// VK_ERROR_FEATURE_NOT_PRESENT. So a type is a grant's only when some buffer made for imported
// host memory may be bound to it (`grantTypes`). On Dozen none is, no memory is shared, and
// every buffer keeps all its types.

#pragma once

#include <cstdint>

namespace dsx {

// The single usages a buffer made with flags 0 can have in Vulkan 1.0
// (VkBufferUsageFlagBits). A usage that holds more bits has a subset of the memory types of
// each of its bits, so a type no single usage offers is offered to no buffer.
inline constexpr uint32_t kSingleBufferUsages[] = {0x1, 0x2, 0x4, 0x8, 0x10, 0x20, 0x40, 0x80,
                                                   0x100};

// The types the shared graphics memory may be granted in: the ones the driver imports host
// memory into (`importBits`, all ones when the driver cannot say) that a buffer made for
// imported host memory may be bound to (`importBufferBits`, the union of its types over
// `kSingleBufferUsages`) and that are host visible (`hostVisibleBits`). A grant is host memory
// the guest maps, so it is never a type the guest cannot map: a driver that cannot say which
// types it imports into would otherwise have its device-local types granted.
inline uint32_t grantTypes(uint32_t importBits, uint32_t importBufferBits,
                           uint32_t hostVisibleBits) {
    return importBits & importBufferBits & hostVisibleBits;
}

struct BufferImportChoice {
    // Made with the host-allocation handle type, so a grant may be bound to it.
    bool external = false;
    // Memory types the guest is not offered for the buffer: with a plain buffer, the types
    // whose memory may be a grant, which a plain buffer cannot be bound to.
    uint32_t hiddenTypes = 0;
};

namespace detail {

// How many of the types in `wanted` have their property flags among the types in `offered`:
// an allocator that wants one of those types' flags finds them there.
inline uint32_t typesCovered(uint32_t wanted, uint32_t offered, const uint32_t* typeFlags,
                             uint32_t typeCount) {
    uint32_t covered = 0;
    for (uint32_t t = 0; t < typeCount && t < 32; ++t) {
        if (!(wanted & (1u << t))) continue;
        for (uint32_t u = 0; u < typeCount && u < 32; ++u) {
            if ((offered & (1u << u)) && typeFlags[u] == typeFlags[t]) {
                ++covered;
                break;
            }
        }
    }
    return covered;
}

}  // namespace detail

// `plainBits` and `externalBits` are the memory types the driver reports for the buffer made
// without and with the host-allocation handle type, `importBits` the types it imports the
// shared graphics memory into, and `typeFlags` each type's property flags.
inline BufferImportChoice chooseBufferImport(uint32_t plainBits, uint32_t externalBits,
                                             uint32_t importBits, const uint32_t* typeFlags,
                                             uint32_t typeCount) {
    // The handle type costs the buffer nothing, as on every driver but Adreno's.
    if ((externalBits & plainBits) == plainBits) return {true, 0};
    const uint32_t plainKept = plainBits & ~importBits;
    // No type of the plain buffer takes a grant: it is never shared and keeps all its types.
    if (plainKept == plainBits) return {false, 0};
    // Both ways lose types: the one whose remaining types still offer the flags of more of
    // the buffer's types wins, and on a tie the one that can share memory.
    const uint32_t byExternal =
        detail::typesCovered(plainBits, externalBits & plainBits, typeFlags, typeCount);
    const uint32_t byPlain = detail::typesCovered(plainBits, plainKept, typeFlags, typeCount);
    if (byExternal >= byPlain) return {true, 0};
    return {false, importBits};
}

}  // namespace dsx
