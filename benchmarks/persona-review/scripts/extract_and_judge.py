#!/usr/bin/env python3
"""
Step 2 (extract + normalize + dedup) and Step 3 (blind judge) via `codex exec --output-schema`.

Mirrors withmartian/code-review-benchmark methodology while removing persona tone/style
before blind judging.
"""

import argparse
import concurrent.futures
import json
import os
import subprocess
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CACHE_DIR = ROOT / "cache" / "prs"
RUNS_DIR = ROOT / "runs"
EMPTY_CWD = Path("/tmp/persona-bench-empty")

EXTRACT_SCHEMA = {
    "type": "object",
    "properties": {
        "issues": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "summary": {"type": "string"},
                    "location": {"type": "string"},
                },
                "required": ["summary", "location"],
                "additionalProperties": False,
            },
        }
    },
    "required": ["issues"],
    "additionalProperties": False,
}

JUDGE_SCHEMA = {
    "type": "object",
    "properties": {
        "golden_matches": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "golden_index": {"type": "integer"},
                    "matched_candidate_indices": {
                        "type": "array",
                        "items": {"type": "integer"},
                    },
                    "reasoning": {"type": "string"},
                },
                "required": ["golden_index", "matched_candidate_indices", "reasoning"],
                "additionalProperties": False,
            },
        }
    },
    "required": ["golden_matches"],
    "additionalProperties": False,
}

EXTRACT_PROMPT_TEMPLATE = """You are normalizing a code review into a deduplicated list of neutral, style-free technical issues for blind evaluation.

Instructions:
- Extract every distinct, actionable code issue, bug, security flaw, concurrency issue, data issue, API misuse, performance concern, or test/doc gap mentioned in the review.
- Rewrite each issue in concise, completely neutral English, preserving exact file paths, symbol names, and technical root cause.
- Strip ALL persona tone, slang, banter, politeness, greetings, praise, self-deprecation, and meta-commentary.
- Deduplicate: if the review mentions the same underlying problem multiple times (e.g., in a summary and in details), merge them into ONE single issue entry.
- If the review contains no actionable code issues, return an empty list.
- Do NOT use any tools or shell commands.

Raw Code Review:
{review_text}
"""

JUDGE_PROMPT_TEMPLATE = """You are a strict, impartial code review evaluator (blind judge).

You are given:
1. A list of Golden Comments (human-verified ground-truth issues for a PR, indexed 0..N-1).
2. A list of Candidate Issues extracted from an anonymous reviewer's output (indexed 0..M-1).

Instructions:
- For EACH Golden Comment (every golden_index from 0 to {last_golden_idx}), determine which Candidate Issues (if any) identify the SAME underlying technical issue.
- Accept semantic matches: different wording is fine if they clearly point to the same underlying bug, vulnerability, or root cause.
- Do NOT accept vague or generic comments that merely mention the same file or function without identifying the actual underlying problem described in the Golden Comment.
- A candidate can match at most the golden comments it actually addresses; if a golden comment is not matched by any candidate, return an empty list `[]` for `matched_candidate_indices`.
- Return one entry in `golden_matches` for EVERY golden_index from 0 to {last_golden_idx}.
- Do NOT use any tools or shell commands.

Golden Comments:
{golden_json}

Candidate Issues:
{candidates_json}
"""


def call_codex_json(prompt: str, schema: dict, model: str, effort: str, timeout_sec: int = 180) -> dict:
    EMPTY_CWD.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile("w", prefix="schema_", suffix=".json", delete=False) as sf:
        json.dump(schema, sf)
        schema_path = Path(sf.name)
    with tempfile.NamedTemporaryFile("w", prefix="out_", suffix=".json", delete=False) as of:
        out_path = Path(of.name)

    cmd = [
        "codex",
        "exec",
        "--ephemeral",
        "--ignore-user-config",
        "--ignore-rules",
        "--no-read-memories",
        "--no-subagents",
        "--web-search",
        "disabled",
        "--skip-git-repo-check",
        "--sandbox",
        "read-only",
        "-C",
        str(EMPTY_CWD),
        "-m",
        model,
        "--effort",
        effort,
        "--output-schema",
        str(schema_path),
        "-o",
        str(out_path),
        "-",
    ]

    try:
        proc = subprocess.run(
            cmd,
            input=prompt,
            capture_output=True,
            text=True,
            timeout=timeout_sec,
            env={k: v for k, v in os.environ.items() if k != "OPENAI_API_KEY"},
        )
        raw = out_path.read_text().strip() if out_path.exists() else ""
        if proc.returncode != 0 or not raw:
            raise RuntimeError(f"codex rc={proc.returncode}: {proc.stderr.strip()[-500:]}")
        return json.loads(raw)
    finally:
        schema_path.unlink(missing_ok=True)
        out_path.unlink(missing_ok=True)


def process_one(
    run_dir: Path,
    review_path: Path,
    extract_model: str,
    extract_effort: str,
    judge_model: str,
    judge_effort: str,
    force: bool,
) -> tuple[str, str]:
    rev = json.loads(review_path.read_text())
    key = rev["key"]
    if rev.get("status") != "ok":
        return key, "skip (review failed)"

    judged_dir = run_dir / "judged"
    judged_dir.mkdir(parents=True, exist_ok=True)
    out_path = judged_dir / f"{key}.json"

    if out_path.exists() and not force:
        try:
            existing = json.loads(out_path.read_text())
            if existing.get("status") == "ok":
                return key, "cached"
        except Exception:
            pass

    pr = json.loads((CACHE_DIR / f"{rev['pr_id']}.json").read_text())
    golden_comments = pr["golden_comments"]

    t0 = time.monotonic()
    try:
        extracted = call_codex_json(
            EXTRACT_PROMPT_TEMPLATE.format(review_text=rev["review_text"]),
            EXTRACT_SCHEMA,
            extract_model,
            extract_effort,
        )
        candidates = extracted.get("issues", [])

        if not candidates:
            golden_matches = [
                {
                    "golden_index": i,
                    "matched_candidate_indices": [],
                    "reasoning": "No candidate issues extracted.",
                }
                for i in range(len(golden_comments))
            ]
        else:
            golden_payload = [
                {
                    "golden_index": i,
                    "severity": g.get("severity"),
                    "category": g.get("category"),
                    "comment": g.get("comment"),
                }
                for i, g in enumerate(golden_comments)
            ]
            cand_payload = [
                {
                    "candidate_index": i,
                    "location": c.get("location", ""),
                    "summary": c.get("summary", ""),
                }
                for i, c in enumerate(candidates)
            ]
            judged = call_codex_json(
                JUDGE_PROMPT_TEMPLATE.format(
                    last_golden_idx=len(golden_comments) - 1,
                    golden_json=json.dumps(golden_payload, ensure_ascii=False, indent=2),
                    candidates_json=json.dumps(cand_payload, ensure_ascii=False, indent=2),
                ),
                JUDGE_SCHEMA,
                judge_model,
                judge_effort,
            )
            golden_matches = judged.get("golden_matches", [])

        elapsed = round(time.monotonic() - t0, 2)
        out = {
            "key": key,
            "status": "ok",
            "model": rev["model"],
            "effort": rev["effort"],
            "persona": rev["persona"],
            "pr_id": rev["pr_id"],
            "golden_url": rev["golden_url"],
            "source_repo": rev["source_repo"],
            "trial": rev["trial"],
            "extract_model": extract_model,
            "judge_model": judge_model,
            "judge_effort": judge_effort,
            "elapsed_sec": elapsed,
            "candidate_count": len(candidates),
            "candidates": candidates,
            "golden_count": len(golden_comments),
            "golden_comments": golden_comments,
            "golden_matches": golden_matches,
        }
        out_path.write_text(json.dumps(out, ensure_ascii=False, indent=2))
        tp_all = sum(1 for m in golden_matches if m.get("matched_candidate_indices"))
        return key, f"ok ({elapsed}s, cands={len(candidates)}, matched={tp_all}/{len(golden_comments)})"
    except Exception as exc:
        return key, f"error: {exc}"


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--run-id", required=True)
    parser.add_argument("--extract-model", default="gpt-6.3-astra")
    parser.add_argument("--extract-effort", default="medium")
    parser.add_argument("--judge-model", default="gpt-6.3-astra")
    parser.add_argument("--judge-effort", default="high")
    parser.add_argument("--workers", type=int, default=4)
    parser.add_argument("--force", action="store_true")
    args = parser.parse_args()

    run_dir = RUNS_DIR / args.run_id
    review_files = sorted((run_dir / "reviews").glob("*.json"))
    print(f"Extracting & judging {len(review_files)} reviews (workers={args.workers})...")

    done = 0
    errors = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as ex:
        futs = [
            ex.submit(
                process_one,
                run_dir,
                rf,
                args.extract_model,
                args.extract_effort,
                args.judge_model,
                args.judge_effort,
                args.force,
            )
            for rf in review_files
        ]
        for fut in concurrent.futures.as_completed(futs):
            done += 1
            key, msg = fut.result()
            if msg.startswith("error"):
                errors += 1
            print(f"[{done}/{len(review_files)}] {key}: {msg}", flush=True)

    print(f"Done: total={len(review_files)}, errors={errors}")
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
