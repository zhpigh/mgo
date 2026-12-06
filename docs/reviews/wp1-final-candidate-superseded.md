# WP1 superseded candidate record

The following prior WP1 candidates are superseded for downstream use:

| Candidate | Manifest SHA-256 | Files | Disposition |
|---|---|---:|---|
| Initial final candidate | `3d30270728e7c674f682eea3b81aebfffe916378fe8cbfaf8c473426b838f935` | 116 | Superseded by remediation candidates. |
| First blocked remediated candidate | `56bdec8fdacb6ee92f2b3a9ef7db1decf0dc94f307db6a708ca83f6aff24c2b4` | 137 | Superseded after the subsequent independent review. |
| Blocked second-remediation candidate | `57b95db576e247821f6398d331a69b41f0ec0603efdd56594dffca359d7bae3f` | 156 | Superseded by this second-remediation fixes candidate after B1/B2 blockers and follow-up observations were addressed. |

The replacement canonical file-set manifest is
`docs/reviews/wp1-final-file-set-sha256.txt`; its exact hash and changed-list
hash are published by the coordinator completion report. The blocked second
remediation changed-list hash is
`86d185df50a9175baf5c955b836b72e89576e71ff3d4cc2b5f31b2a269ed9551`.

Historical manifests and logs are retained unchanged as provenance, not
final-state evidence. Downstream consumers should use the replacement manifest
and canonical `crates/mgo-core/src/peer_ports.rs` hash published in
`docs/reviews/wp1-final-downstream-delta.md`.

This record does not declare a contract freeze, establish device capability, or
mark item 87 done.
