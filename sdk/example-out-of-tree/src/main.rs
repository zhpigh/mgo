//! Out-of-tree consumption example for `mgo-sdk`.
//!
//! This program is not a member of the mgo workspace. It depends on the SDK by
//! path and uses only the SDK's re-exported surface, so it proves the surface an
//! external program actually sees. It performs no device, network, or account
//! operation: the transport is a deterministic in-process fake.

use mgo_sdk::{
    AdapterError, ClientRequest, CommonClient, CorrelationId, DeliveryDisposition, DeviceId,
    ErrorCode, MgoSdk, Operation, ProtocolEnvelope, ProtocolVersion, RequestId, ResponseBody,
    ResponseData, SDK_API_VERSION, ServerResponse, SdkError, VERSIONING_POLICY, confirm_effect,
};

struct DeterministicTransport;

impl CommonClient for DeterministicTransport {
    fn invoke(
        &self,
        request: &ProtocolEnvelope<ClientRequest>,
    ) -> Result<ServerResponse, AdapterError> {
        Ok(ServerResponse {
            version: request.version,
            request_id: request.request_id.clone(),
            correlation_id: request.correlation_id.clone(),
            body: ResponseBody::Ok {
                data: ResponseData::Unit,
            },
        })
    }
}

fn main() {
    assert_eq!(SDK_API_VERSION, ProtocolVersion::CURRENT);
    assert!(VERSIONING_POLICY.contains("semver"));
    assert_eq!(Operation::ALL.len(), 12);

    let sdk = MgoSdk::new(DeterministicTransport);
    assert_eq!(sdk.api_version(), SDK_API_VERSION);

    let request_id = RequestId::new("out-of-tree-request").expect("request id");
    let correlation_id = CorrelationId::new("out-of-tree-correlation").expect("correlation id");
    let device_id = DeviceId::new("device-1").expect("device id");
    let response = sdk
        .session(request_id, correlation_id, device_id)
        .expect("session call");
    assert_eq!(confirm_effect(&response), None);

    let uncertain = SdkError::from(AdapterError {
        code: ErrorCode::OutcomeUnknown,
        retryable: true,
        delivery: DeliveryDisposition::Unknown,
    });
    assert!(!uncertain.retry_permitted());
    assert!(uncertain.reconciliation_required());
    assert!(uncertain.reconciliation_hint().is_some());

    let unsent = SdkError::from(AdapterError {
        code: ErrorCode::BackendDisconnected,
        retryable: true,
        delivery: DeliveryDisposition::NotSent,
    });
    assert!(unsent.retry_permitted());

    println!("SDK_CONTRACT_OK");
}
