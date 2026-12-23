// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "compose_request.h"

#include <algorithm>
#include <cmath>
#include <cstring>

namespace dsa::hwc {

std::vector<uint8_t> buildComposeRequest(uint32_t displayId, uint32_t target, const Rect& bounds,
                                         const std::vector<ComposeInput>& layers,
                                         const Rect* damage) {
    std::vector<uint8_t> out(sizeof(WireComposeDeviceV2) + layers.size() * sizeof(WireComposeLayer) +
                             (damage ? sizeof(WireComposeDamage) : 0));
    WireComposeDeviceV2 header{2, displayId, target, static_cast<uint32_t>(layers.size())};
    std::memcpy(out.data(), &header, sizeof(header));

    uint8_t* cursor = out.data() + sizeof(header);
    for (const ComposeInput& in : layers) {
        const Rect frame = in.frame.relativeTo(bounds);
        WireComposeLayer layer{};
        layer.cbHandle = in.mode == ComposeMode::Device ? in.colorBuffer : 0;
        layer.composeMode = static_cast<int32_t>(in.mode);
        layer.displayFrame = WireRect{frame.left, frame.top, frame.right, frame.bottom};
        layer.crop = WireFRect{in.crop.left, in.crop.top, in.crop.right, in.crop.bottom};
        layer.blendMode = in.blendMode;
        layer.alpha = in.alpha;
        layer.color = WireColor{in.color[0], in.color[1], in.color[2], in.color[3]};
        layer.transform = in.transform;
        std::memcpy(cursor, &layer, sizeof(layer));
        cursor += sizeof(layer);
    }
    if (damage) {
        const WireComposeDamage trailer{
            kComposeDamageMagic, WireRect{damage->left, damage->top, damage->right, damage->bottom}};
        std::memcpy(cursor, &trailer, sizeof(trailer));
    }
    return out;
}

namespace {

Rect unite(const Rect& a, const Rect& b) {
    if (a.empty()) return b;
    if (b.empty()) return a;
    return Rect{std::min(a.left, b.left), std::min(a.top, b.top), std::max(a.right, b.right),
                std::max(a.bottom, b.bottom)};
}

bool sameShape(const DamageLayer& a, const DamageLayer& b) {
    return a.id == b.id && a.client == b.client && a.frame == b.frame &&
           a.crop.left == b.crop.left && a.crop.top == b.crop.top &&
           a.crop.right == b.crop.right && a.crop.bottom == b.crop.bottom &&
           a.blendMode == b.blendMode && a.alpha == b.alpha &&
           std::memcmp(a.color, b.color, sizeof(a.color)) == 0 && a.transform == b.transform;
}

// Where on the display a layer's new picture differs from its last one.
Rect changedArea(const DamageLayer& layer) {
    const float cropHeight = layer.crop.bottom - layer.crop.top;
    if (!layer.damageKnown || layer.transform != 0 || cropHeight <= 0) {
        return layer.frame;
    }
    if (layer.damageBottom <= layer.damageTop) {
        return Rect{};
    }
    const float perRow = static_cast<float>(layer.frame.height()) / cropHeight;
    const float top = static_cast<float>(layer.frame.top) +
                      (static_cast<float>(layer.damageTop) - layer.crop.top) * perRow;
    const float bottom = static_cast<float>(layer.frame.top) +
                         (static_cast<float>(layer.damageBottom) - layer.crop.top) * perRow;
    return Rect{layer.frame.left, static_cast<int32_t>(std::floor(top)), layer.frame.right,
                static_cast<int32_t>(std::ceil(bottom))}
        .intersect(layer.frame);
}

}  // namespace

void FrameDamage::frame(const Rect& bounds, const std::vector<DamageLayer>& layers) {
    bool whole = !mHasLast || bounds != mLastBounds || layers.size() != mLast.size();
    Rect changed;
    for (size_t i = 0; !whole && i < layers.size(); ++i) {
        const DamageLayer& now = layers[i];
        // SurfaceFlinger's own drawing of a client layer is not described layer by layer.
        if (now.client || !sameShape(now, mLast[i])) {
            whole = true;
            break;
        }
        if (now.newPicture || now.buffer != mLast[i].buffer) {
            changed = unite(changed, changedArea(now));
        }
    }
    if (whole) {
        mWhole = true;
    } else if (!mWhole) {
        mPending = unite(mPending, changed.intersect(bounds));
    }
    mLast = layers;
    mLastBounds = bounds;
    mHasLast = true;
}

Rect FrameDamage::pending(const Rect& bounds) const {
    if (mWhole) {
        return Rect{0, 0, static_cast<int32_t>(bounds.width()),
                    static_cast<int32_t>(bounds.height())};
    }
    return mPending.empty() ? Rect{} : mPending.relativeTo(bounds);
}

void FrameDamage::posted() {
    mWhole = false;
    mPending = Rect{};
}

}  // namespace dsa::hwc
