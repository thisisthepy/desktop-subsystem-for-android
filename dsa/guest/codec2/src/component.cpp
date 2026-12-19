// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "component.h"

#include <dlfcn.h>
#include <fcntl.h>
#include <linux/dma-buf.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#include <cerrno>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstring>

#include <android/hardware_buffer_aidl.h>
#include <cutils/native_handle.h>

#include <C2ParamDef.h>
#include <SimpleC2Interface.h>
#include <codec2/aidl/ParamTypes.h>

#include "log.h"
#include "output_buffer.h"
#include "picture_copy.h"

namespace dsa::codec2 {

using ::aidl::android::hardware::HardwareBuffer;
using ::aidl::android::hardware::common::NativeHandle;
using c2aidl::BaseBlock;
using c2aidl::Block;
using c2aidl::Buffer;
using c2aidl::FrameData;
using c2aidl::IComponentListener;
using c2aidl::IGraphicBufferAllocator;
using c2aidl::Params;
using c2aidl::Status;
using c2aidl::Work;
using c2aidl::WorkBundle;
using c2aidl::Worklet;
using c2aidl::utils::CachedConfigurable;
using c2aidl::utils::ConfigurableC2Intf;
using c2aidl::utils::CreateParamsBlob;
using c2aidl::utils::ParameterCache;
using c2aidl::utils::ParseParamsBlob;

namespace {

// The metadata of a block, as the framework's HAL client writes and reads it.
struct C2Hal_Range {
    uint32_t offset;
    uint32_t length;
};
typedef C2GlobalParam<C2Info, C2Hal_Range, 0> C2Hal_RangeInfo;

struct C2Hal_Rect {
    uint32_t left;
    uint32_t top;
    uint32_t width;
    uint32_t height;
};
typedef C2GlobalParam<C2Info, C2Hal_Rect, 1> C2Hal_RectInfo;

// C2PlatformAllocatorStore::IGBA: the framework hands its surface's buffers through an
// IGraphicBufferAllocator.
constexpr int32_t kAllocatorIgba = 0x14;
// How long a picture waits for a buffer of the app's surface before it is dropped.
constexpr auto kAllocateWait = std::chrono::seconds(2);
// How long one wait on the allocator's waitable lasts before it asks the allocator again.
constexpr auto kAllocatePoll = std::chrono::milliseconds(50);
// How long a buffer's release fence may take: past it the surface's consumer is still reading
// the buffer, and a picture written into it would show while it is being written.
constexpr auto kFenceWait = std::chrono::seconds(1);
// How long a flush waits for the host's answer. It returns without one after this: the
// output gate stays closed to the stream before the flush until the answer comes
// (output_gate.h), and the packets still unsent were dropped, so the host answers as soon as
// it has the flush. Every IComponent call returns well within a second, whatever the host
// or the app's surface do: the app may be waiting for it on its UI thread.
constexpr auto kFlushWait = std::chrono::milliseconds(250);
// How long a stop waits for the thread that writes the pictures (bounded_thread.h).
constexpr auto kStopWait = std::chrono::milliseconds(300);
// How long queue() waits for room among the packets still unsent before it gives up: the
// host has stopped reading.
constexpr auto kQueueWait = std::chrono::milliseconds(500);
// The host's pictures that may wait for the component's own thread: enough that the host
// decodes on while one picture waits for a buffer of the app's surface, and few, since each
// is a decoded frame in memory (345 KiB at 640x360; at 4096x2304, the byte bound lets two).
constexpr size_t kWaitingPictures = 4;
constexpr size_t kWaitingBytes = 32 * 1024 * 1024;

using Clock = std::chrono::steady_clock;

std::chrono::microseconds since(Clock::time_point from, Clock::time_point to) {
    return std::chrono::duration_cast<std::chrono::microseconds>(to - from);
}

ndk::ScopedAStatus status(c2_status_t error) { return ndk::ScopedAStatus::fromServiceSpecificError(error); }

ndk::ScopedAStatus unsupported() { return ndk::ScopedAStatus::fromExceptionCode(EX_UNSUPPORTED_OPERATION); }

// The C2 interface the framework reaches through IConfigurable.
struct CompIntf : public ConfigurableC2Intf {
    explicit CompIntf(const std::shared_ptr<C2ComponentInterface>& intf)
        : ConfigurableC2Intf(intf->getName(), intf->getId()), mIntf(intf) {}

    c2_status_t query(const std::vector<C2Param::Index>& indices, c2_blocking_t mayBlock,
                      std::vector<std::unique_ptr<C2Param>>* const params) const override {
        return mIntf->query_vb({}, indices, mayBlock, params);
    }
    c2_status_t config(const std::vector<C2Param*>& params, c2_blocking_t mayBlock,
                       std::vector<std::unique_ptr<C2SettingResult>>* const failures) override {
        return mIntf->config_vb(params, mayBlock, failures);
    }
    c2_status_t querySupportedParams(std::vector<std::shared_ptr<C2ParamDescriptor>>* const params) const override {
        return mIntf->querySupportedParams_nb(params);
    }
    c2_status_t querySupportedValues(std::vector<C2FieldSupportedValuesQuery>& fields,
                                     c2_blocking_t mayBlock) const override {
        return mIntf->querySupportedValues_vb(fields, mayBlock);
    }

    std::shared_ptr<C2ComponentInterface> mIntf;
};

struct NoCache : public ParameterCache {
    c2_status_t validate(const std::vector<std::shared_ptr<C2ParamDescriptor>>&) override { return C2_OK; }
};

// The bytes of a work's input: its first block, a buffer of the framework's mapped here.
bool readInput(const WorkBundle& bundle, const FrameData& input, std::vector<uint8_t>* data) {
    data->clear();
    if (input.buffers.empty() || input.buffers[0].blocks.empty()) {
        return true;
    }
    const Block& block = input.buffers[0].blocks[0];
    if (block.index < 0 || static_cast<size_t>(block.index) >= bundle.baseBlocks.size()) {
        return false;
    }
    const BaseBlock& base = bundle.baseBlocks[block.index];
    if (base.getTag() != BaseBlock::nativeBlock) {
        CODEC_LOGE("an input buffer came from a buffer pool; the guest image disables those for codecs");
        return false;
    }
    const NativeHandle& handle = base.get<BaseBlock::nativeBlock>();
    if (handle.fds.empty()) {
        return false;
    }
    uint32_t offset = 0;
    uint32_t length = 0;
    std::vector<C2Param*> meta;
    if (ParseParamsBlob(&meta, block.meta)) {
        for (C2Param* param : meta) {
            if (param && param->index() == C2Hal_RangeInfo::PARAM_TYPE) {
                const auto* range = static_cast<const C2Hal_RangeInfo*>(param);
                offset = range->offset;
                length = range->length;
            }
        }
    }
    if (length == 0) {
        return true;
    }
    const int fd = handle.fds[0].get();
    const size_t mapped = static_cast<size_t>(offset) + length;
    void* memory = mmap(nullptr, mapped, PROT_READ, MAP_SHARED, fd, 0);
    if (memory == MAP_FAILED) {
        CODEC_LOGE("cannot map an input buffer of %zu bytes", mapped);
        return false;
    }
    const auto* bytes = static_cast<const uint8_t*>(memory);
    data->assign(bytes + offset, bytes + mapped);
    munmap(memory, mapped);
    return true;
}

// libnativewindow's AHardwareBuffer_getNativeHandle: an LLNDK call the NDK headers leave out.
using GetNativeHandle = const native_handle_t* (*)(const AHardwareBuffer*);
GetNativeHandle nativeHandleCall() {
    static const GetNativeHandle call = [] {
        void* library = dlopen("libnativewindow.so", RTLD_NOW | RTLD_NOLOAD);
        if (library == nullptr) {
            library = dlopen("libnativewindow.so", RTLD_NOW);
        }
        return library == nullptr
                   ? nullptr
                   : reinterpret_cast<GetNativeHandle>(dlsym(library, "AHardwareBuffer_getNativeHandle"));
    }();
    return call;
}

// Brackets the CPU's writes into a mapped dma-buf, as its exporter asks.
bool syncDmaBuf(int fd, uint64_t flags) {
    dma_buf_sync sync{};
    sync.flags = flags | DMA_BUF_SYNC_WRITE;
    while (ioctl(fd, DMA_BUF_IOCTL_SYNC, &sync) != 0) {
        if (errno != EINTR && errno != EAGAIN) {
            return false;
        }
    }
    return true;
}

void unmapBuffer(const MappedBuffer& mapped) {
    if (mapped.base != nullptr) {
        munmap(mapped.base, mapped.size);
    }
    if (mapped.fd >= 0) {
        close(mapped.fd);
    }
}

// Whether `plane`, `rows` rows of `samples` samples, lies inside a mapping of `size` bytes.
bool planeFits(const MappedPlane& plane, uint32_t samples, uint32_t rows, size_t size) {
    if (rows == 0 || samples == 0 || plane.pixelStride == 0) {
        return false;
    }
    const uint64_t last = plane.offset + static_cast<uint64_t>(rows - 1) * plane.rowStride +
                          static_cast<uint64_t>(samples - 1) * plane.pixelStride;
    return last < size;
}

Work workFor(const c2aidl::WorkOrdinal& ordinal, int32_t inputFlags) {
    Work work;
    work.input.ordinal = ordinal;
    work.input.flags = inputFlags;
    work.result.status = Status::OK;
    return work;
}

const char* describe(WriteResult result) {
    switch (result) {
        case WriteResult::Written:
            return "written";
        case WriteResult::WrongBuffer:
            return "the buffer is smaller than the picture";
        case WriteResult::NotLocked:
            return "the buffer could not be locked";
        case WriteResult::BadPlanes:
            return "the buffer's planes do not fit its size";
        case WriteResult::NotCopied:
            return "the picture is shorter than its size";
        case WriteResult::NotUnlocked:
            return "the buffer could not be unlocked";
        case WriteResult::NotDecoded:
            return "the picture has rows its decoder never wrote, which would show green";
    }
    return "unknown";
}

}  // namespace

std::shared_ptr<c2aidl::IConfigurable> makeConfigurable(const std::shared_ptr<C2ComponentInterface>& intf) {
    auto configurable = ndk::SharedRefBase::make<CachedConfigurable>(std::make_unique<CompIntf>(intf));
    configurable->init(std::make_shared<NoCache>());
    return configurable;
}

ComponentInterface::ComponentInterface(const std::shared_ptr<C2ComponentInterface>& intf)
    : mConfigurable(makeConfigurable(intf)) {}

ndk::ScopedAStatus ComponentInterface::getConfigurable(std::shared_ptr<c2aidl::IConfigurable>* configurable) {
    *configurable = mConfigurable;
    return ndk::ScopedAStatus::ok();
}

std::shared_ptr<C2ComponentInterface> makeDecoderInterface(const std::shared_ptr<C2ReflectorHelper>& reflector,
                                                           const DecoderInfo& info, const CodecSupport& support,
                                                           std::shared_ptr<DecoderIntf>* params) {
    *params = std::make_shared<DecoderIntf>(reflector, info, support.maxWidth, support.maxHeight);
    static std::atomic<c2_node_id_t> nextId{1};
    return std::make_shared<android::SimpleInterface<DecoderIntf>>(info.name, nextId++, *params);
}

Component::Component(const DecoderInfo& info, const std::shared_ptr<C2ComponentInterface>& intf,
                     const std::shared_ptr<DecoderIntf>& params, const std::shared_ptr<IComponentListener>& listener)
    : mInfo(info),
      mIntf(intf),
      mParams(params),
      mListener(listener),
      mInterface(ndk::SharedRefBase::make<ComponentInterface>(intf)),
      mArrivals(std::make_shared<ArrivalQueue>(kWaitingPictures, kWaitingBytes)),
      mMapped(unmapBuffer) {
    // Closed until a start opens a queue of its own.
    mArrivals->close();
}

Component::~Component() {
    {
        std::lock_guard<std::mutex> lock(mLock);
        mGate.stop();
    }
    arrivals()->close();
    closeHost();
    stopWorker();
}

std::shared_ptr<ArrivalQueue> Component::arrivals() const { return std::atomic_load(&mArrivals); }

void Component::startWorker() {
    if (mWorker.started()) {
        return;
    }
    // A new queue: a thread an earlier stop let go may still hold the old one.
    std::shared_ptr<ArrivalQueue> queue = std::make_shared<ArrivalQueue>(kWaitingPictures, kWaitingBytes);
    std::atomic_store(&mArrivals, queue);
    std::weak_ptr<Component> self = ref<Component>();
    mWorker.start([self, queue] {
        Arrival arrival;
        while (queue->pop(&arrival)) {
            std::shared_ptr<Component> component = self.lock();
            if (!component) {
                return;
            }
            {
                std::lock_guard<std::mutex> handling(component->mHandling);
                component->handle(arrival);
            }
            // The component may go here, on this thread, when this was its last reference;
            // its destructor then lets this thread go, which ends at the closed queue.
            component.reset();
        }
    });
}

void Component::stopWorker() {
    // Wakes the thread whether it waits for a message or, through a closed gate, for a buffer.
    arrivals()->close();
    if (!mWorker.stop(kStopWait)) {
        // Inside a call to the app (a buffer of its surface, a finished work) that has not
        // come back. It finishes on its own; the closed gate drops what it then has.
        CODEC_LOGW("%s: the picture being written is still waiting on the app; stopping without it", mInfo.name);
    }
}

void Component::closeHost() {
    std::unique_ptr<HostDecoder> host;
    {
        std::lock_guard<std::mutex> lock(mLock);
        host = std::move(mHost);
    }
    if (host) {
        host->close();
    }
}

ndk::ScopedAStatus Component::configureVideoTunnel(int32_t, NativeHandle*) { return unsupported(); }

ndk::ScopedAStatus Component::createBlockPool(const BlockPoolAllocator& allocator, BlockPool* pool) {
    Pool entry;
    entry.allocatorId = allocator.allocatorId;
    if (allocator.allocatorId == kAllocatorIgba && allocator.gbAllocator) {
        entry.igba = allocator.gbAllocator->igba;
        entry.waitableFd = allocator.gbAllocator->waitableFd.dup();
    }
    std::lock_guard<std::mutex> lock(mLock);
    const int64_t id = mNextPoolId++;
    mPools[id] = std::move(entry);
    pool->blockPoolId = id;
    pool->configurable = makeConfigurable(mIntf);
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Component::destroyBlockPool(int64_t blockPoolId) {
    std::lock_guard<std::mutex> lock(mLock);
    if (mPools.erase(blockPoolId) == 0) {
        return status(C2_NOT_FOUND);
    }
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Component::start() {
    std::lock_guard<std::mutex> lock(mLock);
    if (mHost) {
        return ndk::ScopedAStatus::ok();
    }
    std::string error;
    std::weak_ptr<Component> self = ref<Component>();
    // The thread that takes the host's pictures runs before the host can send one.
    startWorker();
    mHost = HostDecoder::open(
        mInfo.codec, mParams->width(), mParams->height(),
        [self](HostMessage message) {
            if (auto component = self.lock()) {
                component->onHostMessage(std::move(message));
            }
        },
        &error);
    if (!mHost) {
        CODEC_LOGE("%s: no decoder on the host: %s", mInfo.name, error.c_str());
        return status(C2_NO_INIT);
    }
    mWidth = 0;
    mHeight = 0;
    CODEC_LOGI("%s: decoding %ux%u on the host's GPU", mInfo.name, mParams->width(), mParams->height());
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Component::queue(const WorkBundle& bundle) {
    for (const Work& work : bundle.works) {
        const FrameData& input = work.input;
        const bool eos = (input.flags & FrameData::END_OF_STREAM) != 0;
        const bool config = (input.flags & FrameData::CODEC_CONFIG) != 0;
        std::vector<uint8_t> data;
        if (!readInput(bundle, input, &data)) {
            return status(C2_BAD_VALUE);
        }
        Work pending = workFor(input.ordinal, input.flags);
        const uint64_t frameIndex = static_cast<uint64_t>(input.ordinal.frameIndex);
        HostDecoder* host = nullptr;
        {
            std::lock_guard<std::mutex> lock(mLock);
            host = mHost.get();
            if (host && !data.empty() && !config) {
                mPending[frameIndex] = std::move(pending);
            } else if (host && eos) {
                mPending[frameIndex] = std::move(pending);
            }
        }
        if (host == nullptr) {
            return status(C2_BAD_STATE);
        }
        if (!data.empty() || eos) {
            // A packet of a picture is worthless after a flush; codec configuration and the
            // end of the stream are not.
            const bool droppable = !config && !eos;
            const PushResult sent = host->send(
                encodePacket(frameIndex, input.ordinal.timestampUs, data.data(), data.size(), config, eos),
                droppable, kQueueWait);
            if (sent != PushResult::Queued) {
                if (sent == PushResult::Full) {
                    CODEC_LOGE("%s: the host's decoder has read nothing for too long; the stream stops", mInfo.name);
                } else {
                    CODEC_LOGE("%s: the host's decoder is gone", mInfo.name);
                }
                {
                    std::lock_guard<std::mutex> lock(mLock);
                    mPending.erase(frameIndex);
                }
                Status corrupted;
                corrupted.status = C2_CORRUPTED;
                mListener->onError(corrupted, C2_CORRUPTED);
                return status(C2_CORRUPTED);
            }
        }
        // The input is copied out: the framework may reuse its buffer now.
        if (!input.buffers.empty()) {
            IComponentListener::InputBuffer released;
            released.frameIndex = input.ordinal.frameIndex;
            released.arrayIndex = 0;
            mListener->onInputBuffersReleased({released});
        }
        // Codec configuration and empty inputs have no picture of their own.
        if (config || (data.empty() && !eos)) {
            finish(workFor(input.ordinal, input.flags), nullptr, 0, 0, false);
        }
    }
    return ndk::ScopedAStatus::ok();
}

void Component::onHostMessage(HostMessage message) {
    const Clock::time_point now = Clock::now();
    const uint64_t ticket = mGate.ticket();
    if (mPeerGone.load()) {
        return;
    }
    if (const auto* frame = std::get_if<Frame>(&message)) {
        if (!frame->endOfStream) {
            mStats.received(now);
            if (!mGate.open(ticket)) {
                // A flush is waiting for the host's answer, and this picture is of the stream
                // before it: its work goes back with the flushed ones.
                mStats.dropped(now, Drop::Flushed);
                return;
            }
        }
    } else if (std::holds_alternative<Flushed>(message)) {
        // Taken at once. The gate opens once every flush has its answer; the pictures before
        // it are dropped by the component's own thread as it comes to them, their tickets
        // being stale.
        std::lock_guard<std::mutex> lock(mLock);
        mGate.endFlush();
        mFlushed.notify_all();
        return;
    } else if (std::holds_alternative<DecodeError>(message)) {
        if (!mGate.open(ticket)) {
            // An error of the stream before a flush: the work it would end went back with
            // the flushed ones.
            return;
        }
    } else {
        return;
    }
    // Waits while the queue is full, which holds the host back; a stop ends the wait.
    arrivals()->push(Arrival{std::move(message), ticket, now});
}

void Component::handle(Arrival& arrival) {
    if (auto* frame = std::get_if<Frame>(&arrival.message)) {
        if (frame->endOfStream) {
            endOfStream(*frame);
        } else if (carriesNoPicture(*frame)) {
            noPicture(*frame, arrival.ticket);
        } else {
            picture(*frame, arrival.ticket, arrival.arrived);
        }
    } else if (const auto* error = std::get_if<DecodeError>(&arrival.message)) {
        if (mGate.open(arrival.ticket)) {
            decodeError(error->error);
        }
    }
}

void Component::noPicture(const Frame& frame, uint64_t ticket) {
    const Clock::time_point now = Clock::now();
    std::optional<Work> work;
    {
        std::lock_guard<std::mutex> lock(mLock);
        if (mGate.open(ticket)) {
            auto pending = mPending.find(frame.frameIndex);
            if (pending != mPending.end()) {
                work = std::move(pending->second);
                mPending.erase(pending);
            }
        }
    }
    if (work) {
        finish(std::move(*work), nullptr, 0, 0, false);
        mStats.dropped(now, Drop::BeforeKeyFrame);
    } else {
        mStats.dropped(now, Drop::Flushed);
    }
    logStats();
}

void Component::peerGone(const char* what) {
    if (mPeerGone.exchange(true)) {
        return;
    }
    CODEC_LOGW("%s: the app's process is gone (%s); the stream stops", mInfo.name, what);
    {
        std::lock_guard<std::mutex> lock(mLock);
        mGate.stop();
        mPending.clear();
    }
    // Ends the reader's wait for room; the reader and the writer end with the link, which
    // the component's destructor or the app's last call closes. Nothing is waited for here:
    // this runs on the component's own thread, inside a picture.
    arrivals()->close();
}

void Component::logStats() {
    std::string line;
    if (mStats.report(Clock::now(), arrivals()->size(), &line)) {
        CODEC_LOGI("%s %ux%u %s", mInfo.name, mLastWidth, mLastHeight, line.c_str());
    }
}

void Component::discard(AHardwareBuffer* buffer, const std::shared_ptr<IGraphicBufferAllocator>& from) {
    if (buffer == nullptr) {
        return;
    }
    if (from && !mPeerGone.load()) {
        // The surface's allocator counts the buffer as the component's until it hears back, as
        // the platform's own pool tells it when a block it never queued goes away. Without
        // this, every buffer dropped here would be one fewer the surface ever hands out.
        uint64_t id = 0;
        if (AHardwareBuffer_getId(buffer, &id) == 0) {
            bool done = false;
            const ndk::ScopedAStatus result = from->deallocate(static_cast<int64_t>(id), &done);
            if (!result.isOk() || !done) {
                CODEC_LOGW("%s: the surface did not take back a buffer that was not shown", mInfo.name);
            }
        }
    }
    AHardwareBuffer_release(buffer);
}

std::optional<MappedBuffer> Component::mappingOf(AHardwareBuffer* buffer, const IGraphicBufferAllocator* from) {
    const GetNativeHandle getHandle = nativeHandleCall();
    const native_handle_t* handle = getHandle != nullptr ? getHandle(buffer) : nullptr;
    if (handle == nullptr) {
        return std::nullopt;
    }
    const std::optional<GrallocLayout> layout = grallocLayout(handle->data, handle->numFds, handle->numInts);
    if (!layout) {
        return std::nullopt;
    }
    AHardwareBuffer_Desc desc{};
    AHardwareBuffer_describe(buffer, &desc);
    std::lock_guard<std::mutex> lock(mMappedLock);
    if (from != mMappedFrom || desc.width != mMappedWidth || desc.height != mMappedHeight) {
        // Another surface, or buffers of another size: the old ones are on their way out.
        mMapped.clear();
        mMappedFrom = from;
        mMappedWidth = desc.width;
        mMappedHeight = desc.height;
    }
    if (const MappedBuffer* mapped = mMapped.handedOut(layout->id)) {
        return *mapped;
    }
    // The first time this buffer comes: one gralloc lock says where its planes lie, relative
    // to its first plane, which the handle places in the dma-buf.
    AHardwareBuffer_Planes planes{};
    if (AHardwareBuffer_lockPlanes(buffer, AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN, -1, nullptr, &planes) != 0) {
        return std::nullopt;
    }
    MappedBuffer mapped;
    bool placed = planes.planeCount >= 3;
    MappedPlane* const targets[3] = {&mapped.y, &mapped.u, &mapped.v};
    for (uint32_t i = 0; placed && i < 3; ++i) {
        const int64_t offset = static_cast<int64_t>(layout->firstPlaneOffset) +
                               (static_cast<const uint8_t*>(planes.planes[i].data) -
                                static_cast<const uint8_t*>(planes.planes[0].data));
        placed = offset >= 0 && static_cast<uint64_t>(offset) < layout->planeBytes;
        *targets[i] = MappedPlane{static_cast<uint64_t>(offset), planes.planes[i].pixelStride,
                                  planes.planes[i].rowStride};
    }
    AHardwareBuffer_unlock(buffer, nullptr);
    mapped.size = static_cast<size_t>(layout->planeBytes);
    const uint32_t chromaWidth = (desc.width + 1) / 2;
    const uint32_t chromaHeight = (desc.height + 1) / 2;
    if (!placed || !planeFits(mapped.y, desc.width, desc.height, mapped.size) ||
        !planeFits(mapped.u, chromaWidth, chromaHeight, mapped.size) ||
        !planeFits(mapped.v, chromaWidth, chromaHeight, mapped.size)) {
        return std::nullopt;
    }
    mapped.fd = fcntl(layout->fd, F_DUPFD_CLOEXEC, 0);
    if (mapped.fd < 0) {
        return std::nullopt;
    }
    void* base = mmap(nullptr, mapped.size, PROT_READ | PROT_WRITE, MAP_SHARED, mapped.fd, 0);
    if (base == MAP_FAILED) {
        close(mapped.fd);
        return std::nullopt;
    }
    mapped.base = static_cast<uint8_t*>(base);
    mMapped.add(layout->id, mapped);
    return mapped;
}

void Component::forgetMapping(AHardwareBuffer* buffer) {
    const GetNativeHandle getHandle = nativeHandleCall();
    const native_handle_t* handle = getHandle != nullptr ? getHandle(buffer) : nullptr;
    if (handle == nullptr) {
        return;
    }
    if (const std::optional<GrallocLayout> layout = grallocLayout(handle->data, handle->numFds, handle->numInts)) {
        std::lock_guard<std::mutex> lock(mMappedLock);
        mMapped.forget(layout->id);
    }
}

AHardwareBuffer* Component::allocate(uint32_t width, uint32_t height, uint64_t ticket,
                                     std::shared_ptr<IGraphicBufferAllocator>* from, SurfaceAnswer* answer) {
    *answer = SurfaceAnswer::Waited;
    std::shared_ptr<IGraphicBufferAllocator> igba;
    int waitable = -1;
    {
        std::lock_guard<std::mutex> lock(mLock);
        auto pool = mPools.find(mParams->outputPoolId());
        if (pool != mPools.end() && pool->second.igba) {
            igba = pool->second.igba;
            waitable = pool->second.waitableFd.get();
        }
    }
    from->reset();
    const uint64_t usage = mParams->outputUsage() | AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN |
                           AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE;
    uint32_t failures = 0;
    if (igba) {
        IGraphicBufferAllocator::Description desc;
        desc.width = static_cast<int32_t>(width);
        desc.height = static_cast<int32_t>(height);
        desc.format = static_cast<int32_t>(kOutputFormat);
        desc.usage = static_cast<int64_t>(usage);
        const auto deadline = std::chrono::steady_clock::now() + kAllocateWait;
        bool lastReady = false;
        while (true) {
            if (mPeerGone.load()) {
                return nullptr;
            }
            IGraphicBufferAllocator::Allocation allocation;
            const ndk::ScopedAStatus result = igba->allocate(desc, &allocation);
            if (result.isOk()) {
                AHardwareBuffer* buffer = allocation.buffer.release();
                if (buffer == nullptr) {
                    return nullptr;
                }
                // The buffer may still be on screen, or being copied up to the host: it is
                // written only once its consumer has let it go, as the platform's own pool
                // does, and given back when that takes too long.
                const int fence = allocation.fence.get();
                if (fence >= 0) {
                    const WaitResult released =
                        waitReadable(fence, std::chrono::steady_clock::now() + kFenceWait, mGate, ticket);
                    if (released != WaitResult::Ready) {
                        if (released != WaitResult::Closed && mAllocateFailures.shouldLog(&failures)) {
                            CODEC_LOGW("%s: a buffer of the surface was still in use; a picture is dropped (%u "
                                       "in a row)",
                                       mInfo.name, failures);
                        }
                        discard(buffer, igba);
                        *answer = SurfaceAnswer::Late;
                        return nullptr;
                    }
                }
                mAllocateFailures.reset();
                *from = igba;
                *answer = SurfaceAnswer::Given;
                return buffer;
            }
            if (peerIsGone(result.getExceptionCode(), result.getStatus())) {
                peerGone("its surface gave no buffer");
                return nullptr;
            }
            const int32_t error = result.getServiceSpecificError();
            switch (classifyAllocateError(error)) {
                case AllocateFailure::Wait:
                    break;
                case AllocateFailure::Stopped:
                    return nullptr;
                case AllocateFailure::Failed:
                    *answer = SurfaceAnswer::Refused;
                    if (mAllocateFailures.shouldLog(&failures)) {
                        CODEC_LOGE("%s: the surface gave no %ux%u buffer (%u in a row): %s", mInfo.name, width,
                                   height, failures, result.getDescription().c_str());
                    }
                    return nullptr;
            }
            // Every buffer of the surface is shown or queued. The waitable becomes readable
            // once one comes back; a stop or a flush ends the wait sooner.
            const auto now = std::chrono::steady_clock::now();
            if (now >= deadline || !mGate.open(ticket)) {
                break;
            }
            const WaitResult waited =
                waitForBuffer(waitable, std::min(deadline, now + kAllocatePoll), mGate, ticket, lastReady);
            if (waited == WaitResult::Closed) {
                break;
            }
            // Readable, yet the next ask may still find no buffer: the one after waits first.
            lastReady = waited == WaitResult::Ready;
            if (waited == WaitResult::Failed) {
                // A waitable in error stays readable: ask again only once a poll has passed.
                waitReadable(-1, std::min(deadline, now + kAllocatePoll), mGate, ticket);
            }
        }
        if (mGate.open(ticket) && mAllocateFailures.shouldLog(&failures)) {
            CODEC_LOGW("%s: no buffer of the surface came back in time; a picture is dropped (%u in a row)",
                       mInfo.name, failures);
        }
        return nullptr;
    }
    AHardwareBuffer_Desc desc{};
    desc.width = width;
    desc.height = height;
    desc.layers = 1;
    desc.format = kOutputFormat;
    desc.usage = usage | AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN;
    AHardwareBuffer* buffer = nullptr;
    if (AHardwareBuffer_allocate(&desc, &buffer) != 0) {
        *answer = SurfaceAnswer::Refused;
        if (mAllocateFailures.shouldLog(&failures)) {
            CODEC_LOGE("%s: cannot allocate a %ux%u picture buffer (%u in a row)", mInfo.name, width, height,
                       failures);
        }
        return nullptr;
    }
    mAllocateFailures.reset();
    *answer = SurfaceAnswer::Given;
    return buffer;
}

void Component::picture(const Frame& frame, uint64_t ticket, Clock::time_point arrived) {
    const Clock::time_point begun = Clock::now();
    mLastWidth = frame.width;
    mLastHeight = frame.height;
    if (!mGate.open(ticket)) {
        // A flush, a stop or a reset came after it: its work goes back with the flushed ones.
        // Waiting for a buffer here would hold the flush up by as long.
        mStats.dropped(begun, Drop::Flushed);
        logStats();
        return;
    }
    PictureTimes times;
    times.queued = since(arrived, begun);
    const PictureSize bufferSize = bufferSizeFor(frame.width, frame.height);
    std::shared_ptr<IGraphicBufferAllocator> from;
    SurfaceAnswer answer = SurfaceAnswer::Waited;
    AHardwareBuffer* buffer = allocate(bufferSize.width, bufferSize.height, ticket, &from, &answer);
    const Clock::time_point allocated = Clock::now();
    times.buffer = since(begun, allocated);
    const bool gotBuffer = buffer != nullptr;
    if (buffer != nullptr) {
        // The buffer's own size, which an allocator may make larger than asked: every sample
        // of it is written, so none is left as zeros (green) or as an older picture.
        AHardwareBuffer_Desc desc{};
        AHardwareBuffer_describe(buffer, &desc);
        // Into the buffer's lasting mapping where it has one; otherwise through a gralloc
        // lock, which maps and unmaps the buffer around each picture.
        const std::optional<MappedBuffer> mapped = mappingOf(buffer, from.get());
        LockPlanes lockPlanes;
        UnlockPlanes unlockPlanes;
        if (mapped) {
            lockPlanes = [&mapped](YuvPlanes* yuv, uint32_t* planeCount) {
                if (!syncDmaBuf(mapped->fd, DMA_BUF_SYNC_START)) {
                    return false;
                }
                const auto plane = [&mapped](const MappedPlane& at) {
                    return Plane{mapped->base + at.offset, at.pixelStride, at.rowStride};
                };
                yuv->y = plane(mapped->y);
                yuv->u = plane(mapped->u);
                yuv->v = plane(mapped->v);
                *planeCount = 3;
                return true;
            };
            unlockPlanes = [&mapped] { return syncDmaBuf(mapped->fd, DMA_BUF_SYNC_END); };
        } else {
            lockPlanes = [buffer](YuvPlanes* yuv, uint32_t* planeCount) {
                AHardwareBuffer_Planes planes{};
                if (AHardwareBuffer_lockPlanes(buffer, AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN, -1, nullptr,
                                               &planes) != 0) {
                    return false;
                }
                *planeCount = planes.planeCount;
                if (planes.planeCount >= 3) {
                    yuv->y = Plane{static_cast<uint8_t*>(planes.planes[0].data), planes.planes[0].pixelStride,
                                   planes.planes[0].rowStride};
                    yuv->u = Plane{static_cast<uint8_t*>(planes.planes[1].data), planes.planes[1].pixelStride,
                                   planes.planes[1].rowStride};
                    yuv->v = Plane{static_cast<uint8_t*>(planes.planes[2].data), planes.planes[2].pixelStride,
                                   planes.planes[2].rowStride};
                }
                return true;
            };
            unlockPlanes = [buffer] { return AHardwareBuffer_unlock(buffer, nullptr) == 0; };
        }
        // From the message, or from the memory shared with the host: a single copy either way,
        // and a picture in shared memory gives its slot back once the frame is gone.
        const WriteResult written =
            writePicture(pictureBytes(frame), pictureSize(frame), frame.width, frame.height, frame.stride,
                         BufferSize{desc.width, desc.height}, lockPlanes, unlockPlanes);
        if (mapped && (written == WriteResult::NotLocked || written == WriteResult::NotUnlocked ||
                       written == WriteResult::BadPlanes)) {
            // The mapping itself failed: the next time this buffer comes, it is mapped again.
            forgetMapping(buffer);
        }
        if (written != WriteResult::Written) {
            uint32_t failures = 0;
            if (mWriteFailures.shouldLog(&failures)) {
                CODEC_LOGE("%s: a %ux%u picture was not written into its %ux%u buffer (%s); it is dropped (%u in "
                           "a row)",
                           mInfo.name, frame.width, frame.height, desc.width, desc.height, describe(written),
                           failures);
            }
            discard(buffer, from);
            buffer = nullptr;
        } else {
            mWriteFailures.reset();
        }
    }
    const Clock::time_point copied = Clock::now();
    times.write = since(allocated, copied);
    std::optional<Work> work;
    {
        std::lock_guard<std::mutex> lock(mLock);
        if (!mGate.open(ticket)) {
            // Flushed or stopped while it waited: a flush hands its work back, a stop drops it.
            work.reset();
        } else {
            auto pending = mPending.find(frame.frameIndex);
            if (pending != mPending.end()) {
                work = std::move(pending->second);
                mPending.erase(pending);
            } else {
                // A picture of a work already finished (its decode error came first): it goes
                // out as a work of its own.
                c2aidl::WorkOrdinal ordinal;
                ordinal.frameIndex = static_cast<int64_t>(frame.frameIndex);
                ordinal.timestampUs = frame.timestampUs;
                work = workFor(ordinal, 0);
            }
        }
    }
    if (!work) {
        discard(buffer, from);
        mStats.dropped(copied, Drop::Flushed);
        logStats();
        return;
    }
    // Without a buffer that holds the whole picture the work finishes with no output, rather
    // than with a buffer that would show green or an older picture.
    const bool taken = finish(std::move(*work), buffer, frame.width, frame.height, false);
    if (buffer != nullptr) {
        if (taken) {
            AHardwareBuffer_release(buffer);
        } else {
            // The framework never got it, so it will never queue or free it: given back here,
            // or the surface would have one buffer fewer for every work that did not reach it,
            // until it had none.
            discard(buffer, from);
        }
    }
    const Clock::time_point handed = Clock::now();
    if (buffer != nullptr) {
        times.handOff = since(copied, handed);
        mStats.shown(handed, times);
        mStarvation.reset();
    } else if (!mGate.open(ticket)) {
        mStats.dropped(handed, Drop::Flushed);
        mStarvation.reset();
    } else {
        mStats.dropped(handed, gotBuffer ? Drop::NotWritten : Drop::NoBuffer);
        if (gotBuffer) {
            // A buffer came and only its write failed: the surface is alive.
            mStarvation.reset();
        } else if (mStarvation.dropped(answer, handed)) {
            // The surface's allocator has refused every ask for a buffer in a long while: the
            // surface is gone, not slow. The screen keeps the last picture shown, as no
            // unwritten buffer ever goes out; the session is reported broken so the app makes a
            // new decoder and surface, as it does for any codec error.
            CODEC_LOGE("%s: the surface has refused every buffer for 10 s or more; the decoder reports an "
                       "error so the app starts it again",
                       mInfo.name);
            if (mListener && !mPeerGone.load()) {
                Status starved;
                starved.status = C2_TIMED_OUT;
                mListener->onError(starved, C2_TIMED_OUT);
            }
        }
    }
    logStats();
}

void Component::endOfStream(const Frame& frame) {
    std::map<uint64_t, Work> left;
    {
        std::lock_guard<std::mutex> lock(mLock);
        left.swap(mPending);
    }
    // Works whose pictures never came (the decoder dropped them) finish empty; the last
    // carries the end of the stream.
    Work eos;
    bool haveEos = false;
    for (auto& [index, work] : left) {
        if (index == frame.frameIndex && (work.input.flags & FrameData::END_OF_STREAM) != 0) {
            eos = std::move(work);
            haveEos = true;
        } else {
            finish(std::move(work), nullptr, 0, 0, false);
        }
    }
    if (!haveEos) {
        c2aidl::WorkOrdinal ordinal;
        ordinal.frameIndex = static_cast<int64_t>(frame.frameIndex);
        ordinal.timestampUs = frame.timestampUs;
        eos = workFor(ordinal, FrameData::END_OF_STREAM);
    }
    finish(std::move(eos), nullptr, 0, 0, true);
}

void Component::decodeError(const std::string& error) {
    CODEC_LOGW("%s: %s", mInfo.name, error.c_str());
    // The oldest work waiting is the likeliest to have lost its picture; it finishes empty,
    // so the framework's pipeline keeps moving.
    std::optional<Work> oldest;
    {
        std::lock_guard<std::mutex> lock(mLock);
        if (!mPending.empty()) {
            oldest = std::move(mPending.begin()->second);
            mPending.erase(mPending.begin());
        }
    }
    if (oldest) {
        finish(std::move(*oldest), nullptr, 0, 0, false);
    }
}

bool Component::finish(Work work, AHardwareBuffer* output, uint32_t width, uint32_t height, bool eos) {
    WorkBundle bundle;
    Worklet worklet;
    worklet.componentId = 0;
    worklet.output.ordinal = work.input.ordinal;
    worklet.output.flags = eos ? FrameData::END_OF_STREAM : 0;
    if (output != nullptr) {
        // A new size goes to the framework with the first picture of that size.
        bool resized = false;
        {
            std::lock_guard<std::mutex> lock(mLock);
            if (width != mWidth || height != mHeight) {
                mWidth = width;
                mHeight = height;
                resized = true;
            }
        }
        if (resized) {
            C2StreamPictureSizeInfo::output size(0u, width, height);
            std::vector<std::unique_ptr<C2SettingResult>> failures;
            mIntf->config_vb({&size}, C2_MAY_BLOCK, &failures);
            CreateParamsBlob(&worklet.output.configUpdate, std::vector<C2Param*>{&size});
        }
        HardwareBuffer hardwareBuffer;
        AHardwareBuffer_acquire(output);
        hardwareBuffer.reset(output);
        bundle.baseBlocks.push_back(BaseBlock::make<BaseBlock::hwbBlock>(std::move(hardwareBuffer)));
        Block block;
        block.index = 0;
        // The picture's own rectangle of the buffer, which may be a sample larger.
        const Crop visible = cropFor(width, height, bufferSizeFor(width, height));
        C2Hal_RectInfo crop;
        crop.left = visible.left;
        crop.top = visible.top;
        crop.width = visible.width;
        crop.height = visible.height;
        CreateParamsBlob(&block.meta, std::vector<C2Param*>{&crop});
        Buffer buffer;
        buffer.blocks.push_back(std::move(block));
        worklet.output.buffers.push_back(std::move(buffer));
    }
    work.worklets.clear();
    work.worklets.push_back(std::move(worklet));
    work.workletsProcessed = 1;
    work.result.status = Status::OK;
    bundle.works.push_back(std::move(work));
    if (mPeerGone.load() || !mListener) {
        return false;
    }
    const ndk::ScopedAStatus result = mListener->onWorkDone(bundle);
    if (!result.isOk()) {
        if (peerIsGone(result.getExceptionCode(), result.getStatus())) {
            peerGone("a finished work did not reach it");
            return false;
        }
        CODEC_LOGW("%s: the framework did not take a finished work: %s", mInfo.name,
                   result.getDescription().c_str());
        return false;
    }
    return true;
}

ndk::ScopedAStatus Component::flush(WorkBundle* flushed) {
    HostDecoder* host = nullptr;
    {
        std::unique_lock<std::mutex> lock(mLock);
        // Every picture until the host's answer belongs to the stream before the flush: one
        // waiting for a buffer gives up, and one still on its way is dropped as it comes, so
        // the answer behind them is not held up by the app's surface.
        mGate.beginFlush();
        host = mHost.get();
    }
    // The packets still unsent are of the stream before the flush: the flush goes in their
    // place, so the host answers it without decoding them first.
    if (host != nullptr && host->sendFlush(encodeFlush())) {
        std::unique_lock<std::mutex> lock(mLock);
        if (!mFlushed.wait_for(lock, kFlushWait, [this] { return !mGate.flushing(); })) {
            // The gate stays closed to the stream before it until the answer comes.
            CODEC_LOGI("%s: the host has not answered a flush yet; the flush returns without waiting longer",
                       mInfo.name);
        }
    } else {
        // No answer will come.
        std::lock_guard<std::mutex> lock(mLock);
        mGate.endFlush();
    }
    std::map<uint64_t, Work> left;
    {
        std::lock_guard<std::mutex> lock(mLock);
        left.swap(mPending);
    }
    for (auto& [index, work] : left) {
        work.workletsProcessed = 0;
        flushed->works.push_back(std::move(work));
    }
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Component::drain(bool withEos) {
    if (!withEos) {
        return ndk::ScopedAStatus::ok();
    }
    HostDecoder* host = nullptr;
    {
        std::lock_guard<std::mutex> lock(mLock);
        host = mHost.get();
    }
    if (host == nullptr ||
        host->send(encodePacket(0, 0, nullptr, 0, false, true), false, kQueueWait) != PushResult::Queued) {
        return status(C2_BAD_STATE);
    }
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Component::getInterface(std::shared_ptr<c2aidl::IComponentInterface>* intf) {
    *intf = mInterface;
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Component::stop() {
    {
        // Ends a picture's waits for its buffer, so closing the host (which waits for the
        // reader) does not wait for the surface.
        std::lock_guard<std::mutex> lock(mLock);
        mGate.stop();
    }
    // Ends a reader's wait for room in the queue, then the reader, then the thread that
    // writes the pictures, waiting for that one only a short while (bounded_thread.h).
    arrivals()->close();
    closeHost();
    stopWorker();
    {
        std::lock_guard<std::mutex> mappedLock(mMappedLock);
        mMapped.clear();
    }
    std::lock_guard<std::mutex> lock(mLock);
    mPending.clear();
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Component::reset() {
    {
        std::lock_guard<std::mutex> lock(mLock);
        mGate.stop();
    }
    arrivals()->close();
    closeHost();
    stopWorker();
    {
        std::lock_guard<std::mutex> mappedLock(mMappedLock);
        mMapped.clear();
    }
    std::lock_guard<std::mutex> lock(mLock);
    mPending.clear();
    mPools.clear();
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus Component::release() { return reset(); }

ndk::ScopedAStatus Component::connectToInputSurface(const std::shared_ptr<c2aidl::IInputSurface>&,
                                                    std::shared_ptr<c2aidl::IInputSurfaceConnection>*) {
    return unsupported();
}

ndk::ScopedAStatus Component::asInputSink(std::shared_ptr<c2aidl::IInputSink>*) { return unsupported(); }

}  // namespace dsa::codec2
