# Resource preflight provenance

`tools/check_disk.py` and `tools/check_resources.py` started as byte-for-byte copies of the mgo Phase 0 controls at:

- `~/orca/workspaces/mgo/mgo-phase0/scripts/check_disk.py`
- `~/orca/workspaces/mgo/mgo-phase0/scripts/check_resources.py`

They were copied read-only into this spike so the benchmark is reproducible without depending on another worktree. The source worktree was not modified.

## Local change to `check_resources.py` (2026-12-06, recovery run)

`tools/check_resources.py` is **no longer** a byte-for-byte copy. The Phase 0 copy was edited in this worktree so that the machine guard matches the revised mgo Phase 1 guard issued by the coordinator on 2026-12-06. The Phase 0 source file was **not** edited.

What changed:

| Control | Phase 0 copy | Revised Phase 1 guard (this worktree) |
|---|---|---|
| Swap stop condition | `swap used > 75%` **and** `swap grew >= 256 MiB over >= 5 min` | `swap grew > 256 MiB over >= 5 min` — the absolute percentage is no longer a stop condition |
| Free swap | not measured | new metric `swap_free_mib`; stops below `512 MiB` |
| System-wide memory free | stops below `10%` | stops below `25%` |
| Data-volume free space | stops below `20 GiB` | stops below `12 GiB` |
| 1-minute load | pauses above `8.0` on two consecutive checks | reported as a non-blocking **warning** |

Rationale for the load change: on this host the 1-minute load average was already `22.52` **before** any build started, driven by macOS background daemons (`lsregister`, `siriknowledged`), and the previous attempt's own sanctioned release build pushed it to `58.87`. Treating load average as a stop condition blocked heavy work for hours without indicating unsafe memory, disk, or swap pressure. The evidence behind the guard change is in `reports/raw/desktop-stack-spike-2026-12-06/host-observations-recovery.txt` and `build-release-attempt1-icon-missing.resource-after.txt`.

`tools/check_disk.py` is unchanged from the Phase 0 copy.

## Task budget

The first-run heavy-task budget is 6144 MiB. Derivation: the existing Phase 1 integration `target` was about 1.93 GiB; this spike adds two GUI dependency graphs and release/debug outputs, so 6 GiB is a conservative allowance rather than an artifact measurement. `check_disk.py` reserves twice the task budget and fails closed below that watermark.

Measured on this host during the recovery run: `target` grew from 2.4 GiB to 2.4 GiB (the Slint and Tauri dependency graphs were already built by the pre-recovery attempt), and Data-volume free space stayed above 63 GiB.

Renderer `null` is accepted as optional evidence, exactly as the Phase 0 control specifies; it is not converted to zero. Missing required local metrics still fail closed.
