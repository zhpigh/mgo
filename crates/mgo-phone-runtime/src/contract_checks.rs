//! Lightweight source-boundary checks. These inspect WP4 source only and do
//! not compile or invoke peer/native implementations.

pub use crate::snapshot::WP1_PEER_PORT_SHA256;

use crate::snapshot::{
    WP1_CHANGED_FILES_SHA256, WP1_DOWNSTREAM_DELTA_SHA256, WP1_EXACT_FILE_SET_MANIFEST_SHA256,
    WP1_FREEZE_RECORD_SHA256,
};

const PEER_PORT_METHODS: [&str; 21] = [
    "pair",
    "authenticate",
    "negotiate",
    "open_session",
    "renew_session",
    "fence_session",
    "revoke_pairing",
    "close_session",
    "map_remote_principal",
    "authorize_remote_request",
    "reconcile_remote_state",
    "issue_remote_lease",
    "renew_remote_lease",
    "fence_remote_lease",
    "revoke_remote_lease",
    "transfer_manifest",
    "authorize_activation",
    "commit_activation",
    "get_activation_status",
    "mark_destination_ready",
    "abort_transfer",
];

const OBSOLETE_WP1_HASH_PREFIXES: [&str; 3] =
    ["f28bb13c4048324e", "24e8586e706131e1", "3addd1a545cd5574"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundaryCheck {
    pub name: &'static str,
    pub passed: bool,
    pub detail: &'static str,
}

fn production_source(source: &str) -> &str {
    source.split("#[cfg(test)]").next().unwrap_or(source)
}

fn declares_type(lowered_source: &str, name: &str) -> bool {
    ["struct", "enum", "trait"]
        .iter()
        .any(|keyword| lowered_source.contains(&format!("{keyword} {name}")))
}

pub fn check_phone_runtime_source(modules: &[(&str, &str)]) -> Vec<BoundaryCheck> {
    let source = modules
        .iter()
        .map(|(_, source)| *source)
        .collect::<Vec<_>>()
        .join("\n");
    let lowered = source.to_ascii_lowercase();
    let contains_any = |tokens: &[&str]| tokens.iter().any(|token| lowered.contains(token));
    let peer_source = modules
        .iter()
        .find(|(name, _)| *name == "peer_integration.rs")
        .map(|(_, source)| production_source(source));
    let snapshot_source = modules
        .iter()
        .find(|(name, _)| *name == "snapshot.rs")
        .map(|(_, source)| production_source(source));
    let transport_tokens = [
        "std::net",
        "tokio::net",
        "mio::",
        "tcpstream",
        "tcplistener",
        "udsstream",
        "quinn",
        "tungstenite",
        "websocket",
        "quic",
        "rfcomm",
        "corebluetooth",
    ];
    let pairing_tokens = ["pairing_validator", "validate_pairing", "pairingauthority"];
    let remote_state_tokens = [
        "remote_session_state",
        "remote_lease_state",
        "remotesessionstore",
        "remoteleasestore",
    ];
    let endpoint_tokens = [
        "endpoint_lifecycle_state",
        "hostendpointstate",
        "endpointstate",
        "endpointlifecycle",
    ];
    let uses_shared_port =
        lowered.contains("mgo_core::peer_ports") && lowered.contains("peerbridgeport");
    let exposes_all_peer_methods = peer_source.is_some_and(|source| {
        PEER_PORT_METHODS
            .iter()
            .all(|method| source.contains(&format!("pub fn {method}(")))
    });
    let uses_frozen_audit_context = peer_source.is_some_and(|source| {
        source.contains("PeerAuditContext")
            && source.contains("context: &PeerAuditContext")
            && source.contains("impl PeerAuditHook for LocalPeerAudit")
    });
    let does_not_fabricate_human_confirmation = peer_source.is_some_and(|source| {
        !source.contains("human_confirmation:") && !source.contains("HumanConfirmationAttribution")
    });
    let uses_frozen_snapshot = snapshot_source.is_some_and(|source| {
        [
            WP1_EXACT_FILE_SET_MANIFEST_SHA256,
            WP1_CHANGED_FILES_SHA256,
            WP1_FREEZE_RECORD_SHA256,
            WP1_DOWNSTREAM_DELTA_SHA256,
            WP1_PEER_PORT_SHA256,
        ]
        .iter()
        .all(|hash| source.contains(hash))
            && !OBSOLETE_WP1_HASH_PREFIXES
                .iter()
                .any(|prefix| source.contains(prefix))
    });
    let peer_hooks_fail_closed = peer_source.is_some_and(|source| {
        [
            "Err(PeerBridgeError::Unauthenticated)",
            "Err(PeerBridgeError::AuthorityUnavailable)",
            "Err(PeerBridgeError::OutcomeUnknown)",
            "Err(PeerBridgeError::PolicyDenied)",
        ]
        .iter()
        .all(|token| source.contains(token))
    });
    let second_peer_owner_names = [
        "pairingauthority",
        "remotesessionstore",
        "remotelease",
        "hostendpoint",
        "mobileclient",
        "peertransport",
        "securechannel",
    ];
    let has_no_second_peer_owner = !second_peer_owner_names
        .iter()
        .any(|name| declares_type(&lowered, name));

    vec![
        BoundaryCheck {
            name: "no_peer_pairing_validator",
            passed: !contains_any(&pairing_tokens),
            detail: "pairing proof validation is owned by WP4b",
        },
        BoundaryCheck {
            name: "no_remote_transport",
            passed: !contains_any(&transport_tokens),
            detail: "no socket, async-network, WebSocket, QUIC, or radio transport primitives",
        },
        BoundaryCheck {
            name: "no_remote_session_or_lease_state_machine",
            passed: !contains_any(&remote_state_tokens),
            detail: "WP4 consumes the port but owns no remote state machine",
        },
        BoundaryCheck {
            name: "no_endpoint_lifecycle_owner",
            passed: !contains_any(&endpoint_tokens),
            detail: "endpoint lifecycle belongs to WP4b",
        },
        BoundaryCheck {
            name: "uses_shared_peer_bridge_port",
            passed: uses_shared_port,
            detail: "integration consumes the WP1 model-neutral seam",
        },
        BoundaryCheck {
            name: "exposes_all_21_frozen_peer_methods",
            passed: exposes_all_peer_methods,
            detail: "adapter surface matches the final frozen WP4b handoff",
        },
        BoundaryCheck {
            name: "uses_frozen_peer_audit_context",
            passed: uses_frozen_audit_context,
            detail: "audit sink accepts the frozen context and operation-specific admission",
        },
        BoundaryCheck {
            name: "does_not_fabricate_human_confirmation",
            passed: does_not_fabricate_human_confirmation,
            detail: "production adapter supplies no synthesized human attribution",
        },
        BoundaryCheck {
            name: "uses_frozen_wp1_snapshot",
            passed: uses_frozen_snapshot,
            detail: "consumed evidence uses frozen hashes and contains no obsolete seam hash",
        },
        BoundaryCheck {
            name: "peer_hooks_fail_closed",
            passed: peer_hooks_fail_closed,
            detail: "missing attestation, authority, reconciliation evidence, or policy denies access",
        },
        BoundaryCheck {
            name: "no_peer_implementation_dependency",
            passed: !lowered.contains("mgo_peer::"),
            detail: "WP4 references the shared port, not WP4b implementation internals",
        },
        BoundaryCheck {
            name: "no_second_peer_owner_declaration",
            passed: has_no_second_peer_owner,
            detail: "pairing, transport, session, lease, endpoint, and mobile state have one WP4b owner",
        },
        BoundaryCheck {
            name: "no_public_mutable_authority_accessor",
            passed: !lowered.contains("pub fn authority_mut"),
            detail: "host shells can mutate authority only through mediated runtime commands",
        },
    ]
}

pub fn all_passed(checks: &[BoundaryCheck]) -> bool {
    !checks.is_empty() && checks.iter().all(|check| check.passed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_modules() -> Vec<(&'static str, &'static str)> {
        vec![
            ("peer_integration.rs", include_str!("peer_integration.rs")),
            ("snapshot.rs", include_str!("snapshot.rs")),
        ]
    }

    #[test]
    fn boundary_vectors_fail_closed() {
        assert!(all_passed(&check_phone_runtime_source(&valid_modules())));
        for forbidden in [
            "std::net",
            "tcpstream",
            "pairing_validator",
            "remote_session_state",
            "endpoint_lifecycle_state",
            "mgo_peer::",
            "struct RemoteLease",
            "trait PeerTransport",
        ] {
            let source = format!("{}\n{forbidden}", include_str!("peer_integration.rs"));
            assert!(
                !all_passed(&check_phone_runtime_source(&[
                    ("peer_integration.rs", &source),
                    ("snapshot.rs", include_str!("snapshot.rs")),
                ])),
                "missed {forbidden}"
            );
        }
    }

    #[test]
    fn peer_surface_and_audit_checks_reject_drift() {
        let missing_method = include_str!("peer_integration.rs").replacen(
            "pub fn abort_transfer(",
            "pub fn omitted_abort_transfer(",
            1,
        );
        assert!(!all_passed(&check_phone_runtime_source(&[
            ("peer_integration.rs", &missing_method),
            ("snapshot.rs", include_str!("snapshot.rs")),
        ])));

        let fabricated_confirmation = include_str!("peer_integration.rs").replacen(
            "#[cfg(test)]",
            "const FAKE: Option<HumanConfirmationAttribution> = None;\n#[cfg(test)]",
            1,
        );
        assert!(!all_passed(&check_phone_runtime_source(&[
            ("peer_integration.rs", &fabricated_confirmation),
            ("snapshot.rs", include_str!("snapshot.rs")),
        ])));

        let stale_snapshot = format!(
            "{}\n{}",
            include_str!("snapshot.rs"),
            OBSOLETE_WP1_HASH_PREFIXES[0]
        );
        assert!(!all_passed(&check_phone_runtime_source(&[
            ("peer_integration.rs", include_str!("peer_integration.rs")),
            ("snapshot.rs", &stale_snapshot),
        ])));
    }

    #[test]
    fn fail_closed_hook_check_rejects_a_grant() {
        let source = include_str!("peer_integration.rs").replacen(
            "Err(PeerBridgeError::PolicyDenied)",
            "Ok(())",
            1,
        );
        assert!(!all_passed(&check_phone_runtime_source(&[
            ("peer_integration.rs", &source),
            ("snapshot.rs", include_str!("snapshot.rs")),
        ])));
    }
}
