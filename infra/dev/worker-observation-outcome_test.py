"""Evidence cases for the read-only worker outcome adapter (bb3b00c6)."""
import importlib.util
import json
from pathlib import Path
import unittest
from urllib.parse import parse_qs, urlsplit


RUN = "10000001-0000-4000-8000-000000000001"
CONTROL = "10000002-0000-4000-8000-000000000002"
CAR = "10000003-0000-4000-8000-000000000003"
CONTROL_CAR = "10000004-0000-4000-8000-000000000004"
GATE = "10000005-0000-4000-8000-000000000005"
REVIEW = "10000006-0000-4000-8000-000000000006"
INCIDENT = "10000007-0000-4000-8000-000000000007"
TRAIN = "10000008-0000-4000-8000-000000000008"
SESSION = "dev-build-0000000000000001"


def job(job_id, kind, status="closed", **metadata):
    return dict(id=job_id, kind=kind, status=status, metadata=metadata, steps=[])


class Evidence:
    def __init__(self):
        self.runs = {run: job(run, "agent-run", outcome="landed") for run in (RUN, CONTROL)}
        self.cars = {
            run: [job(car, "ship-a-change", outcome="merged", merged="true",
                      train=TRAIN, merge_ref="a" * 12, agent_run=run)]
            for run, car in ((RUN, CAR), (CONTROL, CONTROL_CAR))
        }
        for rows in self.cars.values():
            rows[0]["steps"] = [
                dict(spec_slug="review", metadata={}),
                dict(spec_slug="landed-review", metadata={}),
            ]
        self.gates = {
            run: [job(GATE, "gate-run", outcome="completed", agent_run=run)]
            for run in (RUN, CONTROL)
        }
        self.reviews = {}
        self.disputes = []

    def read(self, url):
        target = urlsplit(url)
        if target.path.endswith("/review-history"):
            car = target.path.split("/")[-2]
            rows = self.reviews.get(car, [])
            return 200, dict(car=car, data=rows, total=len(rows))
        if target.path != "/api/jobs":
            return 200, self.runs[target.path.split("/")[-1]]
        query = parse_qs(target.query)
        if "metadata" in query:
            run = json.loads(query["metadata"][0])["agent_run"]
            rows = (self.gates if query["kind"] == ["gate-run"] else self.cars)[run]
        else:
            rows = self.disputes
        offset = int(query["offset"][0])
        limit = int(query["limit"][0])
        full = query.get("full") == ["true"]
        page = rows[offset:offset + limit]
        if not full:
            page = [dict(row, steps=[
                {"slim": True, **{key: value for key, value in step.items()
                                  if key not in ("metadata", "fields")}}
                for step in row["steps"]
            ]) for row in page]
        return 200, dict(data=page, total=len(rows), offset=offset, limit=limit, full=full)


class OutcomeTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        path = Path(__file__).with_name("worker-observation-outcome.py")
        spec = importlib.util.spec_from_file_location("worker_outcome", path)
        cls.adapter = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.adapter)

    def setUp(self):
        self.records = Evidence()

    def evidence(self, owner=None, read=None):
        owners = {SESSION: owner if owner is not None else dict(session=SESSION, run=RUN)}
        return self.adapter.session_outcomes(read or self.records.read, CONTROL, owners)[SESSION]

    def test_only_a_closed_delivering_run_and_merged_car_are_successful(self):
        self.assertEqual(self.evidence()["outcome"], "successful")
        self.assertIs(self.evidence()["disputed"], False)
        self.records.cars[RUN][0]["status"] = "open"
        self.assertEqual(self.evidence()["outcome"], "unknown")
        self.records.runs[RUN]["status"] = "open"
        self.assertEqual(self.evidence()["outcome"], "unknown")

    def test_any_red_survives_a_green_and_a_refused_run_is_failed(self):
        self.records.gates[RUN].append(job(REVIEW, "gate-run", outcome="failed", agent_run=RUN))
        self.assertEqual(self.evidence()["outcome"], "failed")
        self.records.gates[RUN].clear()
        self.records.runs[RUN]["metadata"]["outcome"] = "refused"
        self.assertEqual(self.evidence()["outcome"], "failed")

    def test_an_open_gate_for_a_delivering_run_is_incomplete(self):
        self.records.gates[RUN].append(job(REVIEW, "gate-run", status="open", agent_run=RUN))
        self.assertFalse(self.evidence()["owners_complete"])

    def test_past_changes_and_open_incident_retain_the_car(self):
        self.records.reviews[CAR] = [
            job(REVIEW, "agent-run", packet=CAR, step="review",
                review={"car": CAR, "verdict": "changes"}),
        ]
        self.assertIs(self.evidence()["disputed"], True)
        self.records.reviews.clear()
        self.records.disputes.append(job(INCIDENT, "incident", status="open",
                                         report={"evidence": f"See car {CAR[:8]}."}))
        self.assertIs(self.evidence()["disputed"], True)

    def test_open_dispute_named_only_in_step_metadata_retains_the_car(self):
        incident = job(INCIDENT, "incident", status="open")
        incident["steps"] = [dict(spec_slug="triage", metadata={"evidence": f"See run {RUN}."})]
        self.records.disputes.append(incident)
        self.assertIs(self.evidence()["disputed"], True)

    def test_a_dispute_listing_that_ignores_full_is_incomplete(self):
        def slim_disputes(path):
            if "kinds=" in path:
                path = path.replace("full=true", "full=false")
            return self.records.read(path)

        self.assertFalse(self.evidence(read=slim_disputes)["owners_complete"])

    def test_unlanded_car_is_disputed(self):
        self.records.cars[RUN][0]["metadata"].update(unlanded="true", outcome="unlanded")
        self.assertIs(self.evidence()["disputed"], True)

    def test_missing_owner_non_200_and_failed_control_retain(self):
        self.assertEqual(self.evidence(owner={})["outcome"], "unknown")
        def unreadable(path):
            return (403, {}) if path == f"/api/jobs/{RUN}" else self.records.read(path)
        self.assertFalse(self.evidence(read=unreadable)["owners_complete"])
        self.records.runs[CONTROL]["status"] = "open"
        self.assertEqual(self.evidence()["outcome"], "unknown")
        self.assertFalse(self.evidence()["owners_complete"])

    def test_truncated_evidence_is_incomplete(self):
        def truncated(path):
            status, body = self.records.read(path)
            if CAR in path and path.endswith("/review-history"):
                body["total"] += 1
            return status, body
        self.assertFalse(self.evidence(read=truncated)["owners_complete"])


if __name__ == "__main__":
    unittest.main()
