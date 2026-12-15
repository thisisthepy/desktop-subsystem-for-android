"""Tests for the framework patches that keep a dialog of the system process (an app not
responding, an app that keeps stopping) from holding up or blocking the input of every app.

0030 (framework.jar) draws the system process's windows in software, so its first dialog never
waits ten seconds for the process's GPU renderer on the thread that also takes the display's
pointer events for the window manager. 0031 (services.jar) makes such a dialog take only the
touches on itself, and the key focus only while the agent says the user works in its desktop
window, so the other apps' tasks on the default display keep their input while it is up and its
buttons still work from the keyboard. Whether the patches apply to the pinned source, after 0029, is checked by
.github/scripts/framework/check-patches.sh in the framework build; these tests check what they
change, in both Android versions."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASE = HERE / "patches/frameworks/base"
VERSIONS = ("android16", "android17")
COMMITS = {"android16": "45034f0663f960d9ee5fb0a101a4732b71f6e2f4",
           "android17": "94b4c163b7dfe5ce3607f7bb8456f9573f7de57d"}
RENDERER = "core/java/android/view/ThreadedRenderer.java"
POLICY = "services/core/java/com/android/server/wm/DisplayPolicy.java"
STATE = "services/core/java/com/android/server/wm/WindowState.java"
SHELL = "services/core/java/com/android/server/wm/WindowManagerShellCommand.java"


def patch(android, number):
    found = list((BASE / android).glob(f"{number}-*.patch"))
    assert len(found) == 1, (android, number)
    return found[0].read_text(encoding="utf-8").replace("\r\n", "\n")


def changed_files(text):
    return re.findall(r"^\+\+\+ b/(\S+)$", text, re.M)


def added(text):
    return "\n".join(line[1:] for line in text.splitlines()
                     if line.startswith("+") and not line.startswith("+++"))


def removed(text):
    return [line[1:] for line in text.splitlines()
            if line.startswith("-") and not line.startswith("---")]


class SystemDialogPatches(unittest.TestCase):
    def test_fr41_the_system_process_draws_its_windows_in_software(self):
        for android in VERSIONS:
            text = patch(android, "0030")
            self.assertEqual(changed_files(text), [RENDERER], android)
            self.assertEqual(removed(text), [], android)
            body = added(text)
            self.assertIn("sRendererEnabled = false;", body, android)
            # Turned off after the low-memory check, for every device.
            self.assertNotIn("if (", body, android)
            self.assertIn(COMMITS[android], text, android)

    def test_fr41_a_system_dialog_does_not_block_input_to_other_tasks(self):
        for android in VERSIONS:
            text = patch(android, "0031")
            self.assertEqual(sorted(changed_files(text)), sorted([POLICY, SHELL, STATE]), android)
            self.assertEqual(removed(text), [], android)
            body = added(text)
            # Only the touches on the dialog, and no key focus taken from the tasks: the dialog
            # is marked, and a marked dialog takes keys only while it is given them.
            self.assertIn("FLAG_NOT_TOUCH_MODAL", body, android)
            self.assertIn("win.mDsaSystemDialog = true;", body, android)
            self.assertIn("if (mDsaSystemDialog && !mDsaKeyFocus) {", body, android)
            self.assertIn("&= ~WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH", body, android)
            # The ANR and crash dialogs' types (BaseErrorDialog: TYPE_SYSTEM_ALERT, the ANR and
            # error dialogs: TYPE_SYSTEM_ERROR) and the other system dialog types.
            for kind in ("TYPE_SYSTEM_ALERT", "TYPE_SYSTEM_ERROR", "TYPE_SYSTEM_DIALOG"):
                self.assertIn(f"case WindowManager.LayoutParams.{kind}:", body, android)
            # Only the system process's own windows: never an app's overlay.
            self.assertIn("win.mSession.mPid == android.os.Process.myPid()", body, android)
            self.assertIn(COMMITS[android], text, android)

    def test_fr41_wait_and_close_work_by_keyboard(self):
        for android in VERSIONS:
            body = added(patch(android, "0031"))
            # The dialog stays focusable: the patch never sets FLAG_NOT_FOCUSABLE, so Wait and
            # Close app take the keys once the agent gives the dialog the focus.
            self.assertNotIn("FLAG_NOT_FOCUSABLE", body, android)
            self.assertIn('case "dsa-dialog-focus":', body, android)
            self.assertIn('"none".equals(windowArg)', body, android)
            self.assertIn("w.mDsaKeyFocus = focus;", body, android)
            # The focus is computed again at once, input windows included.
            self.assertIn("mInternal.updateFocusedWindowLocked(WindowManagerService.UPDATE_FOCUS_NORMAL,",
                          body, android)
            self.assertIn("MANAGE_ACTIVITY_TASKS", body, android)

    def test_fr41_the_patches_have_no_em_dash(self):
        for android in VERSIONS:
            for number in ("0030", "0031"):
                self.assertNotIn(chr(0x2014), patch(android, number), (android, number))

    def test_fr41_wait_dismisses_the_dialog_of_a_process_that_has_answered(self):
        am = "services/core/java/com/android/server/am/"
        for android in VERSIONS:
            text = patch(android, "0033")
            self.assertEqual(changed_files(text), [
                am + "ActivityManagerService.java", am + "AppErrors.java",
                am + "ProcessErrorStateRecord.java"], android)
            self.assertEqual(removed(text), [], android)
            body = added(text)
            # Set before the report is written, cleared when the process answers, and asked
            # before the dialog is shown, at first and again after "Wait".
            self.assertIn("proc.mErrorState.mDsaInputWaiting = true;", body, android)
            self.assertIn("errState.mDsaInputWaiting = false;", body, android)
            shown = body.index("if (data.isContinuousAnr && !errState.mDsaInputWaiting) {")
            self.assertIn("errState.setNotResponding(false);", body[shown:], android)
            self.assertIn("return;", body[shown:], android)
            self.assertIn(COMMITS[android], text, android)


if __name__ == "__main__":
    unittest.main()
