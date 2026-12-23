"""Tests for the guest Vulkan driver's copy of what the GPU drew back into a gralloc buffer's
memory, for a CPU that reads it. A Hyper-V VM has no virtio-gpu device, so the drawing is only
in the host ColorBuffer: screencap, an IDE's screenshot and an ImageReader read zeros without
it. The policy itself is in include/dsx_cpu_readback.h, tested by tests/cpu_readback_test.cpp."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PATCH = next((HERE.parents[2] / "patches/mesa/guest").glob("0002-read-what-the-gpu-drew-back-for-the-cpu.patch"))
LOCK_PATCH = next((HERE.parents[2] / "patches/mesa/guest").glob("0006-write-the-drawing-back-through-a-gralloc-lock.patch"))
FETCH = HERE / "fetch.sh"
HEADER = HERE.parents[2] / "dsx/hal/graphics/include/dsx_cpu_readback.h"
TESTS = HERE / "tests/test.sh"


def file_hunks(patch, name):
    """The added and removed lines of one file in a patch."""
    text = patch.read_text(encoding="utf-8")
    parts = re.split(r"^diff --git ", text, flags=re.M)
    for part in parts:
        if part.startswith(f"a/{name} "):
            lines = part.splitlines()
            return ([l[1:] for l in lines if l.startswith("+") and not l.startswith("+++")],
                    [l[1:] for l in lines if l.startswith("-") and not l.startswith("---")])
    raise AssertionError(f"{patch.name} does not change {name}")


def function(added, signature):
    """The added lines of one function, from its signature to its closing brace."""
    start = next(i for i, line in enumerate(added) if line.startswith(signature))
    end = next(i for i in range(start, len(added)) if added[i] == "}")
    return "\n".join(added[start:end + 1])


class CpuReadbackPatchTests(unittest.TestCase):
    def test_pr3_the_minigbm_gralloc_reads_the_colorbuffer_into_the_buffers_memory(self):
        added, _ = file_hunks(PATCH, "src/gfxstream/guest/android/GrallocMinigbm.cpp")
        wants = function(added, "bool MinigbmGralloc::wantsCpuReadback(")
        # Only without virtio-gpu, whose kernel moves the drawing itself.
        self.assertIn("if (mDevice || !handle) {", wants)
        self.assertIn("dsx::wantsCpuReadback(static_cast<uint64_t>(cros_handle->usage))", wants)
        self.assertIn("dsx::readbackFormat(cros_handle->format, &format)", wants)

        read = function(added, "int MinigbmGralloc::readBackForCpu(")
        self.assertIn("const uint32_t hostHandle = getHostHandle(handle);", read)
        self.assertIn("rcEnc->rcReadColorBuffer(rcEnc, hostHandle, 0, 0,", read)
        self.assertIn("format.glFormat, format.glType", read)
        # Into the memory a CPU lock maps, at the buffer's offset and stride.
        self.assertIn("mmap(nullptr, mapSize, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0)", read)
        self.assertIn("const size_t stride = cros_handle->strides[0];", read)
        self.assertIn("dsx::copyReadbackRows(", read)
        self.assertIn("DMA_BUF_IOCTL_SYNC", read)
        self.assertIn("munmap(mapped, mapSize);", read)
        self.assertIn('#include "dsx_cpu_readback.h"', added)

    def test_pr3_the_drawing_is_written_through_the_lock_screencap_reads_with(self):
        # Image test run 42562909966: the read back ran for SurfaceFlinger's capture, but the
        # dma-buf mmap failed ("cannot map buffer 18 to write the GPU's drawing into it:
        # Invalid argument") at every screencap, which locked the same buffer and read zeros.
        added, removed = file_hunks(LOCK_PATCH, "src/gfxstream/guest/android/GrallocMinigbm.cpp")
        write = function(added, "static int writeThroughGralloc(")
        # The buffer wrapped as it was allocated, from a clone of the handle.
        self.assertIn("desc.format = static_cast<uint32_t>(cros_handle->droid_format);", write)
        self.assertIn("desc.usage = static_cast<uint64_t>(cros_handle->usage);", write)
        self.assertIn("AHARDWAREBUFFER_CREATE_FROM_HANDLE_METHOD_CLONE", write)
        self.assertIn("AHardwareBuffer_lock(ahb, AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN, -1, nullptr, &mapped);",
                      write)
        self.assertIn("const size_t stride = cros_handle->strides[0];", write)
        self.assertIn("dsx::copyReadbackRows(", write)
        self.assertLess(write.index("AHardwareBuffer_unlock(ahb, nullptr);"),
                        write.index("AHardwareBuffer_release(ahb);"))
        # Tried first; the dma-buf mapping stays for a gralloc that cannot lock it.
        text = "\n".join(added)
        self.assertIn("    const int locked = writeThroughGralloc(cros_handle, handle, format, pixels);\n"
                      "    if (locked == 0) {\n        return 0;\n    }", text)
        self.assertTrue(any("cannot map buffer" in line for line in removed))
        # The driver links against a stub of libnativewindow that has the vendor-only call.
        stub = (HERE / "cmake/nativewindow_stub.c").read_text(encoding="utf-8")
        self.assertIn("int AHardwareBuffer_createFromHandle(", stub)
        names = sorted(p.name for p in (HERE.parents[2] / "patches/mesa/guest").glob("*.patch"))
        self.assertGreater(names.index(LOCK_PATCH.name), names.index(PATCH.name))

    def test_pr3_every_gralloc_offers_the_read_back_and_only_minigbm_does_it(self):
        added, _ = file_hunks(PATCH, "src/gfxstream/guest/android/include/gfxstream/guest/GfxStreamGralloc.h")
        self.assertIn("    virtual bool wantsCpuReadback(const native_handle_t* /*handle*/) { return false; }",
                      added)
        self.assertIn("    virtual int readBackForCpu(const native_handle_t* /*handle*/) { return -1; }", added)
        added, _ = file_hunks(PATCH, "src/gfxstream/guest/android/GrallocMinigbm.h")
        self.assertIn("    bool wantsCpuReadback(const native_handle_t* handle) override;", added)
        self.assertIn("    int readBackForCpu(const native_handle_t* handle) override;", added)

    def test_pr3_imported_buffers_a_cpu_reads_are_tracked_from_import_to_free(self):
        added, _ = file_hunks(PATCH, "src/gfxstream/guest/vulkan_enc/ResourceTracker.cpp")
        text = "\n".join(added)
        self.assertIn("mGralloc->wantsCpuReadback(mGralloc->getNativeHandle(info.ahw))", text)
        self.assertIn("mCpuReadback.add((uint64_t)memory, (uint64_t)device, info.ahw);", text)
        self.assertIn("    mCpuReadback.remove((uint64_t)mem);", added)
        # Window images (an ImageReader's buffers), made on or bound to a gralloc buffer.
        self.assertIn("mGralloc->wantsCpuReadback((const native_handle_t*)anbInfoPtr->handle)", text)
        self.assertIn("mGralloc->wantsCpuReadback((const native_handle_t*)anb->handle)", text)

    def test_pr3_the_drawing_comes_back_wherever_the_cpu_learns_it_is_done(self):
        added, _ = file_hunks(PATCH, "src/gfxstream/guest/vulkan_enc/ResourceTracker.cpp")
        # Fences and semaphores handed out (SurfaceFlinger's capture), and the driver's waits.
        self.assertEqual(added.count("        readBackForCpu(enc, device);"), 2)
        self.assertIn("            readBackForCpu(vkEncoder, device);", added)
        self.assertIn("        if (device != VK_NULL_HANDLE) readBackForCpu(enc, device);", added)
        # A window image released to its consumer.
        self.assertIn("        if (result == VK_SUCCESS) readBackImageForCpu(image);", added)
        # Each waits until the host has the drawing.
        read = function(added, "void ResourceTracker::readBackForCpu(")
        self.assertIn("enc->vkDeviceWaitIdle(device, true /* do lock */) == VK_SUCCESS", read)
        self.assertIn("AHardwareBuffer_acquire(ahb);", read)
        self.assertIn("AHardwareBuffer_release(ahb);", read)

    def test_pr3_no_thread_says_the_drawing_is_there_while_another_writes_it(self):
        # One thread had taken the buffers and was still reading when the
        # next found none pending and gave out its fence: screencap read zeros.
        patch = next((HERE.parents[2] / "patches/mesa/guest").glob("0024-let-one-thread-at-a-time-read-the-drawing-back.patch"))
        added, _ = file_hunks(patch, "src/gfxstream/guest/vulkan_enc/ResourceTracker.cpp")
        text = patch.read_text(encoding="utf-8")
        turn = text.index("+    std::lock_guard<std::mutex> turn(mCpuReadbackTurn);")
        # Taken before the pending buffers are, and not given back in a scope of its own.
        self.assertLess(turn, text.index("mCpuReadback.takePending("))
        self.assertIn("    std::lock_guard<std::mutex> turn(mCpuReadbackTurn);", added)
        # A process no CPU reads from returns before it.
        self.assertLess(text.index("if (mCpuReadback.empty()) return;"), turn)
        names = sorted(p.name for p in patch.parent.glob("*.patch"))
        self.assertGreater(names.index(patch.name), names.index(PATCH.name))

    def test_pr3_submits_stay_asynchronous_while_a_cpu_reads_buffers(self):
        # The host decodes every stream of a process in the order of the sequence number each
        # packet carries (queue submit with commands), so a reading thread's vkDeviceWaitIdle,
        # numbered after the submit, never runs before it. A synchronous submit would only add a
        # round trip to the host to every submit.
        tracker = "src/gfxstream/guest/vulkan_enc/ResourceTracker.cpp"
        for patch in sorted((HERE.parents[2] / "patches/mesa/guest").glob("*.patch")):
            if f"diff --git a/{tracker} " not in patch.read_text(encoding="utf-8"):
                continue
            added, _ = file_hunks(patch, tracker)
            self.assertFalse(
                [line for line in added if "supportsAsyncQueueSubmit() &&" in line], patch.name
            )

    def test_pr3_a_thread_that_finds_the_work_done_gets_the_drawing(self):
        # ANGLE's glFinish asks for a fence's status before it waits, and waits for none that is
        # signalled: a capture the host had drawn by then was handed out as zeros.
        folder = HERE.parents[2] / "patches/mesa/guest"
        patch = next(folder.glob("0029-*.patch"))
        text = patch.read_text(encoding="utf-8")
        added, _ = file_hunks(patch, "src/gfxstream/guest/vulkan_enc/ResourceTracker.cpp")
        # At a fence's status and a semaphore's value, before the return for a host that shares
        # its memory.
        for call in ("    readBackForCpuAfterFence(enc, device, fence);",
                     "    readBackForCpuAfterSemaphoreValue(enc, device, semaphore, value);"):
            self.assertIn(call, added)
            at = text.index("+" + call)
            self.assertLess(at, text.index("     if (usingDirectMapping()) return;", at))
        # The waits that only read back mapped memory. What the device had before its wait is
        # done after it, so nothing waits for the device a second time.
        waits, _ = file_hunks(patch, "src/gfxstream/guest/vulkan_enc/func_table.cpp")
        self.assertEqual(
            [line.strip() for line in waits if "ResourceTracker" in line],
            ["const uint64_t work = gfxstream::vk::ResourceTracker::get()->workSoFar();",
             "gfxstream::vk::ResourceTracker::get()->readBackForCpuUpTo(",
             "gfxstream::vk::ResourceTracker::get()->readBackForCpuAfterSemaphoreWait("])

    def test_pr3_a_thread_that_asks_waits_for_no_work_and_copies_no_drawing_again(self):
        patch = next((HERE.parents[2] / "patches/mesa/guest").glob("0029-*.patch"))
        text = patch.read_text(encoding="utf-8")
        added, _ = file_hunks(patch, "src/gfxstream/guest/vulkan_enc/ResourceTracker.cpp")
        # The one wait for the device is in the call that waits, before the lock the copies are
        # made under: a thread that asks for a status would otherwise wait for that work too.
        waits = [line for line in added if "vkDeviceWaitIdle(" in line]
        self.assertEqual(len(waits), 1)
        start = text.index("+void ResourceTracker::readBackForCpu(VkEncoder* enc, VkDevice device) {")
        wait = text.index("vkDeviceWaitIdle(", start)
        self.assertLess(wait, text.index("+    readBackForCpuUpTo(enc, device, upTo);", start))
        # Every way to learn that work is done takes the drawing out of the set, by the number of
        # the work it covers.
        for take in ("mCpuReadback.takeFinished((uint64_t)device, upTo)",
                     "mCpuReadback.takeFinished((uint64_t)device, (uint64_t)it->second.workQueue,",
                     "mCpuReadback.takeReached((uint64_t)device, (uint64_t)semaphore, value)"):
            self.assertTrue(any(take in line for line in added), take)
        # A piece of a submit with no commands draws nothing, and each has a number of its own: a
        # semaphore says nothing of the pieces after the one that signals it.
        self.assertIn("                if (getCommandBufferCount(pSubmits[i]) > 0) {", added)
        self.assertIn("                    work = mCpuReadback.submitted(device, (uint64_t)queue);", added)
        self.assertIn("    mCpuReadback.forgetSemaphore((uint64_t)sem);", added)

    def test_pr3_composition_without_cpu_readers_pays_nothing(self):
        added, _ = file_hunks(PATCH, "src/gfxstream/guest/vulkan_enc/ResourceTracker.cpp")
        text = "\n".join(added)
        self.assertIn("    if (!mCpuReadback.empty()) {", added)
        self.assertIn("mCpuReadback.submitted((uint64_t)queueIt->second.device);", text)
        read = function(added, "void ResourceTracker::readBackForCpu(")
        self.assertLess(read.index("if (mCpuReadback.empty()) return;"),
                        read.index("vkDeviceWaitIdle"))
        self.assertLess(read.index("if (buffers.empty()) return;"), read.index("vkDeviceWaitIdle"))
        added, _ = file_hunks(PATCH, "src/gfxstream/guest/vulkan_enc/ResourceTracker.h")
        self.assertIn('#include "dsx_cpu_readback.h"', added)
        self.assertIn("    dsx::CpuReadbackSet mCpuReadback;", added)
        self.assertIn("class CpuReadbackSet {", HEADER.read_text(encoding="utf-8"))

    def test_pr3_fetch_applies_it_after_the_patches_it_builds_on_and_its_test_runs(self):
        script = FETCH.read_text(encoding="utf-8")
        self.assertIn('for patch in "$mesa_patch_dir"/guest/*.patch; do', script)
        self.assertLess(script.index('"$mesa_patch_dir"/0008-*.patch'), script.index('"$mesa_patch_dir"/guest/*.patch'))
        names = sorted(p.name for p in (HERE.parents[2] / "patches/mesa/guest").glob("*.patch"))
        # After the lost-stream patch, whose tree it is made on.
        self.assertEqual(names[names.index(PATCH.name) - 1][:5], "0001-")
        self.assertIn('"$here/cpu_readback_test.cpp"', TESTS.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
