import pytest

ROUTE = """\
[route]
motion = "camera"
start = [100.0, 0.0, 10.0]
end = [140.0, 0.0, 10.0]
"""
PASSES = """
[[passes]]
name = "one"
seconds = 8

[[passes]]
name = "two"
seconds = 8
"""


@pytest.fixture
def write_track(tmp_path):
    """Write a track file; by default a valid one with two passes of 8 s."""

    def write(text=ROUTE + PASSES, name="sample.toml"):
        path = tmp_path / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8", newline="\n")
        return path

    return write
