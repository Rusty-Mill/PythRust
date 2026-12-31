"""Download the raw benchmark evidence into docs/benchmarks and verify it.

Usage: python ci/fetch_evidence.py [ARCHIVE]

The evidence (timings, disassembly and logs behind the reports) is a GitHub
release asset, not tracked files (D504). The bench tests re-verify it, so
run this before them. ARCHIVE is a local copy, for use offline. Published
evidence never changes: new evidence is a new release, and a new pin here.
"""

import hashlib
import io
import sys
import tarfile
import time
import urllib.request
from pathlib import Path

URL = (
    "https://github.com/Rusty-Mill/PythRust/releases/download/"
    "benchmark-evidence-v1/benchmark-evidence-v1.tar.gz"
)
SHA256 = "68340820a041ee076638abe36f15a9c440924a310ead26d8508c81a26132196e"
ROOT = Path(__file__).resolve().parent.parent
FOLDER = "docs/benchmarks/"
ATTEMPTS = 3


def download(url: str) -> bytes:
    """The asset's bytes, retrying a failed transfer."""
    for attempt in range(1, ATTEMPTS + 1):
        try:
            with urllib.request.urlopen(url, timeout=60) as reply:
                return reply.read()
        except OSError as error:
            if attempt == ATTEMPTS:
                raise
            print(f"attempt {attempt} failed: {error}; retrying", file=sys.stderr)
            time.sleep(5 * attempt)
    raise AssertionError("unreachable")


def unpack(data: bytes, sha256: str, root: Path) -> int:
    """Extract a verified archive under `root`; the number of files."""
    actual = hashlib.sha256(data).hexdigest()
    if actual != sha256:
        raise ValueError(f"evidence archive has SHA-256 {actual}, expected {sha256}")
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        files = [member for member in archive.getmembers() if member.isfile()]
        for member in files:
            if not member.name.startswith(FOLDER) or member.name.endswith(".md"):
                raise ValueError(f"unexpected file in the evidence archive: {member.name}")
        archive.extractall(root, members=files, filter="data")
    return len(files)


def main(args: list[str]) -> int:
    if len(args) > 1:
        print(__doc__, file=sys.stderr)
        return 2
    data = Path(args[0]).read_bytes() if args else download(URL)
    print(f"{unpack(data, SHA256, ROOT)} evidence files in {FOLDER}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
