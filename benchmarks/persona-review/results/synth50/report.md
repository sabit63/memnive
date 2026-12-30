# Persona Code Review Benchmark Report (`synth50`)

- Manifest: `manifest_all.json` (50 PRs)
- Models: gpt-6.3-astra (effort=`medium`)
- Personas: baseline, analytical, supportive, analytical_boundary, supportive_boundary
- Trials: 1

## Model: `gpt-6.3-astra`

### Profile: Strict

| Persona | Recall (TP/G) | Precision (TP/C) | F1 | F2 | Avg Cands/PR | Avg Chars | Avg Out Tok | Avg Sec |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `baseline` | 52.5% (73/139) | 21.5% (72/335) | 30.5% | 40.8% | 6.92 | 3516 | 1785 | 41.3s |
| `analytical` | 53.2% (74/139) | 22.9% (72/314) | 32.1% | 42.1% | 6.52 | 3393 | 1711 | 39.8s |
| `supportive` | 52.5% (73/139) | 22.4% (73/326) | 31.4% | 41.4% | 6.76 | 3850 | 1976 | 45.0s |
| `analytical_boundary` | 51.8% (72/139) | 22.0% (71/323) | 30.9% | 40.7% | 6.68 | 3413 | 1730 | 39.8s |
| `supportive_boundary` | 54.7% (76/139) | 22.4% (74/331) | 31.7% | 42.4% | 6.84 | 3915 | 2012 | 46.2s |

### Profile: Core

| Persona | Recall (TP/G) | Precision (TP/C) | F1 | F2 | Avg Cands/PR | Avg Chars | Avg Out Tok | Avg Sec |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `baseline` | 52.5% (83/158) | 23.5% (81/344) | 32.5% | 42.2% | 6.92 | 3516 | 1785 | 41.3s |
| `analytical` | 53.2% (84/158) | 25.1% (81/323) | 34.1% | 43.4% | 6.52 | 3393 | 1711 | 39.8s |
| `supportive` | 53.2% (84/158) | 24.7% (83/336) | 33.7% | 43.2% | 6.76 | 3850 | 1976 | 45.0s |
| `analytical_boundary` | 51.9% (82/158) | 24.1% (80/332) | 32.9% | 42.2% | 6.68 | 3413 | 1730 | 39.8s |
| `supportive_boundary` | 54.4% (86/158) | 24.4% (83/340) | 33.7% | 43.7% | 6.84 | 3915 | 2012 | 46.2s |

### Profile: All

| Persona | Recall (TP/G) | Precision (TP/C) | F1 | F2 | Avg Cands/PR | Avg Chars | Avg Out Tok | Avg Sec |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `baseline` | 50.3% (87/173) | 24.0% (83/346) | 32.5% | 41.2% | 6.92 | 3516 | 1785 | 41.3s |
| `analytical` | 51.4% (89/173) | 25.8% (84/326) | 34.3% | 42.9% | 6.52 | 3393 | 1711 | 39.8s |
| `supportive` | 50.9% (88/173) | 25.1% (85/338) | 33.7% | 42.2% | 6.76 | 3850 | 1976 | 45.0s |
| `analytical_boundary` | 49.7% (86/173) | 24.6% (82/334) | 32.9% | 41.3% | 6.68 | 3413 | 1730 | 39.8s |
| `supportive_boundary` | 52.0% (90/173) | 24.9% (85/342) | 33.6% | 42.7% | 6.84 | 3915 | 2012 | 46.2s |

### Recall by Severity (All)

| Persona | Critical | High | Medium | Low |
|---|---:|---:|---:|---:|
| `baseline` | 9/12 (75%) | 31/54 (57%) | 34/61 (56%) | 13/46 (28%) |
| `analytical` | 8/12 (67%) | 32/54 (59%) | 35/61 (57%) | 14/46 (30%) |
| `supportive` | 9/12 (75%) | 31/54 (57%) | 34/61 (56%) | 14/46 (30%) |
| `analytical_boundary` | 9/12 (75%) | 30/54 (56%) | 34/61 (56%) | 13/46 (28%) |
| `supportive_boundary` | 9/12 (75%) | 32/54 (59%) | 35/61 (57%) | 14/46 (30%) |

### Recall by Category (All)

| Persona | api | bug | concurrency | data | doc_defect | perf | security | speculative | style | test_gap |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `baseline` | 7/13 (54%) | 48/94 (51%) | 12/14 (86%) | 4/7 (57%) | 5/9 (56%) | 2/6 (33%) | 2/11 (18%) | 3/5 (60%) | 1/10 (10%) | 3/4 (75%) |
| `analytical` | 8/13 (62%) | 48/94 (51%) | 12/14 (86%) | 4/7 (57%) | 5/9 (56%) | 2/6 (33%) | 2/11 (18%) | 4/5 (80%) | 1/10 (10%) | 3/4 (75%) |
| `supportive` | 7/13 (54%) | 48/94 (51%) | 12/14 (86%) | 4/7 (57%) | 6/9 (67%) | 2/6 (33%) | 2/11 (18%) | 3/5 (60%) | 1/10 (10%) | 3/4 (75%) |
| `analytical_boundary` | 7/13 (54%) | 48/94 (51%) | 11/14 (79%) | 4/7 (57%) | 5/9 (56%) | 2/6 (33%) | 2/11 (18%) | 3/5 (60%) | 1/10 (10%) | 3/4 (75%) |
| `supportive_boundary` | 8/13 (62%) | 50/94 (53%) | 12/14 (86%) | 4/7 (57%) | 5/9 (56%) | 2/6 (33%) | 2/11 (18%) | 3/5 (60%) | 1/10 (10%) | 3/4 (75%) |

### Pairwise McNemar Test vs `baseline` (All Golden Items)

| Persona | Both Hit | Persona Only | Baseline Only | Both Miss | Exact p-value |
|---|---:|---:|---:|---:|---:|
| `analytical` | 86 | 3 | 1 | 83 | 0.6250 |
| `supportive` | 87 | 1 | 0 | 85 | 1.0000 |
| `analytical_boundary` | 86 | 0 | 1 | 86 | 1.0000 |
| `supportive_boundary` | 87 | 3 | 0 | 83 | 0.2500 |

