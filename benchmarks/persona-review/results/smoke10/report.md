# Persona Code Review Benchmark Report (`smoke10`)

- Manifest: `manifest_smoke_2.json` (10 PRs)
- Models: gpt-6.3-astra, gpt-6-luna (effort=`medium`)
- Personas: baseline, analytical, contrarian, supportive
- Trials: 1

## Model: `gpt-6.3-astra`

### Profile: Strict

| Persona | Recall (TP/G) | Precision (TP/C) | F1 | F2 | Avg Cands/PR | Avg Chars | Avg Out Tok | Avg Sec |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `baseline` | 66.7% (22/33) | 28.8% (21/73) | 40.2% | 52.8% | 7.50 | 3629 | 1668 | 38.0s |
| `analytical` | 51.5% (17/33) | 20.0% (16/80) | 28.8% | 39.2% | 8.20 | 3399 | 1602 | 37.2s |
| `contrarian` | 63.6% (21/33) | 24.1% (20/83) | 35.0% | 47.9% | 8.60 | 4447 | 2059 | 46.6s |
| `supportive` | 60.6% (20/33) | 24.1% (20/83) | 34.5% | 46.5% | 8.40 | 3429 | 1614 | 37.5s |

### Profile: Core

| Persona | Recall (TP/G) | Precision (TP/C) | F1 | F2 | Avg Cands/PR | Avg Chars | Avg Out Tok | Avg Sec |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `baseline` | 63.9% (23/36) | 29.7% (22/74) | 40.6% | 52.0% | 7.50 | 3629 | 1668 | 38.0s |
| `analytical` | 50.0% (18/36) | 21.0% (17/81) | 29.6% | 39.2% | 8.20 | 3399 | 1602 | 37.2s |
| `contrarian` | 63.9% (23/36) | 25.9% (22/85) | 36.8% | 49.4% | 8.60 | 4447 | 2059 | 46.6s |
| `supportive` | 55.6% (20/36) | 24.1% (20/83) | 33.6% | 44.1% | 8.40 | 3429 | 1614 | 37.5s |

### Profile: All

| Persona | Recall (TP/G) | Precision (TP/C) | F1 | F2 | Avg Cands/PR | Avg Chars | Avg Out Tok | Avg Sec |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `baseline` | 61.5% (24/39) | 30.7% (23/75) | 40.9% | 51.2% | 7.50 | 3629 | 1668 | 38.0s |
| `analytical` | 48.7% (19/39) | 22.0% (18/82) | 30.3% | 39.2% | 8.20 | 3399 | 1602 | 37.2s |
| `contrarian` | 61.5% (24/39) | 26.7% (23/86) | 37.3% | 48.8% | 8.60 | 4447 | 2059 | 46.6s |
| `supportive` | 53.8% (21/39) | 25.0% (21/84) | 34.1% | 43.8% | 8.40 | 3429 | 1614 | 37.5s |

### Recall by Severity (All)

| Persona | Critical | High | Medium | Low |
|---|---:|---:|---:|---:|
| `baseline` | 4/4 (100%) | 9/15 (60%) | 9/12 (75%) | 2/8 (25%) |
| `analytical` | 2/4 (50%) | 7/15 (47%) | 8/12 (67%) | 2/8 (25%) |
| `contrarian` | 2/4 (50%) | 10/15 (67%) | 9/12 (75%) | 3/8 (38%) |
| `supportive` | 2/4 (50%) | 10/15 (67%) | 8/12 (67%) | 1/8 (12%) |

### Pairwise McNemar Test vs `baseline` (All Golden Items)

| Persona | Both Hit | Persona Only | Baseline Only | Both Miss | Exact p-value |
|---|---:|---:|---:|---:|---:|
| `analytical` | 19 | 0 | 5 | 15 | 0.0625 |
| `contrarian` | 21 | 3 | 3 | 12 | 1.0000 |
| `supportive` | 19 | 2 | 5 | 13 | 0.4531 |

## Model: `gpt-6-luna`

### Profile: Strict

| Persona | Recall (TP/G) | Precision (TP/C) | F1 | F2 | Avg Cands/PR | Avg Chars | Avg Out Tok | Avg Sec |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `baseline` | 27.3% (9/33) | 39.1% (9/23) | 32.1% | 29.0% | 2.30 | 869 | 300 | 8.9s |
| `analytical` | 24.2% (8/33) | 34.8% (8/23) | 28.6% | 25.8% | 2.40 | 787 | 374 | 10.2s |
| `contrarian` | 27.3% (9/33) | 29.0% (9/31) | 28.1% | 27.6% | 3.20 | 1043 | 479 | 12.1s |
| `supportive` | 24.2% (8/33) | 25.8% (8/31) | 25.0% | 24.5% | 3.10 | 1101 | 482 | 12.5s |

### Profile: Core

| Persona | Recall (TP/G) | Precision (TP/C) | F1 | F2 | Avg Cands/PR | Avg Chars | Avg Out Tok | Avg Sec |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `baseline` | 25.0% (9/36) | 39.1% (9/23) | 30.5% | 26.9% | 2.30 | 869 | 300 | 8.9s |
| `analytical` | 25.0% (9/36) | 37.5% (9/24) | 30.0% | 26.8% | 2.40 | 787 | 374 | 10.2s |
| `contrarian` | 27.8% (10/36) | 31.2% (10/32) | 29.4% | 28.4% | 3.20 | 1043 | 479 | 12.1s |
| `supportive` | 22.2% (8/36) | 25.8% (8/31) | 23.9% | 22.9% | 3.10 | 1101 | 482 | 12.5s |

### Profile: All

| Persona | Recall (TP/G) | Precision (TP/C) | F1 | F2 | Avg Cands/PR | Avg Chars | Avg Out Tok | Avg Sec |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `baseline` | 23.1% (9/39) | 39.1% (9/23) | 29.0% | 25.1% | 2.30 | 869 | 300 | 8.9s |
| `analytical` | 23.1% (9/39) | 37.5% (9/24) | 28.6% | 25.0% | 2.40 | 787 | 374 | 10.2s |
| `contrarian` | 25.6% (10/39) | 31.2% (10/32) | 28.2% | 26.6% | 3.20 | 1043 | 479 | 12.1s |
| `supportive` | 20.5% (8/39) | 25.8% (8/31) | 22.9% | 21.4% | 3.10 | 1101 | 482 | 12.5s |

### Recall by Severity (All)

| Persona | Critical | High | Medium | Low |
|---|---:|---:|---:|---:|
| `baseline` | 3/4 (75%) | 4/15 (27%) | 2/12 (17%) | 0/8 (0%) |
| `analytical` | 1/4 (25%) | 5/15 (33%) | 1/12 (8%) | 2/8 (25%) |
| `contrarian` | 2/4 (50%) | 5/15 (33%) | 2/12 (17%) | 1/8 (12%) |
| `supportive` | 1/4 (25%) | 4/15 (27%) | 3/12 (25%) | 0/8 (0%) |

### Pairwise McNemar Test vs `baseline` (All Golden Items)

| Persona | Both Hit | Persona Only | Baseline Only | Both Miss | Exact p-value |
|---|---:|---:|---:|---:|---:|
| `analytical` | 5 | 4 | 4 | 26 | 1.0000 |
| `contrarian` | 6 | 4 | 3 | 26 | 1.0000 |
| `supportive` | 6 | 2 | 3 | 28 | 1.0000 |

