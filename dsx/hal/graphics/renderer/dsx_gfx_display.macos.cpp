/*
 * Copyright 2026 The DSA Authors
 * SPDX-License-Identifier: Apache-2.0
 */

/* The per-display presentation's own way on macOS: each frame is copied on the GPU into the
 * IOSurface the embedder gives for its display, before the dmabuf and the pixels the shared
 * presentation (dsx_gfx_display_presenter.cpp) tries next. */

#include "dsx_gfx_display_presenter.h"

/* CoreFoundation's reference counting, which an IOSurfaceRef follows. */
extern "C" const void* CFRetain(const void* object);
extern "C" void CFRelease(const void* object);

namespace dsx::display {

namespace {

/* VkImportMetalIOSurfaceInfoEXT (VK_EXT_metal_objects), laid out as the Vulkan headers
 * declare it, so the file builds whether or not they were included with the Metal
 * platform. */
struct ImportIoSurfaceInfo {
    VkStructureType sType;
    const void* pNext;
    void* ioSurface;
};
constexpr VkStructureType kImportMetalIoSurfaceInfo = static_cast<VkStructureType>(1000311009);

/* How many of a display's IOSurfaces stay imported: the embedder cycles through two. */
constexpr size_t kImportsPerDisplay = 3;

}  // namespace

/* One of the embedder's IOSurfaces, imported into Vulkan and held while it is. */
struct SurfaceImport {
    const void* surface = nullptr;
    uint32_t width = 0;
    uint32_t height = 0;
    VkImage image = VK_NULL_HANDLE;
    VkDeviceMemory memory = VK_NULL_HANDLE;
    uint64_t last_used = 0;
};

/* The IOSurfaces each display has imported, made with the first one. */
struct HostState {
    std::map<uint32_t, std::vector<SurfaceImport>> imports;
    uint64_t uses = 0;
};

void free_host_state(HostState* state) { delete state; }

namespace {

HostState& host_state(PixelPresenter& presenter) {
    if (!presenter.host) {
        presenter.host = new HostState();
    }
    return *presenter.host;
}

void release_import(VkEmulation& emu, SurfaceImport& import) {
    VulkanDispatch* vk = emu.getDeviceDispatch();
    if (import.image != VK_NULL_HANDLE) {
        vk->vkDestroyImage(emu.getDevice(), import.image, nullptr);
    }
    if (import.memory != VK_NULL_HANDLE) {
        vk->vkFreeMemory(emu.getDevice(), import.memory, nullptr);
    }
    if (import.surface) {
        CFRelease(import.surface);
    }
    import = SurfaceImport{};
}

void forget_display(PixelPresenter& presenter, uint32_t display_id) {
    if (!presenter.host) {
        return;
    }
    auto found = presenter.host->imports.find(display_id);
    if (found == presenter.host->imports.end()) {
        return;
    }
    VkEmulation* emu = emulation();
    if (emu) {
        for (SurfaceImport& import : found->second) {
            release_import(*emu, import);
        }
    }
    presenter.host->imports.erase(found);
}

/* Whether the Vulkan device can take an IOSurface as an image's storage. */
bool imports_iosurfaces(VkEmulation& emu) {
    static int answer = -1;
    if (answer >= 0) {
        return answer == 1;
    }
    answer = 0;
    VulkanDispatch* ivk = emu.getInstanceDispatch();
    uint32_t count = 0;
    if (ivk->vkEnumerateDeviceExtensionProperties(emu.getPhysicalDevice(), nullptr, &count,
                                                  nullptr) != VK_SUCCESS) {
        return false;
    }
    std::vector<VkExtensionProperties> extensions(count);
    if (ivk->vkEnumerateDeviceExtensionProperties(emu.getPhysicalDevice(), nullptr, &count,
                                                  extensions.data()) != VK_SUCCESS) {
        return false;
    }
    for (const VkExtensionProperties& extension : extensions) {
        if (std::strcmp(extension.extensionName, "VK_EXT_metal_objects") == 0) {
            answer = 1;
        }
    }
    return answer == 1;
}

/* Makes a Vulkan image whose storage is the embedder's IOSurface, and holds the surface. */
bool import_surface(VkEmulation& emu, const void* surface, uint32_t width, uint32_t height,
                    SurfaceImport* out) {
    VulkanDispatch* vk = emu.getDeviceDispatch();
    VkDevice device = emu.getDevice();
    ImportIoSurfaceInfo import_info = {};
    import_info.sType = kImportMetalIoSurfaceInfo;
    import_info.ioSurface = const_cast<void*>(surface);

    VkImageCreateInfo image_info = {};
    image_info.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO;
    image_info.pNext = &import_info;
    image_info.imageType = VK_IMAGE_TYPE_2D;
    image_info.format = VK_FORMAT_B8G8R8A8_UNORM;
    image_info.extent = {width, height, 1};
    image_info.mipLevels = 1;
    image_info.arrayLayers = 1;
    image_info.samples = VK_SAMPLE_COUNT_1_BIT;
    image_info.tiling = VK_IMAGE_TILING_OPTIMAL;
    image_info.usage = VK_IMAGE_USAGE_TRANSFER_DST_BIT;
    image_info.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    image_info.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;

    SurfaceImport import;
    import.width = width;
    import.height = height;
    if (vk->vkCreateImage(device, &image_info, nullptr, &import.image) != VK_SUCCESS) {
        log_once("the Vulkan driver cannot make an image of an IOSurface; frames are read back");
        return false;
    }
    VkMemoryRequirements requirements = {};
    vk->vkGetImageMemoryRequirements(device, import.image, &requirements);
    VkPhysicalDeviceMemoryProperties memory = {};
    emu.getInstanceDispatch()->vkGetPhysicalDeviceMemoryProperties(emu.getPhysicalDevice(),
                                                                   &memory);
    uint32_t type_index = UINT32_MAX;
    for (uint32_t i = 0; i < memory.memoryTypeCount; i++) {
        if ((requirements.memoryTypeBits & (1u << i)) &&
            (memory.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)) {
            type_index = i;
            break;
        }
    }
    if (type_index == UINT32_MAX) {
        for (uint32_t i = 0; i < memory.memoryTypeCount; i++) {
            if (requirements.memoryTypeBits & (1u << i)) {
                type_index = i;
                break;
            }
        }
    }
    /* MoltenVK keeps the image's texture on the IOSurface; the memory bound is only what
     * the API asks for. */
    VkMemoryDedicatedAllocateInfo dedicated = {};
    dedicated.sType = VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO;
    dedicated.image = import.image;
    VkMemoryAllocateInfo allocate_info = {};
    allocate_info.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
    allocate_info.pNext = &dedicated;
    allocate_info.allocationSize = requirements.size;
    allocate_info.memoryTypeIndex = type_index;
    if (type_index == UINT32_MAX ||
        vk->vkAllocateMemory(device, &allocate_info, nullptr, &import.memory) != VK_SUCCESS ||
        vk->vkBindImageMemory(device, import.image, import.memory, 0) != VK_SUCCESS) {
        log_once("the Vulkan driver cannot bind an IOSurface image; frames are read back");
        release_import(emu, import);
        return false;
    }
    import.surface = CFRetain(surface);
    *out = import;
    return true;
}

/* The display's import of `surface`, made when it is new. The oldest import goes when the
 * display holds more than it cycles through. */
SurfaceImport* surface_import(VkEmulation& emu, PixelPresenter& presenter, uint32_t display_id,
                              const void* surface, uint32_t width, uint32_t height) {
    HostState& state = host_state(presenter);
    std::vector<SurfaceImport>& imports = state.imports[display_id];
    state.uses++;
    for (SurfaceImport& import : imports) {
        if (import.surface == surface && import.width == width && import.height == height) {
            import.last_used = state.uses;
            return &import;
        }
    }
    SurfaceImport import;
    if (!import_surface(emu, surface, width, height, &import)) {
        return nullptr;
    }
    import.last_used = state.uses;
    while (imports.size() >= kImportsPerDisplay) {
        auto oldest = std::min_element(imports.begin(), imports.end(),
                                       [](const SurfaceImport& a, const SurfaceImport& b) {
                                           return a.last_used < b.last_used;
                                       });
        release_import(emu, *oldest);
        imports.erase(oldest);
    }
    imports.push_back(import);
    return &imports.back();
}

/* Copies the frame into the IOSurface the embedder gives, on the GPU. False when the device
 * cannot, and the frame is read back instead. */
bool present_iosurface(PixelPresenter& presenter, uint32_t display_id, const PendingFrame& frame) {
    VkEmulation* emu = emulation();
    FrameBuffer* fb = FrameBuffer::getFB();
    if (!emu || !fb) {
        return false;
    }
    if (!imports_iosurfaces(*emu)) {
        log_once("the Vulkan device has no VK_EXT_metal_objects; frames are read back");
        return false;
    }
    auto keep_alive = fb->findColorBuffer(frame.color_buffer);
    if (!keep_alive) {
        return true;
    }
    const uint32_t width = keep_alive->getWidth();
    const uint32_t height = keep_alive->getHeight();
    if (width == 0 || height == 0 || width > kMaxSide || height > kMaxSide) {
        return true;
    }
    void* surface = presenter.iosurface_cb(presenter.context, display_id, width, height);
    if (!surface) {
        /* Shown nowhere: what was imported for the display goes. */
        forget_display(presenter, display_id);
        return true;
    }
    SurfaceImport* target = surface_import(*emu, presenter, display_id, surface, width, height);
    if (!target) {
        return false;
    }
    if (!ensure_commands(*emu, presenter)) {
        log_once("could not set up the Vulkan commands that copy frames into task windows");
        return false;
    }
    std::unique_ptr<BorrowedImageInfoVk> source = emu->borrowColorBufferForDisplay(frame.color_buffer);
    if (!source) {
        return true;
    }
    uint32_t content_width = frame.width ? frame.width : width;
    uint32_t content_height = frame.height ? frame.height : height;
    content_width = std::min(std::min(content_width, width), source->imageCreateInfo.extent.width);
    content_height =
        std::min(std::min(content_height, height), source->imageCreateInfo.extent.height);
    if (content_width == 0 || content_height == 0) {
        return true;
    }
    const uint32_t family = emu->getQueueFamilyIndex();

    CopyBarriers barriers;
    gfxstream::vk::addNeededBarriersToUseBorrowedImage(
        *source, family, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_ACCESS_TRANSFER_READ_BIT,
        &barriers.acquire_transfers, &barriers.acquire_layouts, &barriers.release_layouts,
        &barriers.release_transfers);
    barriers.acquire_layouts.push_back(image_barrier(
        target->image, 0, VK_ACCESS_TRANSFER_WRITE_BIT, VK_IMAGE_LAYOUT_UNDEFINED,
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED));
    barriers.release_layouts.push_back(image_barrier(
        target->image, VK_ACCESS_TRANSFER_WRITE_BIT, 0, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        VK_IMAGE_LAYOUT_GENERAL, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED));
    /* A blit, not a copy: the color buffer is RGBA and the surface BGRA, and only a blit
     * converts between them. In bands, none of them one GPU job the size of the window. */
    if (!copy_in_bands(*emu, presenter, display_id, source->image, target->image, content_width,
                       content_height, true, barriers)) {
        return true;
    }
    presenter.delivered++;
    presenter.iosurface_frame_cb(presenter.context, display_id, content_width, content_height);
    return true;
}

}  // namespace

bool present_on_host(PixelPresenter& presenter, uint32_t display_id, const PendingFrame& frame) {
    if (presenter.iosurface_cb && presenter.iosurface_frame_cb && !presenter.iosurface_failed) {
        if (present_iosurface(presenter, display_id, frame)) {
            return true;
        }
        presenter.iosurface_failed = true;
    }
    return false;
}

void forget_on_host(PixelPresenter& presenter, const std::vector<uint32_t>& forget) {
    if (VkEmulation* emu = emulation()) {
        auto device_use = emu->useDevice();
        follow_device(*emu, presenter);
        for (uint32_t display_id : forget) {
            forget_display(presenter, display_id);
        }
    }
    if (!forget.empty()) {
        /* What the window's display held may now be the trim's to give back. */
        dsx_gfx_trim_work();
    }
}

void host_device_changed(PixelPresenter& presenter) {
    if (!presenter.host) {
        return;
    }
    /* The surfaces stay the embedder's; only this side's hold on them goes. */
    for (auto& [display_id, imports] : presenter.host->imports) {
        for (SurfaceImport& import : imports) {
            if (import.surface) {
                CFRelease(import.surface);
            }
        }
    }
    presenter.host->imports.clear();
}

void host_stop(VkEmulation& emu, PixelPresenter& presenter) {
    if (!presenter.host) {
        return;
    }
    for (auto& [display_id, imports] : presenter.host->imports) {
        for (SurfaceImport& import : imports) {
            release_import(emu, import);
        }
    }
    presenter.host->imports.clear();
}

}  // namespace dsx::display

extern "C" DSX_GFX_EXPORT int dsx_gfx_set_display_iosurface_callbacks(
    dsx_display_iosurface_fn target, dsx_display_iosurface_frame_fn frame,
    dsx_display_pixels_fn fallback, void* context) {
    if (target && frame && !dsx::display::emulation()) {
        return -1;
    }
    dsx::display::Handover handover;
    handover.pixels = fallback;
    handover.iosurface = target;
    handover.iosurface_frame = frame;
    return dsx::display::start_presenter(handover, context);
}
