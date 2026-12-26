// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// How the renderer runs one guest process's calls in order (dsa_sequence_number.h, host patch
// 0058), run on the build machine.

#include "dsa_sequence_number.h"

#include <cstdint>
#include <cstdio>
#include <stdexcept>
#include <thread>
#include <vector>

static int failures = 0;

#define EXPECT(cond)                                                                \
    do {                                                                            \
        if (!(cond)) {                                                              \
            std::fprintf(stderr, "%s:%d: expected %s\n", __FILE__, __LINE__, #cond); \
            ++failures;                                                             \
        }                                                                           \
    } while (0)

static void nfr5_calls_run_in_the_order_of_their_numbers_across_threads() {
    constexpr uint32_t kThreads = 4;
    constexpr uint32_t kCalls = 20000;
    dsa::SequenceNumber numbers;
    std::vector<uint32_t> ran;  // guarded by the turn itself
    std::vector<std::thread> threads;
    for (uint32_t i = 0; i < kThreads; ++i) {
        threads.emplace_back([&, i] {
            for (uint32_t number = i + 1; number <= kCalls; number += kThreads) {
                if (!numbers.waitFor(number)) return;
                ran.push_back(number);
                numbers.fetch_add(1);
            }
        });
    }
    for (auto& thread : threads) thread.join();
    EXPECT(ran.size() == kCalls);
    bool inOrder = true;
    for (uint32_t i = 0; i < ran.size(); ++i) inOrder = inOrder && ran[i] == i + 1;
    EXPECT(inOrder);
}

static void nfr5_the_count_goes_on_past_its_largest_value() {
    dsa::SequenceNumber numbers;
    numbers.store(UINT32_MAX);
    EXPECT(numbers.waitFor(0));
    numbers.fetch_add(1);
    EXPECT(numbers.waitFor(1));
}

static void nfr5_a_number_that_never_comes_is_waited_for_only_until_the_process_ends() {
    dsa::SequenceNumber numbers;
    bool turn = true;
    // Number 1 went into a connection nobody reads.
    std::thread waiter([&] { turn = numbers.waitFor(2); });
    numbers.end();
    waiter.join();
    EXPECT(!turn);
    EXPECT(!numbers.waitFor(2));
    // What had arrived in order still runs.
    EXPECT(numbers.waitFor(1));
}

static void nfr5_a_call_that_ends_its_stream_has_had_its_turn() {
    dsa::SequenceNumber numbers;
    try {
        EXPECT(numbers.waitFor(1));
        dsa::SequenceTurn turn(numbers, 1);
        throw std::runtime_error("a fatal guest error");
    } catch (const std::runtime_error&) {
    }
    // The other streams of the process go on.
    EXPECT(numbers.waitFor(2));

    // One that had counted already is not counted twice, nor is one that ends normally.
    try {
        dsa::SequenceTurn turn(numbers, 2);
        numbers.fetch_add(1);
        throw std::runtime_error("after it ran");
    } catch (const std::runtime_error&) {
    }
    EXPECT(numbers.load() == 2);
    {
        dsa::SequenceTurn turn(numbers, 3);
    }
    EXPECT(numbers.load() == 2);
}

int main() {
    nfr5_calls_run_in_the_order_of_their_numbers_across_threads();
    nfr5_the_count_goes_on_past_its_largest_value();
    nfr5_a_number_that_never_comes_is_waited_for_only_until_the_process_ends();
    nfr5_a_call_that_ends_its_stream_has_had_its_turn();
    if (failures) {
        std::fprintf(stderr, "%d expectations failed\n", failures);
        return 1;
    }
    std::printf("sequence number: ok\n");
    return 0;
}
