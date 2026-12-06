use mgo_core::phase1::{
    action::{
        ActionPayload, CancelOutcome, CancelResult, RedactionPolicy, SensitiveText, redact_action,
    },
    audit::{AuditActor, AuditEvent},
    capability::CancellationSemantics,
    capability::{EvidenceKind, EvidenceReference, Sha256},
    error::ContractError,
    human::{ActorClass, ActorIdentity},
    idempotency::CanonicalRequestHash,
    identity::{ActorId, GrantId, MonotonicMillis, OsSessionId, OsUserId, TimestampMs},
    observation::{
        FrameStreamEvent, TreeInvalidated, TreeInvalidationReason, UiNodeReference, UiTreeSnapshot,
    },
    result::{OperationResult, OperationState, WasDispatched},
    version::SchemaVersion,
};
use mgo_protocol::phase1::{
    AuditSummaryRecord, AuditSummaryReply, AuditSummaryRequest, ClientRequest, DiscoveryReply,
    DiscoveryRequest, EventEnvelope, NegotiationRequest, ProtocolEnvelope, ResponseBody,
    ResponseData, ServerEvent, ServerResponse, TargetDescriptor, canonical_action_bytes,
    decode_event_envelope, decode_server_response, validate_action_reference,
    validate_action_shape, validate_client_request, validate_event_envelope, validate_frame_event,
    validate_operation_result, validate_reference, validate_request_envelope,
    validate_server_response, validate_ui_tree,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn vector(name: &str) -> Value {
    serde_json::from_str(match name {
        "canonical" => include_str!("../test-vectors/phase1/canonical-action.json"),
        "results" => include_str!("../test-vectors/phase1/result-taxonomy.json"),
        "target-results" => include_str!("../test-vectors/phase1/target-result-semantics.json"),
        "frames" => include_str!("../test-vectors/phase1/frame-credit-drop.json"),
        "tree" => include_str!("../test-vectors/phase1/ui-tree-invalidation.json"),
        "versions" => include_str!("../test-vectors/phase1/version-negotiation.json"),
        other => panic!("unknown vector {other}"),
    })
    .unwrap()
}

fn evidence() -> mgo_core::phase1::capability::EvidenceReference {
    EvidenceReference {
        evidence_id: mgo_core::phase1::identity::EvidenceId::new("evidence-a").unwrap(),
        kind: EvidenceKind::MockContract,
        source: "mock-backend".to_string(),
        source_version: "1".to_string(),
        observed_at: mgo_core::phase1::identity::TimestampMs(1),
        hash: Sha256::from_bytes([7; 32]),
        interpretation: "mock-confirmed".to_string(),
    }
}

fn target_result_response(
    result: mgo_core::phase1::target::TargetOperationResult,
) -> ServerResponse {
    ServerResponse {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        request_id: mgo_core::phase1::identity::RequestId::new("request-target").unwrap(),
        correlation_id: mgo_core::phase1::identity::CorrelationId::new("correlation-target")
            .unwrap(),
        body: ResponseBody::Ok {
            data: ResponseData::TargetOperation { result },
        },
    }
}

fn target_result_event(result: mgo_core::phase1::target::TargetOperationResult) -> EventEnvelope {
    EventEnvelope {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        event_id: mgo_core::phase1::identity::AuditEventId::new("event-target").unwrap(),
        sequence: mgo_core::phase1::identity::EventSequence::new(1),
        occurred_at: TimestampMs(20),
        event: ServerEvent::TargetOperationResult { result },
    }
}

fn human_actor() -> ActorIdentity {
    ActorIdentity {
        actor_id: ActorId::new("actor-a").unwrap(),
        actor_class: ActorClass::HumanBrokerVerified,
        os_user_id: Some(OsUserId::new("os-user-a").unwrap()),
        os_session_id: Some(OsSessionId::new("os-session-a").unwrap()),
        harness: None,
    }
}

#[test]
fn canonical_request_vector_is_stable_across_generations() {
    let vector = vector("canonical");
    let mut envelope: mgo_core::phase1::action::ActionEnvelope =
        serde_json::from_value(vector["envelope"].clone()).unwrap();
    let expected = vector["canonical_json"].as_str().unwrap().as_bytes();
    assert_eq!(
        canonical_action_bytes(&envelope).unwrap().as_slice(),
        expected
    );

    envelope.operation_id =
        mgo_core::phase1::identity::OperationId::new("123e4567-e89b-42d3-a456-426614174999")
            .unwrap();
    envelope.session_id = mgo_core::phase1::identity::SessionId::new("session-successor").unwrap();
    envelope.claim_id = mgo_core::phase1::identity::ClaimId::new("claim-successor").unwrap();
    envelope.claim_epoch = mgo_core::phase1::identity::ClaimEpoch::new(9);
    envelope.fence_epoch = mgo_core::phase1::identity::FenceEpoch::new(12);
    envelope.request_id = mgo_core::phase1::identity::RequestId::new("request-successor").unwrap();
    envelope.correlation_id =
        mgo_core::phase1::identity::CorrelationId::new("correlation-successor").unwrap();
    envelope.deadline.millis = MonotonicMillis(999_999);
    assert_eq!(
        canonical_action_bytes(&envelope).unwrap().as_slice(),
        expected
    );

    let expected_hash = vector["sha256"].as_str().unwrap();
    let hash = CanonicalRequestHash::from_hex(expected_hash).unwrap();
    assert_eq!(hash.to_hex(), expected_hash);
}

#[test]
fn result_vector_accepts_unknown_and_rejects_dispatched_fenced_not_dispatched() {
    let vector = vector("results");
    let unknown: OperationResult =
        serde_json::from_value(vector["unknown_outcome"].clone()).unwrap();
    validate_operation_result(&unknown).unwrap();

    let invalid: OperationResult =
        serde_json::from_value(vector["invalid_dispatched_fenced"].clone()).unwrap();
    assert!(validate_operation_result(&invalid).is_err());

    let response = ServerResponse {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        request_id: mgo_core::phase1::identity::RequestId::new("request-a").unwrap(),
        correlation_id: mgo_core::phase1::identity::CorrelationId::new("correlation-a").unwrap(),
        body: ResponseBody::Ok {
            data: ResponseData::Operation {
                result: unknown.clone(),
            },
        },
    };
    validate_server_response(
        &response,
        mgo_core::phase1::version::ProtocolVersion::CURRENT,
    )
    .unwrap();

    let mut diagnostic_error = mgo_core::phase1::error::ProtocolError::new(
        mgo_core::phase1::error::ErrorCode::BackendError,
    );
    diagnostic_error.message = "PRIVATE_SENTINEL_DO_NOT_LOG".to_string();
    let invalid_response = ServerResponse {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        request_id: mgo_core::phase1::identity::RequestId::new("request-a").unwrap(),
        correlation_id: mgo_core::phase1::identity::CorrelationId::new("correlation-a").unwrap(),
        body: ResponseBody::Err {
            error: diagnostic_error,
        },
    };
    assert!(
        validate_server_response(
            &invalid_response,
            mgo_core::phase1::version::ProtocolVersion::CURRENT,
        )
        .is_err()
    );
}

#[test]
fn target_result_vector_enforces_full_semantics_on_responses_and_events() {
    let vector = vector("target-results");
    let required_fields = vector["required_fields"].as_array().unwrap();
    assert!(
        required_fields
            .iter()
            .any(|field| field == "lease_invalidated")
    );
    assert!(!required_fields.iter().any(|field| field == "device_id"));

    let cases = vector["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 18);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let expected_valid = case["expected_valid"].as_bool().unwrap();
        let result: mgo_core::phase1::target::TargetOperationResult =
            serde_json::from_value(case["result"].clone()).unwrap();
        assert_eq!(
            result.validate().is_ok(),
            expected_valid,
            "unexpected direct target result validation for {name}"
        );

        let response_bytes = serde_json::to_vec(&target_result_response(result.clone())).unwrap();
        assert_eq!(
            decode_server_response(
                &response_bytes,
                mgo_core::phase1::version::ProtocolVersion::CURRENT,
            )
            .is_ok(),
            expected_valid,
            "unexpected target response validation for {name}"
        );

        let event_bytes = serde_json::to_vec(&target_result_event(result)).unwrap();
        assert_eq!(
            decode_event_envelope(
                &event_bytes,
                mgo_core::phase1::version::ProtocolVersion::CURRENT,
            )
            .is_ok(),
            expected_valid,
            "unexpected target event validation for {name}"
        );
    }
}

#[test]
fn target_result_wire_decoders_require_independent_lease_invalidation() {
    let vector = vector("target-results");
    assert!(
        serde_json::from_value::<mgo_core::phase1::target::TargetOperationResult>(
            vector["missing_lease_invalidated_result"].clone(),
        )
        .is_err()
    );

    let valid = vector["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == "valid_without_phone_device_id")
        .unwrap();
    let result: mgo_core::phase1::target::TargetOperationResult =
        serde_json::from_value(valid["result"].clone()).unwrap();
    let mut response_json = serde_json::to_value(target_result_response(result.clone())).unwrap();
    assert!(
        response_json["body"]["data"]["value"]["result"]
            .get("device_id")
            .is_none()
    );
    response_json["body"]["data"]["value"]["result"]
        .as_object_mut()
        .unwrap()
        .remove("lease_invalidated");
    let response_bytes = serde_json::to_vec(&response_json).unwrap();
    assert!(
        decode_server_response(
            &response_bytes,
            mgo_core::phase1::version::ProtocolVersion::CURRENT,
        )
        .is_err()
    );

    let mut event_json = serde_json::to_value(target_result_event(result)).unwrap();
    assert!(
        event_json["event"]["payload"]["result"]
            .get("device_id")
            .is_none()
    );
    event_json["event"]["payload"]["result"]
        .as_object_mut()
        .unwrap()
        .remove("lease_invalidated");
    let event_bytes = serde_json::to_vec(&event_json).unwrap();
    assert!(
        decode_event_envelope(
            &event_bytes,
            mgo_core::phase1::version::ProtocolVersion::CURRENT,
        )
        .is_err()
    );
}

#[test]
fn failed_unknown_operation_response_requires_evidence_backed_dispatch_state() {
    let base: OperationResult =
        serde_json::from_value(vector("results")["unknown_outcome"].clone()).unwrap();
    let cases = [
        (
            "proven non-dispatch",
            WasDispatched::False,
            None,
            None,
            false,
        ),
        (
            "evidence cannot override proven non-dispatch",
            WasDispatched::False,
            None,
            Some(evidence()),
            false,
        ),
        (
            "uncertain dispatch",
            WasDispatched::Unknown,
            None,
            None,
            true,
        ),
        (
            "proven dispatch with timestamp",
            WasDispatched::True,
            Some(TimestampMs(2)),
            None,
            true,
        ),
        (
            "proven dispatch requires timestamp",
            WasDispatched::True,
            None,
            Some(evidence()),
            false,
        ),
        (
            "uncertain dispatch cannot have timestamp",
            WasDispatched::Unknown,
            Some(TimestampMs(2)),
            Some(evidence()),
            false,
        ),
    ];

    for (case, was_dispatched, dispatched_at, dispatch_evidence, expected_valid) in cases {
        let mut result = base.clone();
        result.state = OperationState::Failed;
        result.reconciled_at = None;
        result.was_dispatched = was_dispatched;
        result.dispatched_at = dispatched_at;
        result.evidence = dispatch_evidence;
        let response = ServerResponse {
            version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
            request_id: mgo_core::phase1::identity::RequestId::new("request-a").unwrap(),
            correlation_id: mgo_core::phase1::identity::CorrelationId::new("correlation-a")
                .unwrap(),
            body: ResponseBody::Ok {
                data: ResponseData::Operation { result },
            },
        };
        assert_eq!(
            validate_server_response(
                &response,
                mgo_core::phase1::version::ProtocolVersion::CURRENT,
            )
            .is_ok(),
            expected_valid,
            "unexpected response validation for {case}"
        );
    }
}

#[test]
fn frame_credit_drop_vector_enforces_bounded_delivery() {
    let vector = vector("frames");
    let event: FrameStreamEvent = serde_json::from_value(vector["valid_event"].clone()).unwrap();
    validate_frame_event(&event).unwrap();

    let mut invalid = vector["valid_event"].clone();
    invalid["drops"][0]["count"] = json!(0);
    let invalid: FrameStreamEvent = serde_json::from_value(invalid).unwrap();
    assert!(validate_frame_event(&invalid).is_err());

    let request: ClientRequest =
        serde_json::from_value(vector["zero_credit_request"].clone()).unwrap();
    assert!(validate_client_request(&request).is_err());
}

#[test]
fn ui_tree_reference_vector_rejects_expired_or_wrong_revision_refs() {
    let vector = vector("tree");
    let snapshot: UiTreeSnapshot = serde_json::from_value(vector["snapshot"].clone()).unwrap();
    let reference: UiNodeReference = serde_json::from_value(vector["reference"].clone()).unwrap();
    validate_reference(
        &reference,
        &snapshot,
        mgo_core::phase1::identity::TimestampMs(20),
    )
    .unwrap();
    assert!(
        validate_reference(
            &reference,
            &snapshot,
            mgo_core::phase1::identity::TimestampMs(100),
        )
        .is_err()
    );

    let mut wrong_revision = reference.clone();
    wrong_revision.revision = mgo_core::phase1::identity::UiRevision::new(3);
    assert!(
        validate_reference(
            &wrong_revision,
            &snapshot,
            mgo_core::phase1::identity::TimestampMs(20),
        )
        .is_err()
    );

    let mut action = ActionPayload::UiReference {
        reference,
        expected_revision: mgo_core::phase1::identity::UiRevision::new(4),
    };
    validate_action_reference(
        &action,
        &snapshot,
        mgo_core::phase1::identity::TimestampMs(20),
    )
    .unwrap();
    if let ActionPayload::UiReference {
        expected_revision, ..
    } = &mut action
    {
        *expected_revision = mgo_core::phase1::identity::UiRevision::new(3);
    } else {
        panic!("expected UI-reference action");
    }
    assert!(
        validate_action_reference(
            &action,
            &snapshot,
            mgo_core::phase1::identity::TimestampMs(20),
        )
        .is_err()
    );
}

#[test]
fn version_vector_rejects_major_mismatch_and_envelope_mismatch() {
    let vector = vector("versions");
    let request: ClientRequest =
        serde_json::from_value(vector["negotiate_request"].clone()).unwrap();
    validate_client_request(&request).unwrap();

    let envelope = ProtocolEnvelope {
        version: mgo_core::phase1::version::ProtocolVersion::new(1, 1),
        schema_version: SchemaVersion::PROTOCOL_V1,
        request_id: mgo_core::phase1::identity::RequestId::new("request-a").unwrap(),
        correlation_id: mgo_core::phase1::identity::CorrelationId::new("correlation-a").unwrap(),
        payload: request,
    };
    assert_eq!(
        validate_request_envelope(
            &envelope,
            mgo_core::phase1::version::ProtocolVersion::CURRENT,
        ),
        Err(ContractError::VersionMismatch)
    );
    assert_eq!(
        mgo_core::phase1::error::ProtocolError::from(ContractError::VersionMismatch).code,
        mgo_core::phase1::error::ErrorCode::ProtocolVersionMismatch
    );
}

#[test]
fn privacy_vector_never_serializes_sensitive_action_material() {
    let sentinel = "PRIVATE_SENTINEL_DO_NOT_LOG";
    let action = ActionPayload::InputText {
        text: SensitiveText::new(sentinel),
    };
    let summary = redact_action(&action, &RedactionPolicy::default());
    let event = AuditEvent::ActionAdmitted {
        operation_id: mgo_core::phase1::identity::OperationId::new(
            "123e4567-e89b-42d3-a456-426614174010",
        )
        .unwrap(),
        action: summary,
    };
    let serialized = serde_json::to_string(&event).unwrap();
    assert!(!serialized.contains(sentinel));
    assert!(serialized.contains("redacted"));
    assert!(!format!("{action:?}").contains(sentinel));
}

#[test]
fn wire_action_shape_rejects_zero_timeout_and_accepts_typed_action() {
    let vector = vector("canonical");
    let mut envelope: mgo_core::phase1::action::ActionEnvelope =
        serde_json::from_value(vector["envelope"].clone()).unwrap();
    validate_action_shape(&envelope).unwrap();
    envelope.timeout_ms = 0;
    assert!(validate_action_shape(&envelope).is_err());
}

#[test]
fn event_envelope_uses_exact_negotiated_version() {
    let event = EventEnvelope {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        event_id: mgo_core::phase1::identity::AuditEventId::new("event-a").unwrap(),
        sequence: mgo_core::phase1::identity::EventSequence::new(1),
        occurred_at: mgo_core::phase1::identity::TimestampMs(2),
        event: ServerEvent::Audit {
            record: serde_json::from_value(vector("canonical")["audit_record"].clone()).unwrap(),
        },
    };
    validate_event_envelope(&event, mgo_core::phase1::version::ProtocolVersion::CURRENT).unwrap();
    let mut mismatched = event;
    mismatched.version = mgo_core::phase1::version::ProtocolVersion::new(2, 0);
    assert!(
        validate_event_envelope(
            &mismatched,
            mgo_core::phase1::version::ProtocolVersion::CURRENT,
        )
        .is_err()
    );
}

#[test]
fn discovery_and_audit_summary_are_typed_validated_wire_operations() {
    let actor = ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-discovery").unwrap());
    let discovery_request = ClientRequest::DiscoverTargets {
        request: DiscoveryRequest {
            actor: actor.clone(),
            include_unavailable: false,
            limit: 10,
        },
    };
    validate_client_request(&discovery_request).unwrap();
    assert_eq!(
        discovery_request.schema_version(),
        SchemaVersion::PROTOCOL_V1
    );

    let authority_scope = mgo_core::phase1::AuthorityScope::local_desktop(
        mgo_core::phase1::identity::TargetLineageId::new("lineage-discovery").unwrap(),
        mgo_core::phase1::identity::TargetId::new("target-discovery").unwrap(),
        mgo_core::phase1::identity::AppId::new("app-discovery").unwrap(),
    );
    let discovery = DiscoveryReply {
        observed_at: TimestampMs(20),
        targets: vec![TargetDescriptor {
            authority_scope,
            display_name: Some("Mock desktop app".to_owned()),
            available: true,
        }],
    };
    let response = ServerResponse {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        request_id: mgo_core::phase1::identity::RequestId::new("request-discovery").unwrap(),
        correlation_id: mgo_core::phase1::identity::CorrelationId::new("correlation-discovery")
            .unwrap(),
        body: ResponseBody::Ok {
            data: ResponseData::Targets { discovery },
        },
    };
    validate_server_response(
        &response,
        mgo_core::phase1::version::ProtocolVersion::CURRENT,
    )
    .unwrap();

    let mut duplicate = response.clone();
    if let ResponseBody::Ok {
        data: ResponseData::Targets { discovery },
    } = &mut duplicate.body
    {
        discovery.targets.push(discovery.targets[0].clone());
    }
    assert!(
        validate_server_response(
            &duplicate,
            mgo_core::phase1::version::ProtocolVersion::CURRENT,
        )
        .is_err()
    );

    let mut invalid_scope = response.clone();
    if let ResponseBody::Ok {
        data: ResponseData::Targets { discovery },
    } = &mut invalid_scope.body
    {
        discovery.targets[0].authority_scope.deployment_mode =
            mgo_core::phase1::DeploymentMode::MobileEmbedded;
    }
    assert!(
        validate_server_response(
            &invalid_scope,
            mgo_core::phase1::version::ProtocolVersion::CURRENT,
        )
        .is_err()
    );

    let oversized_discovery = (0..101)
        .map(|index| TargetDescriptor {
            authority_scope: mgo_core::phase1::AuthorityScope::local_desktop(
                mgo_core::phase1::identity::TargetLineageId::new(format!("lineage-{index}"))
                    .unwrap(),
                mgo_core::phase1::identity::TargetId::new(format!("target-{index}")).unwrap(),
                mgo_core::phase1::identity::AppId::new("app-discovery").unwrap(),
            ),
            display_name: None,
            available: true,
        })
        .collect();
    let mut oversized = response;
    if let ResponseBody::Ok {
        data: ResponseData::Targets { discovery },
    } = &mut oversized.body
    {
        discovery.targets = oversized_discovery;
    }
    assert!(
        validate_server_response(
            &oversized,
            mgo_core::phase1::version::ProtocolVersion::CURRENT,
        )
        .is_err()
    );

    for limit in [0, 101] {
        let invalid = ClientRequest::DiscoverTargets {
            request: DiscoveryRequest {
                actor: actor.clone(),
                include_unavailable: true,
                limit,
            },
        };
        assert!(validate_client_request(&invalid).is_err());
    }

    let audit_request = ClientRequest::GetAuditSummary {
        request: AuditSummaryRequest {
            actor,
            operation_id: None,
            limit: 10,
        },
    };
    validate_client_request(&audit_request).unwrap();
    assert_eq!(audit_request.schema_version(), SchemaVersion::PROTOCOL_V1);
    let audit_response = ServerResponse {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        request_id: mgo_core::phase1::identity::RequestId::new("request-audit").unwrap(),
        correlation_id: mgo_core::phase1::identity::CorrelationId::new("correlation-audit")
            .unwrap(),
        body: ResponseBody::Ok {
            data: ResponseData::AuditSummary {
                summary: AuditSummaryReply {
                    records: vec![AuditSummaryRecord {
                        record: serde_json::from_value(vector("canonical")["audit_record"].clone())
                            .unwrap(),
                    }],
                    health: mgo_core::phase1::audit::AuditHealth {
                        main_sink: mgo_core::phase1::audit::AuditSinkState::Available,
                        fence_journal: mgo_core::phase1::audit::FenceJournalState::Available,
                        normal_mutation_admission: true,
                        emergency_fence_available: true,
                    },
                    truncated: false,
                },
            },
        },
    };
    validate_server_response(
        &audit_response,
        mgo_core::phase1::version::ProtocolVersion::CURRENT,
    )
    .unwrap();

    let mut oversized_audit = audit_response;
    if let ResponseBody::Ok {
        data: ResponseData::AuditSummary { summary },
    } = &mut oversized_audit.body
    {
        summary.records = (0..101)
            .map(|_| AuditSummaryRecord {
                record: serde_json::from_value(vector("canonical")["audit_record"].clone())
                    .unwrap(),
            })
            .collect();
    }
    assert!(
        validate_server_response(
            &oversized_audit,
            mgo_core::phase1::version::ProtocolVersion::CURRENT,
        )
        .is_err()
    );

    for limit in [0, 101] {
        let invalid = ClientRequest::GetAuditSummary {
            request: AuditSummaryRequest {
                actor: ActorIdentity::ai_or_untrusted_same_user(
                    ActorId::new("actor-audit").unwrap(),
                ),
                operation_id: None,
                limit,
            },
        };
        assert!(validate_client_request(&invalid).is_err());
    }
}

fn assert_unknown_field_rejected<T>(value: &Value, path: &[&str])
where
    T: serde::de::DeserializeOwned + std::fmt::Debug,
{
    let mut unknown = value.clone();
    let mut object = &mut unknown;
    for component in path {
        object = &mut object[component];
    }
    assert!(
        object.is_object(),
        "unknown-field path must select an object"
    );
    object["unexpected_field"] = json!({ "must": "not be silently discarded" });

    let raw = serde_json::to_string(&unknown).unwrap();
    let error =
        serde_json::from_str::<T>(&raw).expect_err("unknown field must fail deserialization");
    assert!(
        error.to_string().contains("unexpected_field"),
        "unexpected rejection for {raw}: {error}"
    );
}

#[test]
fn raw_discovery_and_audit_requests_reject_unknown_nested_fields() {
    let actor = ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-discovery").unwrap());
    let requests = [
        ClientRequest::DiscoverTargets {
            request: DiscoveryRequest {
                actor: actor.clone(),
                include_unavailable: false,
                limit: 10,
            },
        },
        ClientRequest::GetAuditSummary {
            request: AuditSummaryRequest {
                actor,
                operation_id: None,
                limit: 10,
            },
        },
    ];
    for request in requests {
        let value = serde_json::to_value(request).unwrap();
        assert_unknown_field_rejected::<ClientRequest>(&value, &["params", "request"]);
    }
}

#[test]
fn raw_request_json_rejects_unknown_fields_at_every_wire_object_level() {
    let request = ProtocolEnvelope {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        schema_version: SchemaVersion::PROTOCOL_V1,
        request_id: mgo_core::phase1::identity::RequestId::new("request-a").unwrap(),
        correlation_id: mgo_core::phase1::identity::CorrelationId::new("correlation-a").unwrap(),
        payload: ClientRequest::Negotiate {
            request: NegotiationRequest {
                client_version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
                client_window: mgo_core::phase1::version::CompatibilityWindow::CURRENT,
            },
        },
    };
    let value = serde_json::to_value(request).unwrap();
    for path in [
        vec![],
        vec!["payload"],
        vec!["payload", "params"],
        vec!["payload", "params", "request"],
        vec!["payload", "params", "request", "client_window"],
    ] {
        assert_unknown_field_rejected::<ProtocolEnvelope<ClientRequest>>(&value, &path);
    }
}

#[test]
fn raw_response_json_rejects_unknown_fields_at_every_wire_object_level() {
    let result: OperationResult =
        serde_json::from_value(vector("results")["unknown_outcome"].clone()).unwrap();
    let response = ServerResponse {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        request_id: mgo_core::phase1::identity::RequestId::new("request-a").unwrap(),
        correlation_id: mgo_core::phase1::identity::CorrelationId::new("correlation-a").unwrap(),
        body: ResponseBody::Ok {
            data: ResponseData::Operation { result },
        },
    };
    let value = serde_json::to_value(response).unwrap();
    for path in [
        vec![],
        vec!["body"],
        vec!["body", "data"],
        vec!["body", "data", "value"],
        vec!["body", "data", "value", "result"],
    ] {
        assert_unknown_field_rejected::<ServerResponse>(&value, &path);
    }
}

#[test]
fn raw_event_json_rejects_unknown_fields_at_every_wire_object_level() {
    let event = EventEnvelope {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        event_id: mgo_core::phase1::identity::AuditEventId::new("event-a").unwrap(),
        sequence: mgo_core::phase1::identity::EventSequence::new(1),
        occurred_at: mgo_core::phase1::identity::TimestampMs(1),
        event: ServerEvent::Audit {
            record: serde_json::from_value(vector("canonical")["audit_record"].clone()).unwrap(),
        },
    };
    let value = serde_json::to_value(event).unwrap();
    for path in [
        vec![],
        vec!["event"],
        vec!["event", "payload"],
        vec!["event", "payload", "record"],
        vec!["event", "payload", "record", "actor"],
        vec!["event", "payload", "record", "event", "action"],
    ] {
        assert_unknown_field_rejected::<EventEnvelope>(&value, &path);
    }
}

#[test]
fn human_actions_require_broker_class_and_explicit_grant_binding() {
    let mut envelope: mgo_core::phase1::action::ActionEnvelope =
        serde_json::from_value(vector("canonical")["envelope"].clone()).unwrap();
    envelope.actor = human_actor();
    let generic = ClientRequest::SubmitAction {
        action: envelope.clone(),
    };
    assert_eq!(
        validate_client_request(&generic),
        Err(ContractError::InvalidRequest)
    );

    envelope.actor.os_user_id = None;
    let missing_identity = ClientRequest::SubmitHumanAction {
        grant_id: GrantId::new("grant-a").unwrap(),
        action: envelope.clone(),
    };
    assert_eq!(
        validate_client_request(&missing_identity),
        Err(ContractError::InvalidRequest)
    );

    envelope.actor = human_actor();
    let human = ClientRequest::SubmitHumanAction {
        grant_id: GrantId::new("grant-a").unwrap(),
        action: envelope,
    };
    validate_client_request(&human).unwrap();
}

#[test]
fn cancellation_response_requires_evidence_for_backend_confirmed_outcomes() {
    let base = CancelResult {
        operation_id: mgo_core::phase1::identity::OperationId::new(
            "123e4567-e89b-42d3-a456-426614174010",
        )
        .unwrap(),
        capability: CancellationSemantics::NativeConfirmed,
        outcome: CancelOutcome::BackendConfirmedNoEffect,
        evidence: None,
        input_cleanup: Vec::new(),
    };
    let response = ServerResponse {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        request_id: mgo_core::phase1::identity::RequestId::new("request-cancel").unwrap(),
        correlation_id: mgo_core::phase1::identity::CorrelationId::new("correlation-cancel")
            .unwrap(),
        body: ResponseBody::Ok {
            data: ResponseData::Cancel {
                result: base.clone(),
            },
        },
    };
    assert_eq!(
        validate_server_response(
            &response,
            mgo_core::phase1::version::ProtocolVersion::CURRENT,
        ),
        Err(ContractError::InvalidRequest)
    );

    let valid = CancelResult {
        evidence: Some(evidence()),
        ..base
    };
    let response = ServerResponse {
        body: ResponseBody::Ok {
            data: ResponseData::Cancel { result: valid },
        },
        ..response
    };
    validate_server_response(
        &response,
        mgo_core::phase1::version::ProtocolVersion::CURRENT,
    )
    .unwrap();
}

#[test]
fn frame_drop_ranges_must_be_ordered_and_non_overlapping() {
    let mut event: FrameStreamEvent =
        serde_json::from_value(vector("frames")["valid_event"].clone()).unwrap();
    if let FrameStreamEvent::FramesDropped { drops, .. } = &mut event {
        let mut second = drops[0].clone();
        second.first_sequence = 44;
        second.last_sequence = 45;
        second.count = 2;
        drops.push(second);
    } else {
        panic!("expected dropped-frame event");
    }
    validate_frame_event(&event).unwrap();
    if let FrameStreamEvent::FramesDropped { drops, .. } = &mut event {
        drops[1].first_sequence = 43;
    }
    assert_eq!(
        validate_frame_event(&event),
        Err(ContractError::InvalidRequest)
    );
}

#[test]
fn ui_tree_parents_and_invalidation_revisions_are_validated() {
    let vector = vector("tree");
    let mut snapshot: UiTreeSnapshot = serde_json::from_value(vector["snapshot"].clone()).unwrap();
    validate_ui_tree(&snapshot).unwrap();
    snapshot.nodes[0].parent_id = Some(snapshot.nodes[0].node_id.clone());
    assert_eq!(
        validate_ui_tree(&snapshot),
        Err(ContractError::InvalidRequest)
    );

    let event = TreeInvalidated {
        tree_id: mgo_core::phase1::identity::TreeId::new("tree-a").unwrap(),
        device_id: mgo_core::phase1::identity::DeviceId::new("device-a").unwrap(),
        session_id: mgo_core::phase1::identity::SessionId::new("session-a").unwrap(),
        invalidated_revision: mgo_core::phase1::identity::UiRevision::new(4),
        reason: TreeInvalidationReason::Navigation,
        invalidated_at: mgo_core::phase1::identity::TimestampMs(20),
        replacement_revision: Some(mgo_core::phase1::identity::UiRevision::new(5)),
    };
    let event_envelope = EventEnvelope {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        event_id: mgo_core::phase1::identity::AuditEventId::new("tree-event").unwrap(),
        sequence: mgo_core::phase1::identity::EventSequence::new(2),
        occurred_at: mgo_core::phase1::identity::TimestampMs(20),
        event: ServerEvent::TreeInvalidated { event },
    };
    validate_event_envelope(
        &event_envelope,
        mgo_core::phase1::version::ProtocolVersion::CURRENT,
    )
    .unwrap();
    let mut stale = event_envelope;
    if let ServerEvent::TreeInvalidated { event } = &mut stale.event {
        event.replacement_revision = Some(event.invalidated_revision);
    }
    assert_eq!(
        validate_event_envelope(&stale, mgo_core::phase1::version::ProtocolVersion::CURRENT,),
        Err(ContractError::StaleReference)
    );
}

#[test]
fn audit_event_envelope_requires_exact_id_sequence_and_timestamp_correlation() {
    let record: mgo_core::phase1::audit::AuditRecord =
        serde_json::from_value(vector("canonical")["audit_record"].clone()).unwrap();
    let event = EventEnvelope {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        event_id: record.event_id.clone(),
        sequence: record.sequence,
        occurred_at: record.occurred_at,
        event: ServerEvent::Audit {
            record: record.clone(),
        },
    };
    validate_event_envelope(&event, mgo_core::phase1::version::ProtocolVersion::CURRENT).unwrap();
    let mut bad_id = event.clone();
    bad_id.event_id = mgo_core::phase1::identity::AuditEventId::new("other-event").unwrap();
    assert_eq!(
        validate_event_envelope(&bad_id, mgo_core::phase1::version::ProtocolVersion::CURRENT,),
        Err(ContractError::InvalidRequest)
    );
    let mut bad_sequence = event.clone();
    bad_sequence.sequence = mgo_core::phase1::identity::EventSequence::new(9);
    assert_eq!(
        validate_event_envelope(
            &bad_sequence,
            mgo_core::phase1::version::ProtocolVersion::CURRENT,
        ),
        Err(ContractError::InvalidRequest)
    );
    let mut bad_timestamp = event.clone();
    bad_timestamp.occurred_at = mgo_core::phase1::identity::TimestampMs(99);
    assert_eq!(
        validate_event_envelope(
            &bad_timestamp,
            mgo_core::phase1::version::ProtocolVersion::CURRENT,
        ),
        Err(ContractError::InvalidRequest)
    );
    let _ = event;
}

#[test]
fn event_decoder_enforces_exact_byte_edges_before_json_allocation() {
    let record: mgo_core::phase1::audit::AuditRecord =
        serde_json::from_value(vector("canonical")["audit_record"].clone()).unwrap();
    let event = EventEnvelope {
        version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        event_id: record.event_id.clone(),
        sequence: record.sequence,
        occurred_at: record.occurred_at,
        event: ServerEvent::Audit { record },
    };
    let encoded = serde_json::to_vec(&event).unwrap();
    let mut exact = encoded.clone();
    exact.resize(mgo_core::phase1::bounds::MAX_EVENT_BYTES, b' ');
    assert_eq!(decode_event_envelope(&exact, event.version).unwrap(), event);

    exact.push(b' ');
    assert_eq!(
        decode_event_envelope(&exact, event.version),
        Err(ContractError::InvalidRequest)
    );
    assert_eq!(
        decode_event_envelope(&[], event.version),
        Err(ContractError::InvalidRequest)
    );
    assert_eq!(
        decode_event_envelope(
            &encoded,
            mgo_core::phase1::version::ProtocolVersion::new(1, 1)
        ),
        Err(ContractError::VersionMismatch)
    );
    let mut truncated = encoded;
    truncated.pop();
    assert_eq!(
        decode_event_envelope(&truncated, event.version),
        Err(ContractError::InvalidRequest)
    );
}

#[test]
fn actor_class_wire_name_is_closed() {
    assert_eq!(
        serde_json::to_value(ActorClass::HumanBrokerVerified).unwrap(),
        json!("human_broker_verified")
    );
    assert_eq!(
        serde_json::to_value(ActorClass::AiOrUntrustedSameUser).unwrap(),
        json!("ai_or_untrusted_same_user")
    );
    let _ = ActorId::new("actor-a").unwrap();
    let _ = AuditActor {
        actor_id: None,
        actor_class: ActorClass::AiOrUntrustedSameUser,
    };
    assert!(serde_json::from_str::<mgo_core::phase1::identity::DeviceId>("\"bad id\"").is_err());
    assert!(
        serde_json::from_str::<mgo_core::phase1::identity::OperationId>("\"not-a-uuid\"").is_err()
    );
}

fn assert_duplicate_known_field_rejected<T>(row: &Value)
where
    T: DeserializeOwned + std::fmt::Debug,
{
    let valid_json = row["valid_json"].as_str().unwrap();
    let duplicate_json = row["json"].as_str().unwrap();
    // The duplicate vector collapses to the valid value under a permissive
    // parser, but the reviewed Serde boundary must reject the repeated field.
    let _: T = serde_json::from_str(valid_json).unwrap();
    let error = serde_json::from_str::<T>(duplicate_json).expect_err("duplicate field accepted");
    assert!(
        error.to_string().contains("duplicate field"),
        "unexpected parser error: {error}"
    );
}

#[test]
fn duplicate_known_fields_are_rejected_at_every_reviewed_parser_boundary() {
    let vector: Value = serde_json::from_str(include_str!(
        "../test-vectors/phase1/boundary-validation-matrix.json"
    ))
    .unwrap();
    let rows = vector["duplicate_known_field_rows"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    for row in rows {
        match row["boundary"].as_str().unwrap() {
            "envelope" => {
                assert_duplicate_known_field_rejected::<ProtocolEnvelope<ClientRequest>>(row);
            }
            "payload" => assert_duplicate_known_field_rejected::<ClientRequest>(row),
            "request" => assert_duplicate_known_field_rejected::<DiscoveryRequest>(row),
            "actor" => assert_duplicate_known_field_rejected::<ActorIdentity>(row),
            "action" => {
                assert_duplicate_known_field_rejected::<mgo_core::phase1::action::ActionEnvelope>(
                    row,
                );
            }
            "transfer_record" => {
                assert_duplicate_known_field_rejected::<
                    mgo_core::phase1::transfer::TransferredOperationRecord,
                >(row);
            }
            other => panic!("unexpected duplicate-field boundary {other}"),
        }
    }
}
