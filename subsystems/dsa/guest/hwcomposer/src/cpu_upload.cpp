// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "cpu_upload.h"

#include <android/hardware_buffer.h>
#include <cutils/native_handle.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <linux/dma-buf.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#include <cerrno>

#include <cinttypes>
#include <cstring>
#include <ctime>
#include <mutex>
#include <string>

#include "dsx_hardware_buffer_import.h"
#include "dsx_spare_pages.h"
#include "log.h"

// The shared core's graphics headers declare their names in dsx; DSA's code finds them as
// its own.
namespace dsa {
using namespace dsx;
}  // namespace dsa

namespace dsa::hwc {

namespace {

// The libnativewindow calls a CPU lock needs, opened once.
struct NativeWindow {
    using CreateFromHandle = int (*)(const AHardwareBuffer_Desc*, const native_handle_t*, int32_t,
                                     AHardwareBuffer**);
    using Lock = int (*)(AHardwareBuffer*, uint64_t, int32_t, const ARect*, void**);
    using Unlock = int (*)(AHardwareBuffer*, int32_t*);
    using Release = void (*)(AHardwareBuffer*);

    CreateFromHandle createFromHandle = nullptr;
    Lock lock = nullptr;
    Unlock unlock = nullptr;
    Release release = nullptr;

    bool ok() const { return createFromHandle && lock && unlock && release; }

    static const NativeWindow& get() {
        static NativeWindow calls;
        static std::once_flag once;
        std::call_once(once, [] {
            void* library = dlopen("libnativewindow.so", RTLD_NOW | RTLD_LOCAL);
            if (!library) {
                HWC_LOGE("cannot open libnativewindow.so (%s): what a CPU writes into a layer "
                         "will not reach the host",
                         dlerror());
                return;
            }
            calls.createFromHandle = reinterpret_cast<CreateFromHandle>(
                dlsym(library, "AHardwareBuffer_createFromHandle"));
            calls.lock = reinterpret_cast<Lock>(dlsym(library, "AHardwareBuffer_lock"));
            calls.unlock = reinterpret_cast<Unlock>(dlsym(library, "AHardwareBuffer_unlock"));
            calls.release = reinterpret_cast<Release>(dlsym(library, "AHardwareBuffer_release"));
            if (!calls.ok()) {
                HWC_LOGE("libnativewindow.so lacks a CPU lock call: what a CPU writes into a "
                         "layer will not reach the host");
            }
        });
        return calls;
    }
};

uint64_t monotonicNs() {
    timespec now = {};
    clock_gettime(CLOCK_MONOTONIC, &now);
    return uint64_t(now.tv_sec) * 1000000000ULL + uint64_t(now.tv_nsec);
}

}  // namespace

GrallocHandle::~GrallocHandle() {
    for (int fd : fds) {
        if (fd >= 0) {
            close(fd);
        }
    }
}

std::shared_ptr<GrallocHandle> GrallocHandle::from(
    const aidl::android::hardware::common::NativeHandle& handle) {
    auto owned = std::make_shared<GrallocHandle>();
    owned->fds.reserve(handle.fds.size());
    for (const auto& fd : handle.fds) {
        const int copy = fd.get() >= 0 ? dup(fd.get()) : -1;
        if (fd.get() >= 0 && copy < 0) {
            return nullptr;
        }
        owned->fds.push_back(copy);
    }
    owned->ints = handle.ints;
    return owned;
}

namespace {

void unmapPlanes(const BufferMappings::Mapping& mapping) {
    munmap(const_cast<uint8_t*>(mapping.base), mapping.size);
    close(mapping.fd);
}

// Brackets the CPU's reads of a mapped dma-buf, as its exporter asks.
bool syncRead(int fd, uint64_t flags) {
    dma_buf_sync sync = {};
    sync.flags = flags | DMA_BUF_SYNC_READ;
    while (ioctl(fd, DMA_BUF_IOCTL_SYNC, &sync) != 0) {
        if (errno != EINTR && errno != EAGAIN) {
            return false;
        }
    }
    return true;
}

}  // namespace

CpuUploads::CpuUploads() : mMappings(unmapPlanes) {}

bool CpuUploads::readPlanes(const BufferRef& buffer,
                            const std::function<bool(const uint8_t* bytes)>& read, int* result) {
    *result = 0;
    const GrallocHandle& owned = *buffer.handle;
    // A minigbm buffer is one dma-buf, its planes at their offsets: mapped once, read in place.
    const BufferMappings::Mapping* mapping =
        owned.fds.empty() || owned.fds[0] < 0 || buffer.planeBytes == 0
            ? nullptr
            : mMappings.of(buffer.id, [&owned, &buffer] {
                  BufferMappings::Mapping made;
                  const int fd = fcntl(owned.fds[0], F_DUPFD_CLOEXEC, 0);
                  if (fd < 0) {
                      return made;
                  }
                  void* base = mmap(nullptr, size_t(buffer.planeBytes), PROT_READ, MAP_SHARED, fd, 0);
                  if (base == MAP_FAILED) {
                      close(fd);
                      return made;
                  }
                  made.base = static_cast<const uint8_t*>(base);
                  made.size = size_t(buffer.planeBytes);
                  made.fd = fd;
                  return made;
              });
    const uint64_t first = buffer.planeCount ? buffer.offsets[0] : 0;
    if (mapping && first < mapping->size) {
        if (!syncRead(mapping->fd, DMA_BUF_SYNC_START)) {
            *result = -errno;
            mMappings.forget(buffer.id);
            return false;
        }
        const bool ok = read(mapping->base + first);
        syncRead(mapping->fd, DMA_BUF_SYNC_END);
        return ok;
    }

    // Through a gralloc lock: the buffer is imported, mapped and unmapped for this picture.
    const NativeWindow& calls = NativeWindow::get();
    if (!calls.ok()) {
        return false;
    }
    // The handle as gralloc laid it out: the descriptors, then the ints.
    std::vector<uint8_t> storage(sizeof(native_handle_t) +
                                 (owned.fds.size() + owned.ints.size()) * sizeof(int));
    auto* native = reinterpret_cast<native_handle_t*>(storage.data());
    native->version = sizeof(native_handle_t);
    native->numFds = static_cast<int>(owned.fds.size());
    native->numInts = static_cast<int>(owned.ints.size());
    std::memcpy(&native->data[0], owned.fds.data(), owned.fds.size() * sizeof(int));
    std::memcpy(&native->data[owned.fds.size()], owned.ints.data(), owned.ints.size() * sizeof(int));

    // The buffer as it was allocated: the mapper checks a description against the handle.
    const dsx::HardwareBufferImport import = dsx::cloneImportFor(dsx::GrallocBufferFacts{
        buffer.width, buffer.height, buffer.androidFormat, buffer.usage, buffer.pixelStride});
    AHardwareBuffer_Desc desc = {};
    desc.width = import.width;
    desc.height = import.height;
    desc.layers = import.layers;
    desc.format = import.format;
    desc.usage = import.usage;
    desc.stride = import.stride;
    AHardwareBuffer* ahb = nullptr;
    *result = calls.createFromHandle(&desc, native, import.method, &ahb);
    if (*result != 0 || !ahb) {
        return false;
    }
    void* address = nullptr;
    *result = calls.lock(ahb, AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN, -1, nullptr, &address);
    bool ok = *result == 0 && address;
    if (ok) {
        ok = read(static_cast<const uint8_t*>(address));
        calls.unlock(ahb, nullptr);
    }
    calls.release(ahb);
    return ok;
}

bool CpuUploads::holdsPicture(HostRenderer& host, const BufferRef& buffer) const {
    if (!buffer.cpuWritten()) {
        return true;
    }
    if (!dsx::uploadLayout(buffer.format, buffer.width, buffer.height, host.hostHasYuv()).valid()) {
        // Never copied up at all (upload() leaves it alone), as before.
        return true;
    }
    return mTracker.holds(buffer.id);
}

bool CpuUploads::upload(HostRenderer& host, uint32_t colorBuffer, const BufferRef& buffer,
                        bool fresh, int64_t layer, dsx::RowBand damage, bool damageKnown) {
    if (!buffer.cpuWritten() || colorBuffer == 0) {
        return true;
    }
    const dsx::UploadLayout layout =
        dsx::uploadLayout(buffer.format, buffer.width, buffer.height, host.hostHasYuv());
    if (!layout.valid()) {
        // Its ColorBuffer cannot hold its planes as they are (a YUV buffer on a host without
        // YUV ColorBuffers, or a format with no upload).
        return true;
    }
    // The lock maps the first plane at its offset; the others follow at theirs.
    const uint32_t planes = buffer.planeCount < 4 ? buffer.planeCount : 4;
    const uint64_t first = planes ? buffer.offsets[0] : 0;
    dsx::SourcePlane sources[4];
    for (uint32_t i = 0; i < planes; ++i) {
        sources[i] = dsx::SourcePlane{
            buffer.offsets[i] >= first ? buffer.offsets[i] - first : UINT64_MAX / 2,
            buffer.strides[i]};
    }
    const size_t mapped = buffer.planeBytes > first ? size_t(buffer.planeBytes - first) : 0;

    // A new picture adds where it differs from the one before it to every buffer of the
    // layer; this buffer's ColorBuffer then lacks only the rows changed since its last upload.
    dsx::LayerDamage& layerDamage = mDamage[layer];
    if (fresh) {
        layerDamage.picture(damage, damageKnown);
    }
    const dsx::RowBand rows = layerDamage.toUpload(buffer.id, buffer.height);
    if (fresh && rows.empty() && mTracker.holds(buffer.id)) {
        // The new picture is the one before it, which its ColorBuffer holds already.
        return true;
    }
    dsx::UploadLayout sent = layout;
    dsx::SourcePlane bandSource = sources[0];
    const bool band = rows.top != 0 || rows.bottom != layout.planes[0].rows
                          ? dsx::cutToRows(&sent, &bandSource, rows)
                          : false;
    const dsx::SourcePlane* sentSources = band ? &bandSource : sources;
    const uint32_t sentPlanes = band ? 1 : planes;
    uint64_t sentPrint = 0;

    int result = 0;
    bool send = false;
    bool noPicture = false;
    uint64_t print = 0;
    uint8_t* packed = nullptr;
    const bool ok = readPlanes(buffer, [&](const uint8_t* bytes) {
        print = dsx::fingerprint(bytes, mapped, sources, planes, layout);
        if (print == 0) {
            return false;
        }
        if (!mTracker.needsUpload(buffer.id, print, fresh)) {
            return true;
        }
        // Into the graphics memory the host shares where it offers some: the host reads the
        // planes there, and they do not cross the stream.
        packed = host.stagingFor(sent.packedSize());
        if (!packed) {
            mStaging.resize(sent.packedSize());
            packed = mStaging.data();
        }
        send = dsx::packPlanes(bytes, mapped, sentSources, sentPlanes, sent, packed);
        sentPrint = band ? dsx::fingerprint(bytes, mapped, sentSources, sentPlanes, sent) : print;
        // Zeros where a picture should be (no producer wrote this buffer) never go up: its
        // ColorBuffer would show solid green. The layer keeps its last picture.
        noPicture = send && dsx::packedHoldsNoPicture(packed, sent);
        return send;
    }, &result);
    if (noPicture) {
        mTally.heldNoPicture();
        uint32_t failures = 0;
        if (mFailures.shouldLog(&failures)) {
            HWC_LOGE("gralloc buffer %u (%ux%u, format %#x) holds no picture (luma and chroma "
                     "zeros) when it is shown: it is not copied up, and its layer keeps its last "
                     "picture (%u in a row)",
                     buffer.id, buffer.width, buffer.height, buffer.format, failures);
        }
        mTracker.forget(buffer.id);
        layerDamage.forget(buffer.id);
        return false;
    }
    if (!ok) {
        uint32_t failures = 0;
        if (mFailures.shouldLog(&failures)) {
            HWC_LOGE("cannot read gralloc buffer %u (%ux%u, format %#x) to copy what the CPU "
                     "wrote: lock %d (%u in a row)",
                     buffer.id, buffer.width, buffer.height, buffer.format, result, failures);
        }
        mTracker.forget(buffer.id);
        layerDamage.forget(buffer.id);
        return false;
    }
    if (!send) {
        return true;
    }
    const bool uploaded =
        host.uploadColorBuffer(colorBuffer, sent, packed, static_cast<int32_t>(band ? rows.top : 0));
    // The host has the planes, so the copy is dead until the next picture: its pages past the
    // first part go back once the guest reclaims page cache, not when the hwcomposer ends
    // (a 2880x2880 picture is 32 MiB). The next picture writes them again without a fault.
    if (packed == mStaging.data()) {
        dsx::releaseSparePages(mStaging.data(), mStaging.size());
    }
    if (!uploaded) {
        uint32_t failures = 0;
        if (mFailures.shouldLog(&failures)) {
            HWC_LOGE("the host did not take what the CPU wrote into gralloc buffer %u (%ux%u, "
                     "format %#x) (%u in a row)",
                     buffer.id, buffer.width, buffer.height, buffer.format, failures);
        }
        mTracker.forget(buffer.id);
        layerDamage.forget(buffer.id);
        return false;
    }
    // Planes in the shared graphics memory are read by the host where they lie. If they are
    // not what was packed once it has answered, something wrote that memory while the host
    // read it (a scrub of the region, another writer), and the ColorBuffer may hold zeros: the
    // layer keeps its last picture rather than show it.
    if (packed != mStaging.data() && dsx::packedFingerprint(packed, sent) != sentPrint) {
        mTally.changedUnderHost();
        uint32_t failures = 0;
        if (mFailures.shouldLog(&failures)) {
            HWC_LOGE("what was packed for gralloc buffer %u (%ux%u, format %#x) changed in the "
                     "graphics memory the host shares before the host had read it: its layer "
                     "keeps its last picture (%u in a row)",
                     buffer.id, buffer.width, buffer.height, buffer.format, failures);
        }
        mTracker.forget(buffer.id);
        layerDamage.forget(buffer.id);
        return false;
    }
    mFailures.reset();
    mTracker.uploaded(buffer.id, print);
    layerDamage.uploaded(buffer.id);
    std::string line;
    if (mTally.uploaded(monotonicNs(), sent, &line)) {
        HWC_LOGD("%s", line.c_str());
    }
    return true;
}

}  // namespace dsa::hwc
