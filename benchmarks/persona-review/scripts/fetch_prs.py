#!/usr/bin/env python3
"""Fetch PR metadata and unified diffs from withmartian benchmark_data.json into cache/prs/."""

import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCHMARK_DATA = ROOT / "code-review-benchmark" / "offline" / "results" / "benchmark_data.json"
CACHE_DIR = ROOT / "cache" / "prs"


def pr_id_for(golden_url: str, source_repo: str) -> str:
    short_hash = hashlib.sha1(golden_url.encode()).hexdigest()[:8]
    repo_slug = source_repo.replace("/", "__").replace(".", "_")
    num = golden_url.rstrip("/").split("/")[-1]
    return f"{repo_slug}__PR{num}__{short_hash}"


def pick_smoke_urls(data: dict, per_repo: int = 2) -> list[str]:
    by_repo: dict[str, list[tuple[str, dict]]] = {}
    for url, entry in data.items():
        repo = entry.get("golden_source_file") or entry.get("source_repo") or "unknown"
        by_repo.setdefault(repo, []).append((url, entry))

    selected: list[str] = []
    for repo in sorted(by_repo.keys()):
        # Sort deterministically by URL, preferring entries with >= 2 golden comments
        items = sorted(by_repo[repo], key=lambda kv: (len(kv[1].get("golden_comments", [])) < 2, kv[0]))
        for url, _ in items[:per_repo]:
            selected.append(url)
    return selected


def fetch_pr_via_gh(pr_url: str) -> tuple[dict, str]:
    view = subprocess.run(
        ["gh", "pr", "view", pr_url, "--json", "title,body,additions,deletions,changedFiles"],
        capture_output=True,
        text=True,
        check=True,
    )
    meta = json.loads(view.stdout)
    diff = subprocess.run(
        ["gh", "pr", "diff", pr_url],
        capture_output=True,
        text=True,
        check=True,
    )
    return meta, diff.stdout


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--all", action="store_true", help="Fetch all 50 PRs instead of smoke subset")
    parser.add_argument("--per-repo", type=int, default=2, help="PRs per repo in smoke mode")
    parser.add_argument("--force", action="store_true", help="Refetch even if cached")
    args = parser.parse_args()

    CACHE_DIR.mkdir(parents=True, exist_ok=True)
    data = json.loads(BENCHMARK_DATA.read_text())

    target_urls = sorted(data.keys()) if args.all else pick_smoke_urls(data, per_repo=args.per_repo)
    manifest = []

    for idx, golden_url in enumerate(target_urls, 1):
        entry = data[golden_url]
        source_repo = entry.get("source_repo", "unknown")
        pid = pr_id_for(golden_url, source_repo)
        out_path = CACHE_DIR / f"{pid}.json"

        if out_path.exists() and not args.force:
            cached = json.loads(out_path.read_text())
            print(f"[{idx}/{len(target_urls)}] CACHED {pid} (diff={len(cached['diff'])} chars, golden={len(cached['golden_comments'])})")
            manifest.append(pid)
            continue

        # Try forked PR URLs from reviews first, then golden_url
        candidate_urls: list[str] = []
        seen = set()
        for rev in entry.get("reviews", []):
            u = rev.get("pr_url") if isinstance(rev, dict) else None
            if u and u not in seen:
                seen.add(u)
                candidate_urls.append(u)
        if golden_url not in seen:
            candidate_urls.append(golden_url)

        meta = None
        diff_text = None
        used_url = None
        last_err = None
        for u in candidate_urls[:5]:
            try:
                meta, diff_text = fetch_pr_via_gh(u)
                used_url = u
                break
            except Exception as exc:
                last_err = exc

        if meta is None or diff_text is None:
            print(f"[{idx}/{len(target_urls)}] FAILED {pid}: {last_err}", file=sys.stderr)
            continue

        record = {
            "pr_id": pid,
            "golden_url": golden_url,
            "fetched_pr_url": used_url,
            "source_repo": source_repo,
            "golden_source_file": entry.get("golden_source_file"),
            "pr_title": meta.get("title") or entry.get("pr_title") or "",
            "pr_body": meta.get("body") or "",
            "additions": meta.get("additions"),
            "deletions": meta.get("deletions"),
            "changed_files": meta.get("changedFiles"),
            "diff": diff_text,
            "golden_comments": entry.get("golden_comments", []),
        }
        out_path.write_text(json.dumps(record, ensure_ascii=False, indent=2))
        print(f"[{idx}/{len(target_urls)}] FETCHED {pid} (diff={len(diff_text)} chars, golden={len(record['golden_comments'])})")
        manifest.append(pid)

    manifest_name = "manifest_all.json" if args.all else f"manifest_smoke_{args.per_repo}.json"
    (CACHE_DIR / manifest_name).write_text(json.dumps(manifest, indent=2))
    print(f"Wrote {len(manifest)} PRs to {CACHE_DIR / manifest_name}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
