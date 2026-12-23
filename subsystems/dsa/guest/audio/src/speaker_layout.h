// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The speakers an output plays, one bit per speaker, as the audio port's AudioOutputLayout
// carries them. The bits are those of Android's AudioChannelLayout (and of the host's
// WAVEFORMATEXTENSIBLE): 0x1 front left, 0x2 front right, 0x4 front center, 0x8 low
// frequency, 0x10 back left, 0x20 back right, 0x200 side left, 0x400 side right. A frame
// carries a 16-bit sample for each speaker, in the order of their bits.

#pragma once

#include <cstdint>

namespace dsa::audio {

constexpr uint32_t kStereoMask = 0x3;
// 7.1: the most speakers the host gives the guest, and Android's mixer takes.
constexpr uint32_t kSurround71Mask = 0x63f;

// Channels in a frame of `mask`'s speakers.
constexpr uint32_t channelCount(uint32_t mask) {
    uint32_t count = 0;
    for (; mask != 0; mask &= mask - 1) ++count;
    return count;
}

// Bytes in a frame of `mask`'s speakers, 16-bit samples.
constexpr uint32_t frameBytes(uint32_t mask) { return channelCount(mask) * 2; }

// Whether the outputs may play `mask`: front left and right, and nothing past 7.1.
constexpr bool isOutputLayout(uint32_t mask) {
    return (mask & ~kSurround71Mask) == 0 && (mask & kStereoMask) == kStereoMask;
}

// The layout the outputs play for what the host said: its speakers, or stereo when they are
// not a layout the outputs may play (an older or a misbehaving host).
constexpr uint32_t outputLayoutOf(uint32_t hostMask) {
    return isOutputLayout(hostMask) ? hostMask : kStereoMask;
}

}  // namespace dsa::audio
