// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The transports the guest driver's connection manager can use, for connection_manager_test.cpp:
// all of them send into a list. test.sh puts this file in the place of each header the manager
// includes for them.

#pragma once

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <cstdlib>
#include <mutex>
#include <vector>

#include "gfxstream/guest/IOStream.h"

#define mesa_loge(...) ((void)0)

constexpr int INVALID_DESCRIPTOR = -1;

enum VirtGpuCapset {
    kCapsetGfxStreamVulkan = 3,
};

struct VirtGpuDevice {
    static VirtGpuDevice* getInstance(VirtGpuCapset) {
        static VirtGpuDevice device;
        return &device;
    }
    int32_t getDeviceHandle() { return 0; }
};

class FakeStream : public gfxstream::guest::IOStream {
   public:
    // What the renderer's side sees: how many streams connected, how many exist, and what came.
    static inline std::atomic<bool> sAnswers{true};
    static inline std::atomic<int> sConnected{0};
    static inline std::atomic<int> sExisting{0};
    static inline std::mutex sMutex;
    static inline std::vector<uint32_t> sReceived;

    explicit FakeStream(size_t size, int = 0) : IOStream(size), mSize(size) { ++sExisting; }
    ~FakeStream() override {
        free(mBuffer);
        --sExisting;
    }

    int connect(const char* = nullptr) override {
        if (!sAnswers) return -1;
        ++sConnected;
        return 0;
    }
    void* allocBuffer(size_t least) override {
        mSize = least > mSize ? least : mSize;
        mBuffer = static_cast<uint32_t*>(realloc(mBuffer, mSize));
        return mBuffer;
    }
    int commitBuffer(size_t size) override { return writeFully(mBuffer, size); }
    int writeFully(const void* buffer, size_t size) override {
        std::lock_guard<std::mutex> lock(sMutex);
        const auto* words = static_cast<const uint32_t*>(buffer);
        sReceived.insert(sReceived.end(), words, words + size / sizeof(uint32_t));
        return 0;
    }
    const unsigned char* readFully(void*, size_t) override { return nullptr; }
    const unsigned char* commitBufferAndReadFully(size_t, void*, size_t) override {
        return nullptr;
    }
    const unsigned char* read(void*, size_t*) override { return nullptr; }

    int32_t getRendernodeFd() { return 0; }

   private:
    size_t mSize;
    uint32_t* mBuffer = nullptr;
};

using HvSocketStream = FakeStream;
using QemuPipeStream = FakeStream;
using VirtioGpuPipeStream = FakeStream;

inline gfxstream::guest::IOStream* createVirtioGpuAddressSpaceStream(VirtGpuCapset) {
    return new FakeStream(64);
}
