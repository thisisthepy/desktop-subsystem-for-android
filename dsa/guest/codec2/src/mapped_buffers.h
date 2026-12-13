// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The surface buffers a decoder writes its pictures into, mapped once for as long as they
// stay in the surface's rotation.
//
// A gralloc lock of a minigbm buffer maps its memory and the unlock unmaps it again, and each
// buffer the surface's allocator hands out is a new import. So every picture mapped a fresh
// region and took a page fault for each of its pages: some 760 for a 1080p YV12 picture, and
// with four videos playing the decoder took 264761 minor faults in 11 s. Mapped once, a
// buffer's pages fault in once, and each picture after that writes into memory already mapped.
//
// Free of Android headers, so the build machine tests it.

#pragma once

#include <cstddef>
#include <cstdint>
#include <functional>
#include <map>
#include <optional>

namespace dsa::codec2 {

// What a minigbm (cros_gralloc) handle says about its buffer: its ID, the descriptor of its
// memory (a dma-buf), the bytes its planes span, and where its first plane starts.
struct GrallocLayout {
    uint32_t id = 0;
    int fd = -1;
    uint64_t planeBytes = 0;
    uint32_t firstPlaneOffset = 0;
};

// The layout of the handle whose words (`numFds` descriptors, then `numInts` ints, as a
// native_handle holds them) are `data`, or nothing when it is not a minigbm handle.
std::optional<GrallocLayout> grallocLayout(const int* data, int numFds, int numInts);

// One plane of a mapped buffer: where it starts in the mapping, and its strides.
struct MappedPlane {
    uint64_t offset = 0;
    uint32_t pixelStride = 1;
    uint32_t rowStride = 0;
};

struct MappedBuffer {
    uint8_t* base = nullptr;
    size_t size = 0;
    // The descriptor the mapping was made from (owned), for the CPU access around each write.
    int fd = -1;
    MappedPlane y;
    MappedPlane u;
    MappedPlane v;
};

// The mapped buffers of one surface, by buffer ID. A buffer the surface has not handed out for
// more than twice as many asks as there are mapped buffers has left its rotation (the surface
// let it go, or made a new one in its place), and its mapping goes then: a mapping keeps the
// buffer's memory, which must not outlive the buffer.
class MappedBuffers {
   public:
    using Unmap = std::function<void(const MappedBuffer&)>;
    explicit MappedBuffers(Unmap unmap) : mUnmap(std::move(unmap)) {}
    ~MappedBuffers() { clear(); }
    MappedBuffers(const MappedBuffers&) = delete;
    MappedBuffers& operator=(const MappedBuffers&) = delete;

    // The surface handed out buffer `id`: its mapping, or null when it has none yet (then
    // add() one). Mappings that left the rotation go first.
    const MappedBuffer* handedOut(uint32_t id);
    // Keeps `mapped` as the mapping of `id`.
    void add(uint32_t id, const MappedBuffer& mapped);
    // Unmaps `id`, whose buffer failed a write.
    void forget(uint32_t id);
    // Unmaps every buffer: the surface or the picture size changed, or the component stopped.
    void clear();
    size_t size() const { return mBuffers.size(); }

   private:
    struct Entry {
        MappedBuffer mapped;
        uint64_t lastAsk = 0;
    };
    Unmap mUnmap;
    std::map<uint32_t, Entry> mBuffers;
    uint64_t mAsks = 0;
};

}  // namespace dsa::codec2
