// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// What the guest Vulkan driver does when its stream to the host renderer ends.
//
// The renderer runs in a process of its own, which the window manager restarts when it ends,
// and it ends one guest's stream when that guest sends a command it cannot carry out. Either
// way the guest's socket closes. The driver used to abort the process on the first read that
// failed, and when that process was SurfaceFlinger the whole Android framework restarted.
//
// Now a stream that ended is lost: nothing more is sent on it, a read gives zeros (no handles,
// no counts), and the encoder turns the result of each call into VK_ERROR_DEVICE_LOST. That is
// what a Vulkan driver reports for a lost device, so ANGLE marks its display lost and
// SurfaceFlinger's and HWUI's renderers drop their contexts and build new ones.
//
// Building a new one goes through an instance-level call (vkCreateInstance, which
// eglInitialize makes, or the instance enumerations before it). The first such call after a
// stream was lost starts a new generation: the process registers with the renderer again and
// its sequence numbers start from zero, as a restarted renderer's do. Then every thread whose
// stream is from an older generation connects again, at most every kReconnectInterval while
// the renderer does not answer yet.
//
// A thread that waits for nothing does not notice that its stream ended. So a stream is lost
// as soon as its generation is over, whether or not a read or a write on it failed: it takes no
// number of the new count. One that did would send that number into a connection nobody reads,
// and the renderer runs a process's calls in the order of the numbers, so every later call of
// the process would wait for it. The generation and the count are one atomic value, so a number
// belongs to the generation it was taken in, whatever other threads do meanwhile.

#pragma once

#include <atomic>
#include <chrono>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <vector>

namespace dsa {

// How often a thread whose stream was lost tries to connect again while the renderer does not
// answer: a connect to a port nobody listens on can take a while to fail.
inline constexpr std::chrono::milliseconds kReconnectInterval{250};

// The generation of what belongs to no generation of the process: it is always lost.
inline constexpr uint32_t kNoGeneration = UINT32_MAX;

// The process's streams to the host renderer, counted in generations, and the sequence numbers
// of the current one.
class StreamGenerations {
   public:
    static uint32_t current() { return generationOf(sState.load()); }
    // Whether a stream of the current generation was lost.
    static bool anyLost() { return (sState.load() & kLostBit) != 0; }

    // A stream of `generation` was lost. One of an older generation says nothing about the
    // current one: the process has started over since, and does not start over again for it.
    static void streamLost(uint32_t generation) {
        uint64_t state = sState.load();
        while (generationOf(state) == generation &&
               !sState.compare_exchange_weak(state, state | kLostBit)) {
        }
    }

    // The next number of `generation`, counted from 1. False, and nothing is taken, once that
    // generation is over.
    static bool takeSeqno(uint32_t generation, uint32_t* number) {
        uint64_t state = sState.load();
        for (;;) {
            if (generationOf(state) != generation) {
                return false;
            }
            const uint32_t next = static_cast<uint32_t>(state) + 1;
            if (sState.compare_exchange_weak(state, (state & ~kCountMask) | next)) {
                *number = next;
                return true;
            }
        }
    }

    // The process starts over: a new generation, no stream of it lost, its numbers from zero.
    static void beginNew() {
        uint64_t state = sState.load();
        while (!sState.compare_exchange_weak(
            state, static_cast<uint64_t>(generationOf(state) + 1) << kGenerationShift)) {
        }
    }

   private:
    static constexpr uint64_t kCountMask = UINT32_MAX;
    static constexpr uint64_t kLostBit = uint64_t{1} << 32;
    static constexpr int kGenerationShift = 33;

    static uint32_t generationOf(uint64_t state) {
        return static_cast<uint32_t>(state >> kGenerationShift);
    }

    // The generation, whether one of its streams was lost, and the last number it gave.
    static inline std::atomic<uint64_t> sState{0};
};

// One stream's state: whether the renderer still answers it, and its generation.
class LostStream {
   public:
    LostStream() : LostStream(StreamGenerations::current()) {}
    explicit LostStream(uint32_t generation)
        : mLost(generation == kNoGeneration), mGeneration(generation) {}

    bool lost() const { return mLost; }
    uint32_t generation() const { return mGeneration; }

    // The stream failed a read or a write. True the first time, when the caller logs it.
    bool markLost() {
        if (mLost) {
            return false;
        }
        mLost = true;
        StreamGenerations::streamLost(mGeneration);
        return true;
    }

    // The number the next call on this stream carries, or 0 when the stream is lost, which it
    // is from here on when its generation is over.
    uint32_t nextSeqno() {
        uint32_t number = 0;
        if (!mLost && !StreamGenerations::takeSeqno(mGeneration, &number)) {
            mLost = true;
        }
        return number;
    }

    // What a read on a lost stream gives: zeros.
    static void zero(void* buffer, size_t size) {
        if (buffer && size) {
            std::memset(buffer, 0, size);
        }
    }

    // Where the encoder writes `size` bytes once nothing can be sent.
    uint8_t* scratch(size_t size) {
        if (mScratch.size() < size) {
            mScratch.resize(size);
        }
        return mScratch.data();
    }

   private:
    bool mLost;
    uint32_t mGeneration;
    std::vector<uint8_t> mScratch;
};

// Whether a thread tries to connect now, when its last attempt failed at `lastAttempt`.
inline bool mayConnect(std::chrono::steady_clock::time_point now,
                       std::chrono::steady_clock::time_point lastAttempt) {
    return now - lastAttempt >= kReconnectInterval;
}

// Whether a thread whose stream is from `streamGeneration` connects again now.
inline bool shouldReconnect(uint32_t streamGeneration,
                            std::chrono::steady_clock::time_point now,
                            std::chrono::steady_clock::time_point lastAttempt) {
    return streamGeneration != StreamGenerations::current() && mayConnect(now, lastAttempt);
}

}  // namespace dsa
