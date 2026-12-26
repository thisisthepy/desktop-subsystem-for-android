// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// What the guest Vulkan driver does when its stream to the host renderer ends
// (dsa_lost_stream.h), run on the build machine.

#include "dsa_lost_stream.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <thread>
#include <vector>

using namespace std::chrono_literals;

static int failures = 0;

#define EXPECT(cond)                                                                \
    do {                                                                            \
        if (!(cond)) {                                                              \
            std::fprintf(stderr, "%s:%d: expected %s\n", __FILE__, __LINE__, #cond); \
            ++failures;                                                             \
        }                                                                           \
    } while (0)

static const std::chrono::steady_clock::time_point kStart{};

static void nfr5_a_stream_that_ended_is_lost_once_and_the_process_hears_of_it() {
    dsa::StreamGenerations::beginNew();
    dsa::LostStream stream;
    EXPECT(!stream.lost());
    EXPECT(!dsa::StreamGenerations::anyLost());
    // The first failure is logged; the ones after it are not.
    EXPECT(stream.markLost());
    EXPECT(!stream.markLost());
    EXPECT(stream.lost());
    EXPECT(dsa::StreamGenerations::anyLost());
}

static void nfr5_a_lost_stream_reads_zeros_and_writes_nowhere() {
    // Zeros are no handles and no counts: the encoder reads no arrays after them, and the
    // caller sees VK_ERROR_DEVICE_LOST instead of the result it would have read.
    uint8_t reply[16];
    for (auto& byte : reply) byte = 0xAB;
    dsa::LostStream::zero(reply, sizeof(reply));
    bool allZero = true;
    for (auto byte : reply) allZero = allZero && byte == 0;
    EXPECT(allZero);
    dsa::LostStream::zero(nullptr, 0);

    dsa::LostStream stream;
    uint8_t* small = stream.scratch(8);
    EXPECT(small != nullptr);
    uint8_t* large = stream.scratch(1 << 20);
    EXPECT(large != nullptr);
    large[(1 << 20) - 1] = 1;  // the whole packet fits
    EXPECT(stream.scratch(4) == large);
}

static void nfr5_a_lost_thread_connects_again_only_after_the_process_starts_over() {
    dsa::StreamGenerations::beginNew();
    dsa::LostStream stream;
    stream.markLost();
    // Until an instance-level call starts a new generation, the lost stream stays: calls on
    // the old device go on reporting VK_ERROR_DEVICE_LOST, and nothing reaches a renderer
    // that knows nothing of them.
    EXPECT(!dsa::shouldReconnect(stream.generation(), kStart + 1s, kStart));
    dsa::StreamGenerations::beginNew();
    EXPECT(!dsa::StreamGenerations::anyLost());
    EXPECT(dsa::shouldReconnect(stream.generation(), kStart + 1s, kStart));
    // A stream from the new generation stays, ended or not.
    dsa::LostStream fresh;
    EXPECT(!dsa::shouldReconnect(fresh.generation(), kStart + 1s, kStart));
    fresh.markLost();
    EXPECT(!dsa::shouldReconnect(fresh.generation(), kStart + 1s, kStart));
}

// A process with several streams, one for each thread, whose renderer is replaced. One thread
// waited for nothing, so no read or write told it that its stream ended.
static void nfr5_a_stream_that_has_not_noticed_takes_no_number_of_the_new_count() {
    dsa::StreamGenerations::beginNew();
    dsa::LostStream drawing;
    dsa::LostStream waiting;
    dsa::LostStream unaware;
    EXPECT(drawing.nextSeqno() == 1);
    EXPECT(waiting.nextSeqno() == 2);
    EXPECT(unaware.nextSeqno() == 3);

    // The renderer goes. Two threads find out, and one of them starts the process over.
    EXPECT(drawing.markLost());
    EXPECT(waiting.markLost());
    dsa::StreamGenerations::beginNew();

    // The new renderer counts from zero, and runs number 1 first. A number 1 that went into the
    // connection to the old renderer would never reach it, and every later call would wait.
    EXPECT(!unaware.lost());
    EXPECT(unaware.nextSeqno() == 0);
    EXPECT(unaware.lost());
    dsa::LostStream fresh;
    EXPECT(fresh.nextSeqno() == 1);
    EXPECT(unaware.nextSeqno() == 0);
    EXPECT(fresh.nextSeqno() == 2);

    // The thread connects again at its next call, like one whose read failed, and counts on.
    EXPECT(dsa::shouldReconnect(unaware.generation(), kStart + 1s, kStart));
    dsa::LostStream again;
    EXPECT(again.nextSeqno() == 3);
}

static void nfr5_a_late_notice_on_an_old_stream_does_not_start_the_process_over_again() {
    dsa::StreamGenerations::beginNew();
    dsa::LostStream unaware;
    dsa::LostStream noticed;
    noticed.markLost();
    dsa::StreamGenerations::beginNew();
    // It finds out only now. The current generation works, and ending it would lose the device
    // every other thread has just made.
    EXPECT(unaware.markLost());
    EXPECT(!dsa::StreamGenerations::anyLost());
    // One that has only been refused a number says nothing about the current one either.
    dsa::LostStream current;
    dsa::StreamGenerations::beginNew();
    EXPECT(current.nextSeqno() == 0);
    EXPECT(!dsa::StreamGenerations::anyLost());
}

static void nfr5_what_belongs_to_no_generation_is_always_lost() {
    // The stream a call on an object of an older generation gets: it sends nothing.
    dsa::LostStream none(dsa::kNoGeneration);
    EXPECT(none.lost());
    EXPECT(none.nextSeqno() == 0);
    EXPECT(!none.markLost());
    EXPECT(!dsa::StreamGenerations::anyLost());
}

// Threads take numbers while another starts the process over again and again. Each generation's
// numbers must be 1, 2, 3 and so on with none missing, all of them on streams of that
// generation: one missing number is one the renderer waits for.
static void nfr5_taking_a_number_and_starting_over_do_not_interleave() {
    struct Taken {
        uint32_t generation;
        uint32_t number;
    };
    constexpr int kThreads = 4;
    constexpr int kGenerations = 2000;
    std::atomic<bool> stop{false};
    std::atomic<int> started{0};
    std::vector<std::vector<Taken>> taken(kThreads);
    dsa::StreamGenerations::beginNew();
    const uint32_t first = dsa::StreamGenerations::current();

    std::vector<std::thread> threads;
    for (int i = 0; i < kThreads; ++i) {
        threads.emplace_back([&, i] {
            while (!stop) {
                // The stream lives until it is refused a number, which is how the thread
                // finds out.
                dsa::LostStream stream;
                while (const uint32_t number = stream.nextSeqno()) {
                    taken[i].push_back({stream.generation(), number});
                    if (taken[i].size() == 1) ++started;
                    if (taken[i].size() >= 4000000) stop = true;
                    if (stop) break;
                }
            }
        });
    }
    while (started < kThreads) std::this_thread::yield();
    for (int i = 0; i < kGenerations && !stop; ++i) {
        std::this_thread::yield();
        dsa::StreamGenerations::beginNew();
    }
    stop = true;
    for (auto& thread : threads) thread.join();

    std::vector<Taken> all;
    for (auto& some : taken) all.insert(all.end(), some.begin(), some.end());
    std::sort(all.begin(), all.end(), [](const Taken& a, const Taken& b) {
        return a.generation != b.generation ? a.generation < b.generation : a.number < b.number;
    });
    uint32_t generation = first;
    uint32_t last = 0;
    int wrong = 0;
    for (const Taken& one : all) {
        if (one.generation != generation) {
            generation = one.generation;
            last = 0;
        }
        if (one.number != last + 1) ++wrong;
        last = one.number;
    }
    EXPECT(!all.empty());
    EXPECT(wrong == 0);
}

static void nfr5_attempts_to_connect_again_are_spaced_while_the_renderer_restarts() {
    dsa::StreamGenerations::beginNew();
    dsa::LostStream stream;
    stream.markLost();
    dsa::StreamGenerations::beginNew();
    const auto attempt = kStart + 10s;
    EXPECT(!dsa::shouldReconnect(stream.generation(), attempt + 100ms, attempt));
    EXPECT(dsa::shouldReconnect(stream.generation(), attempt + dsa::kReconnectInterval, attempt));
}

static void nfr5_a_thread_that_never_had_a_connection_spaces_its_attempts_too() {
    const auto attempt = kStart + 10s;
    EXPECT(dsa::mayConnect(attempt, {}));
    EXPECT(!dsa::mayConnect(attempt + 100ms, attempt));
    EXPECT(dsa::mayConnect(attempt + dsa::kReconnectInterval, attempt));
}

int main() {
    nfr5_a_stream_that_ended_is_lost_once_and_the_process_hears_of_it();
    nfr5_a_lost_stream_reads_zeros_and_writes_nowhere();
    nfr5_a_lost_thread_connects_again_only_after_the_process_starts_over();
    nfr5_attempts_to_connect_again_are_spaced_while_the_renderer_restarts();
    nfr5_a_thread_that_never_had_a_connection_spaces_its_attempts_too();
    nfr5_a_stream_that_has_not_noticed_takes_no_number_of_the_new_count();
    nfr5_a_late_notice_on_an_old_stream_does_not_start_the_process_over_again();
    nfr5_what_belongs_to_no_generation_is_always_lost();
    nfr5_taking_a_number_and_starting_over_do_not_interleave();
    if (failures) {
        std::fprintf(stderr, "%d expectations failed\n", failures);
        return 1;
    }
    std::printf("lost stream: ok\n");
    return 0;
}
