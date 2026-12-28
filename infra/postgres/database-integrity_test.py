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


class ClientTests(unittest.TestCase):
    def test_query_disables_synchronized_sequential_scans(self):
        state = checker()
        with patch.object(
            state["subprocess"], "run", return_value=Mock(returncode=0, stdout="")
        ) as run:
            state["psql"]("SELECT 1", 5)

        options = run.call_args.kwargs["env"]["PGOPTIONS"].split()
        self.assertIn("synchronize_seqscans=off", options)


class ScanTests(unittest.TestCase):
    def setUp(self):
        self.state = checker()
        self.state["started"] = lambda: START
        self.state["SECOND_LOOK"] = 0

    def scan(self, indexes=(), tables=(), *, then=None, queries=None, rows=False):
        """One check. Given `then`, each later look at the indexes answers the
        next of it, the last from there on, and the tables are gone after the
        first look at them."""
        looks = [indexes, *([] if then is None else then)]
        seen = {"indexes": 0, "tables": 0}

        def psql(sql, seconds):
            if sql == self.state["INDEXES"]:
                seen["indexes"] += 1
                return looks[min(seen["indexes"], len(looks)) - 1]
            if sql == self.state["TABLES"]:
                seen["tables"] += 1
                return tables if then is None or seen["tables"] == 1 else []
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

                code, output = self.scan([INDEX], then=[[]], queries=queries)
                self.assertEqual(code, status, output)
                if status:
                    self.assertIn("XX000: could not open relation with OID 41", output)
                    self.assertIn("not_checked=1", output)
                    # A recheck that failed is itself said, not only survived.
                    self.assertEqual("catalog recheck failed (57014: " in output, answer is None, output)
                else:
                    self.assertIn("indexes=0 tables=0 damaged=0 not_checked=0 gone=1", output)
                    self.assertIn("gone during the check: 1 (index:public.fixture_idx)", output)
                    self.assertNotIn("RED ", output)

    def test_a_table_is_gone_only_when_its_oid_left_the_catalog(self):
        for answer, status in [([["f"]], 0), ([["t"]], 1), ([], 1), (None, 1)]:
            with self.subTest(answer=answer):
                def queries(sql, _seconds):
                    if sql.startswith("SELECT pg_relation_size(42)"):
                        return [["3"]]
                    if "FROM verify_heapam(42::regclass" in sql:
                        raise self.failed("XX000", "could not open relation with OID 42")
                    self.assertIn("FROM pg_class WHERE oid = 42", sql)
                    if answer is None:
                        raise self.failed("57014", "catalog read timed out")
                    return answer

                code, output = self.scan(tables=[("42", "public.fixture")], then=[[]], queries=queries)
                self.assertEqual(code, status, output)
                self.assertEqual("XX000: could not open relation with OID 42" in output, bool(status), output)
                self.assertEqual("catalog recheck failed (57014: " in output, answer is None, output)
                self.assertIn(f"tables=0 damaged=0 not_checked={status}", output)

    def test_what_appears_during_the_check_is_checked_and_what_leaves_is_named(self):
        new = ("43", "public.fixture_idx", "btree", "t", "f")

        def queries(sql, _seconds):
            if "bt_index_check(43::regclass" in sql:
                raise self.failed("XX002", "item order invariant violated")
            return [[""]]

        status, output = self.scan([INDEX], then=[[new]], queries=queries)
        self.assertEqual(status, 1, output)
        self.assertIn("RED index:public.fixture_idx damaged: item order", output)
        self.assertIn("indexes=2 tables=0 damaged=1 not_checked=0 gone=1", output)
        self.assertIn("gone during the check: 1 (index:public.fixture_idx)", output)

    def test_indexes_that_never_stop_appearing_are_not_checked(self):
        looks = [[(str(n), f"public.i{n}", "btree", "t", "f")] for n in range(41, 60)]
        status, output = self.scan(looks[0], then=looks[1:], queries=lambda *_: [[""]])
        turns = self.state["TURNS"]
        self.assertEqual(status, 1, output)
        self.assertIn(f"index:public.i{41 + turns} still in the catalog after {turns} turns", output)
        self.assertIn(f"verdict: unfinished start={START} rows=no indexes={turns} ", output)
        self.assertIn(f"not_checked=1 gone={turns}", output)

    def test_an_object_that_answers_as_gone_and_is_still_listed_is_not_checked(self):
        for listed in [{"indexes": [INDEX]}, {"tables": [("42", "public.fixture")]}]:
            with self.subTest(listed=listed):
                def queries(sql, _seconds):
                    if sql.startswith("SELECT pg_relation_size("):
                        return [[""]]
                    raise self.failed("42P01")

                status, output = self.scan(**listed, queries=queries)
                self.assertEqual(status, 1, output)
                self.assertIn("RED check:unfinished not-checked: 1 known not checked; ", output)
                self.assertRegex(output, r"public\.fixture\S* \((42P01: |it has no size\)).*still in the catalog")
                self.assertIn("not_checked=1 gone=0", output)

    def test_an_object_that_moved_is_not_lost_when_the_check_stops(self):
        def queries(sql, _seconds):
            if "(41::regclass" in sql:
                raise self.failed("42P01")
            self.state["interrupt"](None, None)

        status, output = self.scan([INDEX, ("42", "public.next", "btree", "t", "f")], queries=queries)
        self.assertEqual(status, 1, output)
        self.assertIn("1 known not checked; the check's time limit expired", output)
        self.assertIn("index:public.fixture_idx (42P01: ", output)
        self.assertIn("not_checked=unknown", output)

    def test_an_index_set_aside_or_a_table_cut_short_waits_for_the_next_list(self):
        aside = ("41", "public.fixture_idx_ccold", "btree", "f", "t")
        status, output = self.scan([INDEX], then=[[aside]], queries=Mock(side_effect=self.failed("0A000")))
        self.assertEqual(status, 0, output)
        self.assertIn("being built now and not checked: 1 (index:public.fixture_idx_ccold)", output)

        answers = Mock(side_effect=[[["9"]], self.failed("22023"), [["1"]], [["0", ""]]])
        status, output = self.scan(tables=[("42", "public.fixture")], queries=answers)
        self.assertEqual(status, 0, output)
        self.assertIn("tables=1 damaged=0 not_checked=0 gone=0", output)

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
        self.assertNotIn("RED index:public.in_progress", output)
        self.assertIn("RED index:public.invalid unusable:", output)
        self.assertIn("damaged=1 not_checked=0", output)
        self.assertIn("being built now and not checked: 1 (index:public.in_progress)", output)

    def test_an_index_is_unusable_only_when_two_looks_find_nobody_building_it(self):
        loose, built = ("41", "public.i", "btree", "f", "f"), ("41", "public.i", "btree", "t", "f")
        building = ("41", "public.i", "btree", "f", "t")
        for looks, status, said in [
            # A build that ends between the looks: valid, or its old index gone.
            ([loose, built], 0, "indexes=1 tables=0 damaged=0 not_checked=0 gone=0"),
            ([loose, None], 0, "damaged=0 not_checked=0 gone=0"),
            # One that had not said so yet at the first.
            ([loose, building], 0, "being built now and not checked: 1 (index:public.i)"),
            # One that fails during the check leaves its index behind.
            ([building, loose], 1, "RED index:public.i unusable: "),
            ([built, loose], 1, "RED index:public.i unusable: "),
        ]:
            with self.subTest(looks=looks):
                looks = [[look] if look else [] for look in looks]
                code, output = self.scan(looks[0], then=looks[1:], queries=lambda *_: [[""]])
                self.assertEqual(code, status, output)
                self.assertIn(said, output)

    def test_undefined_objects_are_gone_and_unrelated_errors_stay_unfinished(self):
        for sqlstate, expected in [("42P01", 0), ("42704", 0), ("55P03", 1)]:
            with self.subTest(sqlstate=sqlstate):
                queries = Mock(side_effect=self.failed(sqlstate))
                status, output = self.scan([INDEX], then=[[]], queries=queries)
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
