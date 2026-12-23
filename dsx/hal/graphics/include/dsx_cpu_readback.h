// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// Copying what the GPU drew back into a gralloc buffer's memory, for a CPU that reads it.
//
// A Hyper-V VM has no virtio-gpu device, so a gralloc buffer the GPU draws into has two
// copies: the guest memory minigbm allocated, which a CPU lock maps, and the host ColorBuffer
// the drawing really goes to. Nothing moves the drawing from the second to the first, so
// `screencap`, an IDE's screenshot and an ImageReader that reads frames on the CPU all saw
// zeros. On a virtio-gpu device the kernel does this move when the buffer is mapped.
//
// The guest Vulkan driver now does it, at the point the drawing is finished for the CPU: when
// it hands out a fence or semaphore for the work (SurfaceFlinger's capture, which screencap
// waits on), when it waits for that work itself, when it answers a thread that only asks that the
// work is done (glFinish in ANGLE asks for a fence's status first, and does not wait for one that
// is signalled), and when it releases a window image to its consumer (an ImageReader). It reads
// the ColorBuffer back from the host and writes it over the buffer's memory, row by row at the
// buffer's stride.
//
// Only buffers a CPU reads and the GPU draws into, and the CPU does not write, are read back.
// Every other buffer pays nothing: a process with no such buffer never waits or reads, and
// one with them reads only those a submit since the last read back may have drawn into. A
// buffer the CPU also writes keeps what the CPU wrote, which a read back would overwrite.
// The one exception is a buffer the composer also uses: SurfaceFlinger's capture asks for CPU
// writes too (GRALLOC_USAGE_SW_WRITE_OFTEN, beside the read), but only the GPU draws into it,
// and without it screencap read zeros.

#pragma once

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <iterator>
#include <unordered_map>
#include <utility>
#include <vector>

namespace dsx {

// The guest's gralloc usage bits (AHARDWAREBUFFER_USAGE_*), mirrored to keep this header free of
// platform headers.
inline constexpr uint64_t kUsageCpuReadMask = 0xFULL;
inline constexpr uint64_t kUsageCpuWriteMask = 0xF0ULL;
inline constexpr uint64_t kUsageGpuColorOutput = 1ULL << 9;
inline constexpr uint64_t kUsageComposerOverlay = 1ULL << 11;

// Whether a buffer with this usage gets the GPU's drawing copied back for the CPU.
inline bool wantsCpuReadback(uint64_t usage) {
    return (usage & kUsageCpuReadMask) != 0 && (usage & kUsageGpuColorOutput) != 0 &&
           ((usage & kUsageCpuWriteMask) == 0 || (usage & kUsageComposerOverlay) != 0);
}

// How one buffer format comes back from the host.
struct ReadbackFormat {
    // What the guest asks rcReadColorBuffer for. Its pixel size must be the size of the host
    // ColorBuffer's own pixels: the host sends those bytes as they are.
    uint32_t glFormat = 0;
    uint32_t glType = 0;
    // A pixel's size in what the host sends, and in the guest buffer.
    uint32_t hostBytesPerPixel = 0;
    uint32_t guestBytesPerPixel = 0;
};

namespace readback_gl {
inline constexpr uint32_t kRgb = 0x1907;
inline constexpr uint32_t kRgba = 0x1908;
inline constexpr uint32_t kLuminance = 0x1909;
inline constexpr uint32_t kBgraExt = 0x80E1;
inline constexpr uint32_t kUnsignedByte = 0x1401;
inline constexpr uint32_t kHalfFloat = 0x140B;
inline constexpr uint32_t kUnsignedShort565 = 0x8363;
inline constexpr uint32_t kUnsignedInt2101010Rev = 0x8368;
}  // namespace readback_gl

constexpr uint32_t readbackFourcc(char a, char b, char c, char d) {
    return uint32_t(uint8_t(a)) | (uint32_t(uint8_t(b)) << 8) | (uint32_t(uint8_t(c)) << 16) |
           (uint32_t(uint8_t(d)) << 24);
}

// The format to read a buffer of this DRM format back in, from the ColorBuffer format
// dsx_shared_color_buffer_gl_format() gives it. False for a format with no ColorBuffer of its
// own (YUV), whose ColorBuffer does not hold the buffer's layout.
inline bool readbackFormat(uint32_t drmFourcc, ReadbackFormat* out) {
    using namespace readback_gl;
    switch (drmFourcc) {
        case readbackFourcc('A', 'B', '2', '4'):  // RGBA_8888: an RGBA ColorBuffer
        case readbackFourcc('X', 'B', '2', '4'):  // RGBX_8888
            *out = {kRgba, kUnsignedByte, 4, 4};
            return true;
        case readbackFourcc('A', 'R', '2', '4'):  // BGRA_8888: a BGRA ColorBuffer
        case readbackFourcc('X', 'R', '2', '4'):
            *out = {kBgraExt, kUnsignedByte, 4, 4};
            return true;
        case readbackFourcc('B', 'G', '2', '4'):  // RGB_888: the host keeps it as RGBA
            *out = {kRgba, kUnsignedByte, 4, 3};
            return true;
        case readbackFourcc('R', 'G', '1', '6'):  // RGB_565
            *out = {kRgb, kUnsignedShort565, 2, 2};
            return true;
        case readbackFourcc('A', 'B', '4', 'H'):  // RGBA_FP16
            *out = {kRgba, kHalfFloat, 8, 8};
            return true;
        case readbackFourcc('A', 'B', '3', '0'):  // RGBA_1010102
            *out = {kRgba, kUnsignedInt2101010Rev, 4, 4};
            return true;
        case readbackFourcc('R', '8', ' ', ' '):  // R_8
            *out = {kLuminance, kUnsignedByte, 1, 1};
            return true;
        default:
            return false;
    }
}

// The bytes the host sends for a whole buffer: its rows packed, with no gap between them.
inline size_t hostReadbackSize(const ReadbackFormat& format, uint32_t width, uint32_t height) {
    return size_t(format.hostBytesPerPixel) * width * height;
}

// Writes the host's packed rows into the guest buffer, whose rows are `guestStride` bytes
// apart in the `guestSize` bytes from `guest`. False, with nothing written, when the buffer
// is too small for its size and stride or the stride for a row.
inline bool copyReadbackRows(const uint8_t* host, size_t hostSize, const ReadbackFormat& format,
                             uint32_t width, uint32_t height, uint8_t* guest, size_t guestStride,
                             size_t guestSize) {
    if (width == 0 || height == 0) return true;
    const size_t hostRow = size_t(format.hostBytesPerPixel) * width;
    const size_t guestRow = size_t(format.guestBytesPerPixel) * width;
    if (hostSize < hostRow * height || guestStride < guestRow ||
        guestSize < guestStride * (height - 1) + guestRow) {
        return false;
    }
    for (uint32_t y = 0; y < height; y++) {
        const uint8_t* from = host + hostRow * y;
        uint8_t* to = guest + guestStride * y;
        if (format.hostBytesPerPixel == format.guestBytesPerPixel) {
            std::memcpy(to, from, guestRow);
            continue;
        }
        // Fewer bytes in the guest (RGB_888 from RGBA): its pixel's first bytes, in order.
        for (uint32_t x = 0; x < width; x++) {
            std::memcpy(to + size_t(format.guestBytesPerPixel) * x,
                        from + size_t(format.hostBytesPerPixel) * x, format.guestBytesPerPixel);
        }
    }
    return true;
}

// The buffers of one process that are read back, by the Vulkan memory they are imported as, and
// which work may have drawn into each since. A drawing is given out once: whoever learns first
// that the work is done takes it, and the others find nothing left.
//
// Each piece of work given to a queue has a number, later work a higher one. The host finishes a
// queue's signals in order, so a fence or a semaphore that is signalled says that the work with
// its number and all before it on that queue is done.
//
// Not thread safe: the driver holds its lock around every call.
class CpuReadbackSet {
   public:
    void add(uint64_t memory, uint64_t device, void* buffer) {
        mEntries[memory] = Entry{device, buffer, {}};
    }
    void remove(uint64_t memory) { mEntries.erase(memory); }
    bool empty() const { return mEntries.empty(); }

    // Work given to `queue` of `device`: the GPU may draw into any of the device's buffers. With no
    // buffer to read back, which is every process but the few that read the GPU's drawing, this
    // marks nothing. Returns the work's number, never 0.
    uint64_t submitted(uint64_t device, uint64_t queue) {
        ++mLast;
        for (auto& item : mEntries) {
            if (item.second.device != device) continue;
            auto drawn = item.second.drawn.emplace(queue, Drawn{mLast, mLast}).first;
            drawn->second.last = mLast;
        }
        return mLast;
    }

    // The number of the last work given to any queue, 0 before the first.
    uint64_t last() const { return mLast; }

    // Whether work may have drawn into a buffer of `device` that nobody has read back since.
    bool pending(uint64_t device) const {
        for (const auto& item : mEntries) {
            if (item.second.device == device && !item.second.drawn.empty()) return true;
        }
        return false;
    }

    // `queue` has finished its work up to number `upTo`: the buffers that work may have drawn into
    // and nobody has read back since. The caller reads them back now. One that later work or
    // another queue may still draw into stays pending for that work alone.
    std::vector<void*> takeFinished(uint64_t device, uint64_t queue, uint64_t upTo) {
        std::vector<void*> buffers;
        for (auto& item : mEntries) {
            Entry& entry = item.second;
            if (entry.device != device) continue;
            auto drawn = entry.drawn.find(queue);
            if (drawn == entry.drawn.end() || drawn->second.first > upTo) continue;
            buffers.push_back(entry.buffer);
            if (finish(drawn->second, upTo)) entry.drawn.erase(drawn);
        }
        return buffers;
    }

    // The same when every queue of `device` has finished its work up to number `upTo`.
    std::vector<void*> takeFinished(uint64_t device, uint64_t upTo) {
        std::vector<void*> buffers;
        for (auto& item : mEntries) {
            Entry& entry = item.second;
            if (entry.device != device) continue;
            bool taken = false;
            for (auto drawn = entry.drawn.begin(); drawn != entry.drawn.end();) {
                if (drawn->second.first > upTo) {
                    ++drawn;
                    continue;
                }
                taken = true;
                drawn = finish(drawn->second, upTo) ? entry.drawn.erase(drawn) : std::next(drawn);
            }
            if (taken) buffers.push_back(entry.buffer);
        }
        return buffers;
    }

    // Work number `submit` on `queue` moves the timeline semaphore `semaphore` to `value` when it
    // is done. Only signals of work with a drawing nobody has read back are kept.
    void signals(uint64_t semaphore, uint64_t value, uint64_t queue, uint64_t submit) {
        std::vector<Signal>& kept = mSignals[semaphore];
        kept.push_back(Signal{value, queue, submit});
        kept.erase(std::remove_if(kept.begin(), kept.end(),
                                  [this](const Signal& signal) { return !awaited(signal); }),
                   kept.end());
        if (kept.empty()) mSignals.erase(semaphore);
    }

    // Whether a value of `semaphore` can say that a drawing is done.
    bool hasSignals(uint64_t semaphore) const { return mSignals.count(semaphore) != 0; }

    // `semaphore` has reached `value`: the buffers to read back now, each once.
    std::vector<void*> takeReached(uint64_t device, uint64_t semaphore, uint64_t value) {
        std::vector<void*> buffers;
        auto found = mSignals.find(semaphore);
        if (found == mSignals.end()) return buffers;
        std::vector<Signal> later;
        for (const Signal& signal : found->second) {
            if (signal.value > value) {
                later.push_back(signal);
                continue;
            }
            for (void* buffer : takeFinished(device, signal.queue, signal.submit)) {
                if (std::find(buffers.begin(), buffers.end(), buffer) == buffers.end()) {
                    buffers.push_back(buffer);
                }
            }
        }
        if (later.empty()) {
            mSignals.erase(found);
        } else {
            found->second = std::move(later);
        }
        return buffers;
    }

    void forgetSemaphore(uint64_t semaphore) { mSignals.erase(semaphore); }

   private:
    // The first and the last work on a queue that may have drawn into a buffer since it was read
    // back.
    struct Drawn {
        uint64_t first;
        uint64_t last;
    };
    struct Entry {
        uint64_t device;
        void* buffer;
        std::unordered_map<uint64_t, Drawn> drawn;  // by queue
    };
    struct Signal {
        uint64_t value;
        uint64_t queue;
        uint64_t submit;
    };

    // The work up to number `upTo` is read back. Returns whether that was all of it.
    static bool finish(Drawn& drawn, uint64_t upTo) {
        if (drawn.last <= upTo) return true;
        drawn.first = upTo + 1;
        return false;
    }

    bool awaited(const Signal& signal) const {
        for (const auto& item : mEntries) {
            auto drawn = item.second.drawn.find(signal.queue);
            if (drawn != item.second.drawn.end() && drawn->second.first <= signal.submit) {
                return true;
            }
        }
        return false;
    }

    std::unordered_map<uint64_t, Entry> mEntries;
    std::unordered_map<uint64_t, std::vector<Signal>> mSignals;  // by semaphore
    uint64_t mLast = 0;
};

}  // namespace dsx
