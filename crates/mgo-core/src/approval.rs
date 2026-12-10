use crate::domain::{Action, ErrorCode, sha256_hex};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalToken {
    pub digest: String,
    pub approver: String,
    pub issued_at_ms: u64,
}

#[derive(Debug, Clone)]
pub struct HighRiskPolicy {
    pub sensitive_app_patterns: Vec<String>,
    pub sensitive_payload_patterns: Vec<String>,
}

impl Default for HighRiskPolicy {
    fn default() -> Self {
        Self {
            sensitive_app_patterns: vec![
                "settings".to_string(),
                "wallet".to_string(),
                "pay".to_string(),
                "bank".to_string(),
                "keychain".to_string(),
                "admin".to_string(),
            ],
            sensitive_payload_patterns: vec![
                "transfer".to_string(),
                "confirm_payment".to_string(),
                "delete_account".to_string(),
                "factory_reset".to_string(),
                "sudo ".to_string(),
                "rm -rf".to_string(),
            ],
        }
    }
}

/// Content-bound SHA-256 digest over `(app_id, action_kind, payload)`.
pub fn compute_approval_digest(app_id: Option<&str>, action: &Action) -> String {
    let canonical = format!(
        "v2|app={}|kind={}|payload={}",
        app_id.unwrap_or(""),
        action.kind_name(),
        action.canonical_payload()
    );
    sha256_hex(canonical.as_bytes())
}

impl HighRiskPolicy {
    pub fn is_high_risk(&self, app_id: Option<&str>, action: &Action) -> bool {
        if let Some(app) = app_id {
            let lower = app.to_ascii_lowercase();
            if self
                .sensitive_app_patterns
                .iter()
                .any(|p| lower.contains(&p.to_ascii_lowercase()))
            {
                return true;
            }
        }
        if let Action::LaunchApp { app_id: target } = action {
            let lower = target.to_ascii_lowercase();
            if self
                .sensitive_app_patterns
                .iter()
                .any(|p| lower.contains(&p.to_ascii_lowercase()))
            {
                return true;
            }
        }
        let payload_lower = action.canonical_payload().to_ascii_lowercase();
        self.sensitive_payload_patterns
            .iter()
            .any(|p| payload_lower.contains(&p.to_ascii_lowercase()))
    }

    pub fn evaluate(
        &self,
        app_id: Option<&str>,
        action: &Action,
        token: Option<&ApprovalToken>,
    ) -> Result<(), (ErrorCode, String)> {
        if !self.is_high_risk(app_id, action) {
            return Ok(());
        }
        let expected = compute_approval_digest(app_id, action);
        let Some(tok) = token else {
            return Err((
                ErrorCode::ApprovalRequired,
                format!("high-risk action requires content-bound approval digest {expected}"),
            ));
        };
        if tok.digest.len() == expected.len()
            && bool::from(tok.digest.as_bytes().ct_eq(expected.as_bytes()))
        {
            Ok(())
        } else {
            Err((
                ErrorCode::ApprovalRequired,
                "approval token digest does not match (app_id, action_kind, payload)".to_string(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_risk_requires_exact_content_bound_digest() {
        let policy = HighRiskPolicy::default();
        let action = Action::Text {
            text: "confirm_payment 100".to_string(),
        };
        assert!(policy.is_high_risk(None, &action));
        assert_eq!(
            policy.evaluate(None, &action, None).unwrap_err().0,
            ErrorCode::ApprovalRequired
        );

        let wrong_token = ApprovalToken {
            digest: compute_approval_digest(
                None,
                &Action::Text {
                    text: "confirm_payment 999".to_string(),
                },
            ),
            approver: "owner".to_string(),
            issued_at_ms: 1,
        };
        assert_eq!(
            policy
                .evaluate(None, &action, Some(&wrong_token))
                .unwrap_err()
                .0,
            ErrorCode::ApprovalRequired
        );

        let good_token = ApprovalToken {
            digest: compute_approval_digest(None, &action),
            approver: "owner".to_string(),
            issued_at_ms: 1,
        };
        assert!(policy.evaluate(None, &action, Some(&good_token)).is_ok());
    }
}
