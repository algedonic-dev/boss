"""Exercise the checker at deterministic failure and timing boundaries."""

import datetime as dt
from pathlib import Path
import signal
import sys
import unittest
from unittest.mock import Mock, patch


CHECKER = Path(__file__).with_name("database-integrity.py")
LIMITS = {"index": 5, "table": 5}
START = "2026-12-26T12:00:00.000000Z"
LATER = "2026-12-26T12:10:00.000000Z"
INDEX = ("41", "public.fixture_idx", "btree", "t", "f")
SOURCE = None


def checker():
    namespace = {"__file__": str(CHECKER), "__name__": "checker"}
    source = CHECKER.read_text() if SOURCE is None else SOURCE
    exec(compile(source, str(CHECKER), "exec"), namespace)
    return namespace


class ScanTests(unittest.TestCase):
    def setUp(self):
        self.state = checker()
        self.state["started"] = lambda: START

    def scan(self, indexes=(), tables=(), *, queries=None, rows=False):
        def psql(sql, seconds):
            if sql == self.state["INDEXES"]:
                return indexes
            if sql == self.state["TABLES"]:
                return tables
            self.assertIsNotNone(queries, sql)
            return queries(sql, seconds)

        self.state["psql"] = psql
        lines = []
        status = self.state["check"](rows, LIMITS, lines.append)
        return status, "\n".join(lines)

    def failed(self, sqlstate, diagnostic="amcheck could not open relation"):
        return self.state["Failed"](sqlstate, diagnostic)

    def test_internal_error_is_gone_only_when_the_index_oid_is_absent(self):
        for answer, status in [([["f"]], 0), ([["t"]], 1), ([], 1), (None, 1)]:
            with self.subTest(answer=answer):
                def queries(sql, _seconds):
                    if sql.startswith("SELECT bt_index_check(41::regclass"):
                        raise self.failed("XX000", "could not open relation with OID 41")
                    self.assertIn("pg_index", sql)
                    self.assertIn("indexrelid = 41", sql)
                    if answer is None:
                        raise self.failed("57014", "catalog read timed out")
                    return answer

                code, output = self.scan([INDEX], queries=queries)
                self.assertEqual(code, status, output)
                if status:
                    self.assertIn("XX000: could not open relation with OID 41", output)
                    self.assertIn("not_checked=1", output)
                else:
                    self.assertIn("indexes=0 tables=0 damaged=0 not_checked=0", output)
                    self.assertNotIn("RED ", output)

    def test_start_marker_precedes_the_catalog_read(self):
        def fail_catalog(_sql, _seconds):
            raise self.failed("57014")

        self.state["psql"] = fail_catalog
        lines = []
        self.assertEqual(self.state["check"](True, LIMITS, lines.append), 1)
        self.assertEqual(lines[0], f"check started: start={START} rows=yes")

    def test_sigterm_installs_the_handler_that_marks_an_interrupted_scan(self):
        seen = {}

        def queries(_sql, _seconds):
            seen[signal.SIGTERM](signal.SIGTERM, None)

        self.state["psql"] = queries
        with (
            patch.object(sys, "argv", [str(CHECKER), "--check"]),
            patch.object(signal, "signal", side_effect=seen.__setitem__),
            patch("builtins.print") as output,
        ):
            self.assertEqual(self.state["main"](), 1)
        report = "\n".join(str(call.args[0]) for call in output.call_args_list)
        self.assertIn("the check's time limit expired", report)
        self.assertIn("verdict: unfinished", report)

    def test_finish_requires_the_same_database_start(self):
        self.state["started"] = Mock(side_effect=[START, LATER])
        status, output = self.scan()
        self.assertEqual(status, 1)
        self.assertIn("the database restarted during the check", output)
        self.assertIn("not_checked=unknown", output)

    def test_row_comparison_is_forwarded_to_amcheck(self):
        for rows in [False, True]:
            with self.subTest(rows=rows):
                queries = Mock(return_value=[[""]])
                self.assertEqual(self.scan([INDEX], queries=queries, rows=rows)[0], 0)
                queries.assert_called_once_with(
                    f"SELECT bt_index_check(41::regclass, {str(rows).lower()})",
                    LIMITS["index"],
                )

    def test_table_checks_every_slice_including_the_short_final_one(self):
        size = 2 * self.state["SLICE"] + 1
        queries = Mock(side_effect=[[[str(size)]], [["0", ""]], [["0", ""]], [["1", "last"]]])
        status, output = self.scan(tables=[("42", "public.fixture")], queries=queries)
        self.assertEqual(status, 1, output)
        self.assertIn("table:public.fixture damaged: 1 finding(s)", output)
        self.assertIn("tables=1 damaged=1 not_checked=0", output)
        for index, call in enumerate(queries.call_args_list[1:]):
            first = self.state["SLICE"] * index
            last = min(first + self.state["SLICE"], size) - 1
            self.assertIn(f"startblock => {first}, endblock => {last}", call.args[0])

    def test_in_progress_index_is_skipped_while_an_invalid_index_is_reported(self):
        indexes = [
            ("41", "public.in_progress", "btree", "f", "t"),
            ("42", "public.invalid", "btree", "f", "f"),
        ]
        status, output = self.scan(indexes)
        self.assertEqual(status, 1)
        self.assertNotIn("public.in_progress", output)
        self.assertIn("RED index:public.invalid unusable:", output)
        self.assertIn("damaged=1 not_checked=0", output)

    def test_undefined_objects_are_gone_and_unrelated_errors_stay_unfinished(self):
        for sqlstate, expected in [("42P01", 0), ("42704", 0), ("55P03", 1)]:
            with self.subTest(sqlstate=sqlstate):
                queries = Mock(side_effect=self.failed(sqlstate))
                status, output = self.scan([INDEX], queries=queries)
                self.assertEqual(status, expected, output)
                self.assertIn(f"not_checked={expected}", output)
                self.assertEqual(queries.call_count, 1)

    def test_data_corruption_is_reported_with_a_bounded_utf8_diagnostic(self):
        queries = Mock(side_effect=self.failed("XX001", "é" * 400))
        status, output = self.scan([INDEX], queries=queries)
        self.assertEqual(status, 1)
        prefix = "RED index:public.fixture_idx damaged: "
        line = next(line for line in output.splitlines() if line.startswith(prefix))
        excerpt = line.removeprefix(prefix)
        self.assertLessEqual(len(excerpt.encode()), 200)
        self.assertTrue(excerpt.endswith("..."))
        self.assertIn("verdict: finished", output)
        self.assertIn("damaged=1 not_checked=0", output)
        self.assertEqual(queries.call_count, 1)


class SchedulingTests(unittest.TestCase):
    @staticmethod
    def packet(output, closed):
        return {
            "metadata": {"closed_at": closed},
            "steps": [{"spec_slug": "run", "metadata": {"output": output}}],
        }

    def test_unknown_start_cannot_hide_a_restart_after_its_close(self):
        now = dt.datetime.fromisoformat("2026-12-26T12:25:00Z")
        for output in ["", "verdict: unfinished start=unknown rows=yes x"]:
            with self.subTest(output=output):
                packet = self.packet(output, "2026-12-26T12:05:00Z")
                owed = checker()["owed"]
                self.assertIsNone(owed(START, [packet], now)[0])
                self.assertIs(owed(LATER, [packet], now)[0], True)

    def test_incomplete_check_is_throttled_for_a_full_hour(self):
        closed = dt.datetime.fromisoformat("2026-12-26T12:05:00Z")
        packet = self.packet(f"check started: start={START} rows=yes", closed.isoformat())
        owed = checker()["owed"]
        self.assertIsNone(owed(START, [packet], closed + dt.timedelta(minutes=45))[0])
        self.assertIs(owed(START, [packet], closed + dt.timedelta(hours=1))[0], True)


if __name__ == "__main__":
    if "--checker-stdin" in sys.argv:
        sys.argv.remove("--checker-stdin")
        SOURCE = sys.stdin.read()
    unittest.main()
