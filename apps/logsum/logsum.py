# logsum: summarize a CSV by a key column.
# The second app (docs/roadmap.md#second-app-log-summarizer). This is the
# CPython version, the oracle for the Pythrust one; it keeps to what
# Pythrust supports, so the two run from one source.
#
#   logsum.py FILE KEY VALUE
#
# FILE has a header line. For every key in column KEY it prints how many
# rows it has and the sum, min, max and mean of the integers in column VALUE,
# sorted by key. A row with too few fields or a non-integer VALUE is
# skipped and counted. Fields split on "," and are stripped: no quoting.
import sys


def column(header: list[str], name: str) -> int:
    for i in range(len(header)):
        if header[i].strip() == name:
            return i
    return -1


def summarize(
    path: str,
    key: str,
    value: str,
    count: dict[str, int],
    total: dict[str, int],
    low: dict[str, int],
    high: dict[str, int],
) -> int:
    skipped = 0
    with open(path, "r", encoding="utf-8") as f:
        first = True
        k = -1
        v = -1
        for line in f:
            fields = line.strip().split(",")
            if first:
                first = False
                k = column(fields, key)
                v = column(fields, value)
                if k < 0 or v < 0:
                    return -1
                continue
            if line.strip() == "":
                continue
            if len(fields) <= k or len(fields) <= v:
                skipped += 1
                continue
            try:
                n = int(fields[v].strip())
            except ValueError:
                skipped += 1
                continue
            name = fields[k].strip()
            if name in count:
                count[name] += 1
                total[name] += n
                if n < low[name]:
                    low[name] = n
                if n > high[name]:
                    high[name] = n
            else:
                count[name] = 1
                total[name] = n
                low[name] = n
                high[name] = n
    return skipped


def main() -> None:
    if len(sys.argv) < 4:
        print("usage: logsum FILE KEY VALUE")
        return
    count: dict[str, int] = {}
    total: dict[str, int] = {}
    low: dict[str, int] = {}
    high: dict[str, int] = {}
    skipped = summarize(sys.argv[1], sys.argv[2], sys.argv[3], count, total, low, high)
    if skipped < 0:
        print("no such column")
        return
    print(f"{sys.argv[2]:<12}{'rows':>6}{'sum':>10}{'min':>8}{'max':>8}{'mean':>9}")
    for name in sorted(count):
        mean = total[name] / count[name]
        head = f"{name:<12}{count[name]:>6}{total[name]:>10}"
        print(head + f"{low[name]:>8}{high[name]:>8}{mean:>9.2f}")
    print(f"skipped {skipped}")


main()
