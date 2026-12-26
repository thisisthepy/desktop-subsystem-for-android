"""Tests for the frameworks/native patch that puts the guest's mouse pointer where the mouse says
it is (0010 on Android 16, 0011 on Android 17), in libinputflinger.

The guest's mouse gave the distance from where the pointer was. When the input reader falls behind,
the kernel drops what no longer fits the device's queue, and Android's pointer was then beside
the host's for good. The mouse now says a place, which the cursor mapper puts on every event of that
device alone, and its wheel is no longer multiplied when it turns fast. Whether the patches apply
to the pinned source is checked by .github/scripts/framework/check-patches.sh in the framework
build; these tests check what they change, for every Android release DSA ships."""

import json
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
PATCHES = HERE / "patches/frameworks/native"
COMMITS = {"android16": "fcbde2bcff56ca1d7bec9cabf8bdca5e288bf103",
           "android17": "ae266dcb706d083868578cfedce381ef44488a07"}
MAPPER = "services/inputflinger/reader/mapper/CursorInputMapper"
DAEMON = REPO / "dsa/guest/channeld/src/guest_mouse.rs"


def versions():
    """Every Android release DSA ships an image of, as dsa/android-versions.json lists them."""
    majors = json.loads((REPO / "dsa/android-versions.json").read_text(encoding="utf-8"))["supported_majors"]
    return [f"android{major}" for major in majors]


def patch(android):
    found = list((PATCHES / android).glob("*-put-the-guests-mouse-pointer-where-it-says.patch"))
    assert len(found) == 1, android
    return found[0].read_text(encoding="utf-8").replace("\r\n", "\n")


def changed(text, marker):
    return [line[1:] for line in text.splitlines()
            if line.startswith(marker) and not line.startswith(("+++ ", "--- "))]


class MousePlacePatchTests(unittest.TestCase):
    def test_fr5_every_supported_android_has_the_patch_for_its_own_source(self):
        for android in versions():
            with self.subTest(android=android):
                self.assertIn(f"Applies to frameworks/native at {COMMITS[android]}", patch(android))

    def test_fr5_every_release_gets_the_same_change_in_the_cursor_mapper_alone(self):
        changes = set()
        for android in versions():
            with self.subTest(android=android):
                text = patch(android)
                files = sorted(line[len("+++ b/"):] for line in text.splitlines() if line.startswith("+++ b/"))
                self.assertEqual(files, [f"{MAPPER}.cpp", f"{MAPPER}.h"])
            changes.add(("\n".join(changed(text, "+")), "\n".join(changed(text, "-"))))
        self.assertEqual(len(changes), 1)

    def test_fr5_only_the_guests_mouse_says_its_place(self):
        name = 'getName() == "DSA mouse"'
        self.assertIn('pub const NAME: &str = "DSA mouse";', DAEMON.read_text(encoding="utf-8"))
        for android in versions():
            with self.subTest(android=android):
                added = "\n".join(changed(patch(android), "+"))
                self.assertIn(name, added)
                self.assertIn("hasAbsoluteAxis(ABS_X)", added)
                self.assertIn("hasAbsoluteAxis(ABS_Y)", added)
                # Under pointer capture it is a relative mouse, as any other.
                self.assertIn("const bool atPlace = mSaysPlace && mParameters.mode == Parameters::Mode::POINTER;", added)
                self.assertIn("atPlace ? 0 : mCursorMotionAccumulator.getRelativeX() * mXScale", added)

    def test_fr5_after_an_overrun_the_place_is_read_back_from_the_kernel(self):
        for android in versions():
            with self.subTest(android=android):
                added = "\n".join(changed(patch(android), "+"))
                for axis in ("X", "Y"):
                    self.assertIn(f"getAbsoluteAxisValue(ABS_{axis}).value_or(mPlace{axis})", added)
                    # On moves and scrolls, and on the buttons' own events.
                    self.assertEqual(
                        added.count(f"setAxisValue(AMOTION_EVENT_AXIS_{axis}, {axis.lower()}CursorPosition);"), 2)

    def test_fr5_the_place_is_not_scaled(self):
        for android in versions():
            with self.subTest(android=android):
                added = "\n".join(changed(patch(android), "+"))
                self.assertIn("xCursorPosition = static_cast<float>(mPlaceX);", added)
                self.assertIn("yCursorPosition = static_cast<float>(mPlaceY);", added)

    def test_fr5_the_guests_wheel_is_not_accelerated_and_any_other_mouses_is(self):
        for android in versions():
            with self.subTest(android=android):
                added = "\n".join(changed(patch(android), "+"))
                self.assertIn("mSaysPlace ? FLAT_VELOCITY_CONTROL_PARAMS : config.wheelVelocityControlParameters",
                              added)

    def test_fr5_nothing_waits_or_asks_again(self):
        for android in versions():
            for word in ("sleep", "Timer", "requestTimeout", "std::thread"):
                self.assertNotIn(word, "\n".join(changed(patch(android), "+")))


if __name__ == "__main__":
    unittest.main()
