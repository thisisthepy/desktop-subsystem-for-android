/*
 * Copyright 2026 The DSA Authors
 * SPDX-License-Identifier: Apache-2.0
 */

/* The per-display presentation of the hosts that take frames as dmabufs or as pixels (Linux
 * and macOS), shared by them. dsx_gfx_display_presenter.cpp holds it; the host's own file
 * (dsx_gfx_display.linux.cpp, dsx_gfx_display.macos.cpp) defines the functions at the end,
 * which hand a frame over in a way only that host has, such as an IOSurface on macOS. */

#ifndef DSX_GFX_DISPLAY_PRESENTER_H
#define DSX_GFX_DISPLAY_PRESENTER_H

#include "dsx_frame_damage.h"
#include "dsx_gfx_display_common.h"

namespace dsx::display {

using gfxstream::FrameBuffer;
using gfxstream::vk::BorrowedImageInfoVk;
using gfxstream::vk::VkEmulation;
using gfxstream::vk::VulkanDispatch;

/* How many images each display cycles through, so the compositor reads one while the next
 * frame is copied into another. */
constexpr uint32_t kSlots = 3;

struct PendingFrame {
    uint32_t color_buffer = 0;
    uint32_t width = 0;
    uint32_t height = 0;
    /* Where it differs from the frame posted to the display before it. */
    dsx::FrameDamage damage;
};

/* One exported image. */
struct Slot {
    uint32_t width = 0;
    uint32_t height = 0;
    VkImage image = VK_NULL_HANDLE;
    VkDeviceMemory memory = VK_NULL_HANDLE;
};

struct Display {
    Slot slots[kSlots];
    uint32_t next = 0;
};

/* What the host's own way of handing frames over keeps, such as the IOSurfaces imported on
 * macOS. The host's file defines it. */
struct HostState;

/* Frees what the host's own way kept; nothing when it kept nothing. */
void free_host_state(HostState* state);

struct PixelPresenter {
    std::mutex mutex;
    std::condition_variable wake;
    std::map<uint32_t, PendingFrame> pending;
    /* Displays the embedder no longer shows. */
    std::vector<uint32_t> forget;
    bool stopping = false;
    std::thread thread;
    dsx_display_pixels_fn pixels_cb = nullptr;
    dsx_display_dmabuf_fn dmabuf_cb = nullptr;
    dsx_display_dmabuf_frame_fn dmabuf_frame_cb = nullptr;
    dsx_display_iosurface_fn iosurface_cb = nullptr;
    dsx_display_iosurface_frame_fn iosurface_frame_cb = nullptr;
    void* context = nullptr;
    /* Only the presentation thread touches these. */
    /* Frames handed to the embedder so far, and the damage of each display's frames that never
     * reached it, which its next frame carries too. */
    uint64_t delivered = 0;
    std::map<uint32_t, dsx::FrameDamage> undelivered;
    std::vector<uint8_t> buffer;
    std::map<uint32_t, Display> displays;
    bool dmabuf_failed = false;
    bool iosurface_failed = false;
    HostState* host = nullptr;
    VkCommandPool pool = VK_NULL_HANDLE;
    VkCommandBuffer commands = VK_NULL_HANDLE;
    VkFence fence = VK_NULL_HANDLE;
    /* The renderer's device these objects were made on (VkEmulation::deviceGeneration). */
    uint64_t generation = 0;

    PixelPresenter() = default;
    PixelPresenter(const PixelPresenter&) = delete;
    PixelPresenter& operator=(const PixelPresenter&) = delete;
    ~PixelPresenter() { free_host_state(host); }
};

/* The barriers a copy into the embedder's image takes: the first band takes the images over
 * (`acquire_*`), the last hands them back (`release_*`). */
struct CopyBarriers {
    std::vector<VkImageMemoryBarrier> acquire_transfers;
    std::vector<VkImageMemoryBarrier> acquire_layouts;
    std::vector<VkImageMemoryBarrier> release_layouts;
    std::vector<VkImageMemoryBarrier> release_transfers;
};

/* The ways a presentation can hand frames over; the first that works for a frame is used. */
struct Handover {
    dsx_display_pixels_fn pixels = nullptr;
    dsx_display_dmabuf_fn dmabuf = nullptr;
    dsx_display_dmabuf_frame_fn dmabuf_frame = nullptr;
    dsx_display_iosurface_fn iosurface = nullptr;
    dsx_display_iosurface_frame_fn iosurface_frame = nullptr;
};

/* What dsx_gfx_display_presenter.cpp gives the host's file. */

/* Logs `what` once in the renderer's life. */
void log_once(const char* what);

/* The renderer's Vulkan emulation, or null when it has none. */
VkEmulation* emulation();

/* Makes the presentation's command buffer, its pool and its fence once. */
bool ensure_commands(VkEmulation& emu, PixelPresenter& presenter);

VkImageMemoryBarrier image_barrier(VkImage image, VkAccessFlags src_access,
                                   VkAccessFlags dst_access, VkImageLayout old_layout,
                                   VkImageLayout new_layout, uint32_t src_family,
                                   uint32_t dst_family);

/* Copies the top-left `width` x `height` of `source` into `target` on the GPU, in bands of at
 * most dsx::kMaxCopyPixels (see dsx_gfx_display_presenter.cpp). */
bool copy_in_bands(VkEmulation& emu, PixelPresenter& presenter, uint32_t display_id,
                   VkImage source, VkImage target, uint32_t width, uint32_t height, bool blit,
                   const CopyBarriers& barriers);

/* Forgets what was made on a device the renderer made again after a GPU reset. */
void follow_device(VkEmulation& emu, PixelPresenter& presenter);

/* Starts the presentation thread with the ways `handover` names, after stopping the one
 * before. 0 when started or when nothing was named, -1 when the renderer cannot present. */
int start_presenter(const Handover& handover, void* context);

/* What the host's file gives dsx_gfx_display_presenter.cpp. Each is called on the
 * presentation thread. */

/* Hands the frame over the host's own way, before a dmabuf and the pixels are tried. True when
 * the frame was handled (shown or dropped); false to try the next way. Called with the device
 * in use. */
bool present_on_host(PixelPresenter& presenter, uint32_t display_id, const PendingFrame& frame);

/* Lets go of what the host's own way holds for the displays the embedder no longer shows. */
void forget_on_host(PixelPresenter& presenter, const std::vector<uint32_t>& forget);

/* The renderer made its device again: the host's own way drops its hold on what it imported,
 * without destroying anything on the device that went. */
void host_device_changed(PixelPresenter& presenter);

/* The presentation stops: the host's own way destroys what it imported. Called with the device
 * in use. */
void host_stop(VkEmulation& emu, PixelPresenter& presenter);

}  // namespace dsx::display

#endif /* DSX_GFX_DISPLAY_PRESENTER_H */
