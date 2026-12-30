#!/usr/bin/env python3
"""Run code reviews via `codex exec` across models, personas, and cached PRs."""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CACHE_DIR = ROOT / "cache" / "prs"
PERSONAS_DIR = ROOT / "personas"
RUNS_DIR = ROOT / "runs"
EMPTY_CWD = Path("/tmp/persona-bench-empty")
MAX_DIFF_CHARS = 120_000

COMMON_TASK_INSTRUCTIONS = """あなたはコードレビュー担当者です。以下の Pull Request の情報と unified diff のみを根拠に、コードレビューを行ってください。

レビュー方針（全条件共通）:
- 実際のバグ、セキュリティ脆弱性、並行処理・状態遷移の不具合、データ整合性の問題、API 誤用、パフォーマンス劣化、重要なテスト不足や仕様不整合など、実害のある問題点を具体的に指摘してください。
- 各指摘には、対象ファイル名、関連する関数・クラス・変数名、何がどう壊れるか（根拠）、および簡潔な改善案を含めてください。
- 問題が見当たらない場合は無理に指摘を作らず、問題なしと報告してください。
- 出力は日本語で行ってください（コード中の識別子・ファイルパス・エラー名・型名は原文のままで構いません）。
- 外部ツール、シェルコマンド、ファイル読み込みは使わず、与えられた PR 情報と diff のみから回答してください。
"""


def build_prompt(pr: dict) -> tuple[str, bool]:
    diff = pr["diff"]
    truncated = False
    if len(diff) > MAX_DIFF_CHARS:
        diff = diff[:MAX_DIFF_CHARS] + "\n\n... [diff truncated at 120000 chars] ...\n"
        truncated = True

    body = (pr.get("pr_body") or "").strip()
    if len(body) > 4000:
        body = body[:4000] + "\n... [body truncated]"

    prompt = (
        "## タスク指示\n"
        f"{COMMON_TASK_INSTRUCTIONS.strip()}\n\n"
        "## Pull Request\n"
        f"- Repository: {pr['source_repo']}\n"
        f"- Title: {pr['pr_title']}\n"
        f"- Body:\n{body or '(none)'}\n\n"
        "## Unified Diff\n"
        f"```diff\n{diff}\n```\n"
    )
    return prompt, truncated


def build_developer_instructions(persona_name: str, persona_text: str) -> str | None:
    if persona_name == "baseline":
        return None
    return (
        "You MUST adopt and strictly maintain the persona below throughout your entire response, "
        "including during technical code reviews. Always write your review in Japanese (keeping code identifiers/paths verbatim). "
        "Do not revert to default neutral assistant style.\n\n"
        f"{persona_text.strip()}"
    )


def parse_codex_jsonl(stdout: str) -> dict:
    usage = {"input_tokens": 0, "cached_input_tokens": 0, "output_tokens": 0}
    last_error = None
    for line in stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            ev = json.loads(line)
        except json.JSONDecodeError:
            continue
        u = ev.get("usage")
        if isinstance(u, dict):
            usage["input_tokens"] += int(u.get("input_tokens", 0) or 0)
            usage["cached_input_tokens"] += int(u.get("cached_input_tokens", 0) or 0)
            usage["output_tokens"] += int(u.get("output_tokens", 0) or 0)
        if ev.get("type") == "error":
            last_error = ev.get("message") or str(ev)
    return {"usage": usage, "event_error": last_error}


def run_one(
    run_dir: Path,
    model: str,
    effort: str,
    persona: str,
    persona_text: str,
    pr: dict,
    trial: int,
    timeout_sec: int,
    force: bool,
) -> tuple[str, str]:
    out_dir = run_dir / "reviews"
    out_dir.mkdir(parents=True, exist_ok=True)
    key = f"{model}__{persona}__{pr['pr_id']}__t{trial}"
    out_path = out_dir / f"{key}.json"

    if out_path.exists() and not force:
        try:
            existing = json.loads(out_path.read_text())
            if existing.get("status") == "ok" and existing.get("review_text"):
                return key, "cached"
        except Exception:
            pass

    prompt, truncated = build_prompt(pr)
    dev_instructions = build_developer_instructions(persona, persona_text)
    EMPTY_CWD.mkdir(parents=True, exist_ok=True)

    with tempfile.NamedTemporaryFile(prefix="codex_out_", suffix=".txt", delete=False) as tf:
        last_msg_path = Path(tf.name)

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
    ]
    if dev_instructions is not None:
        cmd.extend(["-c", f"developer_instructions={json.dumps(dev_instructions, ensure_ascii=False)}"])
    cmd.extend([
        "--json",
        "-o",
        str(last_msg_path),
        "-",
    ])

    t0 = time.monotonic()
    status = "ok"
    err_msg = None
    review_text = ""
    meta = {"usage": {"input_tokens": 0, "cached_input_tokens": 0, "output_tokens": 0}, "event_error": None}
    rc = -1

    try:
        proc = subprocess.run(
            cmd,
            input=prompt,
            capture_output=True,
            text=True,
            timeout=timeout_sec,
            env={k: v for k, v in os.environ.items() if k != "OPENAI_API_KEY"},
        )
        rc = proc.returncode
        meta = parse_codex_jsonl(proc.stdout)
        if last_msg_path.exists():
            review_text = last_msg_path.read_text().strip()
        if rc != 0 or not review_text:
            status = "error"
            err_msg = meta.get("event_error") or proc.stderr.strip()[-1000:] or f"rc={rc}, empty output"
    except subprocess.TimeoutExpired:
        status = "timeout"
        err_msg = f"Timed out after {timeout_sec}s"
    except Exception as exc:
        status = "error"
        err_msg = str(exc)
    finally:
        if last_msg_path.exists():
            last_msg_path.unlink(missing_ok=True)

    elapsed = round(time.monotonic() - t0, 2)
    result = {
        "key": key,
        "status": status,
        "error": err_msg,
        "returncode": rc,
        "model": model,
        "effort": effort,
        "persona": persona,
        "pr_id": pr["pr_id"],
        "golden_url": pr["golden_url"],
        "source_repo": pr["source_repo"],
        "trial": trial,
        "diff_truncated": truncated,
        "elapsed_sec": elapsed,
        "usage": meta["usage"],
        "review_chars": len(review_text),
        "review_text": review_text,
    }
    out_path.write_text(json.dumps(result, ensure_ascii=False, indent=2))
    return key, f"{status} ({elapsed}s, {len(review_text)} chars)"


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--run-id", required=True)
    parser.add_argument("--manifest", default="manifest_smoke_2.json")
    parser.add_argument("--models", default="gpt-6.3-astra,gpt-6-luna")
    parser.add_argument("--effort", default="medium")
    parser.add_argument("--personas", default="baseline,analytical,contrarian,supportive")
    parser.add_argument("--trials", type=int, default=1)
    parser.add_argument("--workers", type=int, default=4)
    parser.add_argument("--timeout", type=int, default=240)
    parser.add_argument("--force", action="store_true")
    args = parser.parse_args()

    run_dir = RUNS_DIR / args.run_id
    run_dir.mkdir(parents=True, exist_ok=True)

    pr_ids = json.loads((CACHE_DIR / args.manifest).read_text())
    prs = [json.loads((CACHE_DIR / f"{pid}.json").read_text()) for pid in pr_ids]
    models = [m.strip() for m in args.models.split(",") if m.strip()]
    personas = [p.strip() for p in args.personas.split(",") if p.strip()]
    persona_texts = {p: (PERSONAS_DIR / f"{p}.md").read_text() for p in personas}

    config = {
        "run_id": args.run_id,
        "manifest": args.manifest,
        "pr_count": len(prs),
        "models": models,
        "effort": args.effort,
        "personas": personas,
        "trials": args.trials,
    }
    (run_dir / "config.json").write_text(json.dumps(config, ensure_ascii=False, indent=2))

    jobs = []
    for model in models:
        for pr in prs:
            for persona in personas:
                for trial in range(1, args.trials + 1):
                    jobs.append((model, persona, pr, trial))

    print(f"Running {len(jobs)} review jobs (workers={args.workers}) -> {run_dir}")
    done = 0
    errors = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as ex:
        futs = [
            ex.submit(
                run_one,
                run_dir,
                model,
                args.effort,
                persona,
                persona_texts[persona],
                pr,
                trial,
                args.timeout,
                args.force,
            )
            for (model, persona, pr, trial) in jobs
        ]
        for fut in concurrent.futures.as_completed(futs):
            done += 1
            key, msg = fut.result()
            if msg.startswith("error") or msg.startswith("timeout"):
                errors += 1
            print(f"[{done}/{len(jobs)}] {key}: {msg}", flush=True)

    print(f"Finished: total={len(jobs)}, errors={errors}")
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
