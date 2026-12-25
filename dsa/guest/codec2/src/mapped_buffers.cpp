// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "mapped_buffers.h"

#include <cstring>

namespace dsa::codec2 {

namespace {

// minigbm's cros_gralloc_handle after its native_handle header, in 32-bit words: five plane
// descriptors, four strides, four offsets, four sizes, then the ID and the rest. The struct is
// packed and its descriptors fill a fixed array, so the words sit at these places whatever
// numFds says.
constexpr int kFdsWord = 0;
constexpr int kOffsetsWord = 9;
constexpr int kIdWord = 17;
constexpr int kMagicWord = 26;
constexpr int kReservedRegionWord = 32;
constexpr int kTotalSizeWord = 34;
constexpr int kHandleWords = 36;
constexpr uint32_t kCrosGrallocMagic = 0xABCDDCBA;

uint64_t word64(const int* data, int at) {
    uint64_t value = 0;
    std::memcpy(&value, data + at, sizeof(value));
    return value;
}

}  // namespace

std::optional<GrallocLayout> grallocLayout(const int* data, int numFds, int numInts) {
    if (data == nullptr || numFds < 1 || numInts < 0 || numFds + numInts < kHandleWords) {
        return std::nullopt;
    }
    if (static_cast<uint32_t>(data[kMagicWord]) != kCrosGrallocMagic) {
        return std::nullopt;
    }
    GrallocLayout layout;
    layout.id = static_cast<uint32_t>(data[kIdWord]);
    layout.fd = data[kFdsWord];
    layout.firstPlaneOffset = static_cast<uint32_t>(data[kOffsetsWord]);
    const uint64_t total = word64(data, kTotalSizeWord);
    const uint64_t reserved = word64(data, kReservedRegionWord);
    layout.planeBytes = total > reserved ? total - reserved : 0;
    if (layout.id == 0 || layout.fd < 0 || layout.planeBytes == 0) {
        return std::nullopt;
    }
    return layout;
}

const MappedBuffer* MappedBuffers::handedOut(uint32_t id) {
    ++mAsks;
    // Each buffer of a rotation of n comes back about once every n asks; one not seen for
    // twice as many is no longer in it.
    const uint64_t stale = 2 * static_cast<uint64_t>(mBuffers.size()) + 2;
    for (auto it = mBuffers.begin(); it != mBuffers.end();) {
        if (it->first != id && mAsks - it->second.lastAsk > stale) {
            mUnmap(it->second.mapped);
            it = mBuffers.erase(it);
        } else {
            ++it;
        }
    }
    auto found = mBuffers.find(id);
    if (found == mBuffers.end()) {
        return nullptr;
    }
    found->second.lastAsk = mAsks;
    return &found->second.mapped;
}

void MappedBuffers::add(uint32_t id, const MappedBuffer& mapped) {
    auto found = mBuffers.find(id);
    if (found != mBuffers.end()) {
        mUnmap(found->second.mapped);
    }
    mBuffers[id] = Entry{mapped, mAsks};
}

void MappedBuffers::forget(uint32_t id) {
    auto found = mBuffers.find(id);
    if (found == mBuffers.end()) {
        return;
    }
    mUnmap(found->second.mapped);
    mBuffers.erase(found);
}

void MappedBuffers::clear() {
    for (auto& [id, entry] : mBuffers) {
        mUnmap(entry.mapped);
    }
    mBuffers.clear();
}

}  // namespace dsa::codec2
