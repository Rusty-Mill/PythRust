"""The Python side of the bridge's task fixture (M6e-3)."""


class Box:
    def __init__(self, n: int) -> None:
        self.n = n


def label(n: int) -> str:
    return f"né{n}"


def box(n: int) -> Box:
    return Box(n)
