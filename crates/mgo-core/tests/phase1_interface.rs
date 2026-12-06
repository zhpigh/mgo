use mgo_core::phase1::{
    capability::{Availability, CapabilityRecord, CapabilitySnapshot},
    error::{ContractError, ErrorCode},
    human::{ActorClass, ActorIdentity},
    identity::{
        ActorId, CapabilityId, CapabilityRevision, CorrelationId, DeviceId, OsSessionId, OsUserId,
        RequestId, SessionId, TargetId,
    },
    interface::{
        CapabilityVisibilityRule, HarnessNegotiationOutcome, HarnessNegotiationRequest,
        HarnessOperation, HarnessRequest, InterfaceAuditContext, InterfaceKind,
        filter_capabilities_for_actor, negotiate_harness,
    },
    version::{CompatibilityWindow, ProtocolVersion},
};

fn audit() -> InterfaceAuditContext {
    InterfaceAuditContext {
        request_id: RequestId::new("request-interface").unwrap(),
        correlation_id: CorrelationId::new("correlation-interface").unwrap(),
        operation_id: None,
        idempotency_key: None,
        cancellation_token: None,
    }
}

fn request(interface: InterfaceKind) -> HarnessNegotiationRequest {
    HarnessNegotiationRequest {
        interface,
        actor: ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-interface").unwrap()),
        audit: audit(),
        client_version: ProtocolVersion::CURRENT,
        client_window: CompatibilityWindow::CURRENT,
        requested_operations: vec![HarnessOperation::DescribeTarget, HarnessOperation::Act],
    }
}

#[test]
fn negotiation_is_harness_neutral_and_policy_intersection_is_deterministic() {
    for interface in InterfaceKind::ALL {
        let outcome = negotiate_harness(
            &request(interface),
            ProtocolVersion::CURRENT,
            CompatibilityWindow::CURRENT,
            &[HarnessOperation::Act, HarnessOperation::ObserveState],
        )
        .unwrap();
        let HarnessNegotiationOutcome::Negotiated { reply } = outcome else {
            panic!("expected negotiation");
        };
        assert_eq!(reply.interface, interface);
        assert_eq!(reply.protocol_version, ProtocolVersion::CURRENT);
        assert_eq!(reply.enabled_operations, vec![HarnessOperation::Act]);
    }

    let incompatible = negotiate_harness(
        &request(InterfaceKind::Cli),
        ProtocolVersion::new(2, 0),
        CompatibilityWindow::new(ProtocolVersion::new(2, 0), ProtocolVersion::new(2, 0)).unwrap(),
        &[HarnessOperation::Act],
    )
    .unwrap();
    assert_eq!(
        incompatible,
        HarnessNegotiationOutcome::Incompatible {
            error: ErrorCode::ProtocolVersionIncompatible
        }
    );

    let rejected = negotiate_harness(
        &request(InterfaceKind::Cli),
        ProtocolVersion::CURRENT,
        CompatibilityWindow::CURRENT,
        &[HarnessOperation::ObserveState],
    )
    .unwrap();
    assert_eq!(
        rejected,
        HarnessNegotiationOutcome::Rejected {
            error: ErrorCode::PermissionDenied
        }
    );
}

#[test]
fn capability_disclosure_filters_native_policy_without_granting_authority() {
    let mut snapshot = CapabilitySnapshot {
        device_id: DeviceId::new("device-interface").unwrap(),
        session_id: SessionId::new("session-interface").unwrap(),
        revision: CapabilityRevision::new(1),
        records: Default::default(),
    };
    for (operation, permission, availability) in [
        ("observe", None, Availability::Available),
        ("act", Some("input"), Availability::Available),
        ("human", Some("human_only"), Availability::Available),
        ("revoked", Some("input"), Availability::PermissionDenied),
    ] {
        let mut record = CapabilityRecord::absent(
            CapabilityId::new(format!("capability-{operation}")).unwrap(),
            operation,
        );
        record.availability = availability;
        record.required_permissions = permission.into_iter().map(str::to_owned).collect();
        snapshot.records.insert(operation.to_owned(), record);
    }
    let rule = CapabilityVisibilityRule {
        allowed_permissions: vec!["human_only".to_owned(), "input".to_owned()],
        human_only_permissions: vec!["human_only".to_owned()],
    };
    let target_id = TargetId::new("target-interface").unwrap();
    let ai = ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-ai").unwrap());
    let ai_view = filter_capabilities_for_actor(&snapshot, &ai, target_id.clone(), &rule).unwrap();
    assert_eq!(
        ai_view
            .capabilities
            .records
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["act", "observe"]
    );

    let human = ActorIdentity {
        actor_id: ActorId::new("actor-human").unwrap(),
        actor_class: ActorClass::HumanBrokerVerified,
        os_user_id: Some(OsUserId::new("user-interface").unwrap()),
        os_session_id: Some(OsSessionId::new("login-interface").unwrap()),
        harness: None,
    };
    let human_view = filter_capabilities_for_actor(&snapshot, &human, target_id, &rule).unwrap();
    assert_eq!(
        human_view
            .capabilities
            .records
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["act", "human", "observe"]
    );

    let invalid_rule = CapabilityVisibilityRule {
        allowed_permissions: vec!["input".to_owned()],
        human_only_permissions: vec!["human_only".to_owned()],
    };
    assert_eq!(
        filter_capabilities_for_actor(
            &snapshot,
            &ai,
            TargetId::new("target-a").unwrap(),
            &invalid_rule
        ),
        Err(ContractError::InvalidScope)
    );
}

#[test]
fn every_interface_preserves_the_closed_error_taxonomy() {
    for error in ErrorCode::ALL {
        assert_eq!(HarnessRequest::map_error(error), error);
    }
}
