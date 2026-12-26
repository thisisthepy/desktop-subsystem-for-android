// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The sockets of the process's streams to the host renderer, so that those of an older
// generation (dsa_lost_stream.h) close when the process starts over.
//
// Each thread has a stream of its own, and closes it when it connects again at its next call. A
// thread that makes no other call kept the dead connection for as long as it lived: a socket and
// what the guest kernel and the host hold for it. The thread that starts the process over now
// hangs up every older one. It must not close the descriptor, since the owner may be about to
// use the number and another file could get it meanwhile. So the socket is shut down, which
// wakes an owner that waits on it, and the number is made to mean /dev/null, which lets go of
// the socket at once. The owner's next read or write fails, as on any stream that ended, and the
// owner closes the number itself.

#pragma once

#include <fcntl.h>
#include <sys/socket.h>
#include <unistd.h>

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <mutex>
#include <vector>

#include "dsa_lost_stream.h"

namespace dsa {

// One stream's socket, from when it is connected until its owner closes it.
class OpenStream {
   public:
    // Belongs to the generation of the moment it is made, which is before it connects.
    OpenStream() : mGeneration(StreamGenerations::current()) {}
    ~OpenStream() { closing(); }
    OpenStream(const OpenStream&) = delete;
    OpenStream& operator=(const OpenStream&) = delete;

    // The stream has connected with `fd`, which stays its owner's to close. When the process
    // started over while it connected, it is hung up here.
    void connected(int fd) {
        Open& open = all();
        std::lock_guard<std::mutex> lock(open.mutex);
        mFd = fd;
        open.streams.push_back(this);
        if (mGeneration != StreamGenerations::current()) {
            hangUp(mFd);
        }
    }

    // The owner is about to close the descriptor.
    void closing() {
        Open& open = all();
        std::lock_guard<std::mutex> lock(open.mutex);
        open.streams.erase(std::remove(open.streams.begin(), open.streams.end(), this),
                           open.streams.end());
        mFd = -1;
    }

    // Hangs up every stream of an older generation. Called once the new one has begun.
    static void hangUpOlder() {
        Open& open = all();
        std::lock_guard<std::mutex> lock(open.mutex);
        for (OpenStream* stream : open.streams) {
            if (stream->mGeneration != StreamGenerations::current()) {
                hangUp(stream->mFd);
            }
        }
    }

   private:
    static void hangUp(int fd) {
        shutdown(fd, SHUT_RDWR);
        const int nothing = ::open("/dev/null", O_RDWR | O_CLOEXEC);
        if (nothing < 0) {
            return;  // it has ended all the same; its owner closes it
        }
        dup3(nothing, fd, O_CLOEXEC);
        close(nothing);
    }

    struct Open {
        std::mutex mutex;
        std::vector<OpenStream*> streams;
    };
    // Never destroyed: a thread may close its stream while the process exits.
    static Open& all() {
        static Open* open = new Open;
        return *open;
    }

    const uint32_t mGeneration;
    int mFd = -1;
};

}  // namespace dsa
