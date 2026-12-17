"""Report conservative path selection and validate a complete GitHub Actions run."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys


def proposed_scope(files):
    # Only a modification to this guide is a candidate. GitHub caps compare at
    # 300 files. Truncation, deletions, renames and packaged Markdown run in full.
    if len(files) == 1 and files[0].get("status") == "modified" and (
        files[0].get("filename") == ".github/CI.md" and "previous_filename" not in files[0]
    ):
        return "guide only"
    return "full"


def classify(event, payload, sha):
    if event == "pull_request":
        base, head = (payload["pull_request"][side]["sha"] for side in ("base", "head"))
    elif event == "push" and payload["ref"] == "refs/heads/main" and not payload.get("forced"):
        base, head = payload["before"], sha
    else:
        return "full"
    if any(not re.fullmatch("[a-f0-9]{40}", ref) or not int(ref, 16) for ref in (base, head)):
        return "full"
    repo = os.environ["GITHUB_REPOSITORY"]
    diff = subprocess.check_output(["gh", "api", f"repos/{repo}/compare/{base}...{head}",
                                    "--jq", ".files"], timeout=30)
    return proposed_scope(json.loads(diff))


def verify(workflow, event, needs):
    jobs = {name: job for name, job in workflow["jobs"].items() if name != "result"}
    if set(needs) != set(jobs):
        raise ValueError(f"wrong dependency set: {sorted(set(needs) ^ set(jobs))}")
    failures = []
    for name, job in jobs.items():
        check = needs[name]
        expected = "skipped" if name == "dependency-review" and event != "pull_request" else "success"
        if check["result"] != expected:
            failures.append(f"{name}: expected {expected}, got {check['result']}")
            continue
        if "strategy" in job:
            rows = job["strategy"]["matrix"]["include"]
            expected_rows = {f"row{i}": row["label"] for i, row in enumerate(rows)}
            if not rows or check.get("outputs") != expected_rows:
                failures.append(f"{name}: expected {expected_rows}, got {check.get('outputs')}")
    if failures:
        raise ValueError("\n".join(failures))
    print(f"Verified {len(jobs)} jobs and all matrix rows for {event}")


def main():
    event = os.environ["GITHUB_EVENT_NAME"]
    if sys.argv[1] == "classify":
        try:
            payload = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())
            scope = classify(event, payload, os.environ["GITHUB_SHA"])
        except (KeyError, ValueError, TypeError, AttributeError, OSError, subprocess.SubprocessError) as exc:
            print(f"Unknown diff ({exc}), keeping the full suite")
            scope = "full"
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as report:
            print(f"Proposed scope **{scope}**. Running the full suite during validation.", file=report)
    else:
        import yaml

        path = Path(".github/workflows") / sys.argv[1]
        verify(yaml.load(path.read_bytes(), Loader=yaml.BaseLoader), event, json.loads(os.environ["NEEDS"]))


if __name__ == "__main__":
    main()
