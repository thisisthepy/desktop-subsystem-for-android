/*
 * Copyright 2026 The DSA Authors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Where a display's frame differs from the frame posted to that display before it, from the
 * guest's composition (the hwcomposer's damage trailer, gfxstream patch 0060) to the embedder.
 * The embedder hands it to its desktop's compositor as the region that changed; nothing is
 * copied for it. A frame posted while an older one still waits replaces it, and the two
 * regions are united, so a frame never claims less than changed since the last one shown.
 */

#pragma once

#include <algorithm>
#include <cstdint>

namespace dsx {

struct FrameDamage {
    bool known = false;
    int32_t rect[4] = {0, 0, 0, 0};

    /* This frame replaces `older`, which was never shown. */
    void unite(const FrameDamage& older) {
        if (!known || !older.known) {
            known = false;
            return;
        }
        const bool empty = rect[2] <= rect[0] || rect[3] <= rect[1];
        const bool olderEmpty = older.rect[2] <= older.rect[0] || older.rect[3] <= older.rect[1];
        if (olderEmpty) return;
        if (empty) {
            std::copy(older.rect, older.rect + 4, rect);
            return;
        }
        rect[0] = std::min(rect[0], older.rect[0]);
        rect[1] = std::min(rect[1], older.rect[1]);
        rect[2] = std::max(rect[2], older.rect[2]);
        rect[3] = std::max(rect[3], older.rect[3]);
    }
};

/* The damage of the frame whose embedder callback runs on this thread. */
inline FrameDamage& currentFrameDamage() {
    thread_local FrameDamage damage;
    return damage;
}

/* Sets the damage `frame_damage` reports for as long as the callback runs. */
class FrameDamageScope {
   public:
    explicit FrameDamageScope(const FrameDamage& damage) { currentFrameDamage() = damage; }
    ~FrameDamageScope() { currentFrameDamage() = FrameDamage{}; }
    FrameDamageScope(const FrameDamageScope&) = delete;
    FrameDamageScope& operator=(const FrameDamageScope&) = delete;
};

}  // namespace dsx
