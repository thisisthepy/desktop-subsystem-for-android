// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "frame_copy.h"

#include <algorithm>
#include <cstring>
#include <limits>

namespace dsa::camera {

namespace {

// The JPEG blob's trailer: CameraBlobId::JPEG and the JPEG's length, as two 32-bit integers.
constexpr int32_t kJpegBlobId = 0x00FF;

uint8_t clamp(int value) { return static_cast<uint8_t>(std::min(255, std::max(0, (value + 128) >> 8))); }

}  // namespace

bool isWhole(const Nv12& picture) {
    if (picture.data == nullptr || picture.width == 0 || picture.height == 0) {
        return false;
    }
    const uint64_t minStride = uint64_t{picture.width} + (picture.width & 1u);
    if (picture.stride < minStride) {
        return false;
    }
    const uint64_t rows = uint64_t{picture.height} + (uint64_t{picture.height} + 1) / 2;
    if (rows > std::numeric_limits<size_t>::max() / picture.stride) {
        return false;
    }
    return picture.size >= static_cast<size_t>(picture.stride) * static_cast<size_t>(rows);
}

Crop centerCrop(uint32_t pictureWidth, uint32_t pictureHeight, uint32_t width, uint32_t height) {
    Crop crop{0, 0, pictureWidth, pictureHeight};
    if (pictureWidth == 0 || pictureHeight == 0 || width == 0 || height == 0) {
        return crop;
    }
    const uint64_t wide = static_cast<uint64_t>(pictureWidth) * height;
    const uint64_t tall = static_cast<uint64_t>(pictureHeight) * width;
    if (wide > tall) {
        crop.width = std::max<uint32_t>(1, static_cast<uint32_t>(tall / height));
    } else if (tall > wide) {
        crop.height = std::max<uint32_t>(1, static_cast<uint32_t>(wide / width));
    }
    // Even offsets, so the region starts on a chroma sample.
    crop.x = ((pictureWidth - crop.width) / 2) & ~1u;
    crop.y = ((pictureHeight - crop.height) / 2) & ~1u;
    return crop;
}

bool scaleToYuv(const Nv12& picture, uint32_t width, uint32_t height, const YuvPlanes& planes) {
    if (!isWhole(picture) || width == 0 || height == 0 || planes.y.data == nullptr || planes.u.data == nullptr ||
        planes.v.data == nullptr) {
        return false;
    }
    const Crop crop = centerCrop(picture.width, picture.height, width, height);
    const size_t ss = picture.stride;
    for (uint32_t y = 0; y < height; ++y) {
        const size_t sy = crop.y + static_cast<size_t>(y) * crop.height / height;
        const uint8_t* src = picture.data + sy * ss + crop.x;
        uint8_t* dst = planes.y.data + static_cast<size_t>(y) * planes.y.rowStride;
        if (crop.width == width && planes.y.pixelStride == 1) {
            std::memcpy(dst, src, width);
            continue;
        }
        for (uint32_t x = 0; x < width; ++x) {
            dst[static_cast<size_t>(x) * planes.y.pixelStride] = src[static_cast<size_t>(x) * crop.width / width];
        }
    }
    const uint8_t* chroma = picture.data + ss * picture.height;
    const uint32_t scw = static_cast<uint32_t>((uint64_t{picture.width} + 1) / 2);
    const uint32_t sch = static_cast<uint32_t>((uint64_t{picture.height} + 1) / 2);
    const uint32_t cx = crop.x / 2;
    const uint32_t cy = crop.y / 2;
    const uint32_t ccw = static_cast<uint32_t>((uint64_t{crop.width} + 1) / 2);
    const uint32_t cch = static_cast<uint32_t>((uint64_t{crop.height} + 1) / 2);
    const uint32_t dcw = static_cast<uint32_t>((uint64_t{width} + 1) / 2);
    const uint32_t dch = static_cast<uint32_t>((uint64_t{height} + 1) / 2);
    for (uint32_t y = 0; y < dch; ++y) {
        const uint32_t sy =
            std::min(sch - 1, cy + static_cast<uint32_t>(static_cast<uint64_t>(y) * cch / dch));
        const uint8_t* src = chroma + static_cast<size_t>(sy) * ss;
        uint8_t* u = planes.u.data + static_cast<size_t>(y) * planes.u.rowStride;
        uint8_t* v = planes.v.data + static_cast<size_t>(y) * planes.v.rowStride;
        for (uint32_t x = 0; x < dcw; ++x) {
            const uint32_t sx =
                std::min(scw - 1, cx + static_cast<uint32_t>(static_cast<uint64_t>(x) * ccw / dcw));
            u[static_cast<size_t>(x) * planes.u.pixelStride] = src[2 * sx];
            v[static_cast<size_t>(x) * planes.v.pixelStride] = src[2 * sx + 1];
        }
    }
    return true;
}

bool scaleToRgba(const Nv12& picture, uint32_t width, uint32_t height, uint8_t* rgba, uint32_t rowBytes) {
    if (!isWhole(picture) || rgba == nullptr || width == 0 || height == 0 || rowBytes < uint64_t{width} * 4) {
        return false;
    }
    const Crop crop = centerCrop(picture.width, picture.height, width, height);
    const size_t ss = picture.stride;
    const uint8_t* chroma = picture.data + ss * picture.height;
    for (uint32_t y = 0; y < height; ++y) {
        const size_t sy = crop.y + static_cast<size_t>(y) * crop.height / height;
        uint8_t* out = rgba + static_cast<size_t>(y) * rowBytes;
        for (uint32_t x = 0; x < width; ++x) {
            const size_t sx = crop.x + static_cast<size_t>(x) * crop.width / width;
            const int luma = picture.data[sy * ss + sx];
            const size_t at = (sy / 2) * ss + (sx / 2) * 2;
            const int u = chroma[at] - 128;
            const int v = chroma[at + 1] - 128;
            const int c = 298 * (luma - 16);
            const size_t dst = static_cast<size_t>(x) * 4;
            out[dst] = clamp(c + 409 * v);
            out[dst + 1] = clamp(c - 100 * u - 208 * v);
            out[dst + 2] = clamp(c + 516 * u);
            out[dst + 3] = 255;
        }
    }
    return true;
}

bool writeJpegBlob(uint8_t* buffer, size_t bufferSize, const uint8_t* jpeg, size_t jpegSize) {
    constexpr size_t kTrailer = 2 * sizeof(int32_t);
    if (buffer == nullptr || bufferSize < kTrailer || jpegSize > bufferSize - kTrailer ||
        (jpeg == nullptr && jpegSize > 0) || jpegSize > static_cast<size_t>(std::numeric_limits<int32_t>::max())) {
        return false;
    }
    if (jpegSize > 0) {
        std::memcpy(buffer, jpeg, jpegSize);
    }
    const int32_t trailer[2] = {kJpegBlobId, static_cast<int32_t>(jpegSize)};
    std::memcpy(buffer + bufferSize - kTrailer, trailer, kTrailer);
    return true;
}

}  // namespace dsa::camera
