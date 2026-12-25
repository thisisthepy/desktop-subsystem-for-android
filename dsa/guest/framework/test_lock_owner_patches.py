"""Tests for the framework patch that lets only the DSA agent change the screen lock.

The PC's sign-in is the guest's lock: the agent sets Android's lock with the host's credential,
opens it at each start and removes it when the host has none. 0032 (services.jar) makes
LockSettingsService refuse a change from any other caller (Settings, apps, `adb shell
locksettings`) and an escrow token's change. Whether the patch applies to the pinned source,
after 0031, is checked by .github/scripts/framework/check-patches.sh in the framework build;
these tests check what it changes, in both Android versions."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASE = HERE / "patches/frameworks/base"
VERSIONS = ("android16", "android17")
COMMITS = {"android16": "45034f0663f960d9ee5fb0a101a4732b71f6e2f4",
           "android17": "94b4c163b7dfe5ce3607f7bb8456f9573f7de57d"}
SERVICE = "services/core/java/com/android/server/locksettings/LockSettingsService.java"
AGENT = "io.github.thisisthepy.dsa.agent"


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
    return [line[1:].strip() for line in text.splitlines()
            if line.startswith("-") and not line.startswith("---")]


class LockOwnerPatches(unittest.TestCase):
    def test_fr36_only_the_agent_changes_the_lock(self):
        for android in VERSIONS:
            text = patch(android, "0032")
            self.assertEqual(changed_files(text), [SERVICE], android)
            body = added(text)
            # setLockCredential asks who calls before it changes anything, and only the agent
            # passes.
            self.assertIn("enforceDsaLockOwner();", body, android)
            self.assertIn(f'DSA_AGENT_PACKAGE = "{AGENT}"', body, android)
            self.assertIn("getPackagesForUid(uid)", body, android)
            self.assertIn("throw new SecurityException(", body, android)
            # The caller is read before the identity is cleared, so it is the real caller.
            self.assertLess(body.index("Binder.getCallingUid()"),
                            body.index("Binder.clearCallingIdentity()"), android)
            # An escrow token changes nothing.
            self.assertIn("return false;", body, android)
            self.assertIn("LockSettingsService.this.setLockCredentialWithToken(", "\n".join(removed(text)),
                          android)
            self.assertIn(COMMITS[android], text, android)

    def test_fr36_checking_a_credential_is_unchanged(self):
        for android in VERSIONS:
            text = patch(android, "0032")
            for line in removed(text):
                self.assertNotIn("verifyCredential", line, android)
                self.assertNotIn("checkCredential", line, android)


if __name__ == "__main__":
    unittest.main()
