// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// Copies what a CPU wrote into a layer's buffer up to the buffer's host ColorBuffer, before the
// host composes the layer or SurfaceFlinger draws it (dsx_cpu_upload.h has why and the rules).
// The hwcomposer is handed every layer SurfaceFlinger shows, client layers included, so it is
// where those buffers are copied: once for each new picture, and again only when the picture
// in a buffer it has seen changes.
//
// The planes are read through a gralloc CPU lock, the mapping every writer uses, from a clone
// of the buffer's handle. libnativewindow is opened when first needed: the binary links only
// the platform's C libraries, and the NDK's stub of it has no AHardwareBuffer_createFromHandle.

#pragma once

#include <aidl/android/hardware/common/NativeHandle.h>

#include <cstdint>
#include <functional>
#include <map>
#include <memory>
#include <vector>

#include "cpu_upload_policy.h"
#include "dsx_cpu_upload.h"
#include "host_renderer.h"

// The shared core's graphics headers declare their names in dsx; DSA's code finds them as
// its own.
namespace dsa {
using namespace dsx;
}  // namespace dsa

namespace dsa::hwc {

// A gralloc handle whose descriptors this process owns: SurfaceFlinger names a buffer by its
// slot after the first frame, so its descriptors are kept for the later uploads.
struct GrallocHandle {
    std::vector<int> fds;
    std::vector<int> ints;

    GrallocHandle() = default;
    GrallocHandle(const GrallocHandle&) = delete;
    GrallocHandle& operator=(const GrallocHandle&) = delete;
    ~GrallocHandle();

    // Duplicates the handle's descriptors. Null when one cannot be duplicated.
    static std::shared_ptr<GrallocHandle> from(
        const aidl::android::hardware::common::NativeHandle& handle);
};

class CpuUploads {
   public:
    // Copies the buffer up to `colorBuffer` if `fresh` (the layer's buffer changed, so it is a
    // new picture) or its fingerprint changed. Returns false when the buffer could not be read
    // or the host refused it; true when it was copied or did not need to be. `damage` is
    // where a fresh picture of layer `layer` differs from the one before it, when `damageKnown`:
    // an RGB buffer then gets only the rows its ColorBuffer lacks (dsx::LayerDamage).
    bool upload(HostRenderer& host, uint32_t colorBuffer, const BufferRef& buffer, bool fresh,
                int64_t layer, dsx::RowBand damage, bool damageKnown);
    // Layer `layer` is gone: what is kept of its damage goes with it.
    void forgetLayer(int64_t layer) { mDamage.erase(layer); }
    CpuUploads();
    void forget(uint32_t bufferId) {
        mTracker.forget(bufferId);
        mMappings.forget(bufferId);
        for (auto& [layer, damage] : mDamage) {
            damage.forget(bufferId);
        }
    }
    // Whether a layer of `buffer` may be shown from its ColorBuffer: it is not written by a
    // CPU, or its last copy up succeeded. A CPU-written buffer (a video's pictures) whose copy
    // failed or never happened holds zeros, solid green for YUV, or an older picture.
    bool holdsPicture(HostRenderer& host, const BufferRef& buffer) const;
    // A new host connection: its ColorBuffers hold nothing yet.
    void clear() {
        mTracker = dsx::UploadTracker{};
        mDamage.clear();
    }

   private:
    // The planes of the buffer `buffer` as the CPU wrote them: its lasting mapping where it
    // can have one, a gralloc lock otherwise (read through `read`, then unlocked).
    bool readPlanes(const BufferRef& buffer, const std::function<bool(const uint8_t* bytes)>& read,
                    int* result);

    dsx::UploadTracker mTracker;
    // Each layer's damage since each of its buffers was last uploaded.
    std::map<int64_t, dsx::LayerDamage> mDamage;
    // The buffers' lasting mappings, kept until SurfaceFlinger can no longer show them.
    BufferMappings mMappings;
    std::vector<uint8_t> mStaging;
    // The once-a-second upload line: what reached the host, counted by the planes' packed
    // size on either path, and what was kept from it.
    UploadTally mTally;
    // A failure that repeats on every picture is logged at its first and then once in a
    // while, with its count: a failure logged only once in a boot hid that no upload ever
    // succeeded.
    UploadFailureLog mFailures;
};

}  // namespace dsa::hwc
