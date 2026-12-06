use crate::audit::{AuditAttribution, AuditEvent, AuditRecord};
use crate::model::{
    DeploymentMode, Direction, ErrorCode, Interface, OperationOutcome, OperationRequest,
    OperationResult, OperationState, WasDispatched,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PayloadKind {
    Operation,
    Error,
    Result,
    Audit,
}

impl PayloadKind {
    pub const ALL: [Self; 4] = [Self::Operation, Self::Error, Self::Result, Self::Audit];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ParityPayload {
    Operation(OperationRequest),
    Error(ErrorCode),
    Result(OperationResult),
    Audit(AuditRecord),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterInvocation {
    pub mock: bool,
    pub mode: DeploymentMode,
    pub direction: Direction,
    pub fixture_id: String,
    pub payload: ParityPayload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterResponse {
    pub mock: bool,
    pub interface: Interface,
    pub mode: DeploymentMode,
    pub direction: Direction,
    pub fixture_id: String,
    pub payload: ParityPayload,
    pub semantic_digest: String,
}

pub trait FakeHarnessAdapter {
    fn interface(&self) -> Interface;
    fn execute(&self, invocation: &AdapterInvocation) -> Result<AdapterResponse, ErrorCode>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MockAdapter {
    pub interface: Interface,
    pub mock: bool,
}

impl MockAdapter {
    pub const fn new(interface: Interface) -> Self {
        Self {
            interface,
            mock: true,
        }
    }
}

impl FakeHarnessAdapter for MockAdapter {
    fn interface(&self) -> Interface {
        self.interface
    }

    fn execute(&self, invocation: &AdapterInvocation) -> Result<AdapterResponse, ErrorCode> {
        if !self.mock || !invocation.mock || invocation.fixture_id.is_empty() {
            return Err(ErrorCode::InvalidRequest);
        }
        validate_payload(&invocation.payload, invocation.direction)?;
        let semantic_material = serde_json::to_string(&(
            invocation.mode,
            invocation.direction,
            &invocation.fixture_id,
            &invocation.payload,
        ))
        .map_err(|_| ErrorCode::InvalidRequest)?;
        Ok(AdapterResponse {
            mock: true,
            interface: self.interface,
            mode: invocation.mode,
            direction: invocation.direction,
            fixture_id: invocation.fixture_id.clone(),
            payload: invocation.payload.clone(),
            semantic_digest: mock_digest(&semantic_material),
        })
    }
}

pub fn standard_adapters() -> Vec<MockAdapter> {
    Interface::ALL.into_iter().map(MockAdapter::new).collect()
}

pub fn baseline_payload(
    kind: PayloadKind,
    direction: Direction,
    mode: DeploymentMode,
) -> ParityPayload {
    match kind {
        PayloadKind::Operation => ParityPayload::Operation(OperationRequest {
            operation_id: "00000000-0000-4000-8000-000000000001".into(),
            fixture_id: format!("fixture:{}", direction.code()),
            actor_id: "actor:parity".into(),
            idempotency_key: "idem:parity".into(),
            canonical_hash: "sha256:mock-parity".into(),
            action_kind: "tap".into(),
            sensitive: false,
            submitted_at: 100,
            deadline_ms: 5_000,
            expected_fence_epoch: 7,
            expected_surface_generation: 3,
        }),
        PayloadKind::Error => ParityPayload::Error(ErrorCode::BackendTimeout),
        PayloadKind::Result => ParityPayload::Result(OperationResult {
            operation_id: "00000000-0000-4000-8000-000000000001".into(),
            state: OperationState::Completed,
            outcome: OperationOutcome::Completed,
            was_dispatched: WasDispatched::True,
            lease_invalidated: false,
            error: None,
            accepted_at: 100,
            dispatched_at: Some(101),
            finished_at: Some(102),
            reconciled_at: None,
            effect_confirmation: crate::model::EffectConfirmation::Confirmed,
            delivery_disposition: crate::model::DeliveryDisposition::DeliveredVerified,
            held_input_cleanup: crate::model::HeldInputCleanup::Confirmed,
        }),
        PayloadKind::Audit => {
            let attribution = if direction == Direction::ConnectedComputer {
                AuditAttribution::remote(
                    "phone-actor:1",
                    "phone-app:1",
                    "computer:1",
                    "remote-principal:1",
                )
                .with_human("human:1")
            } else {
                AuditAttribution::local("actor:parity")
            };
            ParityPayload::Audit(AuditRecord {
                schema: "mgo.audit.v1".into(),
                event_id: "audit:parity:1".into(),
                sequence: 1,
                occurred_at: 102,
                fixture_id: format!("fixture:{}", direction.code()),
                mode,
                direction,
                attribution,
                event: AuditEvent::OperationResult {
                    operation_id: "00000000-0000-4000-8000-000000000001".into(),
                    state: OperationState::Completed,
                    outcome: OperationOutcome::Completed,
                    error: None,
                },
            })
        }
    }
}

fn validate_payload(payload: &ParityPayload, direction: Direction) -> Result<(), ErrorCode> {
    match payload {
        ParityPayload::Operation(request) => {
            if request.operation_id.is_empty() || request.idempotency_key.is_empty() {
                return Err(ErrorCode::InvalidRequest);
            }
        }
        ParityPayload::Error(_) => {}
        ParityPayload::Result(result) => {
            if !result.historical_valid() {
                return Err(ErrorCode::InvalidRequest);
            }
        }
        ParityPayload::Audit(record) => {
            record.validate()?;
            if record.direction != direction {
                return Err(ErrorCode::InvalidRequest);
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParityMismatch {
    pub mode: DeploymentMode,
    pub direction: Direction,
    pub payload_kind: PayloadKind,
    pub interface: Interface,
    pub expected_digest: String,
    pub actual_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParityReport {
    pub invocation_count: usize,
    pub semantic_comparisons: usize,
    pub mismatches: Vec<ParityMismatch>,
}

impl ParityReport {
    pub fn is_conformant(&self) -> bool {
        self.mismatches.is_empty()
    }
}

pub fn run_parity_matrix() -> Result<ParityReport, ErrorCode> {
    let adapters = standard_adapters();
    let mut report = ParityReport {
        invocation_count: 0,
        semantic_comparisons: 0,
        mismatches: Vec::new(),
    };
    for mode in [
        DeploymentMode::DesktopInstallation,
        DeploymentMode::MobileEmbedded,
    ] {
        for direction in Direction::ALL {
            for payload_kind in PayloadKind::ALL {
                let invocation = AdapterInvocation {
                    mock: true,
                    mode,
                    direction,
                    fixture_id: format!("parity:{}:{}", mode.as_str(), direction.code()),
                    payload: baseline_payload(payload_kind, direction, mode),
                };
                let mut expected: Option<AdapterResponse> = None;
                for adapter in &adapters {
                    let response = adapter.execute(&invocation)?;
                    report.invocation_count += 1;
                    if let Some(reference) = &expected {
                        report.semantic_comparisons += 1;
                        if response.semantic_digest != reference.semantic_digest
                            || response.payload != reference.payload
                        {
                            report.mismatches.push(ParityMismatch {
                                mode,
                                direction,
                                payload_kind,
                                interface: adapter.interface,
                                expected_digest: reference.semantic_digest.clone(),
                                actual_digest: response.semantic_digest,
                            });
                        }
                    } else {
                        expected = Some(response);
                    }
                }
            }
        }
    }
    Ok(report)
}

fn mock_digest(value: &str) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in value.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("mock-fnv1a64-{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_fake_interfaces_have_semantic_parity() {
        let report = run_parity_matrix().unwrap();
        assert_eq!(report.invocation_count, 2 * 4 * 4 * 5);
        assert!(report.is_conformant());
    }

    #[test]
    fn mock_marker_is_mandatory() {
        let adapter = MockAdapter::new(Interface::Mcp);
        let invocation = AdapterInvocation {
            mock: false,
            mode: DeploymentMode::DesktopInstallation,
            direction: Direction::LocalDesktop,
            fixture_id: "fixture:test".into(),
            payload: baseline_payload(
                PayloadKind::Error,
                Direction::LocalDesktop,
                DeploymentMode::DesktopInstallation,
            ),
        };
        assert_eq!(adapter.execute(&invocation), Err(ErrorCode::InvalidRequest));
    }
}
