// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The module's watch of the speakers the host's output device has (AudioLayoutWatch on the
// audio port). The module asks once before it serves, so its outputs start with the host's
// layout (askHostLayout). Its ports cannot change once audioserver has read them, so the
// watch then hears each layout the host sends and calls `onChange` when one differs from the
// layout the module serves: the module restarts, and audioserver with it, and reads the
// ports again. The host sends a layout only when its device changed; while it is away, the
// watch waits for word that it listens again (device_ports), never on a timer.

#pragma once

#include <atomic>
#include <cstdint>
#include <functional>
#include <mutex>
#include <thread>

#include "port_news.h"
#include "unique_fd.h"

namespace dsa::audio {

// Says the hello and opens a layout watch on `fd`, and reads the host's first layout into
// `layout` (as outputLayoutOf makes it). False when the host refused or did not answer within
// the socket's two-second timeouts; `fd` is then of no further use. On success the socket
// waits without a time limit from here on.
bool openLayoutWatch(int fd, uint32_t* layout);

class LayoutWatch {
   public:
    // Watches on `fd` when it is open, else connects with `connect` once the host listens
    // again. Calls `onChange` with the host's layout, on the watch's own thread, each time it
    // differs from `served`.
    LayoutWatch(uint32_t served, UniqueFd fd, std::function<int()> connect,
                device_ports::PortNews& news, std::function<void(uint32_t)> onChange);
    ~LayoutWatch();

   private:
    void run(UniqueFd fd);
    // Hears layouts on `fd` until the host goes away.
    void hear(int fd);

    const uint32_t mServed;
    std::function<int()> mConnect;
    device_ports::PortNews& mNews;
    std::function<void(uint32_t)> mOnChange;
    std::atomic<bool> mStopping{false};
    std::mutex mLock;
    // The socket being heard, so the destructor can end the read.
    int mLive = -1;
    std::thread mThread;
};

}  // namespace dsa::audio
