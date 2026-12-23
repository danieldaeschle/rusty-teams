import time
import unittest

import triage
from triage import COMMENT_MARKER, LABEL_NEEDS_INFO, apply, issue_kind

KNOWN = {
    "bug", "enhancement", "documentation", LABEL_NEEDS_INFO, "status: accepted", "priority: P3",
    "area: chat", "area: calls", "area: calendar", "area: search", "area: sharing", "area: sign-in",
    "platform: linux", "platform: windows", "platform: macos",
    "distro: ubuntu", "distro: fedora", "distro: debian", "distro: arch", "distro: opensuse", "distro: cachyos",
    "desktop: gnome", "desktop: kde", "desktop: xfce", "desktop: cosmic", "wm: wayland", "wm: x11",
    "version: 0.8", "version: 0.9",
}  # fmt: skip


def decide(*args, known=KNOWN, **kwargs):
    return triage.decide(*args, known=known, **kwargs)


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
            {"area: chat", "platform: linux", "distro: ubuntu", "desktop: gnome", "wm: wayland", "version: 0.9"},
        )
        self.assertNotIn("bug", labels_of(decision))
        self.assertNotIn("enhancement", labels_of(decision))

    def test_the_form_field_for_the_system_version_counts(self):
        for system, version in (("Linux", "Fedora 43, GNOME, Wayland"), ("Linux", "EndeavourOS, KDE, Wayland"), ("Linux", "Rocky 10, GNOME, X11"), ("Windows", "11"), ("Windows", "Win 11"), ("Windows", "Windows Server 2025"), ("macOS", "26.1")):
            body = f"### App version\n\n0.9.0\n\n### Operating system\n\n{system}\n\n### Operating system version\n\n{version}\n"
            self.assertEqual(decide("Bug: the window never opens", body, [], False).missing, [], f"{system} {version}")

    def test_linux_without_details_needs_info(self):
        decision = decide("Bug: the window never opens", ONLY_LINUX, [], False)
        self.assertEqual(decision.missing, ["app", "distro", "desktop", "wm"])
        self.assertIn(LABEL_NEEDS_INFO, decision.add)
        self.assertIn("platform: linux", decision.add)
        self.assertTrue(decision.comment.startswith(COMMENT_MARKER))
        self.assertIn("App version", decision.comment)
        self.assertNotIn("Windows 11", decision.comment.split("Please add:", 1)[1].split("Distribution")[0])

    def test_a_maintainer_bug_needs_no_info(self):
        decision = decide("Bug: the window never opens", ONLY_LINUX, [], False, maintainer=True)
        self.assertEqual(decision.missing, [])
        self.assertNotIn(LABEL_NEEDS_INFO, decision.add)
        self.assertIn("platform: linux", decision.add)

    def test_a_maintainer_edit_drops_the_old_request(self):
        decision = decide(
            "Bug: the window never opens", ONLY_LINUX, [LABEL_NEEDS_INFO], False,
            opened=False, asked=True, maintainer=True,
        )
        self.assertIn(LABEL_NEEDS_INFO, decision.remove)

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
        self.assertIn("version: 0.9", decision.add)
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

    def test_rolling_distro_needs_no_version(self):
        for name in ("Arch Linux", "CachyOS", "Manjaro", "Omarchy"):
            with self.subTest(name):
                decision = decide("Bug: calls drop", LINUX_BUG.replace("Ubuntu 26.04", name), [], False)
                self.assertEqual(decision.missing, [])

    def test_window_manager_needs_no_desktop(self):
        for system in ("Fedora 43, Hyprland", "Ubuntu 26.04, i3, X11"):
            with self.subTest(system):
                decision = decide("Bug: calls drop", LINUX_BUG.replace("Ubuntu 26.04, GNOME, Wayland", system), [], False)
                self.assertEqual(decision.missing, [])

    def test_client_block_from_help(self):
        body = "### Operating system\n\nLinux\n\n### Client data\n\n- Version: 0.9.0\n- OS: Fedora 43\n- Desktop: gnome\n- Session: x11\n"
        decision = decide("Bug: calls drop", body, [], False)
        self.assertEqual(decision.missing, [])
        self.assertLessEqual({"desktop: gnome", "wm: x11", "version: 0.9"}, labels_of(decision))

    def test_os_version_outside_the_form_field(self):
        for system, text in (
            ("Windows", "I use Windows 11 24H2"),
            ("macOS", "On macOS Sequoia 15.2, M3"),
            ("macOS", "macOS (27.3, Apple M4)"),
        ):
            with self.subTest(text):
                body = f"### App version\n\n0.9.0\n\n### What happened\n\n{text}\n\n### Operating system\n\n{system}\n"
                self.assertEqual(decide("Bug: calls drop", body, [], False).missing, [])

    def test_os_heading_and_prose_name_the_platform(self):
        for body in ("### OS\n\nWindows 11\n", "Windows 11, latest release.\n"):
            with self.subTest(body):
                decision = decide("Bug: calls drop", body, [], False)
                self.assertIn("platform: windows", decision.add)
                self.assertEqual(decision.missing, ["app"])

    def test_windows_aside_in_a_linux_report(self):
        for aside in ("Works on Windows 11.", "Not on Windows."):
            with self.subTest(aside):
                self.assertNotIn("platform: windows", decide("Bug: calls drop", LINUX_BUG + aside, [], False).add)

    def test_cpu_arch_is_not_the_distro(self):
        decision = decide("Bug: calls drop", LINUX_BUG.replace("Ubuntu 26.04", "Fedora 43 (arch x86_64)"), [], False)
        self.assertNotIn("distro: arch", decision.add)

    def test_app_version_forms(self):
        for text, version in (
            ("## App version\n\nRusty Teams 0.9.0\n", "0.9.0"),
            ("Version 0.9.0, Windows 11", "0.9.0"),
            ("## App version\n\n1.0.0\n", "1.0.0"),
            ("Windows build 10.0.26100", None),
            ("Firefox 128.0.1", None),
        ):
            with self.subTest(text):
                self.assertEqual(triage.app_version(text), version)

    def test_long_bodies_stay_fast(self):
        for body in (
            "Operating system" + "\n" * 60000,
            "App version" + "\n" * 60000,
            "App version" + " " * 60000,
            "Version:" + " " * 60000,
            " " * 60000,
            "like " * 12000,
            "ubuntu " * 9000,
            "ubuntu a" + " " * 60000,
            "macOS " * 10000,
            "#" * 60000,
            "1.1.1" * 12000,
            "```\n" * 15000,
            "`crates/" * 8000,
            "https://github.com/a/b/blob/" * 2000,
        ):
            with self.subTest(body[:12]):
                start = time.monotonic()
                decide("Bug: x", body, [], False)
                self.assertLess(time.monotonic() - start, 2)

    def test_replaces_an_old_version_label(self):
        decision = decide("Bug: calls drop", LINUX_BUG, ["version: 0.8"], False)
        self.assertIn("version: 0.9", decision.add)
        self.assertEqual(decision.remove, ["version: 0.8"])

    def test_patch_releases_share_the_minor_label(self):
        decision = decide("Bug: calls drop", LINUX_BUG.replace("0.9.0", "0.9.3"), ["version: 0.9"], False, opened=False)
        self.assertEqual((decision.add, decision.remove), ([], []))

    def test_replaces_an_old_patch_label(self):
        decision = decide("Bug: calls drop", LINUX_BUG, ["version: 0.9.0"], False, opened=False)
        self.assertEqual((decision.add, decision.remove), (["version: 0.9"], ["version: 0.9.0"]))

    def test_complete_report_clears_needs_info_and_keeps_accepted(self):
        labels = ["status: needs info", "status: accepted"]
        decision = decide("Bug: chat message fails to send", LINUX_BUG, labels, False, opened=False, current_type="Bug", asked=True)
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


class IssueKindTests(unittest.TestCase):
    def test_unclear_titles_have_no_type(self):
        for title in (
            "How do I use two accounts?",
            "Docs: README wrong path",
            "Calls drop when camera starts",
            "Messages are not marked read",
            "Why does the app crash on startup",
            "Fixed layout for the sidebar",
            "[Question] search fails",
            "docs: search doesn't explain x",
            "I want the app to never sleep",
            "Add crash reporting",
        ):
            with self.subTest(title):
                self.assertIsNone(issue_kind(title))

    def test_clear_titles_have_a_type(self):
        for title, kind in (
            ("Bug: why does search fail?", "Bug"),
            ("[Bug] calls drop", "Bug"),
            ("feat(sidebar): sort a section", "Feature"),
            ("[Feature] pin a message", "Feature"),
            ("Feature: never show popups", "Feature"),
        ):
            with self.subTest(title):
                self.assertEqual(issue_kind(title), kind)

    def test_unclear_title_keeps_kind_labels(self):
        decision = decide("Calls drop when camera starts", LINUX_BUG, ["bug", "enhancement"], False)
        self.assertIsNone(decision.issue_type)
        self.assertEqual(decision.remove, [])

    def test_bug_form_without_a_clear_title_still_asks(self):
        decision = decide("Calls drop when camera starts", ONLY_LINUX, ["bug"], False)
        self.assertIn(LABEL_NEEDS_INFO, decision.add)

    def test_existing_type_is_kept(self):
        decision = decide("Bug: pin a message", LINUX_BUG, ["bug"], False, current_type="Feature")
        self.assertIsNone(decision.issue_type)
        self.assertEqual(decision.remove, [])
        self.assertEqual(decision.missing, [])


class EditTests(unittest.TestCase):
    def test_edit_does_not_restore_type_area_or_platform(self):
        labels = ["bug", "enhancement", "priority: P3", "version: 0.9"]
        decision = decide("Bug: chat message fails to send", LINUX_BUG, labels, False, opened=False)
        self.assertEqual((decision.issue_type, decision.add, decision.remove), (None, [], []))

    def test_edit_updates_the_version(self):
        decision = decide("Bug: calls drop", LINUX_BUG, ["version: 0.8"], False, opened=False, current_type="Bug")
        self.assertEqual(decision.add, ["version: 0.9"])
        self.assertEqual(decision.remove, ["version: 0.8"])

    def test_edit_keeps_a_needs_info_label_a_maintainer_set(self):
        decision = decide("Bug: calls drop", LINUX_BUG, [LABEL_NEEDS_INFO], False, opened=False, current_type="Bug")
        self.assertNotIn(LABEL_NEEDS_INFO, decision.remove)

    def test_edit_does_not_start_a_request(self):
        decision = decide("Bug: calls drop", ONLY_LINUX, ["status: accepted"], False, opened=False, current_type="Bug")
        self.assertEqual((decision.add, decision.missing), ([], []))

    def test_edit_does_not_restore_a_removed_needs_info(self):
        decision = decide("Bug: calls drop", ONLY_LINUX, [], False, opened=False, current_type="Bug", asked=True)
        self.assertEqual(decision.add, [])
        self.assertEqual(decision.missing, ["app", "distro", "desktop", "wm"])

    def test_rerun_of_opened_clears_a_finished_request(self):
        decision = decide("Bug: calls drop", LINUX_BUG, [LABEL_NEEDS_INFO], False, current_type="Bug", asked=True)
        self.assertEqual(decision.remove, [LABEL_NEEDS_INFO])

    def test_request_ends_when_a_maintainer_says_feature(self):
        decision = decide("Bug: calls drop", ONLY_LINUX, [LABEL_NEEDS_INFO], False, opened=False, current_type="Feature", asked=True)
        self.assertEqual(decision.missing, [])
        self.assertEqual(decision.remove, [LABEL_NEEDS_INFO])


class EditedTextTests(unittest.TestCase):
    TITLE = "Bug: calls drop"

    def edit(self, before, after, labels, title=TITLE, old_title=TITLE):
        decision = decide(title, after, labels, False, opened=False, current_type="Bug", previous=(old_title, before))
        return decision.add, decision.remove

    def test_added_details_add_their_labels(self):
        self.assertEqual(
            self.edit(ONLY_LINUX, LINUX_BUG, ["area: calls", "platform: linux"]),
            (["distro: ubuntu", "desktop: gnome", "wm: wayland", "version: 0.9"], []),
        )

    def test_a_corrected_system_replaces_the_old_labels(self):
        labels = ["version: 0.9", "platform: linux", "distro: ubuntu", "desktop: gnome", "wm: wayland"]
        fedora = LINUX_BUG.replace("Ubuntu 26.04", "Fedora 43")
        self.assertEqual(self.edit(LINUX_BUG, fedora, labels), (["distro: fedora"], ["distro: ubuntu"]))
        windows = LINUX_BUG.replace("Ubuntu 26.04, GNOME, Wayland", "Windows 11")
        self.assertEqual(self.edit(LINUX_BUG, windows, labels), (["platform: windows"], labels[1:]))

    def test_a_new_title_moves_the_area(self):
        title = "Bug: search is empty"
        self.assertEqual(self.edit("", "", ["area: calls"], title=title), (["area: search"], ["area: calls"]))

    def test_a_text_that_says_less_keeps_the_labels(self):
        labels = ["area: calls", "platform: linux", "distro: ubuntu", "desktop: gnome", "wm: wayland", "version: 0.9"]
        self.assertEqual(self.edit(LINUX_BUG, "", labels, title="Bug: it stops"), ([], []))

    def test_an_unrelated_edit_keeps_a_maintainers_correction(self):
        labels = ["area: chat", "platform: windows", "version: 0.9"]
        self.assertEqual(self.edit(LINUX_BUG, LINUX_BUG + "\nMore steps.\n", labels), ([], []))

    def test_text_before_an_edit(self):
        issue = {"title": "new", "body": None}
        self.assertEqual(triage.text_before_edit({"issue": issue, "changes": {"title": {"from": "old"}}}), ("old", ""))
        self.assertEqual(triage.text_before_edit({"issue": issue, "changes": {"body": {"from": "x"}}}), ("new", "x"))
        self.assertIsNone(triage.text_before_edit({"issue": issue, "changes": {}}))


class FoundInCodeTests(unittest.TestCase):
    CODE = "The list is cut in `crates/core/src/people.rs`.\n\n" + ONLY_LINUX

    def test_a_code_finding_needs_no_setup(self):
        decision = decide("Bug: the picker cuts the list", self.CODE, [], False)
        self.assertEqual(decision.missing, [])
        self.assertIn("platform: linux", decision.add)

    def test_line_ranges_and_links_count(self):
        for reference in (
            "`crates/core/src/people.rs:10`",
            "`crates/core/src/people.rs:10-20`",
            "`crates/core/src/people.rs#L10-L20`",
            "[here](https://github.com/danieldaeschle/rusty-teams/blob/main/crates/core/src/people.rs#L10)",
        ):
            with self.subTest(reference):
                self.assertTrue(triage.found_in_code(f"See {reference}."))

    def test_an_edit_ends_the_old_request(self):
        labels = [LABEL_NEEDS_INFO]
        decision = decide("Bug: the picker cuts the list", self.CODE, labels, False, opened=False, asked=True)
        self.assertEqual((decision.missing, decision.remove), ([], [LABEL_NEEDS_INFO]))

    def test_a_pasted_backtrace_still_needs_the_setup(self):
        for trace in ("panicked at crates/app/src/main.rs:12", "```\nat `crates/app/src/main.rs:12`\n```"):
            with self.subTest(trace):
                self.assertIn("desktop", decide("Bug: a crash", f"{trace}\n\n{ONLY_LINUX}", [], False).missing)


class KnownLabelTests(unittest.TestCase):
    def test_unknown_version_still_drops_the_old_label(self):
        decision = decide("Bug: calls drop", LINUX_BUG.replace("0.9.0", "0.10.2"), ["version: 0.9"], False, opened=False)
        self.assertEqual((decision.add, decision.remove), ([], ["version: 0.9"]))

    def test_unknown_version_adds_no_label_and_is_not_missing(self):
        body = LINUX_BUG.replace("0.9.0", "0.10.2-nightly.20261215")
        decision = decide("Bug: calls drop", body, [], False)
        self.assertFalse([label for label in decision.add if label.startswith("version:")])
        self.assertEqual(decision.missing, [])

    def test_unknown_session_adds_no_label_and_is_not_missing(self):
        body = LINUX_BUG.replace("Wayland", "Hyprland")
        decision = decide("Bug: calls drop", body, [], False)
        self.assertNotIn("wm: hyprland", decision.add)
        self.assertIn("wm: wayland", decision.add)
        self.assertEqual(decision.missing, [])


class PullRequestTests(unittest.TestCase):
    def test_fix_gets_area(self):
        decision = decide("fix(chat): a sent image no longer blinks", LINUX_BUG, [], True, ["crates/ui/conversation/src/views/conversation.rs"])
        self.assertIsNone(decision.issue_type)
        self.assertEqual(labels_of(decision), {"area: chat"})
        self.assertEqual(decision.missing, [])
        self.assertNotIn(LABEL_NEEDS_INFO, decision.add)

    def test_perf_gets_area_only(self):
        decision = decide("perf(sidebar): skip a layout pass", "", [], True)
        self.assertEqual(decision.add, ["area: chat"])

    def test_the_affects_line_decides_the_platform_labels(self):
        title = "fix(calls): a call has sound, not only on Linux"
        platforms = lambda decision: {label for label in decision.add if label.startswith("platform: ")}  # noqa: E731
        every = {"platform: linux", "platform: windows", "platform: macos"}
        for body, expected in (
            ("Affects: all", every),
            ("Affects: Windows", {"platform: windows"}),
            ("Affects: none", set()),
            ("", {"platform: linux"}),
        ):
            self.assertEqual(platforms(decide(title, body, [], True, ["crates/calling/src/loopback.rs"])), expected, body)

    def test_an_edited_affects_line_moves_the_platform_labels(self):
        title = "fix(calls): a call has sound again"
        decision = decide(
            title, "Affects: Windows, macOS", ["platform: linux", "platform: macos"], True, [], opened=False,
            previous=(title, "Affects: Linux, macOS"),
        )
        self.assertEqual(decision.add, ["platform: windows"])
        self.assertEqual(decision.remove, ["platform: linux"])

    def test_a_changed_affects_line_replaces_every_platform_label(self):
        title = "fix(calls): sound"
        every = ["platform: linux", "platform: windows", "platform: macos"]
        for old, new, labels, add, remove in (
            ("Affects: Linux, Windows 11", "Affects: Linux, Windows", every, [], ["platform: macos"]),
            ("", "Affects: Windows", ["platform: linux", "distro: fedora"], ["platform: windows"], ["platform: linux", "distro: fedora"]),
            ("Affects: Linux", "Affects: none", ["platform: linux"], [], ["platform: linux"]),
        ):
            decision = decide(title, new, labels, True, [], opened=False, previous=(title, old))
            self.assertEqual((decision.add, sorted(decision.remove)), (add, sorted(remove)), new)
        decision = decide(title, "", [], True, ["crates/calling/src/linux/a.rs"], opened=False, previous=(title, ""))
        self.assertEqual(decision.add, [])
        decision = decide(title, "Affects: Linux", [], True, ["crates/calling/src/linux/a.rs"], opened=False, previous=(title, ""))
        self.assertEqual(decision.add, ["platform: linux"])

    def test_an_edit_elsewhere_keeps_a_corrected_platform_label(self):
        decision = decide(
            "fix(calls): sound", "Affects: all\nmore", ["platform: linux"], True, [], opened=False,
            previous=("fix(calls): sound", "Affects: all"),
        )
        self.assertEqual((decision.add, decision.remove), ([], []))

    def test_the_text_before_a_pull_request_edit(self):
        event = {"changes": {"body": {"from": "old"}}, "pull_request": {"title": "fix: a", "body": "new"}}
        self.assertEqual(triage.text_before_edit(event), ("fix: a", "old"))

    def test_pull_request_gets_no_kind_label(self):
        self.assertEqual(decide("feat!: new settings file", "", [], True).add, [])
        self.assertEqual(decide("fix: sent image no longer blinks", "", [], True).add, [])
        self.assertEqual(decide("docs: describe the review gate", "", [], True).add, [])

    def test_x11_in_the_title(self):
        decision = decide("fix(calls): black screen on X11", "", [], True)
        self.assertEqual(
            labels_of(decision),
            {"area: calls", "platform: linux", "wm: x11"},
        )

    def test_arch_in_the_title(self):
        decision = decide("fix(sign-in): Arch login loop", "", [], True)
        self.assertIn("distro: arch", decision.add)
        self.assertIn("platform: linux", decision.add)
        self.assertNotIn("version: 0.9", decision.add)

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
        comments = [
            {"id": 9, "body": f"{COMMENT_MARKER}\nold", "user": {"type": "Bot"}},
            {"id": 10, "body": f"{COMMENT_MARKER}\nhuman", "user": {"type": "User"}},
        ]
        github = FakeGitHub()
        labels = [LABEL_NEEDS_INFO, "status: accepted"]
        decision = decide("Bug: chat message fails to send", LINUX_BUG, labels, False, opened=False, current_type="Bug", asked=True)
        apply(github, 12, "node", comments, decision)
        deleted = [url for method, url, _payload in github.calls if method == "DELETE"]
        self.assertEqual(deleted, ["/issues/12/labels/status%3A%20needs%20info", "/issues/comments/9"])
        self.assertNotIn("TYPE", [call[0] for call in github.calls])

    def test_still_missing_updates_the_bot_comment(self):
        github = FakeGitHub()
        comments = [{"id": 4, "body": f"{COMMENT_MARKER}\nold", "user": {"type": "Bot"}}]
        decision = decide("Bug: the window never opens", ONLY_LINUX, [], False, opened=False, current_type="Bug", asked=True)
        apply(github, 3, "node", comments, decision)
        self.assertEqual([(method, url) for method, url, _payload in github.calls], [("PATCH", "/issues/comments/4")])
        self.assertIn("Distribution and its version", github.calls[0][2]["body"])

    def test_opened_sets_type_and_labels_in_one_go(self):
        github = FakeGitHub()
        decision = decide("Bug: the window never opens", ONLY_LINUX, ["bug"], False)
        apply(github, 3, "node", [], decision)
        self.assertEqual(
            [(call[0], call[1]) for call in github.calls],
            [
                ("TYPE", "node"),
                ("POST", "/issues/3/comments"),
                ("POST", "/issues/3/labels"),
                ("DELETE", "/issues/3/labels/bug"),
            ],
        )

    def test_bug_label_stays_when_the_type_is_refused(self):
        github = FakeGitHub(type_works=False)
        apply(github, 3, "node", [], decide("Bug: the window never opens", ONLY_LINUX, ["bug"], False))
        self.assertNotIn("DELETE", [call[0] for call in github.calls])

    def test_refused_type_is_reported(self):
        github = triage.GitHub("owner/repo", "")
        github._types = {"Bug": "id"}
        github.request = lambda *_args: {"errors": [{"type": "FORBIDDEN"}]}
        self.assertFalse(github.set_issue_type("node", "Bug"))
        github.request = lambda *_args: {"data": {}}
        self.assertTrue(github.set_issue_type("node", "Bug"))


class FakeGitHub:
    def __init__(self, type_works=True):
        self.calls = []
        self.type_works = type_works

    def set_issue_type(self, node_id, name):
        self.calls.append(("TYPE", node_id, name))
        return self.type_works

    def request(self, method, url, payload=None):
        self.calls.append((method, url, payload))
        return None


if __name__ == "__main__":
    unittest.main()
