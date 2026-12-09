#!/usr/bin/env python3
"""CI debug aid: post the cargo-test failure excerpt as check-run annotations.

Reads ci-test-output.txt (written by the Tests step), extracts the failure
section, and creates a check run whose annotations carry the excerpt. The
checks API accepts the default GITHUB_TOKEN and annotations are readable
without authentication, so this works even when the token lacks contents:write.

Env: GITHUB_REPOSITORY, GITHUB_SHA, GH_TOKEN (secrets.GITHUB_TOKEN).
"""
import json
import os
import sys
import urllib.error
import urllib.request

SRC = "ci-test-output.txt"
MAX_CHUNK = 60000  # annotation message limit is 65535; stay under it


def main() -> int:
    if not os.path.exists(SRC):
        print("no test output file; nothing to report")
        return 0
    text = open(SRC, encoding="utf-8", errors="replace").read()

    idx = text.find("\nfailures:")
    if idx == -1:
        idx = text.find("failures:")
    excerpt = text[idx:] if idx != -1 else text[-MAX_CHUNK:]
    excerpt = excerpt[-MAX_CHUNK * 3:]  # keep at most a few chunks

    chunks = []
    while excerpt:
        if len(excerpt) <= MAX_CHUNK:
            chunks.append(excerpt)
            break
        cut = excerpt.rfind("\n", 0, MAX_CHUNK)
        if cut < 40000:
            cut = MAX_CHUNK
        chunks.append(excerpt[:cut])
        excerpt = excerpt[cut:]

    annotations = [
        {
            "path": "ci-test-output.txt",
            "start_line": 1,
            "end_line": 1,
            "annotation_level": "failure",
            "title": f"cargo test failure excerpt {i + 1}/{len(chunks)}",
            "message": c,
        }
        for i, c in enumerate(chunks)
    ]

    payload = {
        "name": "ci-test-failure",
        "head_sha": os.environ["GITHUB_SHA"],
        "status": "completed",
        "conclusion": "failure",
        "output": {
            "title": "cargo test failure details",
            "summary": "See annotations for the failing excerpt.",
            "annotations": annotations,
        },
    }

    req = urllib.request.Request(
        f"https://api.github.com/repos/{os.environ['GITHUB_REPOSITORY']}/check-runs",
        data=json.dumps(payload).encode(),
        headers={
            "Authorization": f"Bearer {os.environ['GH_TOKEN']}",
            "Accept": "application/vnd.github+json",
            "Content-Type": "application/json",
            "X-GitHub-Api-Version": "2022-11-28",
        },
    )
    try:
        with urllib.request.urlopen(req) as r:
            print(f"check run created: HTTP {r.status}")
            return 0
    except urllib.error.HTTPError as e:
        print(f"FAILED to create check run: HTTP {e.code}")
        print(e.read().decode(errors="replace")[:500])
        return 1


if __name__ == "__main__":
    sys.exit(main())