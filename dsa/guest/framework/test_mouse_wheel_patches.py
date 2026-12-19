"""Tests for the framework patches of the mouse: 0023 (framework.jar), which gives a framework
list's edge the stretch under a mouse's wheel that it has under a finger, and 0024
(services.jar), which leaves the guest's mouse pointer to the host and its motion unscaled.

ScrollView, HorizontalScrollView and AbsListView (ListView, GridView) stretched their edge for a
rotary encoder's step past the end and left a mouse's wheel out (`!event.isFromSource(
InputDevice.SOURCE_MOUSE)`). The host's mouse reaches the guest as the events of a real mouse,
"DSA mouse", which the control daemon makes on uinput and moves by the distance to the host's
pointer, so the display must neither draw that pointer nor scale its motion. Whether the patches
apply to the pinned source is checked by .github/scripts/framework/check-patches.sh in the
framework build; these tests check what they change, for every Android release DSA ships."""

import json
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BASE = HERE / "patches/frameworks/base"
COMMITS = {"android16": "45034f0663f960d9ee5fb0a101a4732b71f6e2f4",
           "android17": "94b4c163b7dfe5ce3607f7bb8456f9573f7de57d"}
WIDGETS = "core/java/android/widget"
INPUT = "services/core/java/com/android/server/input/InputManagerService.java"
MOUSE_SOURCE = "dsa/guest/channeld/src/guest_mouse.rs"
AGENT_MOUSE = "dsa/guest/agent/src/main/kotlin/io/github/thisisthepy/dsa/agent/input/GuestMouse.kt"
INJECTOR = "dsa/guest/agent/src/main/kotlin/io/github/thisisthepy/dsa/agent/platform/AndroidInputInjector.kt"


def versions():
    """Every Android release DSA ships an image of, as dsa/android-versions.json lists them."""
    majors = json.loads((REPO / "dsa/android-versions.json").read_text(encoding="utf-8"))["supported_majors"]
    return [f"android{major}" for major in majors]


def patch(android, number):
    found = list((BASE / android).glob(f"{number}-*.patch"))
    assert len(found) == 1, (android, number)
    return found[0].read_text(encoding="utf-8").replace("\r\n", "\n")


def lines(text, marker, path=None):
    """The lines of `path` (or every file) that start with `marker` ("+" added, "-" removed)."""
    found = []
    current = None
    for line in text.splitlines():
        if line.startswith("+++ b/"):
            current = line[len("+++ b/"):]
        elif line.startswith("--- a/"):
            continue
        elif line.startswith(marker) and path in (None, current):
            found.append(line[1:])
    return found


def paths(text):
    return sorted({line[len("+++ b/"):] for line in text.splitlines() if line.startswith("+++ b/")})


def method(joined, signature):
    """The body of the method that starts with `signature` among the added lines."""
    start = joined.index(signature)
    depth = 0
    for i in range(start, len(joined)):
        if joined[i] == "{":
            depth += 1
        elif joined[i] == "}":
            depth -= 1
            if depth == 0:
                return joined[start:i + 1]
    raise AssertionError(f"{signature} does not end")


class MouseWheelPatchTests(unittest.TestCase):
    def test_fr5_every_supported_android_has_both_patches_for_its_own_source(self):
        for android in versions():
            with self.subTest(android=android):
                self.assertIn(android, COMMITS)
                for number in ("0023", "0024"):
                    text = patch(android, number)
                    self.assertIn(f"Applies to frameworks/base at\n{COMMITS[android]}", text)

    def test_fr5_a_framework_lists_edge_stretches_under_a_mouses_wheel(self):
        for android in versions():
            with self.subTest(android=android):
                text = patch(android, "0023")
                # framework.jar only: the widgets, nothing else.
                self.assertEqual(paths(text), [f"{WIDGETS}/AbsListView.java",
                                               f"{WIDGETS}/HorizontalScrollView.java",
                                               f"{WIDGETS}/ScrollView.java"])
                removed = lines(text, "-")
                added = lines(text, "+")
                # Each widget loses the mouse's exclusion and nothing else.
                for widget in ("ScrollView", "HorizontalScrollView"):
                    path = f"{WIDGETS}/{widget}.java"
                    self.assertEqual(len([l for l in lines(text, "-", path)
                                          if "!event.isFromSource(InputDevice.SOURCE_MOUSE)" in l]), 1, path)
                    self.assertTrue(any(l.strip() == "boolean canOverscroll = (overscrollMode == OVER_SCROLL_ALWAYS"
                                        for l in lines(text, "+", path)), path)
                abs_list = f"{WIDGETS}/AbsListView.java"
                self.assertEqual(
                    [l.strip() for l in lines(text, "-", abs_list)],
                    ["} else if (!event.isFromSource(InputDevice.SOURCE_MOUSE) && motionView != null"])
                self.assertIn("} else if (motionView != null", [l.strip() for l in lines(text, "+", abs_list)])
                # The pull and its release, which make the stretch spring back, are untouched.
                for line in removed + added:
                    self.assertNotIn("onPullDistance", line)
                    self.assertNotIn("onRelease", line)
                    self.assertNotIn("getScrollRange", line)
                self.assertFalse(any("SOURCE_MOUSE" in l for l in added))
                # The overscroll mode still rules: NEVER shows nothing, IF_CONTENT_SCROLLS only
                # for content that scrolls.
                context = [l for l in text.splitlines() if l.startswith(" ")]
                self.assertTrue(any("OVER_SCROLL_IF_CONTENT_SCROLLS && range > 0" in l for l in context))
                self.assertTrue(any("!contentFits()" in l for l in context))

    def test_fr5_the_guests_display_leaves_the_mouse_pointer_to_the_host_unscaled(self):
        for android in versions():
            with self.subTest(android=android):
                text = patch(android, "0024")
                self.assertEqual(paths(text), [INPUT])
                # Nothing of Android's is taken away: the patch only adds.
                self.assertEqual(lines(text, "-", INPUT), [])
                joined = "\n".join(lines(text, "+"))
                # Every viewport the window manager gives: the pointer hidden, the motion unscaled.
                self.assertIn("for (DisplayViewport viewport : viewports) {\n"
                              "            dsaHostDrawsPointer(viewport.displayId);", joined)
                # The guest's mouse is tied to no display, so its reader looks its scaling up
                # under INVALID_DISPLAY: with scaling on there, a 262 dpi display scales every
                # move by 0.82 and the pointer falls short of where the daemon puts it.
                self.assertIn("setMouseScalingEnabledInternal(false, Display.INVALID_DISPLAY);",
                              joined)
                # The file as the patch leaves it around its hunk: the added and the kept lines
                # (a release's diff may keep the method's closing brace as context).
                after = "\n".join(line[1:] for line in text.splitlines()
                                  if line[:1] in ("+", " ") and not line.startswith("+++"))
                body = method(after, "private void dsaHostDrawsPointer(int displayId) {")
                self.assertIn("setPointerIconVisible(false, displayId);", body)
                self.assertIn("setMouseScalingEnabledInternal(false, displayId);", body)
                # The injected mouse is gone: no policy for injected wheels or captured events.
                for gone in ("dsaWheelPolicyFlags", "dsaCapturedMousePolicyFlags", "FLAG_FILTERED"):
                    self.assertNotIn(gone, joined)
                # Nothing that waits or asks again: no timer, handler or thread.
                for word in ("Handler", "postDelayed", "Thread", "sleep", "Timer"):
                    self.assertNotIn(word, joined)

    def test_fr5_the_patch_calls_what_each_release_declares(self):
        # The two calls the patch makes are InputManagerService's own private methods, at the
        # frameworks/base commits the images are built from (the image test reads them there).
        for android in versions():
            with self.subTest(android=android):
                text = patch(android, "0024")
                context = [line for line in text.splitlines() if line.startswith(" ")]
                # The patch goes where the viewports reach the native side.
                self.assertTrue(any("mNative.setDisplayViewports(vArray);" in line for line in context))

    def test_fr5_the_mouse_is_the_daemons_device_and_never_injected(self):
        daemon = (REPO / MOUSE_SOURCE).read_text(encoding="utf-8")
        agent = (REPO / AGENT_MOUSE).read_text(encoding="utf-8")
        injector = (REPO / INJECTOR).read_text(encoding="utf-8")
        self.assertIn('pub const NAME: &str = "DSA mouse";', daemon)
        # Both wheels and their high resolution axes, so the reader turns them in 120ths.
        for axis in ("REL_WHEEL", "REL_HWHEEL", "REL_WHEEL_HI_RES", "REL_HWHEEL_HI_RES", "REL_X", "REL_Y"):
            self.assertIn(f"(EV_REL, {axis}),", daemon)
        # The agent calls the daemon, and reads the framework's pointer only when the daemon
        # does not know it.
        self.assertIn("MouseChannel.MOVE_TO", agent)
        self.assertIn("catch (e: IllegalStateException)", agent)
        # Nothing of the mouse is injected any more.
        for gone in ("GUEST_MOUSE", "mouseDevice", "AXIS_VSCROLL", "AXIS_RELATIVE_X"):
            self.assertNotIn(gone, injector)


if __name__ == "__main__":
    unittest.main()
