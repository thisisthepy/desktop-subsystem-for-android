// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// How the renderer runs one guest process's calls in the order the process made them.
//
// Each thread of a guest process has a stream of its own, and a render thread that reads it. The
// guest numbers its calls across its streams, and a render thread runs a call once every lower
// number has run. The wait was a loop with no end: it kept one processor core at full use for as
// long as it lasted, and a number that never came kept it for ever. The render thread then never
// ended, and what a guest process leaves behind is freed only once its render threads have
// ended, one process after another, so nothing was freed for any later process either.
//
// The usual wait is for a call another render thread is running now, so the loop looks for a
// moment first, and then the thread sleeps until a number is counted. The wait ends without its
// turn when the guest process ends or starts over, which closes its process pipe: no number of
// it comes any more. A call that ends its stream with a fatal error counts its own number
// (SequenceTurn), since the calls after it wait for that one and it has had its turn.

#pragma once

#include <atomic>
#include <condition_variable>
#include <cstdint>
#include <exception>
#include <mutex>

#if defined(_MSC_VER)
#include <intrin.h>
#endif

namespace dsa {

class SequenceNumber {
   public:
    // How often a wait looks before the thread sleeps.
    static constexpr int kLooks = 2000;

    uint32_t load(std::memory_order order = std::memory_order_seq_cst) const {
        return mLast.load(order);
    }

    void store(uint32_t number) {
        mLast.store(number);
        wake();
    }

    // The call whose turn it was has run. It costs one load more than the count itself when
    // no thread sleeps.
    void fetch_add(uint32_t count, std::memory_order = std::memory_order_seq_cst) {
        mLast.fetch_add(count);
        wake();
    }

    // Waits until every number below `number` has run. False when the guest process has ended
    // and the turn has not come.
    bool waitFor(uint32_t number) {
        for (int look = 0; look < kLooks; ++look) {
            if (isTurnOf(number)) {
                return true;
            }
            if (mEnded.load()) {
                return false;
            }
            relax();
        }
        std::unique_lock<std::mutex> lock(mMutex);
        // Counted before it looks again: whoever counts a number after that look sees it.
        mSleepers.fetch_add(1);
        mCounted.wait(lock, [&] { return isTurnOf(number) || mEnded.load(); });
        mSleepers.fetch_sub(1);
        return isTurnOf(number);
    }

    // The guest process closed its process pipe, so no number comes any more.
    void end() {
        mEnded.store(true);
        wake();
    }

   private:
    bool isTurnOf(uint32_t number) const { return number - mLast.load() == 1; }

    void wake() {
        if (mSleepers.load() == 0) {
            return;
        }
        {
            std::lock_guard<std::mutex> lock(mMutex);
        }
        mCounted.notify_all();
    }

    static void relax() {
#if defined(_MSC_VER) && (defined(_M_IX86) || defined(_M_X64))
        _mm_pause();
#elif defined(__clang__) && defined(__aarch64__)
        __builtin_arm_yield();
#elif defined(_MSC_VER) && defined(_M_ARM64)
        __yield();
#elif defined(__aarch64__)
        __asm__ __volatile__("yield");
#elif defined(__i386__) || defined(__x86_64__)
        __asm__ __volatile__("pause");
#endif
    }

    std::atomic<uint32_t> mLast{0};
    std::atomic<bool> mEnded{false};
    std::atomic<uint32_t> mSleepers{0};
    std::mutex mMutex;
    std::condition_variable mCounted;
};

// One call's turn, from when it came until the call has run. When the call ends with an
// exception before it counted its number, the number is counted here.
class SequenceTurn {
   public:
    SequenceTurn(SequenceNumber& numbers, uint32_t number)
        : mNumbers(numbers), mNumber(number), mExceptions(std::uncaught_exceptions()) {}
    ~SequenceTurn() {
        // Nobody else counts while it is this call's turn.
        if (std::uncaught_exceptions() > mExceptions && mNumber - mNumbers.load() == 1) {
            mNumbers.fetch_add(1);
        }
    }
    SequenceTurn(const SequenceTurn&) = delete;
    SequenceTurn& operator=(const SequenceTurn&) = delete;

   private:
    SequenceNumber& mNumbers;
    const uint32_t mNumber;
    const int mExceptions;
};

}  // namespace dsa
