"""Tests for check_jobs: python3 -m unittest discover -s ci"""

import copy
import tempfile
import unittest
from pathlib import Path

import check_jobs

ROOT = Path(__file__).resolve().parent.parent
CI = ROOT / ".github" / "workflows" / "ci.yml"
GUARD = ROOT / ".github" / "workflows" / "ci-jobs.yml"


def sound() -> dict:
    jobs = {j: {} for j in check_jobs.EXPECTED_JOBS}
    jobs["check"] = {"strategy": {"matrix": {"include": [
        {"os": os, "target": target, "architecture": arch}
        for os, (target, arch) in check_jobs.EXPECTED_TARGETS.items()
    ]}}}
    jobs["driver"] = {"strategy": {"matrix": {"os": list(check_jobs.EXPECTED_DRIVER_OS)}}}
    jobs["all"] = {"needs": sorted(check_jobs.EXPECTED_JOBS - {"all"})}
    for name, body in jobs.items():
        body["runs-on"] = (
            check_jobs.MATRIX_RUNNER if name in check_jobs.MATRIX_JOBS else check_jobs.FIXED_RUNNER
        )
    return {True: {"push": {"branches": ["main"]}, "pull_request": None}, "jobs": jobs}


class Problems(unittest.TestCase):
    def test_the_repository_workflow_is_sound(self) -> None:
        self.assertEqual(check_jobs.main(str(CI), str(GUARD)), 0)

    def test_a_sound_workflow_has_none(self) -> None:
        self.assertEqual(check_jobs.problems(sound()), [])

    def test_a_missing_job_is_one(self) -> None:
        w = sound()
        del w["jobs"]["race"]
        found = check_jobs.problems(w)
        self.assertTrue(any("jobs are" in p for p in found), found)

    def test_a_missing_platform_is_one(self) -> None:
        w = sound()
        w["jobs"]["check"]["strategy"]["matrix"]["include"].pop()
        self.assertEqual(len(check_jobs.problems(w)), 1)

    def test_a_wrong_or_duplicate_native_lane_is_one(self) -> None:
        for field, value in [("target", "x86_64-pc-windows-msvc"), ("architecture", "x64")]:
            w = sound()
            w["jobs"]["check"]["strategy"]["matrix"]["include"][-1][field] = value
            self.assertEqual(len(check_jobs.problems(w)), 1)
        w = sound()
        lanes = w["jobs"]["check"]["strategy"]["matrix"]["include"]
        lanes.append(lanes[-1])
        self.assertEqual(len(check_jobs.problems(w)), 1)

    def test_excluding_a_native_lane_is_one(self) -> None:
        w = sound()
        w["jobs"]["check"]["strategy"]["matrix"]["exclude"] = [{"os": "windows-11-arm"}]
        self.assertEqual(len(check_jobs.problems(w)), 1)

    def test_the_native_lanes_are_exactly_four_and_none_is_macos(self) -> None:
        self.assertEqual(len(check_jobs.EXPECTED_TARGETS), 4)
        self.assertFalse(any("macos" in os for os in check_jobs.EXPECTED_TARGETS))
        w = sound()
        w["jobs"]["check"]["strategy"]["matrix"]["include"].append(
            {"os": "macos-latest", "target": "aarch64-apple-darwin", "architecture": "arm64"}
        )
        self.assertEqual(len(check_jobs.problems(w)), 1)

    def test_the_driver_runs_on_exactly_linux_and_windows(self) -> None:
        self.assertEqual(check_jobs.EXPECTED_DRIVER_OS, ["ubuntu-latest", "windows-latest"])
        for runners in [
            ["ubuntu-latest"],
            ["windows-latest"],
            ["ubuntu-latest", "windows-latest", "macos-latest"],
            ["ubuntu-latest", "windows-latest", "windows-latest"],
            ["ubuntu-latest", "macos-latest"],
            [],
        ]:
            w = sound()
            w["jobs"]["driver"]["strategy"]["matrix"]["os"] = runners
            found = check_jobs.problems(w)
            self.assertEqual(len(found), 1, runners)
            self.assertIn("`driver` matrix", found[0])
        w = sound()
        w["jobs"]["driver"]["strategy"]["matrix"]["include"] = [{"os": "macos-latest"}]
        self.assertEqual(len(check_jobs.problems(w)), 1)
        w = sound()
        del w["jobs"]["driver"]["strategy"]
        self.assertEqual(len(check_jobs.problems(w)), 1)

    def test_a_noncanonical_runner_is_one_for_every_job(self) -> None:
        for job in sorted(check_jobs.EXPECTED_JOBS):
            for runner in ["macos-latest", "windows-latest", "ubuntu-22.04", ["macos-latest"]]:
                w = sound()
                w["jobs"][job]["runs-on"] = runner
                found = check_jobs.problems(w)
                self.assertEqual(len(found), 1, (job, runner))
                self.assertIn(f"job `{job}` runs on", found[0])

    def test_a_valid_matrix_with_a_fixed_runner_is_one(self) -> None:
        for job in sorted(check_jobs.MATRIX_JOBS):
            w = sound()
            w["jobs"][job]["runs-on"] = "ubuntu-latest"
            self.assertEqual(len(check_jobs.problems(w)), 1, job)

    def test_a_gate_missing_a_job_is_one(self) -> None:
        w = copy.deepcopy(sound())
        w["jobs"]["all"]["needs"].remove("miri")
        self.assertEqual(len(check_jobs.problems(w)), 1)

    def test_no_jobs_is_one(self) -> None:
        self.assertEqual(check_jobs.problems({True: "push"}), ["the workflow has no `jobs` mapping"])
        self.assertEqual(len(check_jobs.problems(None)), 1)

    def test_a_missing_trigger_is_one(self) -> None:
        w = sound()
        del w[True]["pull_request"]
        self.assertEqual(check_jobs.problems(w), ["CI does not run on `pull_request`"])

    def test_a_path_filter_is_one(self) -> None:
        w = sound()
        w[True]["pull_request"] = {"paths": ["crates/**"]}
        found = check_jobs.problems(w)
        self.assertEqual(len(found), 1)
        self.assertIn("every PR", found[0])

    def test_a_filtered_guard_fails(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            guard = Path(d) / "ci-jobs.yml"
            guard.write_text(GUARD.read_text().replace("  pull_request:\n", "  pull_request:\n    paths: [ci/**]\n"))
            self.assertEqual(check_jobs.main(str(CI), str(guard)), 1)

    def test_a_job_without_a_runner_is_one(self) -> None:
        w = sound()
        w["jobs"]["miri"] = {"runs_on": "ubuntu-latest"}
        self.assertEqual(check_jobs.problems(w), ["job `miri` has no `runs-on`"])

    def test_a_duplicate_job_fails(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            dup = Path(d) / "ci.yml"
            dup.write_text(CI.read_text() + "\n  race:\n    runs-on: ubuntu-latest\n")
            self.assertEqual(check_jobs.main(str(dup)), 1)

    def test_unparsable_yaml_fails(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            bad = Path(d) / "ci.yml"
            bad.write_text("jobs:\n  race:\n    - run: a -- b:: c\n   bad: [\n")
            self.assertEqual(check_jobs.main(str(bad)), 1)


if __name__ == "__main__":
    unittest.main()
