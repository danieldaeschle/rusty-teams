import unittest
import urllib.error
from pathlib import Path
from unittest.mock import ANY, patch

import pr_gate
from pr_gate import LABEL_ACCEPTED, LABEL_NO_VISUAL, ChangedFile, PullRequest, check, linked_issue_numbers, parse_sections

GOOD_BODY = """## Summary

A sent image no longer blinks after sending.

## Problem

<!-- template hint -->
After sending an image the bubble shows empty for 200 ms and then the image again.
Expected: the image stays visible the whole time.

## AI model

Claude Code, Opus 5.5

## Tests

Ran: `cargo test -p app image_cache`.
Tested: 0.6.1 on Linux.
Not run: Windows.

## Review

- `/code-review medium`: 1 finding, fixed
- fresh agent session: no findings
"""

BACKEND_FILE = ChangedFile("crates/chatsvc/src/window.rs", 20, 5)
UI_FILE = ChangedFile("crates/app/src/views/conversation.rs", 10, 2)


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
            "crates/app/src/agents/settings_forms.rs",
            "crates/app/src/notify/toast.rs",
            "crates/app-ui-kit/src/channel_tabs.rs",
        ):
            self.assertIn("Screenshot", missing_keys(make(files=[ChangedFile(path, 10, 2)])), path)

    def test_engine_code_needs_no_screenshot(self):
        for path in (
            "crates/core/src/engine.rs",
            "crates/app-state/src/agents/runs/wakeups.rs",
            "crates/app/src/notify/center.rs",
        ):
            self.assertNotIn("Screenshot", missing_keys(make(files=[ChangedFile(path, 10, 2)])), path)

    def test_ui_change_without_visible_change(self):
        ticked = GOOD_BODY + "\n## Screenshot\n\n- [x] No visible change: only the cache key moved\n"
        self.assertEqual(check(make(body=ticked, files=[UI_FILE])), [])
        self.assertEqual(check(make(files=[UI_FILE], labels=[LABEL_NO_VISUAL])), [])

    def test_tests_need_app_version_and_os(self):
        body = GOOD_BODY.replace("Tested: 0.6.1 on Linux.\n", "")
        self.assertIn("Tests", missing_keys(make(body=body)))
        self.assertEqual(check(make(body=GOOD_BODY.replace("0.6.1", "0.6.1-joe.11"))), [])
        self.assertEqual(check(make(body=GOOD_BODY.replace("0.6.1 on Linux", "nightly on macOS"))), [])
        self.assertIn("Tests", missing_keys(make(body=GOOD_BODY.replace("Tested: 0.6.1 on Linux.", "Not run: Windows."))))

    def gate_on(self, where):
        return check(make(body=GOOD_BODY.replace("0.6.1 on Linux", f"0.6.1 on {where}")))

    def test_tested_line_accepts_a_distribution_name(self):
        for system in ("Ubuntu 24.04", "Fedora 41", "Arch Linux", "Manjaro", "openSUSE Tumbleweed", "mac  OS 15"):
            self.assertEqual(self.gate_on(system), [], system)
        self.assertTrue(any(item.startswith("**Tests**") for item in self.gate_on("my laptop")))

    def test_tested_line_does_not_read_an_architecture_as_a_system(self):
        # Without a distribution name, "arch" on its own is the CPU architecture.
        for excuse in ("arch arm64 only; I have no Linux machine", "arch-specific paths by reading"):
            complaints = [item for item in self.gate_on(excuse) if item.startswith("**Tests**")]
            self.assertEqual(len(complaints), 1, f"{excuse}: {self.gate_on(excuse)}")

    def test_docs_and_ci_skip_the_tested_line(self):
        body = GOOD_BODY.replace("Tested: 0.6.1 on Linux.\n", "")
        for path in ("docs/macos-smoke.md", ".github/scripts/pr_gate.py", "CONTRIBUTING.md"):
            self.assertEqual(check(make(body=body, files=[ChangedFile(path, 1, 1)])), [], path)

    def test_prs_opened_before_the_cutoff_skip_the_tested_line(self):
        body = GOOD_BODY.replace("Tested: 0.6.1 on Linux.\n", "")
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

    def test_windows_cfg_lines(self):
        body = GOOD_BODY.replace("Not run: Windows.", "")
        flagged = (
            "#[cfg(windows)]",
            "#[cfg(all(windows, feature = \"x\"))]",
            "#[cfg(all(feature = \"x\", windows))]",
            "#[cfg(target_os = \"windows\")]",
            "#[cfg(all(feature = \"input-msmf\", target_os = \"windows\"))]",
            "#[cfg(any(windows, target_os = \"macos\"))]",
            "#[cfg(any(windows, target_os = \"linux\"))]",
            "#[cfg(any(target_os = \"macos\", windows))]",
            "#[cfg(any(all(windows, feature = \"x\"), target_os = \"macos\"))]",
            "#[cfg(any(target_os = \"macos\", all(windows, feature = \"x\")))]",
            "#[cfg(all(any(windows, target_os = \"linux\"), feature = \"x\"))]",
            "#[cfg(any(target_os = \"macos\", target_os = \"windows\"))]",
            "#[cfg(any(windows))]",
            "#[cfg_attr(windows, allow(dead_code))]",
            "#[cfg_attr(target_os = \"windows\", allow(dead_code))]",
            "#[cfg(feature = \"x\")] #[cfg(windows)]",
            "let enabled = cfg!(target_os = \"windows\");",
            "let enabled = cfg!{target_os = \"windows\"};",
            "let enabled = cfg![target_os = \"windows\"];",
            "let enabled = !cfg!(not(windows));",
            "#[cfg(target_os = r#\"windows\"#)]",
            "#[cfg(target_family = \"windows\")]",
            "#[cfg(any(target_os = \"windows\", target_os = r#\"linux\"#))]",
            "#[cfg(any(target_os = r#\"windows\"#, target_os = \"linux\"))]",
            "#[cfg(any(windows, target_os = \"windows\"))]",
            "#[cfg(any(target_family = \"windows\", target_os = \"linux\"))]",
            "#[cfg(any(windows, any(target_os = \"linux\", target_os = \"macos\")))]",
            "#[cfg(not(not(windows)))]",
            "#[cfg(any(not(not(windows))))]",
            "#[cfg(not(any(not(windows), not(feature = \"x\"))))]",
            "#[cfg(any(\n    windows,\n    target_os = \"macos\",\n))]",
            "#[cfg(any(windows, all(unix, target_os = \"linux\")))]",
            "#[cfg(any(windows, all(target_os = \"linux\", feature = \"x\")))]",
            "#[cfg(any(all(windows, feature = \"x\"), any(target_os = \"macos\", target_os = \"ios\")))]",
            "#[cfg(any(windows, target_os = \"linux\", not(feature = \"foo\")))]",
            "#[cfg(any(windows, // not test\n    target_os = \"macos\"))]",
            "#[cfg(any(/* test */ windows, target_os = \"macos\"))]",
            "#[cfg_attr(\n    target_os = \"windows\",\n    allow(dead_code),\n)]",
            "let quote = '\"';\n#[cfg(windows)]",
            "let path = r\"C:\\\";\n#[cfg(windows)]",
        )
        ignored = (
            "#[cfg(any(windows, test))]",
            "#[cfg(any(test, windows))]",
            "#[cfg(any(test, target_os = \"windows\"))]",
            "#[cfg(any(target_os = \"macos\", target_os = \"windows\", test))]",
            "#[cfg(any(windows, feature = \"x\"))]",
            "#[cfg(any(windows, unix))]",
            "#[cfg(any(feature = \"windows\", target_os = \"linux\"))]",
            "#[cfg(any(target_os = \"linux\", target_os = \"macos\"))]",
            "#[cfg(any(not(windows), test))]",
            "#[cfg(any(not(windows), target_os = \"linux\"))]",
            "#[cfg(any(target_os = \"linux\", not(windows)))]",
            "#[cfg(not(windows))]",
            "#[cfg(not(target_os = \"windows\"))]",
            "#[cfg(not(any(windows, target_os = \"linux\")))]",
            "#[cfg(feature = \"windows-manifest\")]",
            "#[cfg(all(custom = \"windows\"))]",
            "#[cfg(all(custom = \"\\\"windows\"))]",
            "#[cfg(target_os = r#\"linux\"#)]",
            "#[cfg(target_family = \"unix\")]",
            "#[cfg(any(windows, any(target_os = \"linux\", test)))]",
            "#[cfg(any(windows, any(target_os = \"linux\", not(windows))))]",
            "#[cfg(any(target_os = \"windows\", feature = \"x\"))]",
            "#[cfg_attr(feature = \"docs-features\", doc(cfg(windows)))]",
            "#[cfg_attr(target_os = \"linux\", cfg(windows))]",
            "if !cfg!(windows) {}",
            "if ! cfg!{target_os = \"windows\"} {}",
            "fn cfg(windows: bool) {}",
            "cfg(windows);",
            "let target = \"target_os = \\\"windows\\\"\";",
            "// target_os = \"windows\"",
            "#[cfg(/* windows only */ feature = \"x\")]",
            "#[cfg(any(/* windows */ target_os = \"linux\", target_os = \"macos\"))]",
            "#[cfg_attr(/* windows */ feature = \"x\", allow(dead_code))]",
            "// #[cfg(windows)]",
            "let text = \"#[cfg(windows)]\";",
            "let text = r#\"a \"cfg(windows)\"\"#;",
            "let x = cfg[windows];",
        )

        def windows_file(line):
            patch = "@@\n" + "\n".join(f"+{part}" for part in line.splitlines()) + "\n+fn open() {}"
            return ChangedFile("crates/calling/src/camera.rs", 1, 0, patch)

        for line in flagged:
            with self.subTest(line=line):
                self.assertIn("Tests", missing_keys(make(body=body, files=[windows_file(line)])))
        for line in ignored:
            with self.subTest(line=line):
                self.assertEqual(check(make(body=body, files=[windows_file(line)])), [])

    def test_windows_cfg_spanning_context_lines(self):
        body = GOOD_BODY.replace("Not run: Windows.", "")
        flagged = (
            "@@\n #[cfg(any(\n+    windows,\n     target_os = \"linux\",\n ))]\n",
            "@@\n #[cfg(any(\n+    target_os = \"macos\",\n     windows,\n ))]\n",
            # The closing context is beyond the hunk's three lines.
            "@@\n #[cfg(all(\n+    windows,\n     feature = \"x\",\n     target_os = \"linux\",\n     other,\n",
            "@@\n-#[cfg(all(\n+#[cfg(all(windows,\n     feature = \"x\",\n     target_os = \"linux\",\n     other,\n",
            # The opener is above the hunk, but the added line still names Windows.
            "@@\n     feature = \"x\",\n+    target_os = \"windows\",\n     allow(dead_code),\n",
        )
        for patch in flagged:
            with self.subTest(patch=patch):
                file = ChangedFile("crates/calling/src/camera.rs", 1, 0, patch)
                self.assertIn("Tests", missing_keys(make(body=body, files=[file])))
        ignored = (
            "@@\n #[cfg(any(\n+    windows,\n     test,\n     target_os = \"linux\",\n     other,\n",
            "@@\n #[cfg(any(\n+    windows,\n     any(target_os = \"linux\", test),\n     other,\n",
        )
        for patch in ignored:
            with self.subTest(patch=patch):
                file = ChangedFile("crates/calling/src/camera.rs", 1, 0, patch)
                self.assertEqual(check(make(body=body, files=[file])), [])
        commented = "@@\n /*\n+ * #[cfg(windows)]\n */\n"
        file = ChangedFile("crates/calling/src/camera.rs", 1, 0, commented)
        self.assertEqual(check(make(body=body, files=[file])), [])

    def test_multiline_rust_literals_do_not_trigger_cfg_fallback(self):
        body = GOOD_BODY.replace("Not run: Windows.", "")
        cases = (
            '@@\n let text = r#"description\n+target_family = "windows"\n "#;\n',
            '@@\n let text = r#"description\n+target_os = r"windows"\n "#;\n',
            '@@\n let text = "description\n+target_os = \\"windows\\"\n ";\n',
        )
        for patch in cases:
            with self.subTest(patch=patch):
                file = ChangedFile("crates/calling/src/camera.rs", 1, 0, patch)
                self.assertEqual(check(make(body=body, files=[file])), [])

    def test_windows_cargo_dependency_headers_need_windows_note(self):
        body = GOOD_BODY.replace("Not run: Windows.", "")
        headers = (
            "[target.'cfg(windows)'.dependencies]",
            "[target.'cfg(target_os = \"windows\")'.dependencies.windows] # platform API",
            "[target.'cfg(target_family = \"windows\")'.dev-dependencies]",
            "[target.'cfg(any(windows, target_os = \"linux\"))'.build-dependencies.helper]",
            "[target.x86_64-pc-windows-msvc.dependencies]",
        )
        for header in headers:
            with self.subTest(header=header):
                file = ChangedFile("vendor/gpui-pre/Cargo.toml", 1, 0, "@@\n+" + header)
                self.assertIn("Tests", missing_keys(make(body=body, files=[file])))
                self.assertNotIn("Tests", missing_keys(make(files=[file])))

    def test_cargo_ignores_unrelated_or_unchanged_windows_text(self):
        body = GOOD_BODY.replace("Not run: Windows.", "")
        header = "[target.'cfg(windows)'.dependencies]"
        cases = (
            ("Cargo.toml", "@@\n+  # " + header),
            ("Cargo.toml", "@@\n+  description = \"" + header + "\""),
            ("Cargo.toml", '@@\n description = """example\n+' + header + '\n """'),
            ("Cargo.toml", "@@\n description = '''example\n+" + header + "\n '''"),
            ("Cargo.toml", "@@\n " + header + '\n+  # note'),
            ("Cargo.toml", "@@\n+" + "[target.'cfg(not(windows))'.dependencies]"),
            ("Cargo.toml", "@@\n+" + "[target.'cfg(target_os = \"linux\")'.dependencies]"),
            ("Cargo.toml", "@@\n+" + "[target.'cfg(windows)'.metadata]"),
            ("Cargo.toml", "@@\n+" + "[target.'cfg(windows)'.dependencies"),
            ("notCargo.toml", "@@\n+" + header),
            ("README.md", "@@\n+" + header),
        )
        for path, patch in cases:
            with self.subTest(path=path, patch=patch):
                file = ChangedFile(path, 1, 0, patch)
                self.assertNotIn("Tests", missing_keys(make(body=body, files=[file])))

    def test_windows_cfg_text_outside_rust_files_is_ignored(self):
        body = GOOD_BODY.replace("Not run: Windows.", "")
        script = ChangedFile(".github/scripts/pr_gate.py", 1, 0, "@@\n+# Windows-only code: cfg(windows)\n")
        self.assertEqual(check(make(body=body, files=[script])), [])

    def test_deeply_nested_cfg_does_not_raise(self):
        body = GOOD_BODY.replace("Not run: Windows.", "")
        nested = "#[cfg(" + "all(" * 2000 + "windows" + ")" * 2000 + ")]"
        file = ChangedFile("crates/calling/src/camera.rs", 1, 0, "@@\n+" + nested + "\n+fn open() {}")
        self.assertIsInstance(check(make(body=body, files=[file])), list)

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
        )

    def test_contributing_matches_gate(self):
        self.assert_mentions("CONTRIBUTING.md", *self.shared_values(), pr_gate.TESTED_EXAMPLE)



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


class FailureTests(unittest.TestCase):
    def test_a_check_that_fails_clears_the_old_verdict(self):
        github = FakeGitHub(
            {
                "/pulls/5": {
                    "state": "open",
                    "draft": False,
                    "title": "fix(chat): a sent image no longer blinks",
                    "body": "",
                    "labels": [{"name": pr_gate.LABEL_NEEDS_INFO}],
                    "user": {"type": "User"},
                    "author_association": "CONTRIBUTOR",
                },
                "/pulls/5/files": [],
                "/issues/5/comments": [],
            }
        )
        with patch.object(pr_gate, "check", side_effect=RecursionError("too deep")):
            self.assertIsNone(pr_gate.run_gate(github, 5, enforce=False))
        self.assertIn(("DELETE", "/issues/5/labels/status%3A%20needs%20info", None), github.calls)
        self.assertIn(("POST", "/issues/5/comments", {"body": pr_gate.render_error_comment()}), github.calls)

    def test_a_failed_cleanup_step_does_not_skip_the_error_comment(self):
        class FailingDeleteGitHub(FakeGitHub):
            def request(self, method, path, payload=None):
                if method == "DELETE":
                    self.calls.append((method, path, payload))
                    raise RuntimeError("delete failed")
                return super().request(method, path, payload)

        github = FailingDeleteGitHub(
            {
                "/pulls/5": {
                    "state": "open",
                    "draft": False,
                    "title": "fix(chat): a sent image no longer blinks",
                    "body": "",
                    "labels": [{"name": pr_gate.LABEL_NEEDS_INFO}],
                    "user": {"type": "User"},
                    "author_association": "CONTRIBUTOR",
                },
                "/pulls/5/files": [],
                "/issues/5/comments": [],
            }
        )
        with patch.object(pr_gate, "check", side_effect=RecursionError("too deep")):
            self.assertIsNone(pr_gate.run_gate(github, 5, enforce=False))
        self.assertIn(("POST", "/issues/5/comments", {"body": pr_gate.render_error_comment()}), github.calls)

    def test_one_bad_pull_request_does_not_stop_the_sweep(self):
        github = FakeGitHub()
        github.paged = lambda url: [{"number": 1}, {"number": 2}]
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "true", "GITHUB_TOKEN": ""}), patch(
            "sys.argv", ["pr_gate.py"]
        ), patch("pr_gate.GitHub", return_value=github), patch(
            "pr_gate.run_gate", side_effect=[RuntimeError("one bad patch"), True]
        ) as run_gate, patch("pr_gate.rerun_failed_gate") as rerun_failed_gate:
            self.assertEqual(pr_gate.main(), 1)
        self.assertEqual(run_gate.call_count, 2)
        rerun_failed_gate.assert_called_once_with(github, {"number": 2})

    def test_a_check_failure_in_the_sweep_still_fails_the_run(self):
        github = FakeGitHub()
        github.paged = lambda url: [{"number": 1}, {"number": 2}]
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "true", "GITHUB_TOKEN": ""}), patch(
            "sys.argv", ["pr_gate.py"]
        ), patch("pr_gate.GitHub", return_value=github), patch(
            "pr_gate.run_gate", return_value=None
        ) as run_gate, patch("pr_gate.rerun_failed_gate") as rerun_failed_gate:
            self.assertEqual(pr_gate.main(), 1)
        self.assertEqual(run_gate.call_count, 2)
        rerun_failed_gate.assert_not_called()


    def test_a_rerun_api_failure_does_not_stop_the_sweep(self):
        class RerunErrorGitHub(FakeGitHub):
            def request(self, method, path, payload=None):
                super().request(method, path, payload)
                if (method == "GET" and "head_sha=one" in path and failed_method == "GET") or (
                    method == "POST" and path == "/actions/runs/1/rerun" and failed_method == "POST"
                ):
                    raise urllib.error.HTTPError(path, 503, "service unavailable", None, None)
                if method == "GET":
                    run_id = 1 if "head_sha=one" in path else 2
                    return {"workflow_runs": [{"id": run_id, "created_at": "2026-11-25T10:04:38Z", "conclusion": "failure"}]}
                return None

        pulls = [{"number": 1, "head": {"sha": "one"}}, {"number": 2, "head": {"sha": "two"}}]
        for failed_method in ("GET", "POST"):
            github = RerunErrorGitHub({"/pulls?state=open": pulls})
            with self.subTest(failed_method=failed_method), patch.dict(
                "os.environ", {"GITHUB_ACTIONS": "true", "PR_NUMBER": "", "ISSUE_NUMBER": "", "GITHUB_TOKEN": ""}
            ), patch("sys.argv", ["pr_gate.py"]), patch("pr_gate.GitHub", return_value=github), patch(
                "pr_gate.run_gate", return_value=True
            ) as run_gate:
                self.assertEqual(pr_gate.main(), 1)
                self.assertEqual([call.args[1] for call in run_gate.call_args_list], [1, 2])
                self.assertEqual(github.calls[-1], ("POST", "/actions/runs/2/rerun", None))
                self.assertTrue(all(path.startswith("/actions/") for _, path, _ in github.calls))


class DraftRecoveryTests(unittest.TestCase):
    @staticmethod
    def writes(github):
        return [call for call in github.calls if call[0] != "GET"]

    def draft(self, labels=(), comments=()):
        return FakeGitHub(
            {
                "/pulls/5": {
                    "state": "open",
                    "draft": True,
                    "title": "fix(chat): a sent image no longer blinks",
                    "body": GOOD_BODY,
                    "labels": [{"name": name} for name in labels],
                    "user": {"type": "User"},
                    "author_association": "CONTRIBUTOR",
                },
                "/pulls/5/files": [],
                "/issues/5/comments": list(comments),
            }
        )

    def test_a_previously_gated_draft_retries_and_recovers_without_stale_labels(self):
        github = self.draft([pr_gate.LABEL_NEEDS_INFO, "status: needs testing"])
        with patch.object(pr_gate, "check", side_effect=RuntimeError("temporary check error")):
            self.assertIsNone(pr_gate.run_gate(github, 5, enforce=True))
        error_body = pr_gate.render_error_comment(retry_draft=True)
        self.assertEqual(
            self.writes(github),
            [
                ("POST", "/issues/5/comments", {"body": error_body}),
                ("DELETE", "/issues/5/labels/status%3A%20needs%20info", None),
            ],
        )

        github = self.draft(
            ["status: needs testing"],
            [{"id": 42, "body": error_body, "user": {"login": "github-actions[bot]", "type": "Bot"}}],
        )
        with patch.object(pr_gate, "check", side_effect=RuntimeError("still temporarily unavailable")) as check_again:
            self.assertIsNone(pr_gate.run_gate(github, 5, enforce=True))
        check_again.assert_called_once()
        self.assertEqual(self.writes(github), [])
        self.assertTrue(pr_gate.run_gate(github, 5, enforce=True))
        self.assertEqual(
            self.writes(github),
            [("PATCH", "/issues/comments/42", {"body": pr_gate.render_comment([], is_draft=True)})],
        )

    def test_a_new_draft_does_not_retry_based_on_untrusted_or_unrelated_comments(self):
        marker = pr_gate.render_error_comment(retry_draft=True)
        cases = (
            (),
            ({"body": marker, "user": {"type": "User", "login": "contributor"}},),
            ({"body": marker, "user": {"type": "Bot", "login": "unrelated[bot]"}},),
            ({"body": marker + "\nunrelated", "user": {"type": "Bot", "login": "github-actions[bot]"}},),
            ({"body": pr_gate.render_error_comment(), "user": {"type": "Bot", "login": "github-actions[bot]"}},),
        )
        for comments in cases:
            with self.subTest(comments=comments), patch.object(pr_gate, "check") as check_draft:
                github = self.draft(comments=comments)
                self.assertTrue(pr_gate.run_gate(github, 5, enforce=True))
                check_draft.assert_not_called()
                self.assertEqual(self.writes(github), [])

    def test_retry_comment_survives_a_failed_label_write(self):
        error_body = pr_gate.render_error_comment(retry_draft=True)
        github = self.draft(
            comments=[{"id": 42, "body": error_body, "user": {"login": "github-actions[bot]", "type": "Bot"}}]
        )
        missing = ["**Problem**: more details needed."]
        with patch.object(pr_gate, "check", return_value=missing), patch.object(
            pr_gate, "add_label", side_effect=RuntimeError("label write failed")
        ), self.assertRaisesRegex(RuntimeError, "label write failed"):
            pr_gate.run_gate(github, 5, enforce=True)
        self.assertEqual(self.writes(github), [])
        with patch.object(pr_gate, "check", return_value=missing) as check_again:
            pr_gate.run_gate(github, 5, enforce=True)
        check_again.assert_called_once()
        self.assertEqual(
            self.writes(github),
            [
                ("POST", "/issues/5/labels", {"labels": [pr_gate.LABEL_NEEDS_INFO]}),
                ("PATCH", "/issues/comments/42", {"body": pr_gate.render_comment(missing, is_draft=True)}),
            ],
        )

    def test_retry_label_survives_a_failed_comment_write(self):
        github = self.draft([pr_gate.LABEL_NEEDS_INFO])
        with patch.object(pr_gate, "upsert_comment", side_effect=RuntimeError("comment write failed")), self.assertRaisesRegex(
            RuntimeError, "comment write failed"
        ):
            pr_gate.run_gate(github, 5, enforce=True)
        self.assertEqual(self.writes(github), [("POST", "/issues/5/labels", {"labels": [pr_gate.LABEL_NEEDS_REVIEW]})])
        github.responses["/pulls/5"]["labels"].append({"name": pr_gate.LABEL_NEEDS_REVIEW})
        self.assertTrue(pr_gate.run_gate(github, 5, enforce=True))
        self.assertEqual(
            self.writes(github)[1:],
            [
                ("POST", "/issues/5/comments", {"body": pr_gate.render_comment([], is_draft=True)}),
                ("DELETE", "/issues/5/labels/status%3A%20needs%20info", None),
            ],
        )

    def test_draft_keeps_the_only_retry_state_if_comment_write_fails(self):
        github = self.draft([pr_gate.LABEL_NEEDS_INFO])
        with patch.object(pr_gate, "check", side_effect=RuntimeError("check failed")), patch.object(
            pr_gate, "upsert_comment", side_effect=RuntimeError("comment write failed")
        ):
            self.assertIsNone(pr_gate.run_gate(github, 5, enforce=True))
        self.assertEqual(self.writes(github), [])


class AuthorTests(unittest.TestCase):
    COMMENTS = "/issues/7/comments"

    def comments(self, *comments):
        return FakeGitHub({self.COMMENTS: list(comments)})

    def test_a_comment_with_no_author_does_not_stop_the_search(self):
        github = self.comments({"id": 1, "body": f"> {pr_gate.COMMENT_MARKER}\nquoting the gate", "user": None})
        pr_gate.upsert_comment(github, 7, "fresh")
        self.assertEqual(github.calls, [("POST", self.COMMENTS, {"body": "fresh"})])

    def test_the_gate_still_edits_its_own_comment(self):
        github = self.comments(
            {"id": 1, "body": f"{pr_gate.COMMENT_MARKER}\nold", "user": {"type": "Bot", "login": "github-actions[bot]"}}
        )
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


class CommentTests(unittest.TestCase):
    def test_passing_draft_is_told_to_mark_ready(self):
        self.assertIn("mark the PR ready for review", pr_gate.render_comment([], is_draft=True))
        self.assertIn("a maintainer will take a look", pr_gate.render_comment([]))


if __name__ == "__main__":
    unittest.main()
