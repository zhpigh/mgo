# Benchmark-final sample summary (text reduction)

Source: `benchmark-final/raw/samples.jsonl` SHA-256 `cccbfe0323bb5fda99e4f59115e18e47688f446014cf0d54ff03223218846c3d`.

Counts: 622 rows = 22 startup + 600 idle (tauri 11 startup / 300 idle; slint 11 startup / 300 idle).
The two extra startup rows beyond the 10 launches per candidate are the idle-run launches (`launch_index` 10).

## Per-launch rows

| Candidate | Index | Label | Startup ms | Exit |
|---|---:|---|---:|---:|
| tauri | 0 | process_cold | 2061.543875 | 0 |
| tauri | 1 | warm | 297.088292 | 0 |
| tauri | 2 | warm | 303.43925 | 0 |
| tauri | 3 | warm | 304.534 | 0 |
| tauri | 4 | warm | 310.171459 | 0 |
| tauri | 5 | warm | 330.293209 | 0 |
| tauri | 6 | warm | 269.333125 | 0 |
| tauri | 7 | warm | 343.698166 | 0 |
| tauri | 8 | warm | 302.584 | 0 |
| tauri | 9 | warm | 308.571458 | 0 |
| tauri | 10 | idle | 329.143417 | 0 |
| slint | 0 | process_cold | 1253.491834 | 0 |
| slint | 1 | warm | 332.264958 | 0 |
| slint | 2 | warm | 343.108417 | 0 |
| slint | 3 | warm | 333.860166 | 0 |
| slint | 4 | warm | 344.607 | 0 |
| slint | 5 | warm | 354.586125 | 0 |
| slint | 6 | warm | 350.155875 | 0 |
| slint | 7 | warm | 361.449292 | 0 |
| slint | 8 | warm | 360.8855 | 0 |
| slint | 9 | warm | 329.648292 | 0 |
| slint | 10 | idle | 342.73725 | 0 |

## Idle summary (300 samples per candidate, launch_index 10)

| Candidate | Samples | RSS first | RSS median | RSS max | Max process count |
|---|---:|---:|---:|---:|---:|
| tauri | 300 | 58608 | 64120.0 | 92544 | 1 |
| slint | 300 | 59168 | 59280.0 | 76560 | 1 |

Per-sample summary rows are in `benchmark-final/samples-summary.json`; the `per_process` arrays are intentionally omitted there and remain in the local raw dump.
