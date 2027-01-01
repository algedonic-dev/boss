import copy
import importlib.util
import json
from pathlib import Path
import unittest

HERE = Path(__file__).parent

def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module

class DeclarationTests(unittest.TestCase):
    def fixture(self, name):
        return json.loads((HERE / "tests/fixtures" / name).read_text())

    def holds(self, job):
        reader = load("declaration", HERE / "dev-declaration.py")
        self.assertTrue(reader.recognized(job))
        for change in (
            lambda j: j["metadata"].update(namespace="boss"),
            lambda j: j["metadata"].update(name="dev-build-foreign"),
            lambda j: j["spec"]["template"]["spec"].update(hostPID=True),
            lambda j: j["spec"]["template"]["spec"].update(hostPID=0),
            lambda j: j["spec"]["template"]["spec"].update(automountServiceAccountToken=True),
            lambda j: j["spec"]["template"]["spec"]["containers"][0]["volumeMounts"].append({"name":"forge-read", "mountPath":"/token"}),
            lambda j: j["spec"]["template"]["spec"]["containers"][0].update(envFrom=[{"secretRef":{"name":"forge-read"}}]),
            lambda j: j["spec"]["template"]["spec"]["containers"][0].update(serviceAccountName="dev-session"),
            lambda j: j["spec"]["template"]["metadata"]["labels"].update({"controller-uid":"foreign"}),
            lambda j: j["spec"].update(activeDeadlineSeconds=999999),
        ):
            with self.subTest(change=change):
                forged = copy.deepcopy(job)
                change(forged)
                self.assertFalse(reader.recognized(forged))
        self.assertFalse(reader.recognized({"metadata":{"labels":job["metadata"]["labels"]}}))

    def test_native_defaulted_job_matches_owning_factory(self):
        # The private-TMP form (a6d995ae), under the bootstrap that sets
        # its mode.
        self.holds(self.fixture("defaulted-dev-job.json"))

    def test_a_job_launched_before_the_private_tmp_is_still_declared(self):
        # The API-defaulted Job as it was read before a6d995ae, whole:
        # emptyDir /tmp and the 3b1b901a bootstrap, which sets no mode.
        self.holds(self.fixture("defaulted-dev-job-shared-tmp.json"))

    def test_a_worker_being_deleted_is_still_declared(self):
        # Backlog 691d0ba4: Job dev-build-9f9974b683ad4583 was read seconds
        # after its retirement, 2026-12-28, and reported as undeclared.
        reader = load("declaration", HERE / "dev-declaration.py")
        for name in ("defaulted-dev-job.json", "defaulted-dev-job-shared-tmp.json"):
            job = self.fixture(name)
            job["metadata"].update(deletionTimestamp="2026-12-28T00:11:16Z", deletionGracePeriodSeconds=0,
                                   finalizers=["foregroundDeletion"])
            before = copy.deepcopy(job)
            self.holds(job)
            self.assertEqual(job, before, "the reader changes nothing it is handed")
            self.assertFalse(reader.FACTORY.native_job_matches(job), "the doors that run still refuse it")
            self.assertEqual(reader.FACTORY.worker_error(job), "worker Job is retiring")
            job["metadata"]["finalizers"].append("example.invalid/held")
            self.assertFalse(reader.recognized(job))

    def test_neither_form_is_declared_under_the_other_forms_bootstrap(self):
        # Review 7fe93840 on car 909a8593: the private-TMP fixture carried
        # the 3b1b901a bootstrap and was recognised.
        reader = load("declaration", HERE / "dev-declaration.py")
        bootstrap = lambda job: job["spec"]["template"]["spec"]["initContainers"][0]["command"]
        private, shared = self.fixture("defaulted-dev-job.json"), self.fixture("defaulted-dev-job-shared-tmp.json")
        bootstrap(private)[2], bootstrap(shared)[2] = bootstrap(shared)[2], bootstrap(private)[2]
        self.assertFalse(reader.recognized(private), "a private TMP whose bootstrap never sets its mode")
        self.assertFalse(reader.recognized(shared))


if __name__ == "__main__":
    unittest.main()
