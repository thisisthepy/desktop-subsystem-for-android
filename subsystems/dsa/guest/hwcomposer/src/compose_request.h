// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The request the hwcomposer sends with renderControl's rcCompose: the host composes the
// listed layers into one ColorBuffer. The layout is the host renderer's ComposeDevice_v2
// and ComposeLayer (gfxstream host/Hwc2.h), byte for byte.

#pragma once

#include <cstdint>
#include <vector>

#include "task_layout.h"

namespace dsa::hwc {

// hwc2_composition_t values the host compositor understands.
enum class ComposeMode : int32_t {
    Device = 2,
    SolidColor = 3,
};

struct FRect {
    float left = 0;
    float top = 0;
    float right = 0;
    float bottom = 0;
};

// One layer as the composer knows it, in display coordinates.
struct ComposeInput {
    ComposeMode mode = ComposeMode::Device;
    // The host ColorBuffer the layer shows; 0 for a solid colour.
    uint32_t colorBuffer = 0;
    Rect frame;
    FRect crop;
    // The Android blend mode (NONE 1, PREMULTIPLIED 2, COVERAGE 3), which the host takes as is.
    int32_t blendMode = 1;
    float alpha = 1.0f;
    uint8_t color[4] = {0, 0, 0, 0};
    // The Android transform bits, which the host takes as is.
    int32_t transform = 0;
};

#pragma pack(push, 1)
struct WireRect {
    int32_t left, top, right, bottom;
};
struct WireFRect {
    float left, top, right, bottom;
};
struct WireColor {
    uint8_t r, g, b, a;
};
struct WireComposeLayer {
    uint32_t cbHandle;
    int32_t composeMode;
    WireRect displayFrame;
    WireFRect crop;
    int32_t blendMode;
    float alpha;
    WireColor color;
    int32_t transform;
};
struct WireComposeDeviceV2 {
    uint32_t version;
    uint32_t displayId;
    uint32_t targetHandle;
    uint32_t numLayers;
};
#pragma pack(pop)

static_assert(sizeof(WireComposeLayer) == 56, "ComposeLayer must match the host's layout");
static_assert(sizeof(WireComposeDeviceV2) == 16, "ComposeDevice_v2 must match the host's layout");


// The trailer after the layers that tells the host where the composed frame differs from the
// frame posted before it, relative to the target's top left. A host that does not know it
// reads only the layers the header counts, and treats the whole frame as changed.
#pragma pack(push, 1)
struct WireComposeDamage {
    uint32_t magic;
    WireRect rect;
};
#pragma pack(pop)
constexpr uint32_t kComposeDamageMagic = 0x4d445344;  // "DSDM"
static_assert(sizeof(WireComposeDamage) == 20, "the damage trailer is 20 bytes");

// One layer of a task's frame as far as what changed between frames is concerned.
struct DamageLayer {
    int64_t id = 0;
    bool client = false;
    Rect frame;
    FRect crop;
    int32_t blendMode = 1;
    float alpha = 1.0f;
    uint8_t color[4] = {0, 0, 0, 0};
    int32_t transform = 0;
    // The gralloc buffer shown, and whether a new picture came in it with this frame.
    uint32_t buffer = 0;
    bool newPicture = false;
    // Where that picture differs from the one before it, in buffer rows, when known.
    bool damageKnown = false;
    uint32_t damageTop = 0;
    uint32_t damageBottom = 0;
};

// Where a task's frame differs from the frame last posted for it. Every frame counts, posted
// or not, so a frame that was not posted (the host was busy, a layer was missing) leaves its
// changes for the next.
class FrameDamage {
   public:
    // The task's layers in this frame, in display coordinates, in the order they compose.
    void frame(const Rect& bounds, const std::vector<DamageLayer>& layers);
    // Where the next posted frame differs from the last one, relative to `bounds`' top left;
    // all of `bounds` when that is not known.
    Rect pending(const Rect& bounds) const;
    // The frame was posted: the next is compared with it.
    void posted();

   private:
    std::vector<DamageLayer> mLast;
    Rect mLastBounds;
    bool mHasLast = false;
    bool mWhole = true;
    // In display coordinates.
    Rect mPending;
};

// A ComposeDevice_v2 that composes `layers` (bottom to top) into `target`, a ColorBuffer at
// least the size of `bounds`, naming host display `displayId` (0 to name none). Each layer's
// frame is moved so that the task's top left corner is the target's origin, so the frame
// fills the target's top-left `bounds`-sized region; crops stay in buffer coordinates.
// `damage`, when given, goes in the trailer (WireComposeDamage), relative to `bounds`.
std::vector<uint8_t> buildComposeRequest(uint32_t displayId, uint32_t target, const Rect& bounds,
                                         const std::vector<ComposeInput>& layers,
                                         const Rect* damage = nullptr);

}  // namespace dsa::hwc
