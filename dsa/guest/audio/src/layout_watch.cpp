// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "layout_watch.h"

#include <sys/socket.h>
#include <sys/time.h>

#include <variant>
#include <vector>

#include "audio_messages.h"
#include "log.h"
#include "socket_io.h"
#include "speaker_layout.h"

namespace dsa::audio {

namespace {

void setTimeouts(int fd, time_t seconds) {
    timeval timeout{seconds, 0};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout));
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout));
}

}  // namespace

bool openLayoutWatch(int fd, uint32_t* layout) {
    setTimeouts(fd, 2);
    std::vector<uint8_t> frame;
    if (!writeAll(fd, withLength(encodeHello("dsa-audio"))) || !readFrame(fd, &frame)) {
        return false;
    }
    const HostMessage hello = decodeHostFrame(frame.data(), frame.size());
    if (const auto* rejected = std::get_if<Rejected>(&hello)) {
        AUDIO_LOGE("the host refused the layout watch: %s", rejected->detail.c_str());
        return false;
    }
    if (!std::holds_alternative<Accepted>(hello)) return false;
    if (!writeAll(fd, withLength(encodeLayoutWatch())) || !readFrame(fd, &frame)) {
        return false;
    }
    const HostMessage first = decodeHostFrame(frame.data(), frame.size());
    const auto* l = std::get_if<Layout>(&first);
    if (l == nullptr) {
        AUDIO_LOGE("the host did not say its output device's speakers");
        return false;
    }
    *layout = outputLayoutOf(l->channelMask);
    // From here the host speaks only when its device changes, which may be never.
    setTimeouts(fd, 0);
    return true;
}

LayoutWatch::LayoutWatch(uint32_t served, UniqueFd fd, std::function<int()> connect,
                         device_ports::PortNews& news, std::function<void(uint32_t)> onChange)
    : mServed(served), mConnect(std::move(connect)), mNews(news), mOnChange(std::move(onChange)) {
    mThread = std::thread([this, owned = fd.release()] { run(UniqueFd(owned)); });
}

LayoutWatch::~LayoutWatch() {
    {
        std::lock_guard<std::mutex> lock(mLock);
        mStopping = true;
        if (mLive >= 0) shutdown(mLive, SHUT_RDWR);
    }
    mNews.wake();
    if (mThread.joinable()) mThread.join();
}

void LayoutWatch::hear(int fd) {
    {
        std::lock_guard<std::mutex> lock(mLock);
        if (mStopping) return;
        mLive = fd;
    }
    std::vector<uint8_t> frame;
    while (readFrame(fd, &frame)) {
        const HostMessage message = decodeHostFrame(frame.data(), frame.size());
        const auto* layout = std::get_if<Layout>(&message);
        if (layout == nullptr) continue;
        const uint32_t now = outputLayoutOf(layout->channelMask);
        if (now != mServed) {
            mOnChange(now);
        }
    }
    std::lock_guard<std::mutex> lock(mLock);
    mLive = -1;
}

void LayoutWatch::run(UniqueFd fd) {
    for (;;) {
        if (mStopping) return;
        if (fd.ok()) {
            hear(fd.get());
            fd.reset();
            if (mStopping) return;
            AUDIO_LOGW("the layout watch lost the host; it watches again once the host is back");
        }
        // Read before the try, so word that comes while it tries still ends the wait after it.
        const uint32_t seen = mNews.count();
        fd.reset(mConnect());
        uint32_t layout = kStereoMask;
        if (fd.ok() && openLayoutWatch(fd.get(), &layout)) {
            if (layout != mServed) {
                mOnChange(layout);
            }
            continue;
        }
        fd.reset();
        if (!mNews.waitPast(seen, [this] { return mStopping.load(); })) return;
    }
}

}  // namespace dsa::audio
