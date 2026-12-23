// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "host_link.h"

#include <fcntl.h>
#include <poll.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

#include <cerrno>
#include <cstring>
#include <variant>
#include <vector>

#include "audio_messages.h"
#include "host_socket.h"
#include "log.h"
#include "socket_io.h"
#include "speaker_layout.h"

namespace dsa::audio {

namespace {

// 200 ms of sound in frames of `bytesPerFrame` bytes, with its framing: past this the host is not
// reading, and sound is dropped.
constexpr size_t outboundLimit(uint32_t bytesPerFrame) { return 48000 * bytesPerFrame / 5 + 4096; }
// The sound that waits in the memory shared with the host: as much as waits on the stream.
constexpr size_t kSharedSound = 64 * 1024 - 64;

}  // namespace

int connectToHost() {
    return device_ports::connectToHost("audio", kAudioPort);
}

HostLink::HostLink(std::string name, uint32_t framesPerBurst, uint32_t channelMask,
                   std::function<int()> connect, device_ports::PortNews& news)
    : mName(std::move(name)),
      mFramesPerBurst(framesPerBurst),
      mChannelMask(channelMask),
      mFrameBytes(frameBytes(channelMask)),
      mConnect(std::move(connect)),
      mNews(news),
      mOutbound(outboundLimit(frameBytes(channelMask))) {
    mThread = std::thread([this] { run(); });
}

HostLink::~HostLink() {
    {
        std::lock_guard<std::mutex> lock(mLock);
        mStopping = true;
        if (mLive) {
            shutdown(mSocket.get(), SHUT_RDWR);
        }
    }
    mNews.wake();
    if (mThread.joinable()) {
        mThread.join();
    }
}

bool HostLink::open(int fd) {
    timeval timeout{2, 0};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout));
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout));
    std::vector<uint8_t> frame;
    if (!writeAll(fd, withLength(encodeHello("dsa-audio"))) || !readFrame(fd, &frame)) {
        return false;
    }
    const HostMessage hello = decodeHostFrame(frame.data(), frame.size());
    if (const auto* rejected = std::get_if<Rejected>(&hello)) {
        AUDIO_LOGE("the host refused the %s stream: %s", mName.c_str(), rejected->detail.c_str());
        return false;
    }
    if (!std::holds_alternative<Accepted>(hello)) {
        AUDIO_LOGE("the host answered the %s stream's hello with something else", mName.c_str());
        return false;
    }
    if (!writeAll(fd, withLength(encodeOpen(mName, mFramesPerBurst, mChannelMask))) || !readFrame(fd, &frame)) {
        return false;
    }
    const HostMessage ready = decodeHostFrame(frame.data(), frame.size());
    const auto* r = std::get_if<Ready>(&ready);
    if (r == nullptr) {
        AUDIO_LOGE("the host did not open the %s stream", mName.c_str());
        return false;
    }
    mHostDelay.store(r->bufferedFrames + r->deviceFrames);
    // From here the stream's thread sends, and must never wait on the socket.
    fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK);
    return true;
}

void HostLink::run() {
    bool loggedRetry = false;
    for (;;) {
        if (mStopping) return;
        // Read before the try, so word that comes while it tries still ends the wait after it.
        const uint32_t seen = mNews.count();
        UniqueFd fd(mConnect());
        if (fd.ok() && !open(fd.get())) {
            fd.reset();
        }
        if (!fd.ok()) {
            if (!loggedRetry) {
                AUDIO_LOGW("the host's audio port is not answering; the %s stream is silent until it does",
                           mName.c_str());
                loggedRetry = true;
            }
            // Nobody serves the port, or the host refused: the host says when it listens on a
            // device port again, and until then nothing here wakes.
            if (!mNews.waitPast(seen, [this] { return mStopping.load(); })) return;
            continue;
        }
        loggedRetry = false;
        AUDIO_LOGI("the %s stream reaches the host", mName.c_str());
        const int socket = fd.get();
        {
            std::lock_guard<std::mutex> lock(mLock);
            mSocket = std::move(fd);
            mLive = true;
            mOutbound.clear();
            // The sound goes through memory the host maps too, where the connection has some;
            // only its place goes on the stream.
            mShared.map(socket, kSharedSound, 0);
            if (mHasState) {
                sendLocked(withLength(encodeControl(mState)), false, 0);
            }
        }
        // Watch for the host going away. It sends nothing more after AudioOutputReady, so this
        // sleeps until the connection ends: the host closing it, a send that failed, or the
        // link closing (both shut the socket down, which ends the poll).
        for (;;) {
            pollfd p{socket, POLLIN, 0};
            const int ready = poll(&p, 1, -1);
            if (ready < 0 && errno == EINTR) continue;
            std::lock_guard<std::mutex> lock(mLock);
            if (mStopping || !mLive) {
                break;
            }
            uint8_t scratch[256];
            const ssize_t n = recv(socket, scratch, sizeof(scratch), MSG_DONTWAIT);
            if (ready < 0 || n == 0 || (n < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR)) {
                lost();
                break;
            }
        }
        {
            // The socket is closed here only, by the thread that polls it.
            std::lock_guard<std::mutex> lock(mLock);
            mShared.unmap();
            mSocket.reset();
        }
        if (mStopping) return;
        AUDIO_LOGW("the %s stream lost the host; connecting again", mName.c_str());
    }
}

void HostLink::lost() {
    // Ends the poll of the watching thread, which closes the socket.
    if (mLive) {
        shutdown(mSocket.get(), SHUT_RDWR);
    }
    mLive = false;
    mOutbound.clear();
    mShared.unmap();
}

void HostLink::sendLocked(const std::vector<uint8_t>& frame, bool isPcm, size_t frames) {
    if (!mLive) {
        if (isPcm) mDropped += frames;
        return;
    }
    if (!mOutbound.push(frame) && isPcm) {
        mDropped += frames;
    }
    const int fd = mSocket.get();
    const bool ok = mOutbound.flush([fd](const uint8_t* data, size_t size) -> long {
        for (;;) {
            const ssize_t n = send(fd, data, size, MSG_DONTWAIT | MSG_NOSIGNAL);
            if (n >= 0) return static_cast<long>(n);
            if (errno == EINTR) continue;
            if (errno == EAGAIN || errno == EWOULDBLOCK) return 0;
            return -1;
        }
    });
    if (!ok) {
        lost();
    }
}

void HostLink::pcm(uint64_t position, const uint8_t* data, size_t size) {
    std::lock_guard<std::mutex> lock(mLock);
    // Encoded straight into the memory the host reads it from, where there is room.
    uint8_t mark[device_ports::kMarkLength];
    if (mLive && putPcm(mShared, position, data, size, mark)) {
        sendLocked(std::vector<uint8_t>(mark, mark + sizeof(mark)), true, size / mFrameBytes);
        return;
    }
    sendLocked(withLength(encodePcm(position, data, size)), true, size / mFrameBytes);
}

void HostLink::command(HostCommand command) {
    std::lock_guard<std::mutex> lock(mLock);
    if (command != HostCommand::Flush) {
        mHasState = true;
        mState = command;
    }
    sendLocked(withLength(encodeControl(command)), false, 0);
}

}  // namespace dsa::audio
