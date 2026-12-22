import unittest
from datetime import datetime, timedelta, timezone

import stale_prs
from stale_prs import Facts, LABEL_KEEP, LABEL_STALE, decide

NOW = datetime(2027, 1, 30, tzinfo=timezone.utc)


def facts(**changes) -> Facts:
    base = dict(
        number=1, author="someone", author_association="CONTRIBUTOR", is_bot=False, labels=[],
        conflict=True, failing_checks=[], changes_requested=False,
        last_author_activity=NOW - timedelta(days=15), stale_since=None,
    )
    base.update(changes)
    return Facts(**base)


class Decide(unittest.TestCase):
    def test_a_quiet_author_with_a_conflict_gets_a_warning(self):
        action = decide(facts(), NOW)
        self.assertEqual(action.kind, "warn")
        self.assertIn("merge conflict", action.reasons[0])

    def test_thirteen_quiet_days_are_not_enough(self):
        self.assertEqual(decide(facts(last_author_activity=NOW - timedelta(days=13)), NOW).kind, "none")

    def test_a_pr_waiting_on_maintainers_is_never_warned(self):
        self.assertEqual(decide(facts(conflict=False, last_author_activity=NOW - timedelta(days=60)), NOW).kind, "none")

    def test_failing_checks_and_requested_changes_count(self):
        action = decide(facts(conflict=False, failing_checks=["Linux"], changes_requested=True), NOW)
        self.assertEqual(action.kind, "warn")
        self.assertEqual(len(action.reasons), 2)

    def test_two_weeks_after_the_warning_it_closes(self):
        marked = facts(labels=[LABEL_STALE], last_author_activity=NOW - timedelta(days=29),
                       stale_since=NOW - timedelta(days=14))
        self.assertEqual(decide(marked, NOW).kind, "close")

    def test_a_reply_after_the_warning_removes_the_label(self):
        marked = facts(labels=[LABEL_STALE], last_author_activity=NOW - timedelta(days=2),
                       stale_since=NOW - timedelta(days=5))
        self.assertEqual(decide(marked, NOW).kind, "unmark")

    def test_a_fixed_pr_loses_the_label(self):
        marked = facts(labels=[LABEL_STALE], conflict=False, stale_since=NOW - timedelta(days=20))
        self.assertEqual(decide(marked, NOW).kind, "unmark")

    def test_maintainers_bots_and_keep_open_are_skipped(self):
        old = NOW - timedelta(days=90)
        self.assertEqual(decide(facts(author_association="OWNER", last_author_activity=old), NOW).kind, "none")
        self.assertEqual(decide(facts(is_bot=True, last_author_activity=old), NOW).kind, "none")
        self.assertEqual(decide(facts(labels=[LABEL_KEEP], last_author_activity=old), NOW).kind, "none")

    def test_the_texts_name_the_author_and_the_reasons(self):
        text = stale_prs.warn_text("someone", ["it has a merge conflict with `main`"])
        self.assertIn("@someone", text)
        self.assertIn("merge conflict", text)
        self.assertIn(stale_prs.LABEL_CLOSED, stale_prs.close_text("someone"))


if __name__ == "__main__":
    unittest.main()
