// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// A guest thread's connection to the host renderer, from its first call until it ends: the
// connection manager of the patched Mesa tree over fake_transports.h, run on the build machine.

#include "GfxStreamConnectionManager.h"

#include <limits.h>
#include <pthread.h>

#include <atomic>
#include <cstdio>
#include <memory>
#include <mutex>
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

static GfxStreamConnectionManager* connection() {
    return GfxStreamConnectionManager::getThreadLocalInstance(GFXSTREAM_TRANSPORT_HYPERV_SOCKET,
                                                              kCapsetGfxStreamVulkan);
}

static GfxStreamConnectionManager* withoutStream() {
    return GfxStreamConnectionManager::threadLocalWithoutStream(GFXSTREAM_TRANSPORT_HYPERV_SOCKET,
                                                                kCapsetGfxStreamVulkan);
}

static void begin() {
    FakeStream::sAnswers = true;
    FakeStream::sConnected = 0;
    std::lock_guard<std::mutex> lock(FakeStream::sMutex);
    FakeStream::sReceived.clear();
}

static void nfr5_a_thread_whose_first_call_finds_no_renderer_has_something_to_call() {
    begin();
    FakeStream::sAnswers = false;
    std::thread([] {
        EXPECT(connection() == nullptr);
        EXPECT(GfxStreamConnectionManager::threadLocalInstance() == nullptr);
        GfxStreamConnectionManager* instead = withoutStream();
        EXPECT(instead != nullptr && instead->getStream() == nullptr);

        // The renderer is there again. A call that uses the other one goes on with it.
        FakeStream::sAnswers = true;
        GfxStreamConnectionManager* connected = connection();
        EXPECT(connected != nullptr && connected->getStream() != nullptr);
        EXPECT(GfxStreamConnectionManager::threadLocalInstance() == connected);
        EXPECT(withoutStream() == instead);
    }).join();
    EXPECT(FakeStream::sConnected == 1);
}

static void nfr5_asking_for_a_threads_connection_makes_none() {
    begin();
    std::thread([] {
        EXPECT(GfxStreamConnectionManager::threadLocalInstance() == nullptr);
    }).join();
    EXPECT(FakeStream::sConnected == 0);
}

// Sends `word` as the renderer's encoders do: it waits in the stream's buffer until something
// sends it on.
static void put(GfxStreamConnectionManager* mgr, uint32_t word) {
    *reinterpret_cast<uint32_t*>(mgr->getStream()->alloc(sizeof(word))) = word;
}

static std::vector<uint32_t> received() {
    std::lock_guard<std::mutex> lock(FakeStream::sMutex);
    return FakeStream::sReceived;
}

static void nfr1_a_thread_that_ends_closes_its_connection() {
    begin();
    for (int i = 0; i < 3; ++i) {
        std::thread([] {
            EXPECT(connection() != nullptr);
            EXPECT(FakeStream::sExisting == 1);
        }).join();
        EXPECT(FakeStream::sExisting == 0);
    }
    EXPECT(FakeStream::sConnected == 3);
}

static void nfr1_a_connection_that_was_not_made_keeps_nothing() {
    begin();
    FakeStream::sAnswers = false;
    std::thread([] {
        EXPECT(connection() == nullptr);
        EXPECT(FakeStream::sExisting == 0);
    }).join();
}

// What the encoders do as they go: the render control's asks the renderer once more.
class LastWord : public GfxStreamConnection {
   public:
    explicit LastWord(GfxStreamConnectionManager* mgr) : mMgr(mgr) {}
    ~LastWord() override { put(mMgr, 8); }
    void* getEncoder() override { return this; }

   private:
    GfxStreamConnectionManager* mMgr;
};

static void nfr5_what_has_its_number_is_sent_before_the_connection_closes() {
    begin();
    std::thread([] {
        GfxStreamConnectionManager* mgr = connection();
        mgr->addConnection(GFXSTREAM_CONNECTION_VULKAN, std::make_unique<LastWord>(mgr));
        put(mgr, 7);
        EXPECT(received() == std::vector<uint32_t>({0}));  // the first word of a connection
    }).join();
    EXPECT(received() == std::vector<uint32_t>({0, 7, 8}));
    EXPECT(FakeStream::sExisting == 0);
}

static void nfr5_what_waits_in_a_connection_of_an_older_generation_goes_nowhere() {
    begin();
    std::thread([] {
        put(connection(), 7);
        dsa::StreamGenerations::beginNew();
    }).join();
    EXPECT(received() == std::vector<uint32_t>({0}));
    EXPECT(FakeStream::sExisting == 0);
}

static void nfr1_connecting_again_closes_the_old_connection() {
    begin();
    std::thread([] {
        EXPECT(connection() != nullptr);
        dsa::StreamGenerations::beginNew();
        auto* fresh = GfxStreamConnectionManager::replaceThreadLocalInstance(
            GFXSTREAM_TRANSPORT_HYPERV_SOCKET, kCapsetGfxStreamVulkan);
        EXPECT(fresh != nullptr && fresh == connection());
        EXPECT(FakeStream::sExisting == 1);
    }).join();
    EXPECT(FakeStream::sConnected == 2);
    EXPECT(FakeStream::sExisting == 0);
}

// Keys of other libraries, whose values call Vulkan as they go: one made before the manager's
// own key and one after it, so that one goes before it in each round and one after it.
static pthread_key_t sEarlier;
static pthread_key_t sLater;
static std::atomic<int> sCalledWithOne{0};
static std::atomic<int> sCalledWithNone{0};

static void callOnce(void*) { ++(connection() ? sCalledWithOne : sCalledWithNone); }

struct CallsAsItGoes {
    ~CallsAsItGoes() { callOnce(nullptr); }
};

static void nfr1_a_call_while_the_thread_ends_uses_the_connection_it_has() {
    begin();
    sCalledWithOne = sCalledWithNone = 0;
    std::thread([] {
        EXPECT(connection() != nullptr);
        static thread_local CallsAsItGoes own;
        (void)&own;
        pthread_setspecific(sEarlier, &sEarlier);
        pthread_setspecific(sLater, &sLater);
    }).join();
    EXPECT(sCalledWithOne == 3);
    EXPECT(sCalledWithNone == 0);
    EXPECT(FakeStream::sConnected == 1);
    EXPECT(FakeStream::sExisting == 0);
}

static pthread_key_t sEveryRound;

static void callAndAskAgain(void* value) {
    callOnce(nullptr);
    pthread_setspecific(sEveryRound, value);
}

static void nfr1_a_call_after_the_connection_has_closed_makes_no_other() {
    begin();
    sCalledWithOne = sCalledWithNone = 0;
    std::thread([] {
        EXPECT(connection() != nullptr);
        pthread_setspecific(sEveryRound, &sEveryRound);
    }).join();
    EXPECT(sCalledWithOne == PTHREAD_DESTRUCTOR_ITERATIONS - 1);
    EXPECT(sCalledWithNone == 1);
    EXPECT(FakeStream::sConnected == 1);
    EXPECT(FakeStream::sExisting == 0);
}

int main() {
    // Made before the manager's own key, which its first use makes.
    EXPECT(pthread_key_create(&sEarlier, callOnce) == 0);
    nfr5_a_thread_whose_first_call_finds_no_renderer_has_something_to_call();
    nfr5_asking_for_a_threads_connection_makes_none();
    EXPECT(pthread_key_create(&sLater, callOnce) == 0);
    EXPECT(pthread_key_create(&sEveryRound, callAndAskAgain) == 0);
    nfr1_a_thread_that_ends_closes_its_connection();
    nfr1_a_connection_that_was_not_made_keeps_nothing();
    nfr5_what_has_its_number_is_sent_before_the_connection_closes();
    nfr5_what_waits_in_a_connection_of_an_older_generation_goes_nowhere();
    nfr1_connecting_again_closes_the_old_connection();
    nfr1_a_call_while_the_thread_ends_uses_the_connection_it_has();
    nfr1_a_call_after_the_connection_has_closed_makes_no_other();
    if (failures) {
        std::fprintf(stderr, "%d expectations failed\n", failures);
        return 1;
    }
    std::printf("connection manager: ok\n");
    return 0;
}
