// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The module's watch of the host's speakers, against a fake host on a socket pair: the first
// layout is read before the module serves, a layout the module already serves changes
// nothing, and a different one calls for the restart.

#include <sys/socket.h>
#include <unistd.h>

#include <chrono>
#include <condition_variable>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "audio_messages.h"
#include "control.pb.h"
#include "fake_port_news.h"
#include "layout_watch.h"
#include "socket_io.h"
#include "speaker_layout.h"
#include "test_main.h"

using namespace dsa::audio;
namespace v1 = ::dsa::control::v1;

namespace {

std::vector<uint8_t> serialize(const v1::Envelope& envelope) {
    std::string bytes;
    envelope.SerializeToString(&bytes);
    return withLength(std::vector<uint8_t>(bytes.begin(), bytes.end()));
}

v1::Envelope readEnvelope(int fd) {
    std::vector<uint8_t> frame;
    v1::Envelope envelope;
    if (readFrame(fd, &frame)) {
        envelope.ParseFromArray(frame.data(), static_cast<int>(frame.size()));
    }
    return envelope;
}

void sendLayout(int fd, uint32_t mask) {
    v1::Envelope layout;
    layout.mutable_audio_output_layout()->set_channel_mask(mask);
    writeAll(fd, serialize(layout));
}

// A host that accepts the hello and the watch, and answers with `first`.
struct FakeHost {
    int guest = -1;
    int host = -1;
    bool sawWatch = false;
    std::thread thread;

    explicit FakeHost(uint32_t first) {
        int fds[2];
        socketpair(AF_UNIX, SOCK_STREAM, 0, fds);
        guest = fds[0];
        host = fds[1];
        thread = std::thread([this, first] {
            if (!readEnvelope(host).has_hello()) return;
            v1::Envelope accepted;
            accepted.mutable_hello_accepted();
            writeAll(host, serialize(accepted));
            sawWatch = readEnvelope(host).has_audio_layout_watch();
            sendLayout(host, first);
        });
    }
    ~FakeHost() {
        join();
        if (host >= 0) close(host);
    }
    void join() {
        if (thread.joinable()) thread.join();
    }
};

}  // namespace

TEST(fr54_the_hosts_layout_is_read_before_the_module_serves) {
    FakeHost host(kSurround71Mask);
    uint32_t layout = 0;
    EXPECT_TRUE(openLayoutWatch(host.guest, &layout));
    host.join();
    EXPECT_TRUE(host.sawWatch);
    EXPECT_EQ(layout, kSurround71Mask);
    close(host.guest);
}

TEST(fr54_only_a_different_layout_restarts_the_module) {
    FakeHost host(0x3f);
    uint32_t layout = 0;
    EXPECT_TRUE(openLayoutWatch(host.guest, &layout));
    host.join();
    EXPECT_EQ(layout, 0x3fu);

    std::mutex lock;
    std::condition_variable heard;
    std::vector<uint32_t> changes;
    dsa::device_ports::FakePortNews news;
    {
        LayoutWatch watch(layout, UniqueFd(host.guest), [] { return -1; }, news, [&](uint32_t now) {
            std::lock_guard<std::mutex> l(lock);
            changes.push_back(now);
            heard.notify_all();
        });
        // The same layout again (the host's device changed to one with the same speakers):
        // nothing to do. Then stereo headphones: the module must restart.
        sendLayout(host.host, 0x3f);
        sendLayout(host.host, kStereoMask);
        std::unique_lock<std::mutex> l(lock);
        EXPECT_TRUE(heard.wait_for(l, std::chrono::seconds(5), [&] { return !changes.empty(); }));
    }
    EXPECT_EQ(changes.size(), 1u);
    EXPECT_EQ(changes.empty() ? 0u : changes[0], kStereoMask);
}

int main() { return dsa::test::runAll(); }
