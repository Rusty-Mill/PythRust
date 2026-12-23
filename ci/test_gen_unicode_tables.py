"""The checked-in Unicode tables are CPython's answers (D238)."""

import unicodedata
import unittest

import gen_unicode_tables as gen


class Tables(unittest.TestCase):
    def test_runs_are_sorted_and_disjoint(self) -> None:
        runs = gen.ranges(lambda c: c in "ab" or c == "z")
        self.assertEqual(runs, [(0x61, 0x62), (0x7a, 0x7a)])

    @unittest.skipUnless(unicodedata.unidata_version == gen.VERSION, "needs CPython 3.13")
    def test_checked_in_file_is_current(self) -> None:
        self.assertEqual(gen.main(["--check"]), 0)

    @unittest.skipUnless(unicodedata.unidata_version == gen.VERSION, "needs CPython 3.13")
    def test_counts_and_boundaries(self) -> None:
        alpha, digit = (gen.ranges(p) for _, p, _ in gen.PREDICATES)
        self.assertEqual((len(alpha), len(digit)), (660, 83))
        self.assertEqual(sum(hi - lo + 1 for lo, hi in alpha), 136726)
        self.assertEqual(sum(hi - lo + 1 for lo, hi in digit), 808)


if __name__ == "__main__":
    unittest.main()
