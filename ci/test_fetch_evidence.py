"""Evidence is extracted only from the pinned bytes, and only where it belongs."""

import hashlib
import io
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import fetch_evidence


def archive(*names: str) -> tuple[bytes, str]:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as out:
        for name in names:
            info = tarfile.TarInfo(name)
            info.size = 2
            out.addfile(info, io.BytesIO(b"{}"))
    data = buffer.getvalue()
    return data, hashlib.sha256(data).hexdigest()


class Unpack(unittest.TestCase):
    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_extracts_verified_files(self) -> None:
        data, digest = archive("docs/benchmarks/a.json", "docs/benchmarks/logs/b.log")
        self.assertEqual(fetch_evidence.unpack(data, digest, self.root), 2)
        self.assertEqual((self.root / "docs/benchmarks/logs/b.log").read_bytes(), b"{}")

    def test_wrong_digest_extracts_nothing(self) -> None:
        data, digest = archive("docs/benchmarks/a.json")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            fetch_evidence.unpack(data + b"x", digest, self.root)
        self.assertEqual(list(self.root.iterdir()), [])

    def test_files_elsewhere_and_reports_are_refused(self) -> None:
        for name in ("src/main.rs", "docs/benchmarks/card808.md", "../docs/benchmarks/a.json"):
            data, digest = archive("docs/benchmarks/a.json", name)
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "unexpected file"):
                fetch_evidence.unpack(data, digest, self.root)
            self.assertEqual(list(self.root.iterdir()), [])

    def test_parent_segments_cannot_escape(self) -> None:
        data, digest = archive("docs/benchmarks/../../../escaped.json")
        with self.assertRaises(tarfile.FilterError):
            fetch_evidence.unpack(data, digest, self.root)
        self.assertFalse((self.root.parent / "escaped.json").exists())


class Download(unittest.TestCase):
    def test_retries_then_gives_up(self) -> None:
        with (
            patch.object(fetch_evidence.time, "sleep"),
            patch.object(fetch_evidence.urllib.request, "urlopen", side_effect=OSError("down")) as get,
            self.assertRaises(OSError),
        ):
            fetch_evidence.download("https://example.invalid/")
        self.assertEqual(get.call_count, fetch_evidence.ATTEMPTS)


if __name__ == "__main__":
    unittest.main()
