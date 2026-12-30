#!/usr/bin/env python3
"""Aggregate judged results into Strict/Core/All tables, category/severity recall, and McNemar stats."""

from __future__ import annotations

import argparse
import json
import math
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RUNS_DIR = ROOT / "runs"

PROFILES = {
    "Strict": {"bug", "security", "concurrency", "data", "api"},
    "Core": {"bug", "security", "concurrency", "data", "api", "perf", "test_gap", "doc_defect"},
    "All": None,  # include every category
}


def f_beta(p: float, r: float, beta: float) -> float:
    if p + r == 0:
        return 0.0
    b2 = beta * beta
    return (1 + b2) * p * r / (b2 * p + r)


def mcnemar_exact_p(b: int, c: int) -> float:
    """Two-sided exact binomial McNemar p-value for discordant pairs (b, c)."""
    n = b + c
    if n == 0:
        return 1.0
    k = min(b, c)
    # sum_{i=0..k} C(n, i) * 0.5^n * 2
    prob = sum(math.comb(n, i) for i in range(k + 1)) * (0.5 ** n) * 2
    return min(1.0, prob)


def score_profile(records: list[dict], allowed_cats: set[str] | None) -> dict:
    tp_golden = 0
    total_golden = 0
    tp_cands = 0
    denom_cands = 0

    for rec in records:
        goldens = rec["golden_comments"]
        cands = rec["candidates"]
        matches_by_g = {
            m["golden_index"]: set(m.get("matched_candidate_indices", []))
            for m in rec["golden_matches"]
        }

        matched_active_cands: set[int] = set()
        matched_excluded_cands: set[int] = set()

        for gi, g in enumerate(goldens):
            cat = (g.get("category") or "other").lower()
            is_active = allowed_cats is None or cat in allowed_cats
            matched_cs = {ci for ci in matches_by_g.get(gi, set()) if 0 <= ci < len(cands)}
            if is_active:
                total_golden += 1
                if matched_cs:
                    tp_golden += 1
                matched_active_cands |= matched_cs
            else:
                matched_excluded_cands |= matched_cs

        # Withmartian rule: candidates matching only excluded categories are neither rewarded nor penalized
        only_excluded = matched_excluded_cands - matched_active_cands
        tp_cands += len(matched_active_cands)
        denom_cands += len(cands) - len(only_excluded)

    recall = tp_golden / total_golden if total_golden else 0.0
    precision = tp_cands / denom_cands if denom_cands else 0.0
    return {
        "tp_g": tp_golden,
        "total_g": total_golden,
        "tp_c": tp_cands,
        "denom_c": denom_cands,
        "recall": recall,
        "precision": precision,
        "f1": f_beta(precision, recall, 1.0),
        "f2": f_beta(precision, recall, 2.0),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--run-id", required=True)
    args = parser.parse_args()

    run_dir = RUNS_DIR / args.run_id
    config = json.loads((run_dir / "config.json").read_text())
    judged_files = sorted((run_dir / "judged").glob("*.json"))
    reviews_by_key = {
        json.loads(p.read_text())["key"]: json.loads(p.read_text())
        for p in sorted((run_dir / "reviews").glob("*.json"))
    }

    by_mp: dict[tuple[str, str], list[dict]] = defaultdict(list)
    for jf in judged_files:
        rec = json.loads(jf.read_text())
        if rec.get("status") != "ok":
            continue
        by_mp[(rec["model"], rec["persona"])].append(rec)

    lines = [
        f"# Persona Code Review Benchmark Report (`{args.run_id}`)",
        "",
        f"- Manifest: `{config['manifest']}` ({config['pr_count']} PRs)",
        f"- Models: {', '.join(config['models'])} (effort=`{config['effort']}`)",
        f"- Personas: {', '.join(config['personas'])}",
        f"- Trials: {config['trials']}",
        "",
    ]

    for model in config["models"]:
        lines.append(f"## Model: `{model}`")
        lines.append("")

        for profile_name, cats in PROFILES.items():
            lines.append(f"### Profile: {profile_name}")
            lines.append("")
            lines.append("| Persona | Recall (TP/G) | Precision (TP/C) | F1 | F2 | Avg Cands/PR | Avg Chars | Avg Out Tok | Avg Sec |")
            lines.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|")
            for persona in config["personas"]:
                recs = by_mp.get((model, persona), [])
                if not recs:
                    continue
                s = score_profile(recs, cats)
                avg_cands = sum(r["candidate_count"] for r in recs) / len(recs)
                revs = [reviews_by_key[r["key"]] for r in recs if r["key"] in reviews_by_key]
                avg_chars = sum(r["review_chars"] for r in revs) / len(revs) if revs else 0
                avg_out_tok = sum(r["usage"]["output_tokens"] for r in revs) / len(revs) if revs else 0
                avg_sec = sum(r["elapsed_sec"] for r in revs) / len(revs) if revs else 0
                lines.append(
                    f"| `{persona}` | {s['recall']*100:.1f}% ({s['tp_g']}/{s['total_g']}) "
                    f"| {s['precision']*100:.1f}% ({s['tp_c']}/{s['denom_c']}) "
                    f"| {s['f1']*100:.1f}% | {s['f2']*100:.1f}% "
                    f"| {avg_cands:.2f} | {avg_chars:.0f} | {avg_out_tok:.0f} | {avg_sec:.1f}s |"
                )
            lines.append("")

        # Severity & Category recall (All)
        lines.append("### Recall by Severity (All)")
        lines.append("")
        sevs = ["Critical", "High", "Medium", "Low"]
        lines.append("| Persona | " + " | ".join(sevs) + " |")
        lines.append("|---|" + "|".join(["---:"] * len(sevs)) + "|")
        for persona in config["personas"]:
            recs = by_mp.get((model, persona), [])
            if not recs:
                continue
            counts = {sv: [0, 0] for sv in sevs}
            for r in recs:
                m_map = {m["golden_index"]: bool(m.get("matched_candidate_indices")) for m in r["golden_matches"]}
                for gi, g in enumerate(r["golden_comments"]):
                    sv = g.get("severity", "Low")
                    if sv in counts:
                        counts[sv][1] += 1
                        if m_map.get(gi):
                            counts[sv][0] += 1
            cells = [f"{counts[sv][0]}/{counts[sv][1]} ({(counts[sv][0]/counts[sv][1]*100 if counts[sv][1] else 0):.0f}%)" for sv in sevs]
            lines.append(f"| `{persona}` | " + " | ".join(cells) + " |")
        lines.append("")

        # Category recall (All)
        all_cats = sorted({
            (g.get("category") or "other").lower()
            for persona in config["personas"]
            for r in by_mp.get((model, persona), [])
            for g in r["golden_comments"]
        })
        if all_cats:
            lines.append("### Recall by Category (All)")
            lines.append("")
            lines.append("| Persona | " + " | ".join(all_cats) + " |")
            lines.append("|---|" + "|".join(["---:"] * len(all_cats)) + "|")
            for persona in config["personas"]:
                recs = by_mp.get((model, persona), [])
                if not recs:
                    continue
                ccounts = {c: [0, 0] for c in all_cats}
                for r in recs:
                    m_map = {m["golden_index"]: bool(m.get("matched_candidate_indices")) for m in r["golden_matches"]}
                    for gi, g in enumerate(r["golden_comments"]):
                        c = (g.get("category") or "other").lower()
                        ccounts[c][1] += 1
                        if m_map.get(gi):
                            ccounts[c][0] += 1
                cells = [f"{ccounts[c][0]}/{ccounts[c][1]} ({(ccounts[c][0]/ccounts[c][1]*100 if ccounts[c][1] else 0):.0f}%)" for c in all_cats]
                lines.append(f"| `{persona}` | " + " | ".join(cells) + " |")
            lines.append("")

        # McNemar vs baseline on All golden items
        base_recs = {(r["pr_id"], r["trial"]): r for r in by_mp.get((model, "baseline"), [])}
        if base_recs:
            lines.append("### Pairwise McNemar Test vs `baseline` (All Golden Items)")
            lines.append("")
            lines.append("| Persona | Both Hit | Persona Only | Baseline Only | Both Miss | Exact p-value |")
            lines.append("|---|---:|---:|---:|---:|---:|")
            for persona in config["personas"]:
                if persona == "baseline":
                    continue
                both_hit = p_only = b_only = both_miss = 0
                for r in by_mp.get((model, persona), []):
                    br = base_recs.get((r["pr_id"], r["trial"]))
                    if not br:
                        continue
                    pm = {m["golden_index"]: bool(m.get("matched_candidate_indices")) for m in r["golden_matches"]}
                    bm = {m["golden_index"]: bool(m.get("matched_candidate_indices")) for m in br["golden_matches"]}
                    for gi in range(len(r["golden_comments"])):
                        ph, bh = pm.get(gi, False), bm.get(gi, False)
                        if ph and bh:
                            both_hit += 1
                        elif ph and not bh:
                            p_only += 1
                        elif not ph and bh:
                            b_only += 1
                        else:
                            both_miss += 1
                pval = mcnemar_exact_p(p_only, b_only)
                lines.append(f"| `{persona}` | {both_hit} | {p_only} | {b_only} | {both_miss} | {pval:.4f} |")
            lines.append("")

    report_text = "\n".join(lines) + "\n"
    out_path = run_dir / "report.md"
    out_path.write_text(report_text)
    print(report_text)
    print(f"Saved report to {out_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
