use std::collections::BTreeMap;

use mgo_core::{
    peer_ports::{PairRequest, PeerBridgeRequest, SecretProof, validate_peer_request},
    phase1::{
        action::{ActionPayload, SensitiveText},
        bounds::{
            MAX_CAPABILITY_RECORDS, MAX_COLLECTION_ITEMS, MAX_EVENT_BYTES, MAX_EVIDENCE_BYTES,
            MAX_OBSERVATION_NODES, MAX_PROOF_BYTES, MAX_REQUEST_BYTES, MAX_TEXT_BYTES, collection,
            event_bytes, request_bytes,
        },
        capability::{
            Availability, CancellationSemantics, CapabilityRecord, CapabilitySnapshot, Confidence,
            EvidenceKind, EvidenceLevel, EvidenceReference, Sha256, VersionRange,
        },
        domain::AuthorityScope,
        error::ContractError,
        human::{ActorIdentity, CredentialProof, HarnessMetadata},
        identity::{
            ActorId, AppId, BackendInstanceId, BootId, CapabilityId, CapabilityRevision,
            DaemonInstanceId, DeviceId, EvidenceId, SessionId, TargetId, TargetLineageId,
            TimestampMs, UiGeneration,
        },
        interface::{
            CapabilityVisibilityRule, HarnessNegotiationRequest, HarnessOperation, HarnessRequest,
            InterfaceAuditContext, InterfaceKind,
        },
        target::{TargetObservation, TargetUiNode},
        transfer::canonical_json,
        version::{CompatibilityWindow, ProtocolVersion, SchemaVersion},
    },
};
use serde_json::Value;

fn authority_scope() -> AuthorityScope {
    AuthorityScope::local_desktop(
        TargetLineageId::new("lineage-bounds").unwrap(),
        TargetId::new("target-bounds").unwrap(),
        AppId::new("app-bounds").unwrap(),
    )
}

fn actor() -> ActorIdentity {
    ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-bounds").unwrap())
}

fn audit() -> InterfaceAuditContext {
    InterfaceAuditContext {
        request_id: mgo_core::phase1::identity::RequestId::new("request-bounds").unwrap(),
        correlation_id: mgo_core::phase1::identity::CorrelationId::new("correlation-bounds")
            .unwrap(),
        operation_id: None,
        idempotency_key: None,
        cancellation_token: None,
    }
}

fn evidence() -> EvidenceReference {
    EvidenceReference {
        evidence_id: EvidenceId::new("evidence-bounds").unwrap(),
        kind: EvidenceKind::MockContract,
        source: "bounds-test".to_string(),
        source_version: "1".to_string(),
        observed_at: TimestampMs(1),
        hash: Sha256::from_bytes([5; 32]),
        interpretation: "x".repeat(MAX_EVIDENCE_BYTES),
    }
}

fn capability_record(index: usize) -> CapabilityRecord {
    CapabilityRecord {
        capability_id: CapabilityId::new(format!("capability-{index}")).unwrap(),
        operation: format!("operation-{index}"),
        level: EvidenceLevel::L0,
        action_schema: SchemaVersion::ACTION_V1,
        evidence: Vec::new(),
        device_os_backend_range: VersionRange {
            minimum: "1".to_string(),
            maximum: None,
        },
        constraints: Vec::new(),
        required_permissions: Vec::new(),
        cancellation: CancellationSemantics::Unsupported,
        confidence: Confidence::Unknown,
        availability: Availability::Available,
    }
}

#[test]
fn request_and_transfer_canonical_byte_limits_are_exact() {
    assert_eq!(request_bytes(&[]), Err(ContractError::InvalidRequest));
    assert_eq!(request_bytes(&vec![b' '; MAX_REQUEST_BYTES]), Ok(()));
    assert_eq!(
        request_bytes(&vec![b' '; MAX_REQUEST_BYTES + 1]),
        Err(ContractError::InvalidRequest)
    );

    let exact = Value::String("x".repeat(MAX_REQUEST_BYTES - 2));
    assert_eq!(canonical_json(&exact).unwrap().len(), MAX_REQUEST_BYTES);
    let oversized = Value::String("x".repeat(MAX_REQUEST_BYTES - 1));
    assert_eq!(
        canonical_json(&oversized),
        Err(ContractError::InvalidRequest)
    );
}

#[test]
fn event_byte_bounds_are_exact() {
    assert_eq!(event_bytes(&[]), Err(ContractError::InvalidRequest));
    assert_eq!(event_bytes(b" "), Ok(()));
    assert_eq!(event_bytes(&vec![b' '; MAX_EVENT_BYTES]), Ok(()));
    assert_eq!(
        event_bytes(&vec![b' '; MAX_EVENT_BYTES + 1]),
        Err(ContractError::InvalidRequest)
    );
}

#[test]
fn domain_text_proof_and_evidence_limits_are_exact() {
    let exact_text = ActionPayload::InputText {
        text: SensitiveText::new("x".repeat(MAX_TEXT_BYTES)),
    };
    exact_text.validate_bounds().unwrap();
    let oversized_text = ActionPayload::InputText {
        text: SensitiveText::new("x".repeat(MAX_TEXT_BYTES + 1)),
    };
    assert_eq!(
        oversized_text.validate_bounds(),
        Err(ContractError::InvalidRequest)
    );

    for proof in [
        CredentialProof::BrokerSignature {
            key_id: "key-bounds".to_string(),
            signature: SensitiveText::new("s".repeat(MAX_PROOF_BYTES)),
        },
        CredentialProof::OsAttestation {
            method: "method-bounds".to_string(),
            attestation: SensitiveText::new("a".repeat(MAX_PROOF_BYTES)),
        },
    ] {
        proof.validate().unwrap();
    }
    for proof in [
        CredentialProof::BrokerSignature {
            key_id: "key-bounds".to_string(),
            signature: SensitiveText::new("s".repeat(MAX_PROOF_BYTES + 1)),
        },
        CredentialProof::OsAttestation {
            method: "method-bounds".to_string(),
            attestation: SensitiveText::new("a".repeat(MAX_PROOF_BYTES + 1)),
        },
        CredentialProof::BrokerSignature {
            key_id: "key-bounds".to_string(),
            signature: SensitiveText::new(String::new()),
        },
    ] {
        assert_eq!(proof.validate(), Err(ContractError::InvalidRequest));
    }

    evidence().validate().unwrap();
    let mut oversized_evidence = evidence();
    oversized_evidence.interpretation.push('x');
    assert_eq!(
        oversized_evidence.validate(),
        Err(ContractError::InvalidRequest)
    );

    let mut exact_actor = actor();
    exact_actor.harness = Some(HarnessMetadata {
        name: "n".repeat(256),
        run_id: "r".repeat(256),
    });
    exact_actor.validate().unwrap();
    exact_actor.harness.as_mut().unwrap().name.push('n');
    assert_eq!(exact_actor.validate(), Err(ContractError::InvalidRequest));
}

#[test]
fn peer_proof_and_visibility_collection_limits_are_exact() {
    for (size, expected) in [
        (0, false),
        (1, true),
        (MAX_PROOF_BYTES, true),
        (MAX_PROOF_BYTES + 1, false),
    ] {
        let request = PeerBridgeRequest::Pair(PairRequest {
            pairing_id: mgo_core::phase1::identity::PairingId::new("pairing-bounds").unwrap(),
            local_peer_id: mgo_core::phase1::identity::PeerId::new("peer-local").unwrap(),
            remote_peer_id: mgo_core::phase1::identity::PeerId::new("peer-remote").unwrap(),
            requested_at: TimestampMs(1),
            proof: SecretProof::new(vec![7; size]),
        });
        assert_eq!(
            validate_peer_request(&request).is_ok(),
            expected,
            "proof size {size}"
        );
    }

    let exact = CapabilityVisibilityRule {
        allowed_permissions: (0..MAX_COLLECTION_ITEMS)
            .map(|index| format!("permission-{index:04}"))
            .collect(),
        human_only_permissions: Vec::new(),
    };
    exact.validate().unwrap();
    let mut oversized = exact.clone();
    oversized
        .allowed_permissions
        .push("permission-overflow".to_string());
    assert_eq!(oversized.validate(), Err(ContractError::InvalidRequest));

    let mut oversized_text = exact;
    oversized_text.allowed_permissions[0] = "x".repeat(257);
    assert_eq!(
        oversized_text.validate(),
        Err(ContractError::InvalidRequest)
    );

    let negotiation = HarnessNegotiationRequest {
        interface: InterfaceKind::Cli,
        actor: actor(),
        audit: audit(),
        client_version: ProtocolVersion::CURRENT,
        client_window: CompatibilityWindow::CURRENT,
        requested_operations: HarnessOperation::ALL.to_vec(),
    };
    negotiation.validate().unwrap();
    let mut oversized_negotiation = negotiation;
    oversized_negotiation.requested_operations =
        vec![HarnessOperation::Act; MAX_COLLECTION_ITEMS + 1];
    assert_eq!(
        oversized_negotiation.validate(),
        Err(ContractError::InvalidRequest)
    );
    assert_eq!(
        collection(MAX_COLLECTION_ITEMS, MAX_COLLECTION_ITEMS),
        Ok(())
    );
    assert_eq!(
        collection(MAX_COLLECTION_ITEMS + 1, MAX_COLLECTION_ITEMS),
        Err(ContractError::InvalidRequest)
    );
}

#[test]
fn capability_and_observation_collection_limits_are_exact() {
    let mut exact_records = BTreeMap::new();
    for index in 0..MAX_CAPABILITY_RECORDS {
        let record = capability_record(index);
        exact_records.insert(record.operation.clone(), record);
    }
    let exact_snapshot = CapabilitySnapshot {
        device_id: DeviceId::new("device-bounds").unwrap(),
        session_id: SessionId::new("session-bounds").unwrap(),
        revision: CapabilityRevision::new(1),
        records: exact_records,
    };
    exact_snapshot.validate().unwrap();
    let mut oversized_snapshot = exact_snapshot.clone();
    let record = capability_record(MAX_CAPABILITY_RECORDS);
    oversized_snapshot
        .records
        .insert(record.operation.clone(), record);
    assert_eq!(
        oversized_snapshot.validate(),
        Err(ContractError::InvalidRequest)
    );

    let exact_observation = TargetObservation {
        authority_scope: authority_scope(),
        session_id: SessionId::new("session-bounds").unwrap(),
        daemon_boot_id: BootId::new("boot-bounds").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-bounds").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-bounds").unwrap(),
        protocol_version: ProtocolVersion::CURRENT,
        schema_version: SchemaVersion::PROTOCOL_V1,
        ui_generation: UiGeneration::new(1),
        revision: 1,
        nodes: (0..MAX_OBSERVATION_NODES)
            .map(|index| TargetUiNode {
                node_id: format!("node-{index}"),
                parent_id: None,
                visible: true,
                enabled: true,
            })
            .collect(),
    };
    exact_observation.validate().unwrap();
    let mut oversized_observation = exact_observation;
    oversized_observation.nodes.push(TargetUiNode {
        node_id: "node-overflow".to_string(),
        parent_id: None,
        visible: true,
        enabled: true,
    });
    assert_eq!(
        oversized_observation.validate(),
        Err(ContractError::InvalidRequest)
    );
}

#[test]
fn typed_harness_and_peer_requests_enforce_overall_byte_limits() {
    let scope = authority_scope();
    let mut oversized_actor = actor();
    oversized_actor.harness = Some(HarnessMetadata {
        name: "x".repeat(MAX_REQUEST_BYTES),
        run_id: "run-bounds".to_string(),
    });
    let harness = HarnessRequest {
        interface: InterfaceKind::Cli,
        operation: HarnessOperation::DescribeTarget,
        actor: oversized_actor,
        target_id: Some(scope.target_id.clone()),
        authority_scope: Some(scope),
        peer_request: None,
        audit: audit(),
    };
    assert_eq!(harness.validate(), Err(ContractError::InvalidRequest));

    let peer = PeerBridgeRequest::Pair(PairRequest {
        pairing_id: mgo_core::phase1::identity::PairingId::new("pairing-bytes").unwrap(),
        local_peer_id: mgo_core::phase1::identity::PeerId::new("peer-local").unwrap(),
        remote_peer_id: mgo_core::phase1::identity::PeerId::new("peer-remote").unwrap(),
        requested_at: TimestampMs(1),
        proof: SecretProof::new(vec![9; MAX_REQUEST_BYTES]),
    });
    assert_eq!(
        validate_peer_request(&peer),
        Err(ContractError::InvalidRequest)
    );
}
