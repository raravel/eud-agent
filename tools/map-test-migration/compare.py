"""Compare paired map test reports without requiring either engine at comparison time."""
import argparse
from collections import Counter
import json
from pathlib import Path


def verdict(report):
    if report is None:
        return "missing"
    runtime = report.get("runtime", {})
    if runtime.get("status") != "ok":
        return runtime.get("status", "error")
    if runtime.get("stoppedBy") == "time_limit":
        return "incomplete"
    return report.get("script", {}).get("status", "error")


def compare(old, new):
    before, after = verdict(old), verdict(new)
    def checks(report):
        return (report or {}).get("script", {}).get("expects", [])
    a, b = checks(old), checks(new)
    same_ticks = Counter(c.get("frame") for c in a) == Counter(c.get("frame") for c in b)
    if "missing" in (before, after):
        result = "missing"
    elif before == "passed" and after != "passed":
        result = "regression"
    elif before != "passed":
        result = "baseline_issue" if before == after else "changed"
    elif len(a) != len(b) or not all(c.get("ok") is True for c in a + b):
        result = "checks_changed"
    elif not a:
        result = "no_checks"
    elif not same_ticks:
        result = "timing_changed"
    else:
        result = "passed"
    return dict(before=before, after=after, old_checks=len(a), new_checks=len(b),
                same_ticks=same_ticks, result=result)


def read_report(path):
    return json.loads(path.read_bytes()) if path.is_file() else None


def collect(baseline, current):
    rows = []
    for inventory in sorted(current.rglob("inventory.json")):
        rel = inventory.parent.relative_to(current)
        for item in json.loads(inventory.read_bytes()):
            name = item["source"]
            row = dict(project=rel.as_posix(), source=name, conversion=item["status"])
            if item["status"] == "unchanged":
                row["result"] = "unchanged"
            else:
                filename = name + ".json"
                row.update(compare(read_report(baseline / rel / "baseline" / filename),
                                   read_report(inventory.parent / filename)))
            rows.append(row)
    return rows


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    rows = collect(args.baseline, args.current)
    totals = Counter(row["result"] for row in rows)
    print(json.dumps({"counts": totals, "tests": rows}, ensure_ascii=False, indent=2))
    raise SystemExit(1 if not rows or set(totals) - {"passed", "unchanged"} else 0)
