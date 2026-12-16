import unittest

import triage
from triage import COMMENT_MARKER, LABEL_NEEDS_INFO, apply, decide


LINUX_BUG = """## App version

0.9.0

## Operating system

Ubuntu 26.04, GNOME, Wayland
"""

ONLY_LINUX = """## Operating system

Linux
"""


def labels_of(decision):
    return set(decision.add)


class IssueTests(unittest.TestCase):
    def test_complete_linux_bug(self):
        decision = decide("Bug: chat message fails to send", LINUX_BUG, [], False)
        self.assertEqual(decision.issue_type, "Bug")
        self.assertEqual(decision.missing, [])
        self.assertEqual(
            labels_of(decision),
            {"area: chat", "platform: linux", "distro: ubuntu", "desktop: gnome", "wm: wayland", "version: 0.9.0"},
        )
        self.assertNotIn("bug", labels_of(decision))
        self.assertNotIn("enhancement", labels_of(decision))

    def test_linux_without_details_needs_info(self):
        decision = decide("Bug: the window never opens", ONLY_LINUX, [], False)
        self.assertEqual(decision.missing, ["app", "distro", "desktop", "wm"])
        self.assertIn(LABEL_NEEDS_INFO, decision.add)
        self.assertIn("platform: linux", decision.add)
        self.assertTrue(decision.comment.startswith(COMMENT_MARKER))
        self.assertIn("App version", decision.comment)
        self.assertNotIn("Windows 11", decision.comment.split("Please add:", 1)[1].split("Distribution")[0])

    def test_gnome_does_not_imply_wayland(self):
        body = "## App version\n\n0.9.0\n\n## Operating system\n\nUbuntu 26.04, GNOME\n"
        decision = decide("Bug: login fails", body, [], False)
        self.assertIn("desktop: gnome", decision.add)
        self.assertNotIn("wm: wayland", decision.add)
        self.assertEqual(decision.missing, ["wm"])

    def test_example_compositor_is_not_a_session(self):
        body = "## Operating system\n\nLinux. It also fails on tiling compositors like Hyprland.\n"
        decision = decide("Bug: a crash on startup", body, [], False)
        self.assertNotIn("wm: hyprland", decision.add)
        self.assertNotIn("wm: wayland", decision.add)

    def test_named_wayland_session(self):
        body = "## App version\n\n0.9.0\n\n## Operating system\n\nFedora 43, GNOME on Wayland\n"
        decision = decide("Bug: camera fails", body, [], False)
        self.assertIn("desktop: gnome", decision.add)
        self.assertIn("wm: wayland", decision.add)
        self.assertEqual(decision.missing, [])

    def test_aside_about_other_operating_systems(self):
        body = "## Operating system\n\nLinux. The code is shared, so it should be the same on Windows and macOS.\n"
        decision = decide("Bug: search fails", body, [], False)
        self.assertIn("platform: linux", decision.add)
        self.assertNotIn("platform: windows", decision.add)
        self.assertNotIn("platform: macos", decision.add)

    def test_gnome_web_is_not_a_desktop(self):
        body = "## Operating system\n\nLinux. Browser is GNOME Web (Epiphany).\n"
        decision = decide("Bug: sign-in never finishes", body, [], False)
        self.assertNotIn("desktop: gnome", decision.add)

    def test_kubuntu_is_ubuntu_and_kde(self):
        body = "## App version\n\n0.8.0\n\n## Operating system\n\nKubuntu 24.04, X11\n"
        decision = decide("Bug: sharing fails", body, [], False)
        self.assertIn("distro: ubuntu", decision.add)
        self.assertIn("desktop: kde", decision.add)
        self.assertIn("wm: x11", decision.add)
        self.assertNotIn("distro: kubuntu", decision.add)

    def test_nightly_version(self):
        body = "## App version\n\nv0.9.0-nightly.20261213\n\n## Operating system\n\nWindows 11\n"
        decision = decide("Bug: calendar does not open", body, [], False)
        self.assertIn("version: 0.9.0-nightly", decision.add)
        self.assertEqual(decision.missing, [])

    def test_bug_feature_without_a_failure_is_a_feature(self):
        decision = decide("Bug/Feature: select multiple files", "", [], False)
        self.assertEqual(decision.issue_type, "Feature")
        self.assertEqual(decision.missing, [])
        self.assertNotIn(LABEL_NEEDS_INFO, decision.add)

    def test_lowercase_windows_noun_is_not_the_platform(self):
        body = "## App version\n\n0.9.0\n\n## Operating system\n\nUbuntu 26.04, GNOME, Wayland\n"
        decision = decide("Bug: on Wayland, windows of an account stay open", body, [], False)
        self.assertNotIn("platform: windows", decision.add)
        self.assertIn("platform: linux", decision.add)

    def test_arch_without_a_version_still_needs_info(self):
        body = "## App version\n\n0.9.0\n\n## Operating system\n\nArch, KDE, Wayland\n"
        decision = decide("Bug: calls drop", body, [], False)
        self.assertIn("distro: arch", decision.add)
        self.assertIn("distro", decision.missing)

    def test_replaces_an_old_version_label(self):
        decision = decide("Bug: calls drop", LINUX_BUG, ["version: 0.8.0"], False)
        self.assertIn("version: 0.9.0", decision.add)
        self.assertEqual(decision.remove, ["version: 0.8.0"])

    def test_complete_report_clears_needs_info_and_keeps_accepted(self):
        decision = decide("Bug: chat message fails to send", LINUX_BUG, ["status: needs info", "status: accepted"], False)
        self.assertEqual(decision.remove, ["status: needs info"])
        self.assertNotIn("status: accepted", decision.remove)
        self.assertNotIn(LABEL_NEEDS_INFO, decision.add)

    def test_issue_drops_kind_labels(self):
        decision = decide("Feature: pin a message", "", ["bug", "enhancement"], False)
        self.assertEqual(decision.issue_type, "Feature")
        self.assertEqual(decision.remove, ["bug", "enhancement"])

    def test_distro_version_may_follow_one_word(self):
        body = "## App version\n\n0.9.0\n\n## Operating system\n\nopenSUSE Linux 16, COSMIC, Wayland\n"
        decision = decide("Bug: calls drop", body, [], False)
        self.assertIn("distro: opensuse", decision.add)
        self.assertIn("desktop: cosmic", decision.add)
        self.assertEqual(decision.missing, [])

    def test_debian_unstable_counts_as_a_version(self):
        body = "## App version\n\n0.9.0\n\n## Operating system\n\nDebian unstable, XFCE, X11\n"
        decision = decide("Bug: composer fails", body, [], False)
        self.assertEqual(decision.missing, [])
        self.assertIn("distro: debian", decision.add)
        self.assertIn("desktop: xfce", decision.add)


class PullRequestTests(unittest.TestCase):
    def test_fix_gets_bug_and_area(self):
        decision = decide("fix(chat): a sent image no longer blinks", LINUX_BUG, [], True, ["crates/app/src/views/conversation.rs"])
        self.assertIsNone(decision.issue_type)
        self.assertEqual(labels_of(decision), {"bug", "area: chat"})
        self.assertEqual(decision.missing, [])
        self.assertNotIn(LABEL_NEEDS_INFO, decision.add)

    def test_perf_gets_area_only(self):
        decision = decide("perf(sidebar): skip a layout pass", "", [], True)
        self.assertEqual(decision.add, ["area: chat"])

    def test_docs_gets_documentation(self):
        decision = decide("docs: describe the review gate", "", [], True)
        self.assertEqual(decision.add, ["documentation"])

    def test_x11_in_the_title(self):
        decision = decide("fix(calls): black screen on X11", "", [], True)
        self.assertEqual(
            labels_of(decision),
            {"bug", "area: calls", "platform: linux", "wm: x11"},
        )

    def test_arch_in_the_title(self):
        decision = decide("fix(sign-in): Arch login loop", "", [], True)
        self.assertIn("distro: arch", decision.add)
        self.assertIn("platform: linux", decision.add)
        self.assertNotIn("version: 0.9.0", decision.add)

    def test_paths_name_one_platform(self):
        decision = decide("fix(calls): mute stays on", "", [], True, ["crates/calling/src/linux/audio.rs"])
        self.assertIn("platform: linux", decision.add)

    def test_mixed_platform_paths_add_none(self):
        files = ["crates/calling/src/linux/audio.rs", "crates/calling/src/windows/audio.rs"]
        decision = decide("fix(calls): mute stays on", "", [], True, files)
        self.assertNotIn("platform: linux", decision.add)
        self.assertNotIn("platform: windows", decision.add)


class ApplyTests(unittest.TestCase):
    def test_complete_edit_deletes_only_the_bot_comment(self):
        github = FakeGitHub(
            [
                {"id": 9, "body": f"{COMMENT_MARKER}\nold", "user": {"type": "Bot"}},
                {"id": 10, "body": f"{COMMENT_MARKER}\nhuman", "user": {"type": "User"}},
            ]
        )
        decision = decide("Bug: chat message fails to send", LINUX_BUG, [LABEL_NEEDS_INFO, "status: accepted"], False)
        apply(github, 12, "node", "Bug", [LABEL_NEEDS_INFO, "status: accepted"], decision)
        deleted = [url for method, url, _payload in github.calls if method == "DELETE"]
        self.assertIn("/issues/comments/9", deleted)
        self.assertNotIn("/issues/comments/10", deleted)
        self.assertNotIn("status: accepted", " ".join(deleted))

    def test_still_missing_updates_the_bot_comment(self):
        github = FakeGitHub([{"id": 4, "body": f"{COMMENT_MARKER}\nold", "user": {"type": "Bot"}}])
        decision = decide("Bug: the window never opens", ONLY_LINUX, [], False)
        apply(github, 3, "node", None, [], decision)
        patches = [payload["body"] for method, _url, payload in github.calls if method == "PATCH"]
        self.assertEqual(len(patches), 1)
        self.assertIn("Distribution and its version", patches[0])


class FakeGitHub:
    def __init__(self, comments):
        self.comments = comments
        self.calls = []

    def set_issue_type(self, node_id, name):
        self.calls.append(("TYPE", node_id, name))

    def ensure_label(self, name):
        self.calls.append(("ENSURE", name, None))

    def request(self, method, url, payload=None):
        self.calls.append((method, url, payload))
        return None

    def paged(self, url):
        return self.comments


if __name__ == "__main__":
    unittest.main()
