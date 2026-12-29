"""The Python side of the bridge fixtures (M6e-3)."""


class Point:
    def __init__(self, x: int, y: int) -> None:
        self.x = x
        self.y = y
        self.name = "origin" if x == y == 0 else f"point ({x}, {y})"

    def moved(self, dx: int) -> "Point":
        return Point(self.x + dx, self.y)

    def total(self) -> int:
        return self.x + self.y

    def __str__(self) -> str:
        return f"Point({self.x}, {self.y})"

    __repr__ = __str__


def double(n: int) -> int:
    return n * 2


def words(text: str) -> list:
    return text.split()


def counts(items: list) -> dict:
    return {item: items.count(item) for item in items}


def first(items: list):
    return items[0] if items else None


def shout(text: str) -> None:
    print("shouting", text.upper())


def point(x: int, y: int) -> Point:
    return Point(x, y)


def check(n: int) -> int:
    if n < 0:
        raise ValueError(f"negative: {n}")
    return n


def half(n: int):
    return n / 2


def scaled(table: dict, by) -> dict:
    return {k: [x * (by or 1.0) for x in v] for k, v in table.items()}


def target(n: int) -> int:
    return n


def change() -> int:
    """Replaces `target`, which a call already looking it up keeps."""
    global target
    target = lambda n: -n
    return 5
