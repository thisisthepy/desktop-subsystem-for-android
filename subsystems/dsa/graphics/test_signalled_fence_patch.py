"""Tests for the guest Vulkan driver's export of a fence as a sync file without a sync device.

On the owner's PC (build f68e74a64, Intel Arc, Android 17) Chrome's GPU process logged
'eglCreateSyncKHR failed to create sync object' and 'Failed to create android native fence sync
object' 171 times while it played a video, and its task showed frames of one colour (#000000)
between normal ones. Those calls failed because the image turned ANGLE's native fences off
(make-image.py), and it did so because the driver could not back them: ANGLE makes an EGL native
fence by exporting a VkFence as a sync file, and without a virtio-gpu device or a goldfish sync
device (a Hyper-V VM) the pinned gfxstream left the descriptor at -1 and returned VK_SUCCESS. Guest
Mesa patch 0022 returns a sync file from DSA's sync device (/dev/dsa_sync, dsa/kernel/patches/
dsa-sync-file.patch) at once, and one thread per process signals it when the host has finished
the fence. The app's thread never waits for the host."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PATCH = next((HERE.parents[2] / "patches/mesa/guest").glob("0022-export-a-fence-as-a-sync-file-signalled-when-the-host-finishes-it.patch"))
TRACKER = "src/gfxstream/guest/vulkan_enc/ResourceTracker.cpp"
KERNEL_PATCH = HERE.parents[2] / "dsa" / "kernel/patches/dsa-sync-file.patch"


def added(name):
    """The added lines of the patch's changes to `name`."""
    text = PATCH.read_text(encoding="utf-8")
    for piece in re.split(r"^diff --git ", text, flags=re.M):
        if piece.startswith(f"a/{name} "):
            return "\n".join(line[1:] for line in piece.splitlines() if line.startswith("+"))
    return ""


def between(text, start, end):
    return text[text.index(start):text.index(end, text.index(start))]


class SignalledFenceTests(unittest.TestCase):
    def setUp(self):
        self.code = added(TRACKER)
        self.export = between(self.code, "if (guestSignalsFences(mFeatureInfo, mSyncDeviceFd)) {\n"
                                         "            // No device makes", "return VK_SUCCESS;")

    def test_pr3_the_guest_signals_fences_only_when_no_device_signals_them(self):
        self.assertIn("bool hostSignals = features.hasVirtioGpuNativeSync;", self.code)
        self.assertIn("hostSignals = hostSignals || syncDeviceFd >= 0;", self.code)
        self.assertIn("return !hostSignals;", self.code)

    def test_pr3_the_app_thread_gets_an_unsignalled_sync_file_without_waiting(self):
        self.assertIn("HostFenceSignaller::get().exportFence(device, pGetFdInfo->fence)", self.export)
        # No wait for the host on the app's thread, and no signalled stand-in.
        for absent in ("vkWaitForFences", "dma_heap", "DMA_BUF_IOCTL_EXPORT_SYNC_FILE", "signaledSyncFd"):
            self.assertNotIn(absent, self.code if absent != "vkWaitForFences" else self.export)

    def test_pr3_points_are_made_and_queued_in_order_under_one_lock(self):
        body = between(self.code, "int exportFence(VkDevice device, VkFence fence) {", "void waitUntilDone(")
        self.assertIn("std::lock_guard<std::mutex> lock(mMutex);", body)
        self.assertLess(body.index("ioctl(mDevice, DSA_SYNC_CREATE, &create)"),
                        body.index("mJobs.push_back({device, fence, create.point});"))
        self.assertIn("mWake.notify_one();", body)

    def test_pr3_one_thread_per_process_waits_on_its_own_connection_and_signals_each_point(self):
        run = between(self.code, "void run() {", "std::mutex mMutex;")
        self.assertIn("ResourceTracker::threadingCallbacks.hostConnectionGetFunc()", run)
        self.assertIn("ResourceTracker::threadingCallbacks.vkEncoderGetFunc(connection)", run)
        # Woken by the queue, never by a timer.
        self.assertIn("mWake.wait(lock, [this] { return mStopping || !mJobs.empty(); });", run)
        for absent in ("wait_for", "sleep", "usleep", "poll("):
            self.assertNotIn(absent, run)
        wait = run.index("enc->vkWaitForFences(job.device, 1, &job.fence, VK_TRUE, UINT64_MAX,")
        signal = run.index("ioctl(mDevice, DSA_SYNC_SIGNAL, &signal)")
        self.assertLess(wait, signal)
        # The queue's lock is not held across the host wait.
        self.assertLess(run.index("lock.unlock();"), wait)
        self.assertLess(signal, run.index("lock.lock();"))
        # A failed wait signals the point with an error instead of leaving it pending.
        self.assertIn("signal.error = result == VK_ERROR_DEVICE_LOST ? -ENODEV : -EIO;", run)
        self.assertIn("if (!mThread.joinable()) {", self.code)

    def test_pr3_coherent_memory_holds_the_devices_writes_before_the_sync_file_is_signalled(self):
        # ANGLE waits on the sync file alone, so no call of its own reads the memory back.
        run = between(self.code, "void run() {", "std::mutex mMutex;")
        read_back = run.index("ResourceTracker::get()->readBackAfterFence(enc, job.device, job.fence);")
        self.assertLess(run.index("enc->vkWaitForFences("), read_back)
        self.assertLess(read_back, run.index("ioctl(mDevice, DSA_SYNC_SIGNAL, &signal)"))

    def test_pr3_the_fence_thread_connects_again_after_the_renderer_restarts(self):
        # hostConnectionGetFunc replaces a lost connection; one kept from the start stays lost.
        run = between(self.code, "void run() {", "std::mutex mMutex;")
        self.assertLess(run.index("for (;;) {"), run.index("threadingCallbacks.hostConnectionGetFunc()"))
        self.assertLess(run.index("lock.unlock();"), run.index("threadingCallbacks.hostConnectionGetFunc()"))

    def test_pr3_a_fence_or_device_waits_for_its_queued_export_before_the_host_loses_it(self):
        self.assertIn("HostFenceSignaller::get().waitUntilDone(device, fence);", self.code)
        self.assertIn("HostFenceSignaller::get().waitUntilDone(device, pFences[i]);", self.code)
        self.assertIn("HostFenceSignaller::get().waitUntilDone(device, VK_NULL_HANDLE);", self.code)
        self.assertIn("mDone.wait(lock, [&] {", self.code)
        self.assertIn("mDone.notify_all();", self.code)

    def test_pr3_the_fence_thread_stops_and_joins_at_exit(self):
        stop = between(self.code, "~HostFenceSignaller() {", "private:")
        self.assertLess(stop.index("mStopping = true;"), stop.index("mThread.join();"))
        self.assertIn("if (mDevice >= 0) close(mDevice);", stop)

    def test_pr3_a_failed_export_returns_an_error_and_no_descriptor(self):
        self.assertIn("if (fd < 0) {\n                *pFd = -1;", self.export)
        self.assertIn("VK_ERROR_TOO_MANY_OBJECTS", self.export)
        self.assertIn("VK_ERROR_OUT_OF_HOST_MEMORY", self.export)

    def test_pr3_the_driver_and_the_kernel_agree_on_the_sync_device(self):
        kernel = KERNEL_PATCH.read_text(encoding="utf-8")
        for line in ("#define DSA_SYNC_CREATE _IOWR('D', 0x60, struct dsa_sync_create)",
                     "#define DSA_SYNC_SIGNAL _IOW('D', 0x61, struct dsa_sync_signal)"):
            self.assertIn(line, self.code)
            self.assertIn("+" + line, kernel)
        for struct in ("dsa_sync_create", "dsa_sync_signal"):
            fields = re.search(r"struct " + struct + r" \{\n(.*?)\n\};", self.code, re.S).group(1)
            kernel_fields = re.search(r"\+struct " + struct + r" \{\n(.*?)\n\+\};", kernel, re.S).group(1)
            self.assertEqual([f.split() for f in fields.splitlines()],
                             [f.lstrip("+").split() for f in kernel_fields.splitlines()])
        self.assertIn('open("/dev/dsa_sync", O_RDWR | O_CLOEXEC)', self.code)


if __name__ == "__main__":
    unittest.main()
