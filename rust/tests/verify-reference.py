"""Cross-check the Jest JSON report, Cargo test output and original test bytes."""
import csv
import json
import subprocess
import sys
from pathlib import Path

BASE = "6c7884e677fe3403486fdaaaeec32a3599f095fb"
ROOT = Path(__file__).resolve().parents[2]


def git(*args: str) -> bytes:
    return subprocess.check_output(["git", *args], cwd=ROOT)


def read_log(path: Path) -> str:
    data = path.read_bytes()
    return data.decode("utf-16" if data.startswith(b"\xff\xfe") else "utf-8-sig")


def main(jest: Path, cargo: Path) -> None:
    with Path(__file__).with_name("reference-cases.tsv").open(encoding="utf-8") as source:
        cases = list(csv.DictReader(source, delimiter="\t"))
    report = json.loads(read_log(jest))
    original = {}
    for suite in report["testResults"]:
        name = suite["name"].replace("\\", "/")
        path = "src/" + name.rsplit("/src/", 1)[1]
        for case in suite["assertionResults"]:
            original[(path, case["fullName"])] = case["status"]
    expected = {(row["jest_file"], row["jest_case"]) for row in cases}
    assert original.keys() == expected and len(expected) == len(cases), "Jest cases differ from the map"
    assert all(status == "passed" for status in original.values()), "Jest has incomplete cases"
    tests = {line.split()[1] for line in read_log(cargo).splitlines()
             if line.startswith("test ") and line.endswith(" ... ok")}
    required = {row["rust_test"] for row in cases}
    assert len(required) == len(cases) and required <= tests, f"Missing Rust cases: {required - tests}"
    files = sorted({row["jest_file"] for row in cases})
    for name in files:
        reference = git("cat-file", "--filters", "--path=" + name, BASE + ":" + name)
        assert reference == (ROOT / name).read_bytes(), f"Original test changed: {name}"
    print(f"{len(files)} original test files byte-identical; {len(cases)} scenarios passed in both runtimes.")


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
