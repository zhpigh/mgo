# WP1 second-remediation fixes: provenance

This record identifies the authoritative inputs, preserved blocked baseline,
exact file-set generation, and retained validation evidence. It is not a freeze
or capability claim.

## Authoritative inputs

| Input | SHA-256 |
|---|---|
| Second-remediation independent review | `8882922ae0d2c1ca6db23dd831891bb6e3bf2c6905299885ea090dce9b924f0d` |
| Accepted architecture | `c3737d259976c0c79e1aff7fd144d1b1ae00c0e92ae6b4403473344e6fccc2cf` |
| Blocked second-remediation manifest | `57b95db576e247821f6398d331a69b41f0ec0603efdd56594dffca359d7bae3f` |
| Blocked second-remediation changed list | `86d185df50a9175baf5c955b836b72e89576e71ff3d4cc2b5f31b2a269ed9551` |

Implementation workspace: `/Users/zhanping/orca/workspaces/mgo/wp1-phase1-domain-wire-impl`.

The blocked baseline snapshots are retained at
`reports/raw/wp1-blocked-second-remediation-candidate-snapshot.sha256` and
`reports/raw/wp1-blocked-second-remediation-changed-files-snapshot.sha256`.
The provenance generator verifies their exact hashes before regeneration.

## Exact file-set generation

The canonical manifest is `docs/reviews/wp1-final-file-set-sha256.txt`; it
excludes itself, `target/**`, `.agent/**`, and `.git`. The changed/added/removed
list is `docs/reviews/wp1-final-changed-files-sha256.txt` and is regenerated
from the preserved blocked baseline. These derived hashes are reported by the
generator and coordinator completion message rather than embedded in covered
files, avoiding circular hashing. Every manifest and changed-list entry is
verified against its file/current baseline state by
`docs/reviews/regenerate_remediation_provenance.py`.

The exact validation evidence uses prefix
`reports/raw/wp1-second-remediation-fixes-*-20261206.*`; aggregate metadata is
`reports/raw/wp1-second-remediation-fixes-validation-20261206.json`. Full
workspace tests (116 passed), formatting, strict Clippy, 18 Phase 1 vectors,
and deterministic regeneration passed. The WP2 checker was run and failed on
its own `typed.discover_targets.request_limit.100` vector/checker inconsistency;
WP2 was not edited.

Prior manifests, reports, and logs are retained as historical artifacts and are
not final-state evidence. Item 87 remains in progress. No forbidden workspace,
device, credential, network, or external service was touched; no commit, push,
merge, release, PR, cleanup, or deletion action occurred. No freeze or device
capability is claimed.
