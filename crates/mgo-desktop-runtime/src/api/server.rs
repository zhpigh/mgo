//! Desktop API server: host-owned routes, refusal recording, and one-JSON
//! reply framing.
//!
//! The server is transport-agnostic. `handle_line` is the pure entry point used
//! by tests; the desktop host wraps it in a loopback TCP accept loop. There is
//! no listener in the library crate itself.

use std::{collections::VecDeque, sync::Mutex};

use mgo_core::phase1::identity::{ActorId, CorrelationId, OperationId, RequestId};

use super::dispatch::DesktopApiDispatcher;
use super::{
    DESKTOP_API_VERSION, DesktopApiError, DesktopApiOutcome, DesktopApiReply,
    DesktopHostDescription, DesktopRefusalRecord, MAX_DESKTOP_API_REFUSALS,
    MAX_DESKTOP_AUDIT_SUMMARY_RECORDS,
};
use crate::desktop_runtime::system::MAX_IN_MEMORY_AUDIT_RECORDS;

pub struct DesktopApiServer {
    dispatcher: DesktopApiDispatcher,
    host: DesktopHostDescription,
    refusals: Mutex<VecDeque<DesktopRefusalRecord>>,
}

impl DesktopApiServer {
    pub fn new(dispatcher: DesktopApiDispatcher, host: DesktopHostDescription) -> Self {
        Self {
            dispatcher,
            host,
            refusals: Mutex::new(VecDeque::new()),
        }
    }

    pub fn dispatcher(&self) -> &DesktopApiDispatcher {
        &self.dispatcher
    }

    pub fn host(&self) -> &DesktopHostDescription {
        &self.host
    }

    /// Handle one request line and return exactly one JSON object.
    pub fn handle_line(&self, line: &str) -> String {
        self.handle_bytes(line.as_bytes())
    }

    pub fn handle_bytes(&self, bytes: &[u8]) -> String {
        let reply = match self.dispatcher.decode(bytes) {
            Ok(request) => match self.handle(request) {
                Ok(outcome) => DesktopApiReply::success(outcome)
                    .unwrap_or_else(|error| DesktopApiReply::failure(&error)),
                Err(error) => DesktopApiReply::failure(&error),
            },
            Err(error) => DesktopApiReply::failure(&error),
        };
        reply_json(reply)
    }

    pub fn handle(
        &self,
        request: super::dto::DesktopApiRequest,
    ) -> Result<DesktopApiOutcome, DesktopApiError> {
        match request {
            super::dto::DesktopApiRequest::Capabilities {
                api_version,
                request_id,
                correlation_id,
                ..
            } => {
                self.validate_envelope(&api_version, &request_id, &correlation_id)?;
                Ok(DesktopApiOutcome::Capabilities {
                    host: self.host.clone(),
                })
            }
            super::dto::DesktopApiRequest::Status {
                api_version,
                request_id,
                correlation_id,
                ..
            } => {
                self.validate_envelope(&api_version, &request_id, &correlation_id)?;
                Ok(DesktopApiOutcome::Status {
                    authority_status: self.dispatcher.runtime().status(),
                    host: self.host.summary(),
                })
            }
            super::dto::DesktopApiRequest::AuditSummary {
                api_version,
                request_id,
                correlation_id,
                request,
            } => {
                self.validate_envelope(&api_version, &request_id, &correlation_id)?;
                self.audit_summary(request)
            }
            super::dto::DesktopApiRequest::HumanTakeover {
                api_version,
                request_id,
                correlation_id,
                ..
            } => {
                self.validate_envelope(&api_version, &request_id, &correlation_id)?;
                let error = DesktopApiError::HumanIdentityNotAvailable;
                self.record_refusal(
                    "human_takeover",
                    &request_id,
                    &correlation_id,
                    &error.reason(),
                );
                Err(error)
            }
            super::dto::DesktopApiRequest::Fence {
                api_version,
                request_id,
                correlation_id,
                request,
            } => {
                self.validate_envelope(&api_version, &request_id, &correlation_id)?;
                let trigger = request.trigger;
                let trigger_name = trigger.as_str();
                let result = self
                    .dispatcher
                    .dispatch(super::dto::DesktopApiRequest::Fence {
                        api_version,
                        request_id: request_id.clone(),
                        correlation_id: correlation_id.clone(),
                        request,
                    });
                if matches!(
                    result,
                    Err(DesktopApiError::FenceTriggerNotAvailable { .. })
                ) {
                    self.record_refusal(
                        "fence",
                        &request_id,
                        &correlation_id,
                        &format!("desktop_fence_trigger_{trigger_name}_not_available"),
                    );
                }
                result
            }
            other => self.dispatcher.dispatch(other),
        }
    }

    fn validate_envelope(
        &self,
        api_version: &str,
        request_id: &str,
        correlation_id: &str,
    ) -> Result<(), DesktopApiError> {
        self.dispatcher.validate_version(api_version)?;
        RequestId::new(request_id).map_err(|_| DesktopApiError::InvalidRequest)?;
        CorrelationId::new(correlation_id).map_err(|_| DesktopApiError::InvalidRequest)?;
        Ok(())
    }

    fn audit_summary(
        &self,
        request: super::dto::AuditSummaryRequestWire,
    ) -> Result<DesktopApiOutcome, DesktopApiError> {
        let limit = usize::try_from(request.limit).unwrap_or(usize::MAX);
        if limit == 0 {
            return Err(DesktopApiError::InvalidRequest);
        }
        let limit = limit.min(MAX_DESKTOP_AUDIT_SUMMARY_RECORDS);
        let actor_id =
            ActorId::new(request.actor_id).map_err(|_| DesktopApiError::InvalidRequest)?;
        let operation_id = match request.operation_id {
            Some(value) => {
                Some(OperationId::new(value).map_err(|_| DesktopApiError::InvalidRequest)?)
            }
            None => None,
        };
        let records = self.dispatcher.audit_snapshot(MAX_IN_MEMORY_AUDIT_RECORDS);
        let mut filtered: Vec<_> = records
            .into_iter()
            .filter(|record| {
                record.actor.actor_id.as_ref() == Some(&actor_id)
                    && operation_id
                        .as_ref()
                        .is_none_or(|operation| record.operation_id.as_ref() == Some(operation))
            })
            .collect();
        let truncated = filtered.len() > limit;
        filtered.truncate(limit);
        Ok(DesktopApiOutcome::AuditSummary {
            records: filtered,
            refusals: self.refusal_snapshot(limit),
            truncated,
        })
    }

    fn refusal_snapshot(&self, limit: usize) -> Vec<DesktopRefusalRecord> {
        let refusals = self
            .refusals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let take = limit.min(refusals.len());
        refusals
            .iter()
            .skip(refusals.len().saturating_sub(take))
            .cloned()
            .collect()
    }

    fn record_refusal(&self, route: &str, request_id: &str, correlation_id: &str, reason: &str) {
        let record = DesktopRefusalRecord {
            route: route.to_string(),
            request_id: request_id.to_string(),
            correlation_id: correlation_id.to_string(),
            reason: reason.to_string(),
            recorded_at_ms: self.dispatcher.wall_now().0,
        };
        let mut refusals = self
            .refusals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if refusals.len() >= MAX_DESKTOP_API_REFUSALS {
            refusals.pop_front();
        }
        refusals.push_back(record);
    }
}

fn reply_json(reply: DesktopApiReply) -> String {
    serde_json::to_string(&reply).unwrap_or_else(|_| {
        format!(
            r#"{{"api_version":"{DESKTOP_API_VERSION}","error":{{"code":"internal_error","retryable":false,"message":"The desktop reply could not be serialized.","reason":"desktop_reply_serialization_failed"}}}}"#
        )
    })
}
