#!/usr/bin/env python3
"""Deterministic self-checks for benchmark parsing and result schema."""
from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

# `python3 -I` (isolated mode) removes the script directory from sys.path, so the
# sibling module under test has to be put back explicitly before importing it.
sys.path.insert(0, str(Path(__file__).resolve().parent))

import benchmark


class ParserTests(unittest.TestCase):
    def test_parse_ps_time_formats(self) -> None:
        self.assertAlmostEqual(benchmark.parse_ps_time("0:00.01"), 0.01)
        self.assertAlmostEqual(benchmark.parse_ps_time("9:14.34"), 554.34)
        self.assertAlmostEqual(benchmark.parse_ps_time("01:02.03"), 62.03)
        self.assertAlmostEqual(benchmark.parse_ps_time("1:02:03.04"), 3723.04)

    def test_parse_ps_table_and_descendants(self) -> None:
        output = "\n".join(
            [
                " 100 1 0:01.00 1000 /bin/root",
                " 101 100 0:00.50 500 /bin/child",
                " 102 101 0:00.25 250 /bin/grandchild",
                " 200 1 0:02.00 2000 /bin/unrelated",
            ]
        )
        processes = benchmark.parse_ps_table(output)
        tree = benchmark.process_tree(100, processes)
        self.assertEqual([item["pid"] for item in tree], [100, 101, 102])
        self.assertEqual(sum(item["rss_kib"] for item in tree), 1750)
        self.assertAlmostEqual(
            sum(item["cpu_time_seconds"] for item in tree),
            1.75,
        )

    def test_percentile_uses_linear_interpolation(self) -> None:
        self.assertEqual(benchmark.percentile([1.0, 2.0, 3.0, 4.0], 0.5), 2.5)
        self.assertEqual(benchmark.percentile([], 0.5), None)

    def test_launch_directories_are_candidate_scoped(self) -> None:
        raw = Path("/tmp/benchmark/raw")
        tauri = benchmark.launch_directory(raw, "tauri", 0, "process_cold")
        slint = benchmark.launch_directory(raw, "slint", 0, "process_cold")
        self.assertNotEqual(tauri, slint)
        self.assertEqual(tauri, raw / "launches" / "tauri" / "00-process_cold")
        self.assertEqual(slint, raw / "launches" / "slint" / "00-process_cold")

    def test_idle_summary_computes_interval_cpu(self) -> None:
        samples = [
            {
                "timestamp_ns": 0,
                "process_count": 1,
                "rss_sum_kib": 1000,
                "cpu_time_seconds_sum": 1.0,
                "pids": [1],
                "per_process": [],
            },
            {
                "timestamp_ns": 2_000_000_000,
                "process_count": 1,
                "rss_sum_kib": 1200,
                "cpu_time_seconds_sum": 1.2,
                "pids": [1],
                "per_process": [],
            },
        ]
        summary = benchmark.summarize_idle(samples)
        self.assertAlmostEqual(summary["cpu_percent_one_core"], 10.0)
        self.assertEqual(summary["rss_sum_kib"]["median"], 1100.0)


class ProcessSamplingTests(unittest.TestCase):
    """The `ps` collector must survive a transient host stall."""

    def setUp(self) -> None:
        self.original_command = benchmark.PS_COMMAND
        self.original_attempts = benchmark.PS_SAMPLE_ATTEMPTS
        self.original_timeout = benchmark.PS_SAMPLE_TIMEOUT_SECONDS
        self.original_retry = benchmark.PS_SAMPLE_RETRY_SECONDS
        benchmark.PS_SAMPLE_RETRY_SECONDS = 0.0

    def tearDown(self) -> None:
        benchmark.PS_COMMAND = self.original_command
        benchmark.PS_SAMPLE_ATTEMPTS = self.original_attempts
        benchmark.PS_SAMPLE_TIMEOUT_SECONDS = self.original_timeout
        benchmark.PS_SAMPLE_RETRY_SECONDS = self.original_retry

    def test_sample_retries_after_a_transient_timeout(self) -> None:
        calls: list[int] = []

        class FakeCompleted:
            returncode = 0
            stdout = " 100 1 0:01.00 1000 /bin/root\n"
            stderr = ""

        def fake_run(command, **kwargs):
            calls.append(1)
            if len(calls) == 1:
                raise subprocess.TimeoutExpired(cmd=command, timeout=kwargs.get("timeout"))
            return FakeCompleted()

        benchmark.PS_COMMAND = ["ps", "-axo", "pid=,ppid=,time=,rss=,comm="]
        original_run = benchmark.subprocess.run
        benchmark.subprocess.run = fake_run
        try:
            sample = benchmark.sample_process_tree(100)
        finally:
            benchmark.subprocess.run = original_run
        self.assertEqual(len(calls), 2)
        self.assertEqual(sample["process_count"], 1)
        self.assertEqual(sample["rss_sum_kib"], 1000)

    def test_sample_fails_after_all_attempts(self) -> None:
        calls: list[int] = []

        def fake_run(command, **kwargs):
            calls.append(1)
            raise subprocess.TimeoutExpired(cmd=command, timeout=kwargs.get("timeout"))

        benchmark.PS_COMMAND = ["ps", "-axo", "pid=,ppid=,time=,rss=,comm="]
        benchmark.PS_SAMPLE_ATTEMPTS = 3
        original_run = benchmark.subprocess.run
        benchmark.subprocess.run = fake_run
        try:
            with self.assertRaises(RuntimeError) as caught:
                benchmark.sample_process_tree(100)
        finally:
            benchmark.subprocess.run = original_run
        self.assertEqual(len(calls), 3)
        self.assertIn("3 attempts", str(caught.exception))


class SchemaTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        self.base = Path(self.temporary.name)
        self.binary = self.base / "binary"
        self.binary.write_bytes(b"binary")
        self.raw = self.base / "raw" / benchmark.RAW_SAMPLES
        self.raw.parent.mkdir(parents=True)
        self.raw.write_text("")
        self.result = {
            "schema_version": benchmark.SCHEMA_VERSION,
            "platform": "macos",
            "candidates": {},
            "platforms": {"windows": "unverified", "linux": "unverified"},
            "raw_evidence": [f"raw/{benchmark.RAW_SAMPLES}"],
        }
        for name in ("tauri", "slint"):
            self.result["candidates"][name] = {
                "artifact": {
                    "binary": {"path": str(self.binary), "size_bytes": 6},
                    "minimal_app_bundle": {"path": str(self.binary), "size_bytes": 6},
                },
                "startup": {
                    "all_ms": [10.0],
                    "process_cold_ms": [10.0],
                    "warm_ms": [],
                    "p50_ms": 10.0,
                    "p95_ms": 10.0,
                    "samples": [],
                    "cold_cache": {"status": "blocked", "reason": "test"},
                },
                "idle": {"sample_count": 1, "rss_sum_kib": {"median": 1000}},
                "gpu": {"status": "blocked", "reason": "test"},
            }

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def validate(self):
        return benchmark.validate_result(self.result, self.base)

    def test_valid_fixture_passes(self) -> None:
        self.assertEqual(self.validate(), [])

    def test_missing_raw_evidence_fails(self) -> None:
        self.raw.unlink()
        self.assertTrue(any("raw evidence path" in error for error in self.validate()))

    def test_negative_startup_fails(self) -> None:
        self.result["candidates"]["tauri"]["startup"]["all_ms"] = [-1.0]
        self.assertTrue(any("non-negative" in error for error in self.validate()))

    def test_unverified_platform_contract_is_required(self) -> None:
        self.result["platforms"]["linux"] = "verified"
        self.assertTrue(any("unverified" in error for error in self.validate()))

    def test_result_round_trip_is_deterministic(self) -> None:
        path = self.base / "result.json"
        benchmark.write_json(path, self.result)
        self.assertEqual(json.loads(path.read_text()), self.result)

    def test_empty_artifact_path_fails(self) -> None:
        self.result["candidates"]["tauri"]["artifact"]["binary"]["path"] = ""
        self.assertTrue(any("non-empty string" in error for error in self.validate()))

    def test_missing_artifact_path_fails(self) -> None:
        self.result["candidates"]["tauri"]["artifact"]["binary"]["path"] = str(
            self.base / "does-not-exist"
        )
        self.assertTrue(any("does not exist" in error for error in self.validate()))

    def test_empty_raw_evidence_path_fails(self) -> None:
        self.result["raw_evidence"] = [""]
        self.assertTrue(any("non-empty string" in error for error in self.validate()))

    def test_published_percentiles_must_match_the_samples(self) -> None:
        self.result["candidates"]["tauri"]["startup"]["p95_ms"] = 999.0
        self.assertTrue(any("p95_ms" in error for error in self.validate()))

    def test_all_ms_must_match_cold_plus_warm(self) -> None:
        self.result["candidates"]["slint"]["startup"]["all_ms"] = [10.0, 20.0]
        self.result["candidates"]["slint"]["startup"]["p50_ms"] = 15.0
        self.result["candidates"]["slint"]["startup"]["p95_ms"] = 19.5
        self.assertTrue(
            any("process_cold_ms + warm_ms" in error for error in self.validate())
        )

    def test_percentiles_recompute_after_sample_change(self) -> None:
        startup = self.result["candidates"]["tauri"]["startup"]
        startup["all_ms"] = [10.0, 20.0, 30.0]
        startup["process_cold_ms"] = [10.0]
        startup["warm_ms"] = [20.0, 30.0]
        startup["p50_ms"] = benchmark.percentile([10.0, 20.0, 30.0], 0.50)
        startup["p95_ms"] = benchmark.percentile([10.0, 20.0, 30.0], 0.95)
        self.assertEqual(self.validate(), [])


if __name__ == "__main__":
    unittest.main()
