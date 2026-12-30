//! Tuples and lists whose slots are numbers, bools or `None` (the plain
//! push and field read of `codegen/seq.rs`), string literals (one shared
//! object each) and reused freed objects, against `run`.
use std::fs;
use std::path::Path;
use std::process::Command;

mod common;

/// Programs that build, read, share and drop small sequences and strings
/// many times over, with plain and counted slots side by side.
fn cases() -> Vec<&'static str> {
    vec![
        // Plain fields of each kind, read back and printed whole.
        "def tri(a: int) -> tuple[int, float, bool]:\n    return (a, a / 2, a % 2 == 0)\ntotal = 0\nfor i in range(200):\n    x, y, z = tri(i)\n    if z:\n        total += x\n    else:\n        total -= int(y)\nprint(total, tri(7), tri(-8))\n",
        // A counted field between plain ones keeps its count.
        "def tag(i: int) -> tuple[int, str, float]:\n    return (i, \"n\" + str(i), i * 0.5)\nkept = []\nfor i in range(100):\n    a, s, f = tag(i)\n    if i % 25 == 0:\n        kept.append(s)\nprint(kept, tag(3))\n",
        // Lists of plain items: literals, appends, growth past the kept buffers.
        "total = 0\nfor i in range(300):\n    xs = [i, i + 1, i + 2]\n    xs.append(i * 2)\n    total += xs[1] + xs[3] + len(xs)\nbig = []\nfor i in range(100):\n    big.append(i * 1.5)\nflags = [True, False]\nflags.append(True)\nprint(total, big[0], big[99], len(big), flags)\n",
        // Nested and optional slots are counted as before.
        "def pair(i: int) -> tuple[list[int], int | None]:\n    if i % 2 == 0:\n        return ([i], None)\n    return ([i, i], i)\nseen = 0\nfor i in range(50):\n    xs, n = pair(i)\n    seen += len(xs)\n    if n is not None:\n        seen += n\nprint(seen, pair(1), pair(2))\n",
        // A freed object comes back as another type, empty.
        "for i in range(100):\n    a = [i]\n    b = (i, \"s\")\n    c = [\"t\", \"u\"]\n    d = (1.5, i)\n    e = {i: i}\nprint(a, b, c, d, e)\n",
        // Objects: plain and counted fields set, replaced and read.
        "class P:\n    def __init__(self, x: int, w: float, name: str) -> None:\n        self.x = x\n        self.w = w\n        self.name = name\n        self.ok = x % 2 == 0\n\n    def norm(self) -> float:\n        return self.x * self.w\n\ntotal = 0.0\nnames = []\nfor i in range(200):\n    p = P(i, 0.5, \"p\" + str(i))\n    total += p.norm()\n    p.x = p.x + 1\n    p.w = total\n    p.name = p.name + \"!\"\n    if p.ok and i % 50 == 0:\n        names.append(p.name)\nprint(total, names, p.x, p.w, p.ok)\n",
        // Counted fields of every kind, read many times, through two classes.
        "class Leaf:\n    def __init__(self, name: str, kids: list[int], pair: tuple[str, int]) -> None:\n        self.name = name\n        self.kids = kids\n        self.pair = pair\n\nclass Tree:\n    def __init__(self, leaf: Leaf, other: Leaf | None) -> None:\n        self.leaf = leaf\n        self.other = other\n\na = Leaf(\"a\", [1, 2], (\"p\", 3))\nb = Tree(Leaf(\"b\", [4], (\"q\", 5)), a)\ntotal = 0\nfor i in range(300):\n    total += len(b.leaf.name) + b.leaf.kids[0] + b.leaf.pair[1] + len(b.leaf.pair[0])\n    n = b.other\n    if n is not None:\n        total += len(n.kids) + len(n.name)\nt = (\"x\", [1.5], {1: \"y\"}, None, 7)\nprint(total, t[0], t[1], t[2], t[3], t[4], b.leaf.pair, a.kids)\n",
        // Dicts and sets keyed by ints that crowd a table's low bits, and by strings.
        "d = {}\nfor i in range(400):\n    d[i * 1048576] = i\n    d[-i] = i\ns = set()\nfor i in range(300):\n    s.add(i % 37)\nw = {}\nfor i in range(300):\n    k = \"k\" + str(i % 41)\n    if k in w:\n        w[k] = w[k] + 1\n    else:\n        w[k] = 1\ntotal = 0\nfor i in range(400):\n    total += d[i * 1048576] + d[-i]\n    if (i * 1048576 + 1) in d:\n        total += 1000000\ndel d[0]\nprint(total, len(d), len(s), 36 in s, 37 in s, len(w), w[\"k7\"], 1048576 in d, 0 in d)\n",
        // One literal, used many ways: shared, stored, compared, joined.
        "def name() -> str:\n    return \"key\"\nwords = []\nfor i in range(40):\n    w = name()\n    words.append(w)\n    words.append(\"key\")\nline = \"\"\nfor w in words:\n    if w == \"key\":\n        line += w[0]\nprint(len(words), line, name() + \":\" + \"key\", \"\" + \"\", len(\"héllo\"), \"héllo\"[1])\n",
        // `enumerate` and `zip` whose parts go straight to the loop's targets.
        "xs = [3, 1, 2]\nnames = [\"a\", \"bb\", \"ccc\", \"dddd\"]\nfor i, x in enumerate(xs):\n    print(i, x)\nfor i, n in enumerate(names, 10):\n    print(i, n)\nfor a, b in zip(xs, names):\n    print(a, b)\nfor i, (p, q) in enumerate(zip(names, xs)):\n    print(i, p, q)\nfor a2, b2, c2 in zip(xs, names, range(100)):\n    print(a2, b2, c2)\nfor pair in enumerate(names):\n    print(pair)\ngrow = [1, 2]\nfor i, g in enumerate(grow):\n    if i < 3:\n        grow.append(g * 10)\nprint(grow)\npairs = [(i, n) for i, n in enumerate(names) if i != 1]\nprint(pairs)\ntotal = [i * x for i, x in enumerate(xs)]\nprint(total)\nd = {\"k\": 1, \"j\": 2}\nfor i, k in enumerate(d):\n    print(i, k)\nfor k, (j, v) in zip(d, enumerate(d.values())):\n    print(k, j, v)\ni = 99\nx = 98\nfor i, x in enumerate([]):\n    print(\"never\")\nprint(i, x)\nfor i, x in enumerate(xs):\n    if x == 1:\n        break\nelse:\n    print(\"no break\")\nprint(i, x)\nstrs = [\"p\", \"q\"]\nout = []\nfor i, s in enumerate(strs):\n    out.append(s + str(i))\n    s = \"changed\"\nprint(s)\nprint(out, strs)\nprint(sum(i * x for i, x in enumerate(xs)))\n",
        // Sorts, membership, slices and dict reads on their short paths.
        "xs = [5, -3, 0, 9, -3, 7]\nxs.sort()\nprint(xs)\nxs.sort(reverse=True)\nprint(xs)\nws = [\"pear\", \"fig\", \"apple\", \"fig\", \"\", \"é\", \"z\"]\nws.sort()\nprint(ws)\nws.sort(reverse=True)\nprint(ws)\nfs = [2.5, -1.0, 0.0, 9.75]\nfs.sort()\nprint(fs)\nbs = [True, False, True]\nbs.sort()\nprint(bs)\nts = [(2, \"b\"), (1, \"z\"), (2, \"a\")]\nts.sort()\nprint(ts)\nprint(3 in xs, 9 in xs, -3 in xs, \"fig\" in ws, \"figs\" in ws, 2.5 in fs, True in bs)\nprint(xs[1:4], xs[:2], xs[4:], xs[::2], xs[::-1], xs[-2:], xs[5:1], xs[1:99], ws[1:3], ws[::-2])\npart = ws[2:5]\npart.append(\"new\")\nprint(part, len(ws))\nd = {}\nfor i in range(50):\n    d[i] = \"v\" + str(i % 5)\n    d[i] = d[i] + \"!\"\nprint(d[7], d[49], 50 in d, 49 in d, len(d))\ne = {\"a\": 1.5, \"b\": 2.5}\ne[\"a\"] = e[\"a\"] + e[\"b\"]\nprint(e, e[\"a\"])\ng = {True: [1], False: [2]}\ng[True].append(3)\nprint(g)\nh = {(1, \"x\"): 1, (2, \"y\"): 2}\nprint(h[(2, \"y\")], (1, \"x\") in h, (1, \"y\") in h)\n",
        // A dict's items, whose key and value go straight to the loop's targets.
        "d = {\"a\": 1, \"bb\": 2, \"ccc\": 3}\nfor k, v in d.items():\n    print(k, v)\nfor pair in d.items():\n    print(pair)\ne = {1: (\"x\", [1.5]), 2: (\"y\", [])}\nfor n, (name, vals) in e.items():\n    vals.append(n * 1.0)\n    print(n, name, vals)\nprint(e)\nout = [key + str(val) for key, val in d.items() if val != 2]\nprint(out)\nk = \"before\"\nv = -1\nfor k, v in {}.items():\n    print(\"never\")\nprint(k, v)\nfor k, v in d.items():\n    if v == 2:\n        break\nprint(k, v)\nnested = {\"p\": {\"q\": 1}, \"r\": {}}\nfor outer, inner in nested.items():\n    for ik, iv in inner.items():\n        print(outer, ik, iv)\n    inner[\"new\"] = 5\nprint(nested)\ntot = 0\nfor kk, vv in d.items():\n    d[kk] = vv * 10\n    tot += d[kk]\nprint(tot, d)\n",
        // String slices, replace, shared characters, and list copies and extends.
        "s = \"the quick brown fox jumps over the lazy dog\"\nw = \"héllo wörld\"\nprint(s[4:9], s[:3], s[-3:], s[::7], s[::-1], s[10:4], s[40:99], s[5:6])\nprint(w[1:5], w[::-1], w[::2], w[-5:], w[6:7])\nprint(s.replace(\"the\", \"a\"), s.replace(\"zzz\", \"y\"), s.replace(\"o\", \"\"), s.replace(\"\", \"-\")[:9])\nprint(w.replace(\"ö\", \"oe\"), w.replace(\"l\", \"LL\"), \"aaa\".replace(\"aa\", \"b\"), \"\".replace(\"x\", \"y\"))\nsame = s.replace(\"nothing\", \"x\")\nprint(same == s, len(same))\ncount = 0\nfor ch in s:\n    if ch == \"o\":\n        count += 1\nfor ch in w:\n    if ch == \"ö\" or ch == \"l\":\n        count += 1\nprint(count, s[0], s[-1], w[1], w[-4], s[0] == s[31], s[0] + s[1] + w[1])\nletters = []\nfor ch in \"abca\":\n    letters.append(ch)\nletters.sort()\nprint(letters, \"a\" in letters, \"z\" in letters)\na = [1, 2, 3]\nb = [4, 5]\nc = a + b\nd2 = a + a\na += b\na += a\nnames = [\"x\", \"y\"]\nmore = names + [\"z\"] + names\nnames += more\nprint(a, b, c, d2, more, names)\n",
        // Sorted tuples and lists, index and count, join and split, format specs.
        "ts = [(2, \"b\"), (1, \"z\"), (2, \"a\"), (1, \"z\"), (-5, \"\")]\nts.sort()\nprint(ts)\nts.sort(reverse=True)\nprint(ts)\nrows = [[3, 1], [], [3], [3, 1], [2, 9, 9]]\nrows.sort()\nprint(rows)\nfl = [(1.5, \"a\"), (0.5, \"b\")]\nfl.sort()\nprint(fl)\nxs = [5, 3, 5, 9, 3, 5]\nprint(xs.index(9), xs.count(5), xs.count(4), xs.index(3))\nws = [\"a\", \"b\", \"a\"]\nprint(ws.index(\"b\"), ws.count(\"a\"), ws.count(\"zz\"))\ntry:\n    print(xs.index(42))\nexcept ValueError as e:\n    print(\"missing\", e)\nparts = [\"alpha\", \"beta\", \"12345\", \"delta\"]\nprint(\"-\".join(parts), \", \".join([]), \"\".join(ws), \"é\".join([\"x\", \"y\", \"z\"]), \" \".join([\"only\"]))\nprint(\"a much longer separator than fits inline\".join(parts))\nline = \"alpha,beta,,delta\"\nprint(line.split(\",\"), line.split(\",,\"), \"  a  b \".split(), \"x\".split(\"x\"))\nn = 1234567\nx = 3.14159\nprint(f\"{n:05d}|{n:>12,}|{n:#x}|{n:_b}|{-n:+012,}|{x:.3f}|{x:10.1f}|{x:e}|{x:%}|{n:^11}|{0:03}|{'s':>4}|\")\nprint(f\"{n}|{x}|{n / 7:.2f}|{n:020,.3f}|{x:015,.2f}|{'héllo':*^9}|\")\n",
        // Tuple and string keys, a grown index, round, optional numbers, count.
        "grid = {}\nfor i in range(-3, 40):\n    for j in range(-2, 30):\n        grid[(i, j)] = i * 100 + j\nprint(len(grid), grid[(0, 0)], grid[(-3, 29)], grid[(39, -2)], (5, 99) in grid, (5, 9) in grid)\nflags = {(True, 1): \"a\", (False, 1): \"b\"}\nprint(flags[(True, 1)], flags[(False, 1)], (True, 2) in flags)\nmixed = {(1, \"x\"): 1, (1, \"y\"): 2, (2, \"x\"): 3}\nprint(mixed[(1, \"y\")], mixed[(2, \"x\")], (1, \"z\") in mixed)\nnames = {}\nfor i in range(3000):\n    names[\"name\" + str(i)] = i\nprint(len(names), names[\"name0\"], names[\"name2999\"], \"name3000\" in names, \"\" in names)\nnames[\"\"] = -1\nprint(names[\"\"], len(names))\nseen = set()\nfor i in range(5000):\n    seen.add(\"k\" + str(i % 700))\nprint(len(seen), \"k699\" in seen, \"k700\" in seen)\nbig = {}\nfor i in range(70000):\n    big[i * 3] = i\nprint(len(big), big[0], big[209997], 1 in big)\nprint(round(0.5), round(1.5), round(2.5), round(-0.5), round(-1.5), round(2.675, 2), round(1234.5678, -2))\nprint(round(1e15 + 0.5), round(-7.5), round(7.49999), round(3.0), round(0.49999999999999994))\ndef pick(i: int) -> int | None:\n    if i % 3 == 0:\n        return None\n    return i * 2\ndef half(i: int) -> float | None:\n    if i % 2 == 0:\n        return i / 2\n    return None\nfound = 0\nfor i in range(20):\n    v = pick(i)\n    if v is not None:\n        found += v\n    h = half(i)\n    if h is not None:\n        found += int(h)\nprint(found, pick(3), pick(4), half(4), half(5))\ntext = \"the quick brown fox jumps over the lazy dog \" * 20\nprint(text.count(\"o\"), text.count(\"the\"), text.count(\"\"), text.count(\"é\"), \"héé é\".count(\"é\"))\n",
        // Keyed sorts, flat tuple sorts, more small lists than the pool keeps.
        "words = [\"pear\", \"fig\", \"banana\", \"kiwi\", \"apple\", \"fig\", \"date\", \"Zed\", \"éa\"]\nprint(sorted(words, key=len), sorted(words, key=len, reverse=True))\ndef last(w: str) -> str:\n    return w[-1]\nprint(sorted(words, key=last), min(words, key=len), max(words, key=len))\nnums = [5, -3, 9, 0, -3, 7, 5]\ndef neg(n: int) -> int:\n    return -n\nprint(sorted(nums, key=neg), sorted(nums, key=abs), min(nums, key=abs), max(nums, key=neg))\npairs = [(2, True), (1, False), (2, False), (-9, True), (1, False)]\npairs.sort()\nprint(pairs, sorted(pairs, reverse=True))\ntrip = [(1, \"b\", 2), (1, \"a\", 9), (0, \"z\", 0), (1, \"a\", -1)]\nprint(sorted(trip))\nrows = []\nfor r in range(3):\n    for i in range(1500):\n        rows.append([i, r])\nprint(len(rows), rows[0], rows[4499], sorted(rows)[1])\n",
        // Short and long strings, built and dropped in a loop.
        "total = 0\nlong = \"\"\nfor i in range(200):\n    key = \"k\" + str(i) + \":\" + str(i % 7)\n    wide = \"é\" * (i % 12) + key\n    total += len(key) + len(wide)\n    if i % 20 == 0:\n        long += wide\nprint(total, long)\n",
    ]
}

#[test]
fn plain_slots_shared_literals_and_reused_objects_match_run() {
    let dir = common::scratch("plain_slots", "cases");
    let compiler =
        std::env::var_os("PYTHRUST_BIN").unwrap_or_else(|| env!("CARGO_BIN_EXE_pythrust").into());
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut cargo = Command::new(env!("CARGO"));
    cargo
        .current_dir(root)
        .args(["build", "--locked", "-p", "pythrust-rt"]);
    if Path::new(&compiler)
        .parent()
        .is_some_and(|p| p.ends_with("release"))
    {
        cargo.arg("--release");
    }
    let runtime = cargo.output().unwrap();
    assert!(runtime.status.success(), "{runtime:?}");
    for source in cases() {
        let path = dir.join("input.pyr");
        fs::write(&path, source).unwrap();
        let interpreted = Command::new(&compiler)
            .args([Path::new("run"), &path])
            .output()
            .unwrap();
        assert!(interpreted.status.success(), "{source}\n{interpreted:?}");
        let built = Command::new(&compiler)
            .args([Path::new("build"), &path])
            .output()
            .unwrap();
        assert!(built.status.success(), "{source}\n{built:?}");
        // A debug runtime also checks that nothing leaked when it exits.
        let native = Command::new(path.with_extension(std::env::consts::EXE_EXTENSION))
            .output()
            .unwrap();
        assert!(native.status.success(), "{source}\n{native:?}");
        assert_eq!(native.stdout, interpreted.stdout, "{source}");
        assert_eq!(native.stderr, interpreted.stderr, "{source}");
    }
}
