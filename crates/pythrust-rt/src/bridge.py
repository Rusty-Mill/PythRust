# The Python bridge's helper (D253). Pythrust spawns it as
# `python3 -B -c <this file> <program dir> <sys.argv>...` and speaks length-prefixed
# binary frames over its stdin and a copy of its stdout; `bridge.rs`
# describes them. One request is handled at a time (D258).
import importlib
import io
import os
import struct
import sys
import traceback

LOW, HIGH = -(2**63), 2**63 - 1
SCALARS = {"i": int, "f": float, "b": bool, "s": str, "y": bytes, "n": type(None)}


class Mismatch(Exception):
    """A value that cannot cross as the type wanted (D257)."""


class Reader:
    def __init__(self, data):
        self.data, self.at = data, 0

    def take(self, n):
        piece = self.data[self.at : self.at + n]
        self.at += n
        return piece

    def number(self, form):
        return struct.unpack(form, self.take(struct.calcsize(form)))[0]

    def blob(self):
        return self.take(self.number("<I"))

    def text(self):
        return self.blob().decode("utf-8")

    def value(self, handles):
        tag = self.take(1)
        if tag in (b"N", b"T", b"F"):
            return {b"N": None, b"T": True, b"F": False}[tag]
        if tag == b"i":
            return self.number("<q")
        if tag == b"f":
            return self.number("<d")
        if tag == b"s":
            return self.text()
        if tag == b"b":
            return self.blob()
        if tag == b"h":
            return handles[self.number("<Q")]
        if tag == b"l":
            return [self.value(handles) for _ in range(self.number("<I"))]
        pairs = self.number("<I")
        return {self.value(handles): self.value(handles) for _ in range(pairs)}


def blob(tag, data):
    return tag + struct.pack("<I", len(data)) + data


def string(text):
    try:
        return blob(b"", text.encode("utf-8"))
    except UnicodeEncodeError:
        raise Mismatch("str with a lone surrogate") from None


class Helper:
    def __init__(self):
        self.handles = {}
        self.bound = {}
        self.next = 0

    def handle(self, value):
        self.next += 1
        self.handles[self.next] = value
        return b"h" + struct.pack("<Q", self.next) + string(type(value).__name__)

    def scalar(self, value):
        kind = type(value)
        if value is None:
            return b"N"
        if kind is bool:
            return b"T" if value else b"F"
        if kind is int:
            if not LOW <= value <= HIGH:
                raise Mismatch("int outside 64 bits")
            return b"i" + struct.pack("<q", value)
        if kind is float:
            return b"f" + struct.pack("<d", value)
        if kind is str:
            return b"s" + string(value)
        if kind is bytes:
            return blob(b"b", value)
        return None

    def encode(self, value, want):
        """`value` as the type `want` describes, and `want`'s rest."""
        head, rest = want[0], want[1:]
        if head == "v":
            return self.scalar(value) or self.handle(value), rest
        if head == "o":
            if value is None:
                return b"N", skip(rest)
            return self.encode(value, rest)
        if head in SCALARS:
            if type(value) is not SCALARS[head]:
                raise Mismatch(type(value).__name__)
            return self.scalar(value), rest
        if head == "l":
            if type(value) is not list:
                raise Mismatch(type(value).__name__)
            items = [self.encode(item, rest)[0] for item in value]
            return b"l" + struct.pack("<I", len(items)) + b"".join(items), skip(rest)
        if type(value) is not dict:
            raise Mismatch(type(value).__name__)
        after_key = skip(rest)
        pairs = [
            self.encode(k, rest)[0] + self.encode(v, after_key)[0]
            for k, v in value.items()
        ]
        return b"d" + struct.pack("<I", len(pairs)) + b"".join(pairs), skip(after_key)

    def run(self, op, request):
        """The reply's body for `op`."""
        if op == b"I":
            module, _, name = request.text().partition(":")
            value = importlib.import_module(module)
            if not name:
                return self.handle(value)
            # `name?`: a stubbed submodule to be bound by `from`, which
            # CPython would not import past another attribute of the name.
            if name.endswith("?"):
                name, missing = name[:-1], object()
                held = getattr(value, name, missing)
                loaded = sys.modules.get(f"{module}.{name}", missing)
                if held is not missing and held is not loaded:
                    raise ImportError(
                        f"`{module}.{name}` is an attribute of `{module}`, not its "
                        "submodule, so its stub cannot apply"
                    )
                return b"N"
            # `name!site`: what `from` binds, kept for the calls of it.
            if "!" in name:
                self.bound[(module, name)] = getattr(value, name.partition("!")[0])
                return b"N"
            # One lookup: a module's `__getattr__` may run code.
            try:
                value = getattr(value, name)
            except AttributeError:
                value = importlib.import_module(f"{module}.{name}")
            return self.encode(value, "v")[0]
        if op == b"G":
            value = self.handles[request.number("<Q")]
            return self.encode(getattr(value, request.text()), "v")[0]
        if op == b"B":
            value = self.handles[request.number("<Q")]
            return self.handle(getattr(value, request.text()))
        if op == b"M":
            value = self.handles[request.number("<Q")]
            name = request.text()
            method = getattr(value, name) if name else value
            return self.encode(method(*self.args(request)), "v")[0]
        if op == b"L":
            module, name = request.text(), request.text()
            if "!" in name:
                return self.handle(self.bound[(module, name)])
            return self.handle(getattr(importlib.import_module(module), name))
        if op == b"F":
            func = self.handles[request.number("<Q")]
            want = request.text()
            return self.encode(func(*self.args(request)), want)[0]
        value = self.handles[request.number("<Q")]
        show = repr if request.take(1) == b"r" else str
        return b"s" + string(show(value))

    def args(self, request):
        return [request.value(self.handles) for _ in range(request.number("<I"))]


def skip(want):
    """What follows the first type of the description `want`."""
    head, rest = want[0], want[1:]
    if head in ("l", "o"):
        return skip(rest)
    if head == "m":
        return skip(skip(rest))
    return rest


def describe(error):
    lines = traceback.format_exception_only(type(error), error)
    return lines[-1].rstrip("\n")


def answer(helper, op, request):
    """The status and body replying to one request."""
    try:
        return b"k", helper.run(op, request)
    except Mismatch as error:
        return b"m", blob(b"", str(error).encode("utf-8"))
    except BaseException as error:  # any failure crosses as PythonError
        return b"e", blob(b"", describe(error).encode("utf-8", "replace"))


def read(stream, n):
    data = stream.read(n)
    if len(data) < n:
        sys.exit(0)
    return data


def main():
    requests = sys.stdin.buffer
    replies = os.fdopen(os.dup(1), "wb")
    os.dup2(2, 1)  # writes past `sys.stdout` must not corrupt replies
    sys.stdin = io.StringIO()
    sys.path[0] = sys.argv[1]
    sys.argv = sys.argv[2:]
    helper = Helper()
    while True:
        length = struct.unpack("<I", read(requests, 4))[0]
        request = Reader(read(requests, length))
        op = request.take(1)
        if op == b"R":
            helper.handles.pop(request.number("<Q"), None)
            sys.stdout.flush()  # a finalizer's print, on stderr (D292)
            continue
        printed = io.StringIO()
        sys.stdout = printed
        status, body = answer(helper, op, request)
        sys.stdout = sys.__stdout__
        text = printed.getvalue().encode("utf-8", "replace")
        reply = status + blob(b"", text) + body
        replies.write(struct.pack("<I", len(reply)) + reply)
        replies.flush()


main()
