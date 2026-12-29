import unittest
from pathlib import Path
from unittest.mock import ANY, patch

import pr_gate
from pr_gate import LABEL_ACCEPTED, LABEL_NO_VISUAL, ChangedFile, PullRequest, check, linked_issue_numbers, parse_sections

GOOD_BODY = """## Summary

A sent image no longer blinks after sending.
Affects: all

## Problem

<!-- template hint -->
After sending an image the bubble shows empty for 200 ms and then the image again.
Expected: the image stays visible the whole time.

## AI model

Claude Code, Opus 5.5

## Tests

Ran: `cargo test -p app image_cache`.
Tested: 0.6.1 on Linux (Fedora 43).
Not run: Windows.

## Review

- `/code-review medium`: 1 finding, fixed
- fresh agent session: no findings
"""

BACKEND_FILE = ChangedFile("crates/chatsvc/src/window.rs", 20, 5)
UI_FILE = ChangedFile("crates/ui/conversation/src/views/conversation.rs", 10, 2)


def make(title="fix(chat): a sent image no longer blinks", body=GOOD_BODY, files=None, labels=None, issue_labels=None):
    return PullRequest(title, body, labels or [], files if files is not None else [BACKEND_FILE], issue_labels or {})


def missing_keys(pull_request):
    return [item.split("**")[1] for item in check(pull_request)]


@patch.dict("os.environ", GITHUB_REPOSITORY=pr_gate.DEFAULT_REPOSITORY)
class DryRunTests(unittest.TestCase):
    def test_uses_pull_number_even_when_the_link_ends_in_another_number(self):
        url = "https://github.com/danieldaeschle/rusty-teams/pull/42"
        for value in ("42", "#42", url, url + "/", url + "#issuecomment-987", url + "/files?diff=split#r123"):
            with self.subTest(value=value), patch("sys.argv", ["pr_gate.py", "--dry-run", value]), patch.object(
                pr_gate, "dry_run", return_value=0
            ) as dry_run:
                self.assertEqual(pr_gate.main(), 0)
                dry_run.assert_called_once_with(ANY, 42)

    def test_rejects_unrelated_links_before_loading_a_pull_request(self):
        for value in ("typo42", "https://github.com/danieldaeschle/rusty-teams/issues/42", "https://github.com/a/b/pull/42"):
            with self.subTest(value=value), patch("sys.argv", ["pr_gate.py", "--dry-run", value]), patch.object(
                pr_gate, "dry_run"
            ) as dry_run, patch("sys.stderr"):
                self.assertEqual(pr_gate.main(), 2)
                dry_run.assert_not_called()


class SectionTests(unittest.TestCase):
    def test_comments_do_not_count_as_content(self):
        sections = parse_sections("## Summary\n<!-- what and why -->\n## AI model\nNone")
        self.assertEqual(sections["summary"], "")
        self.assertEqual(sections["ai model"], "None")

    def test_test_plan_counts_as_tests(self):
        self.assertEqual(check(make(body=GOOD_BODY.replace("## Tests", "## Test plan"))), [])

    def test_collapsed_sections_count(self):
        body = (
            "### Summary\n\nA sent image no longer blinks.\n\n---\n\n"
            "<details><summary><h3>Review</h3></summary>\n\n- first review\n- second review\n\n</details>\n\n"
            "<details><summary>AI model</summary>\n\nNone\n\n</details>\n"
        )
        sections = parse_sections(body)
        self.assertEqual(sections["summary"], "A sent image no longer blinks.")
        self.assertEqual(sections["review"], "- first review\n- second review")
        self.assertEqual(sections["ai model"], "None")

    def test_nested_details_and_subheadings_stay_in_their_section(self):
        body = (
            "<details><summary><h3>Tests</h3></summary>\n\n### Linux\n- [ ] Windows not run\n"
            "<details><summary>Output</summary>\n\nok\n\n</details>\n\n</details>\n"
        )
        self.assertEqual(parse_sections(body)["tests"], "### Linux\n- [ ] Windows not run\n<details><summary>Output</summary>\n\nok")

    def test_untouched_template_is_empty(self):
        template = (Path(__file__).resolve().parents[1] / "pull_request_template.md").read_text()
        sections = parse_sections(template)
        for name in ("summary", "review", "tests", "problem", "ai model"):
            self.assertEqual(sections[name], "", name)

    def test_any_issue_reference_counts(self):
        self.assertEqual(linked_issue_numbers("Closes #12, part of #3, see #99"), [3, 12, 99])
        self.assertEqual(linked_issue_numbers("<!-- Closes #123 -->"), [])
        self.assertEqual(linked_issue_numbers("Refs https://github.com/danieldaeschle/rusty-teams/issues/42"), [42])
        self.assertEqual(linked_issue_numbers("Refs https://github.com/new-owner/rusty-teams/issues/43"), [43])
        self.assertEqual(linked_issue_numbers("it&#39;s https://example.com/page#5 a/#6"), [])


class GateTests(unittest.TestCase):
    def test_good_pr_passes(self):
        self.assertEqual(check(make()), [])

    def test_bad_title(self):
        self.assertIn("Title", missing_keys(make(title="Bound audio capture lifetime")))

    def test_untouched_template_fails_every_section(self):
        template = "## Summary\n<!-- x -->\n## AI model\n<!-- x -->\n## Review\n<!-- x -->"
        keys = missing_keys(make(body=template))
        for name in ("Summary", "AI model", "Tests", "Review", "Problem"):
            self.assertIn(name, keys)

    def test_issue_link_replaces_problem(self):
        body = GOOD_BODY.replace("## Problem", "Part of #5\n\n## Notes")
        self.assertEqual(check(make(body=body, issue_labels={5: []})), [])

    def test_pull_request_reference_does_not_replace_problem(self):
        body = GOOD_BODY.replace("## Problem", "Builds on #5\n\n## Notes")
        self.assertIn("Problem", missing_keys(make(body=body)))

    def test_feature_needs_accepted_issue(self):
        title = "feat(chat): pin a message"
        self.assertIn("Issue first", missing_keys(make(title=title)))
        body = GOOD_BODY + "\nPart of #7\n"
        self.assertIn("Issue first", missing_keys(make(title=title, body=body, issue_labels={7: ["enhancement"]})))
        self.assertEqual(check(make(title=title, body=body, issue_labels={7: [LABEL_ACCEPTED]})), [])

    def test_large_fix_needs_no_issue(self):
        large = [ChangedFile("crates/chatsvc/src/window.rs", 3500, 1000)]
        self.assertEqual(check(make(files=large)), [])

    def test_ui_change_needs_screenshot(self):
        self.assertIn("Screenshot", missing_keys(make(files=[UI_FILE])))
        with_image = GOOD_BODY + "\n## Screenshot\n\n![chat](https://github.com/user-attachments/assets/abc)\n"
        self.assertEqual(check(make(body=with_image, files=[UI_FILE])), [])

    def test_agent_forms_toasts_and_ui_kit_count_as_ui_code(self):
        for path in (
            "crates/ui/agents/src/agents/settings_forms.rs",
            "crates/ui/notify/src/notify/toast.rs",
            "crates/ui/ui-kit/src/channel_tabs.rs",
            "crates/ui/cards/src/views/adaptive_card.rs",
            "crates/ui/viewers/src/views/image_viewer.rs",
            "crates/ui/widgets/src/views/avatar.rs",
            "crates/ui/settings/src/settings/general.rs",
            "crates/app/src/views/shell.rs",
        ):
            self.assertIn("Screenshot", missing_keys(make(files=[ChangedFile(path, 10, 2)])), path)

    def test_engine_code_needs_no_screenshot(self):
        for path in (
            "crates/core/src/engine.rs",
            "crates/ui/agents-state/src/agents/runs/wakeups.rs",
            "crates/ui/notify/src/notify/center.rs",
        ):
            self.assertNotIn("Screenshot", missing_keys(make(files=[ChangedFile(path, 10, 2)])), path)

    def test_ui_change_without_visible_change(self):
        ticked = GOOD_BODY + "\n## Screenshot\n\n- [x] No visible change: only the cache key moved\n"
        self.assertEqual(check(make(body=ticked, files=[UI_FILE])), [])
        self.assertEqual(check(make(files=[UI_FILE], labels=[LABEL_NO_VISUAL])), [])

    def test_tests_need_app_version_and_os(self):
        body = GOOD_BODY.replace("Tested: 0.6.1 on Linux (Fedora 43).\n", "")
        self.assertIn("Tests", missing_keys(make(body=body)))
        self.assertEqual(check(make(body=GOOD_BODY.replace("0.6.1", "0.6.1-joe.11"))), [])
        self.assertEqual(check(make(body=GOOD_BODY.replace("0.6.1 on Linux (Fedora 43)", "nightly on macOS 26"))), [])
        self.assertIn("Tests", missing_keys(make(body=GOOD_BODY.replace("Tested: 0.6.1 on Linux (Fedora 43).", "Not run: Windows."))))

    def gate_on(self, where):
        return check(make(body=GOOD_BODY.replace("0.6.1 on Linux (Fedora 43)", f"0.6.1 on {where}")))

    def test_tested_line_accepts_a_distribution_name(self):
        for system in ("Ubuntu 24.04", "Fedora 41", "Arch Linux", "Manjaro", "openSUSE Tumbleweed", "mac  OS 15"):
            self.assertEqual(self.gate_on(system), [], system)
        self.assertTrue(any(item.startswith("**Tests**") for item in self.gate_on("my laptop")))

    def test_tested_line_accepts_the_app_name_and_a_note_after_the_version(self):
        def gate(line):
            return missing_keys(make(body=GOOD_BODY.replace("Tested: 0.6.1 on Linux (Fedora 43).", line)))

        for line in (
            "Tested: 0.11.0 (main at 4b62ce13 plus this fix) on Linux (Fedora 43)",
            "Tested: Rusty Teams 0.11.0 on Windows 11 x64",
            "Tested: Rusty Teams 0.11.0 Windows 11 AMD64",
        ):
            self.assertNotIn("Tests", gate(line), line)
        for line in (
            "Tested: 0.11.0 (on Linux)",
            "Tested: 0.11.0, not on Windows",
            "Tested: Rusty Teams on Linux",
            "Tested: 0.11.0\n\nLinux: not run",
        ):
            self.assertIn("Tests", gate(line), line)

    def test_tested_line_does_not_read_an_architecture_as_a_system(self):
        # Without a distribution name, "arch" on its own is the CPU architecture.
        for excuse in ("arch arm64 only; I have no Linux machine", "arch-specific paths by reading"):
            complaints = [item for item in self.gate_on(excuse) if item.startswith("**Tests**")]
            self.assertEqual(len(complaints), 1, f"{excuse}: {self.gate_on(excuse)}")

    def test_the_system_needs_its_version(self):
        for system in ("Linux (Fedora 43)", "Kubuntu 25.10", "Windows 11", "macOS 26", "**Fedora 43**"):
            self.assertEqual(self.gate_on(system), [], system)
        for system in ("Linux", "Windows x64", "macOS", "Linux\n\nFedora 43 was not tested", "macOS\n\n12 tests passed"):
            self.assertTrue(any(item.startswith("**Tests**") for item in self.gate_on(system)), system)

    def test_marks_around_the_tested_line_do_not_matter(self):
        for line in ("**Tested:** 0.6.1 on Fedora 43", "Tested: `nightly` on `Linux (Fedora 43)`"):
            self.assertEqual(check(make(body=GOOD_BODY.replace("Tested: 0.6.1 on Linux (Fedora 43).", line))), [], line)
        self.assertIn("Tests", missing_keys(make(body=GOOD_BODY.replace("Tested: 0.6.1", "Not tested: 0.6.1"))))

    def test_prs_opened_before_the_system_version_rule_keep_the_old_one(self):
        pull_request = make(body=GOOD_BODY.replace("Linux (Fedora 43)", "Linux"))
        pull_request.created_at = "2026-12-23T12:00:00Z"
        self.assertEqual(check(pull_request), [])
        pull_request.created_at = "2026-12-24T00:00:00Z"
        self.assertIn("Tests", missing_keys(pull_request))

    def test_the_untouched_template_line_does_not_count(self):
        template = (Path(__file__).parents[1] / "pull_request_template.md").read_text(encoding="utf-8")
        self.assertIn(f"\n{pr_gate.TESTED_PLACEHOLDER}\n", template)
        self.assertEqual(parse_sections(template)["tests"], "")
        self.assertIn(f"\n{pr_gate.AFFECTS_PLACEHOLDER}\n", template)
        self.assertNotIn("Affects", parse_sections(template)["summary"])
        body = GOOD_BODY.replace("Tested: 0.6.1 on Linux (Fedora 43).", pr_gate.TESTED_PLACEHOLDER)
        self.assertIn("Tests", missing_keys(make(body=body)))

    def test_an_app_change_says_which_systems_it_affects(self):
        for line in ("", "Affects: PLATFORMS", "Affects: not Linux", "<!-- Affects: all -->"):
            body = GOOD_BODY.replace("Affects: all", line)
            self.assertIn("Affects", missing_keys(make(body=body)), line)
            self.assertEqual(check(make(body=body, files=[ChangedFile("CONTRIBUTING.md", 1, 1)])), [], line)
        old = make(body=GOOD_BODY.replace("Affects: all", ""))
        old.created_at = "2026-12-23T12:00:00Z"
        self.assertEqual(check(old), [])

    def test_a_refactor_may_affect_no_system(self):
        self.assertEqual(check(make(body=GOOD_BODY.replace("Affects: all", "Affects: none"))), [])

    def test_the_affects_line_is_no_summary(self):
        for line in ("Affects: all", "**Affects:** Linux"):
            body = GOOD_BODY.replace("A sent image no longer blinks after sending.\nAffects: all", line)
            self.assertEqual(missing_keys(make(body=body)), ["Summary"], line)

    def test_older_prs_read_their_own_rule_in_the_comment(self):
        old = make(body=GOOD_BODY.replace("Tested: 0.6.1 on Linux (Fedora 43).", ""))
        old.created_at = "2026-12-10T12:00:00Z"
        self.assertNotIn("distribution", " ".join(check(old)))

    def test_docs_and_ci_skip_the_tested_line(self):
        body = GOOD_BODY.replace("Tested: 0.6.1 on Linux (Fedora 43).\n", "")
        for path in ("docs/macos-smoke.md", ".github/scripts/pr_gate.py", "CONTRIBUTING.md"):
            self.assertEqual(check(make(body=body, files=[ChangedFile(path, 1, 1)])), [], path)

    def test_prs_opened_before_the_cutoff_skip_the_tested_line(self):
        body = GOOD_BODY.replace("Tested: 0.6.1 on Linux (Fedora 43).\n", "")
        old = make(body=body)
        old.created_at = "2026-11-29T12:00:00Z"
        self.assertEqual(check(old), [])
        opened = make(body=body)
        opened.created_at = "2026-11-30T00:00:00Z"
        self.assertIn("Tests", missing_keys(opened))
        broken = make(body=body)
        broken.created_at = "yesterday"
        self.assertIn("Tests", missing_keys(broken))

    def test_windows_code_needs_windows_note(self):
        windows_file = ChangedFile("crates/calling/src/device.rs", 5, 1, "@@\n+#[cfg(windows)]\n+fn open() {}")
        body = GOOD_BODY.replace("Not run: Windows.", "")
        self.assertIn("Tests", missing_keys(make(body=body, files=[windows_file])))
        self.assertEqual(check(make(files=[windows_file])), [])

    def test_windows_platform_conditions_need_windows_note(self):
        body = GOOD_BODY.replace("Not run: Windows.", "")
        for line in (
            '+#[cfg(all(windows, feature = "x"))]',
            '+#[cfg(all(feature = "x", target_os = "windows"))]',
            '+#![cfg_attr(\n+    all(not(debug_assertions), target_os = "windows"),',
            '+#[cfg(target_os = "windows")]',
            '+#[cfg_attr(target_os = "windows", allow(dead_code))]',
            '+if cfg!(target_os = "windows") {',
            "+#[cfg( all ( windows , not(test) ) )]",
            '+#[cfg(any(windows, target_os = "macos"))]',
            '+#[cfg(any(target_os = "macos", windows))]',
            '+#[cfg(any(windows,target_os="linux"))]',
            '+    #[cfg ( any ( target_os="linux" , windows , ) )]',
            '+#[cfg(any(target_os = "windows", target_os = "linux"))]',
            '+#[cfg(any(\n+    target_os = "linux",\n+    windows,\n+    target_os = "macos",\n+))]',
            ' #[cfg_attr(\n     // A comment before the predicate.\n+    target_os = "windows",\n     allow(dead_code)\n )]',
            '+#[cfg(all(not(any(test, feature = "x")), target_os = "windows"))]',
            '+#[cfg(any(all(windows, feature = "a"), all(target_os = "windows", feature = "b")))]',
            '+#[cfg(any(target_os = "windows",))]',
            '+const QUOTE: char = \'"\';\n+#[cfg(windows)]\n+const NAME: &str = "example";',
            "+fn borrow<'a>(s: &'a str) {}\n+#[cfg(windows)]",
        ):
            with self.subTest(line=line):
                changed = ChangedFile("crates/app/src/main.rs", 1, 0, line)
                self.assertEqual(
                    missing_keys(make(body=body, files=[changed])), ["Tests"]
                )

    def test_cargo_target_conditions_need_windows_note(self):
        body = GOOD_BODY.replace("Not run: Windows.", "")
        for line in (
            '+[target."cfg(windows)".dependencies]',
            "+[target.'cfg(windows)'.dependencies]",
            '+[ "target" . "cfg(windows)" . dependencies ]',
        ):
            with self.subTest(line=line):
                changed = ChangedFile("crates/app/Cargo.toml", 1, 0, line)
                self.assertEqual(missing_keys(make(body=body, files=[changed])), ["Tests"])
        config = ChangedFile(".cargo/config.toml", 1, 0, '+[target."cfg(windows)"]')
        docs = ChangedFile("README.md", 1, 0, "+Example: `cfg(windows)`")
        self.assertIn("Tests", missing_keys(make(body=body, files=[config])))
        self.assertEqual(check(make(body=body, files=[docs])), [])
        changed = ChangedFile(
            "crates/app/src/main.rs", 3, 0, '+const RAW: &str = r#"\n+[target."cfg(windows)".dependencies]\n+"#;',
        )
        self.assertEqual(check(make(body=body, files=[changed])), [])

    def test_other_conditions_do_not_need_windows_note(self):
        body = GOOD_BODY.replace("Not run: Windows.", "")
        for line in (
            "+#[cfg(any(windows, test))]",
            "+#[cfg(any(test, windows))]",
            '+#[cfg(any(windows, target_os = "linux", test))]',
            '+#[cfg(any(target_os = "macos", target_os = "linux"))]',
            '+#[cfg(any(feature = "x", windows))]',
            '+#[cfg(any(test, target_os = "windows"))]',
            '+#[cfg(all(any(windows, target_os = "linux"), not(windows)))]',
            '+#[cfg(all(any(windows, target_os = "linux"), target_os = "linux"))]',
            '+const EXAMPLE: &str = "cfg(windows)";',
            '+const RAW: &str = r#"\" cfg(windows) \""#;',
            '+/* outer /* inner */ #[cfg(windows)] */',
            "+#[cfg(not(windows))]",
            '+#[cfg(all(test, not(target_os = "windows")))]',
            '+#[cfg(not(all(test, target_os = "windows")))]',
            '+#[cfg(not( target_os="windows" ))]',
            '+#[cfg(not(any(target_os = "windows", target_os = "macos")))]',
            "+#[cfg(windows_extra)]",
            '-#[cfg(any(windows, target_os = "macos"))]',
            " #[cfg(windows)]",
        ):
            with self.subTest(line=line):
                changed = ChangedFile("crates/app/src/main.rs", 1, 0, line)
                self.assertEqual(check(make(body=body, files=[changed])), [])

    def test_deep_cfg_does_not_stop_the_gate(self):
        body = GOOD_BODY.replace("Not run: Windows.", "")
        nested = "not(" * 1_200 + "windows" + ")" * 1_200
        line = f"+#[cfg(all({nested}, windows))]"
        changed = ChangedFile("crates/app/src/main.rs", 1, 0, line)
        self.assertIn("Tests", missing_keys(make(body=body, files=[changed])))

    def test_gpui_window_file_is_not_windows_code(self):
        body = GOOD_BODY.replace("Not run: Windows.", "")
        self.assertEqual(check(make(body=body, files=[ChangedFile("crates/chatsvc/src/window.rs", 1, 1)])), [])

    def test_single_review_line_is_not_enough(self):
        body = GOOD_BODY.replace("- fresh agent session: no findings\n", "")
        self.assertIn("Review", missing_keys(make(body=body)))

    def test_planning_folder_and_vendor(self):
        files = [BACKEND_FILE, ChangedFile("openspec/changes/x.md", 10, 0), ChangedFile("vendor/gpui/src/a.rs", 1, 1)]
        self.assertEqual(missing_keys(make(files=files)), ["Scope", "Scope"])


class DocumentationTests(unittest.TestCase):
    """AGENTS.md and CONTRIBUTING.md repeat the gate's rules; they must name the same values."""

    repository_root = Path(__file__).resolve().parents[2]

    def assert_mentions(self, file_name, *expected):
        text = (self.repository_root / file_name).read_text()
        for value in expected:
            self.assertIn(value, text, f"{file_name} does not mention {value!r}")

    def shared_values(self):
        return (
            pr_gate.LABEL_ACCEPTED,
            pr_gate.LABEL_NO_VISUAL,
            pr_gate.LABEL_SKIP,
            *(f"`{folder}/`" for folder in pr_gate.PLANNING_FOLDERS),
        )

    def test_agents_matches_gate(self):
        self.assert_mentions(
            "AGENTS.md",
            *self.shared_values(),
            f"at least {pr_gate.MIN_PROBLEM_CHARACTERS} characters",
            *(f"{directory}/`" for directory in pr_gate.UI_DIRECTORIES),
            *(f"`## {name}`" for name in pr_gate.REQUIRED_SECTIONS),
            pr_gate.TESTED_EXAMPLE,
            pr_gate.AFFECTS_EXAMPLE,
        )

    def test_contributing_matches_gate(self):
        self.assert_mentions("CONTRIBUTING.md", *self.shared_values(), pr_gate.TESTED_EXAMPLE, pr_gate.AFFECTS_EXAMPLE)



class FakeGitHub:
    def __init__(self, responses=None):
        self.calls = []
        self.responses = responses or {}

    def request(self, method, path, payload=None):
        self.calls.append((method, path, payload))
        return self.responses.get(path)

    def paged(self, url):
        return self.responses.get(url, [])


class LabelTests(unittest.TestCase):
    def test_a_failing_gate_replaces_needs_review_with_needs_info(self):
        github = FakeGitHub()
        pr_gate.update_labels(github, 5, [pr_gate.LABEL_NEEDS_REVIEW], ready=False)
        self.assertEqual(
            github.calls,
            [
                ("DELETE", "/issues/5/labels/status%3A%20needs%20review", None),
                ("POST", "/issues/5/labels", {"labels": [pr_gate.LABEL_NEEDS_INFO]}),
            ],
        )

    def test_a_passing_gate_replaces_needs_info_with_needs_review(self):
        github = FakeGitHub()
        pr_gate.update_labels(github, 5, [pr_gate.LABEL_NEEDS_INFO], ready=True)
        self.assertEqual(
            github.calls,
            [
                ("DELETE", "/issues/5/labels/status%3A%20needs%20info", None),
                ("POST", "/issues/5/labels", {"labels": [pr_gate.LABEL_NEEDS_REVIEW]}),
            ],
        )


class AuthorTests(unittest.TestCase):
    COMMENTS = "/issues/7/comments"

    def comments(self, *comments):
        return FakeGitHub({self.COMMENTS: list(comments)})

    def test_a_comment_with_no_author_does_not_stop_the_search(self):
        github = self.comments({"id": 1, "body": f"> {pr_gate.COMMENT_MARKER}\nquoting the gate", "user": None})
        pr_gate.upsert_comment(github, 7, "fresh")
        self.assertEqual(github.calls, [("POST", self.COMMENTS, {"body": "fresh"})])

    def test_the_gate_still_edits_its_own_comment(self):
        github = self.comments({"id": 1, "body": f"{pr_gate.COMMENT_MARKER}\nold", "user": {"type": "Bot"}})
        pr_gate.upsert_comment(github, 7, "new")
        self.assertEqual(github.calls, [("PATCH", "/issues/comments/1", {"body": "new"})])

    def test_an_author_that_is_not_sent_is_not_exempt(self):
        self.assertFalse(pr_gate.is_exempt({"user": None, "author_association": "CONTRIBUTOR"}, []))

    def test_a_bot_author_is_still_exempt(self):
        self.assertTrue(pr_gate.is_exempt({"user": {"type": "Bot"}}, []))
        self.assertFalse(pr_gate.is_exempt({"user": {"type": "User"}}, []))


class RerunTests(unittest.TestCase):
    RUNS_PATH = "/actions/workflows/pr-gate.yml/runs?head_sha=abc&event=pull_request_target&per_page=20"
    PULL = {"number": 5, "head": {"sha": "abc"}}

    def runs(self, *runs):
        return FakeGitHub({self.RUNS_PATH: {"workflow_runs": list(runs)}})

    def test_the_latest_failed_run_is_run_again(self):
        github = self.runs(
            {"id": 1, "created_at": "2026-11-25T10:04:38Z", "conclusion": "failure"},
            {"id": 2, "created_at": "2026-11-25T10:05:01Z", "conclusion": "failure"},
        )
        pr_gate.rerun_failed_gate(github, self.PULL)
        self.assertEqual(github.calls[-1], ("POST", "/actions/runs/2/rerun", None))

    def test_a_passing_latest_run_is_left_alone(self):
        github = self.runs(
            {"id": 1, "created_at": "2026-11-25T10:04:38Z", "conclusion": "failure"},
            {"id": 2, "created_at": "2026-11-25T10:05:01Z", "conclusion": "success"},
        )
        pr_gate.rerun_failed_gate(github, self.PULL)
        self.assertEqual(len(github.calls), 1)


class DraftTests(unittest.TestCase):
    def convert(self, response):
        with patch("builtins.print") as output:
            pr_gate.convert_to_draft(FakeGitHub({"https://api.github.com/graphql": response}), "PR_1")
        return output

    def test_a_refused_conversion_is_reported(self):
        self.convert({"errors": [{"message": "Resource not accessible by integration"}]}).assert_called_once_with(
            "::warning::could not convert to draft: Resource not accessible by integration"
        )

    def test_a_successful_conversion_is_silent(self):
        self.convert({"data": {"convertPullRequestToDraft": {"clientMutationId": None}}}).assert_not_called()


class CommentTests(unittest.TestCase):
    def test_passing_draft_is_told_to_mark_ready(self):
        self.assertIn("mark the PR ready for review", pr_gate.render_comment([], is_draft=True))
        self.assertIn("a maintainer will take a look", pr_gate.render_comment([]))


if __name__ == "__main__":
    unittest.main()
