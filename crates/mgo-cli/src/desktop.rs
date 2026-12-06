//! Additive desktop-direction CLI surface (Direction A).
//!
//! `mgo desktop <command>` is a separate family from `mgo phase1 <command>`.
//! Every command prints exactly one stable JSON object and returns the shared
//! exit-code map. The CLI holds no claim, session, lease, fence, idempotency,
//! audit, or human authority state.

use std::{
    fs,
    io::{self, Read},
    path::PathBuf,
    time::Duration,
};

use mgo_core::phase1::error::ErrorCode;
use mgo_harness::{
    CliAdapter, DeliveryDisposition,
    desktop::{self, DesktopApiRoute, MAX_DESKTOP_API_TIMEOUT_MS, SURFACE_DESKTOP_TOOLS},
    phase1::{self, Phase1Error, Phase1Result, SurfaceMetadata},
};
use serde_json::{Map, Value};

const MAX_INPUT_BYTES: usize = 65_536;

pub const USAGE: &str = "mgo desktop — additive desktop-direction surface

Usage:
  mgo desktop <command> [options]

Commands:
  capabilities           Read the bound host's capability matrix and limitations.
  status                 Read the desktop authority status.
  audit-summary          Read redacted audit records and API refusals.
  connect                Open a desktop claim through the shared runtime.
  activate               Activate the desktop claim/session.
  lease                  Issue, renew or release a desktop lease.
  submit                 Submit and dispatch one desktop action.
  heartbeat              Renew the desktop claim.
  fence                  Emergency-fence the desktop session.
  human-takeover         Always refused; Phase 1 has no desktop human credential.
  release                Release the desktop session.
  recover                Recover the desktop authority after a restart.

Options:
  --api-version <v>         Required. This release: 1.
  --<field> <value>         Named parameter, kebab-case maps to snake_case.
                            Nested DTO objects/arrays are supplied as JSON.
  --json <object>           Inline JSON object of named parameters.
  --input <path|->          Read a JSON object from a file or stdin. 64 KiB max.
  --mgo-request-id <id>     Surface request identity (default: generated).
  --mgo-correlation-id <id> Surface correlation identity (default: request id).
  --mgo-timeout-ms <ms>     Transport timeout, capped at 10000.

The transport address comes from MGO_DESKTOP_API_ADDR and must be loopback. The
daemon must be started with --backend desktop. There is no fallback to the phone
API. Desktop screen coordinates are valid only on this direction.";

const NUMERIC_FIELDS: &[&str] = &[
    "transport_generation",
    "session_generation",
    "claim_epoch",
    "fence_epoch",
    "expected_fence_epoch",
    "next_fence_epoch",
    "requested_claim_ttl_ms",
    "ttl_ms",
    "limit",
    "x",
    "y",
    "x1",
    "y1",
    "x2",
    "y2",
    "expected_revision",
];

const BOOLEAN_FIELDS: &[&str] = &[];

const METADATA_FLAGS: &[(&str, &str)] = &[
    ("--mgo-request-id", "request_id"),
    ("--mgo-correlation-id", "correlation_id"),
    ("--mgo-timeout-ms", "timeout_ms"),
];

/// Run one desktop CLI command. Returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    let Some((command_name, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return 2;
    };
    if command_name == "--help" || command_name == "-h" {
        println!("{USAGE}");
        return 0;
    }
    let Some(route) = DesktopApiRoute::from_command(command_name) else {
        let result = failure_result(
            command_name,
            "unknown",
            Phase1Error {
                code: ErrorCode::InvalidRequest,
                retryable: false,
                message: ErrorCode::InvalidRequest.message().into(),
                detail: Some(format!("unknown command: {command_name}")),
            },
        );
        print_result(&result);
        return result.exit_code() as i32;
    };
    let parsed = match parse_args(route, rest) {
        Ok(parsed) => parsed,
        Err(message) => {
            let result = failure_result(
                route.command_name(),
                desktop::DESKTOP_API_VERSION,
                Phase1Error {
                    code: ErrorCode::InvalidRequest,
                    retryable: false,
                    message: ErrorCode::InvalidRequest.message().into(),
                    detail: Some(message),
                },
            );
            print_result(&result);
            return result.exit_code() as i32;
        }
    };
    let timeout = parsed
        .metadata
        .timeout_ms
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_millis(MAX_DESKTOP_API_TIMEOUT_MS));
    let result = match desktop::desktop_transport_from_env(timeout) {
        Ok(transport) => {
            let client = CliAdapter(transport);
            desktop::execute_desktop_surface(
                &client,
                route,
                &parsed.named,
                parsed.metadata,
                timeout,
                "cli",
            )
        }
        Err(error) => desktop::standalone_desktop_failure(
            route,
            None,
            None,
            error,
            Some("no desktop API transport is configured"),
            "cli",
        ),
    };
    print_result(&result);
    result.exit_code() as i32
}

#[derive(Debug)]
struct ParsedArgs {
    named: Value,
    metadata: SurfaceMetadata,
}

/// Named parameters accepted by one desktop subcommand. These mirror the
/// closed MCP tool schemas and the daemon DTOs.
fn accepted_fields(route: DesktopApiRoute) -> &'static [&'static str] {
    match route {
        DesktopApiRoute::Capabilities
        | DesktopApiRoute::Status
        | DesktopApiRoute::Recover
        | DesktopApiRoute::HumanTakeover => &["api_version"],
        DesktopApiRoute::AuditSummary => &["api_version", "actor_id", "operation_id", "limit"],
        DesktopApiRoute::Connect => &[
            "api_version",
            "binding",
            "claim_id",
            "actor_id",
            "allowed_actions",
            "capability_evidence_hash",
            "backend_exclusivity",
            "requested_claim_ttl_ms",
        ],
        DesktopApiRoute::Activate => &[
            "api_version",
            "binding",
            "claim_id",
            "claim_epoch",
            "fence_epoch",
        ],
        DesktopApiRoute::Lease => &[
            "api_version",
            "binding",
            "claim_id",
            "claim_epoch",
            "fence_epoch",
            "operation",
        ],
        DesktopApiRoute::Submit => &[
            "api_version",
            "binding",
            "session_generation",
            "claim_id",
            "claim_epoch",
            "fence_epoch",
            "actor",
            "action",
            "operation_id",
            "idempotency_key",
        ],
        DesktopApiRoute::Heartbeat => &["api_version", "binding", "claim_id", "claim_epoch"],
        DesktopApiRoute::Fence => &[
            "api_version",
            "binding",
            "expected_fence_epoch",
            "next_fence_epoch",
            "trigger",
        ],
        DesktopApiRoute::Release => &["api_version", "binding"],
    }
}

fn parse_args(route: DesktopApiRoute, args: &[String]) -> Result<ParsedArgs, String> {
    let mut named = Map::new();
    let mut metadata = SurfaceMetadata::default();
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        if !arg.starts_with("--") {
            return Err(format!("unexpected argument: {arg}"));
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_string())),
            None => (arg, None),
        };
        if let Some((_, key)) = METADATA_FLAGS.iter().find(|(name, _)| *name == flag) {
            let value = match inline {
                Some(value) => value,
                None => {
                    index += 1;
                    args.get(index)
                        .cloned()
                        .ok_or_else(|| format!("{flag} needs a value"))?
                }
            };
            match *key {
                "request_id" => metadata.request_id = Some(value),
                "correlation_id" => metadata.correlation_id = Some(value),
                _ => {
                    metadata.timeout_ms = Some(
                        value
                            .parse::<u64>()
                            .map_err(|_| format!("{flag} needs an integer value"))?,
                    );
                }
            }
            index += 1;
            continue;
        }
        match flag {
            "--json" => {
                let value = match inline {
                    Some(value) => value,
                    None => {
                        index += 1;
                        args.get(index).cloned().ok_or("--json needs a value")?
                    }
                };
                if value.len() > MAX_INPUT_BYTES {
                    return Err("--json exceeds 64 KiB".into());
                }
                merge_object(&mut named, parse_object(&value)?);
            }
            "--input" => {
                let value = match inline {
                    Some(value) => value,
                    None => {
                        index += 1;
                        args.get(index).cloned().ok_or("--input needs a value")?
                    }
                };
                let text = read_input(&value)?;
                merge_object(&mut named, parse_object(&text)?);
            }
            _ => {
                let key = flag.trim_start_matches("--").replace('-', "_");
                if !accepted_fields(route).contains(&key.as_str()) {
                    return Err(format!("unknown flag: {flag}"));
                }
                let value = match inline {
                    Some(value) => value,
                    None => match args.get(index + 1) {
                        Some(next) if !next.starts_with("--") => {
                            index += 1;
                            next.clone()
                        }
                        _ => "true".to_string(),
                    },
                };
                let value = match key.as_str() {
                    "api_version" => Value::String(value),
                    _ if value.starts_with('{') || value.starts_with('[') => {
                        serde_json::from_str(&value)
                            .map_err(|error| format!("{flag} needs a JSON value: {error}"))?
                    }
                    _ if NUMERIC_FIELDS.contains(&key.as_str()) => Value::Number(
                        value
                            .parse::<u64>()
                            .map_err(|_| format!("{flag} needs an integer value"))?
                            .into(),
                    ),
                    _ if BOOLEAN_FIELDS.contains(&key.as_str()) => {
                        Value::Bool(value == "true" || value == "1" || value == "yes")
                    }
                    _ => Value::String(value),
                };
                named.insert(key, value);
            }
        }
        index += 1;
    }
    Ok(ParsedArgs {
        named: Value::Object(named),
        metadata,
    })
}

fn merge_object(target: &mut Map<String, Value>, source: Map<String, Value>) {
    for (key, value) in source {
        target.insert(key, value);
    }
}

fn parse_object(text: &str) -> Result<Map<String, Value>, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    match value {
        Value::Object(object) => Ok(object),
        _ => Err("expected a JSON object".into()),
    }
}

fn read_input(source: &str) -> Result<String, String> {
    if source == "-" {
        let mut bytes = Vec::new();
        io::stdin()
            .lock()
            .take(MAX_INPUT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("stdin: {error}"))?;
        if bytes.len() > MAX_INPUT_BYTES {
            return Err("input exceeds 64 KiB".into());
        }
        return String::from_utf8(bytes).map_err(|_| "stdin is not valid UTF-8".into());
    }
    let path = PathBuf::from(source);
    let metadata = fs::metadata(&path).map_err(|error| format!("{source}: {error}"))?;
    if metadata.len() > MAX_INPUT_BYTES as u64 {
        return Err("input exceeds 64 KiB".into());
    }
    fs::read_to_string(&path).map_err(|error| format!("{source}: {error}"))
}

fn failure_result(command: &str, api_version: &str, error: Phase1Error) -> Phase1Result {
    let request_id = phase1::new_request_id();
    Phase1Result {
        surface: "cli".into(),
        command: command.into(),
        api_version: api_version.into(),
        request_id: request_id.as_str().into(),
        correlation_id: request_id.as_str().into(),
        delivery: DeliveryDisposition::NotSent,
        outcome: None,
        error: Some(error),
        reconciliation_hint: None,
    }
}

fn print_result(result: &Phase1Result) {
    println!(
        "{}",
        serde_json::to_string(result).unwrap_or_else(|_| "{}".to_string())
    );
}

/// The complete command-name list, exposed for the skill-package checker.
pub const DESKTOP_COMMANDS: [&str; 12] = [
    "capabilities",
    "status",
    "audit-summary",
    "connect",
    "activate",
    "lease",
    "submit",
    "heartbeat",
    "fence",
    "human-takeover",
    "release",
    "recover",
];

const _: () = {
    // The tool list and command list must describe the same twelve routes.
    assert!(SURFACE_DESKTOP_TOOLS.len() == DESKTOP_COMMANDS.len());
};

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn command_names_match_the_route_list_and_exclude_phone_commands() {
        assert_eq!(DESKTOP_COMMANDS.len(), DesktopApiRoute::ALL.len());
        for (command, route) in DESKTOP_COMMANDS.iter().zip(DesktopApiRoute::ALL) {
            assert_eq!(*command, route.command_name());
            assert_eq!(DesktopApiRoute::from_command(command), Some(route));
        }
        assert!(DesktopApiRoute::from_command("claim-open").is_none());
        assert!(DesktopApiRoute::from_command("submit-ai").is_none());
        assert!(DesktopApiRoute::from_command("emergency-fence").is_none());
        for command in DESKTOP_COMMANDS {
            assert!(USAGE.contains(command), "{command} missing from usage");
        }
        assert!(USAGE.contains("MGO_DESKTOP_API_ADDR"));
        assert!(USAGE.contains("There is no fallback"));
        assert!(USAGE.contains("Desktop screen coordinates are valid only on this direction"));
    }

    #[test]
    fn parses_named_parameters_nested_json_and_metadata() {
        let parsed = parse_args(
            DesktopApiRoute::Connect,
            &args(&[
                "--api-version",
                "1",
                "--binding",
                r#"{"authority_scope":{"target_lineage_id":"l","target_id":"t","app_id":"a"}}"#,
                "--claim-id",
                "claim-1",
                "--requested-claim-ttl-ms",
                "30000",
                "--mgo-request-id",
                "req-1",
                "--mgo-correlation-id=corr-1",
                "--mgo-timeout-ms",
                "250",
            ]),
        )
        .unwrap();
        assert_eq!(parsed.named["api_version"], "1");
        assert_eq!(parsed.named["claim_id"], "claim-1");
        assert_eq!(parsed.named["binding"]["authority_scope"]["app_id"], "a");
        assert_eq!(parsed.named["requested_claim_ttl_ms"], 30000);
        assert_eq!(parsed.metadata.request_id.as_deref(), Some("req-1"));
        assert_eq!(parsed.metadata.correlation_id.as_deref(), Some("corr-1"));
        assert_eq!(parsed.metadata.timeout_ms, Some(250));
    }

    #[test]
    fn rejects_unknown_phone_fields_and_positionals_per_route() {
        for flag in [
            "--device-id",
            "--wall-at-ms",
            "--monotonic-at",
            "--platform",
        ] {
            let error = parse_args(
                DesktopApiRoute::Connect,
                &args(&["--api-version", "1", flag, "x"]),
            )
            .unwrap_err();
            assert!(error.contains("unknown flag"), "{flag}: {error}");
        }
        let error = parse_args(DesktopApiRoute::Status, &args(&["status"])).unwrap_err();
        assert!(error.contains("unexpected argument"));
    }

    #[test]
    fn fence_accepts_only_its_declared_fields() {
        let parsed = parse_args(
            DesktopApiRoute::Fence,
            &args(&[
                "--api-version",
                "1",
                "--expected-fence-epoch",
                "1",
                "--next-fence-epoch",
                "2",
                "--trigger",
                "emergency_fence",
            ]),
        )
        .unwrap();
        assert_eq!(parsed.named["expected_fence_epoch"], 1);
        assert_eq!(parsed.named["next_fence_epoch"], 2);
        assert_eq!(parsed.named["trigger"], "emergency_fence");
        assert!(
            parse_args(
                DesktopApiRoute::Fence,
                &args(&["--api-version", "1", "--claim-id", "c"]),
            )
            .is_err()
        );
    }

    #[test]
    fn json_input_merges_and_later_values_win() {
        let parsed = parse_args(
            DesktopApiRoute::Submit,
            &args(&[
                "--json",
                r#"{"api_version":"1","claim_id":"old","operation_id":"op-1"}"#,
                "--claim-id",
                "new",
            ]),
        )
        .unwrap();
        assert_eq!(parsed.named["claim_id"], "new");
        assert_eq!(parsed.named["operation_id"], "op-1");
        assert!(parse_args(DesktopApiRoute::Submit, &args(&["--json", "[1,2]"])).is_err());
        assert!(parse_args(DesktopApiRoute::Submit, &args(&["--json", "not-json"])).is_err());
    }

    #[test]
    fn numeric_fields_reject_non_integers() {
        let error = parse_args(
            DesktopApiRoute::Connect,
            &args(&["--api-version", "1", "--requested-claim-ttl-ms", "soon"]),
        )
        .unwrap_err();
        assert!(error.contains("integer"), "{error}");
        let error = parse_args(
            DesktopApiRoute::Connect,
            &args(&["--api-version", "1", "--mgo-timeout-ms", "soon"]),
        )
        .unwrap_err();
        assert!(error.contains("integer"), "{error}");
    }

    #[test]
    fn accepted_fields_are_closed_per_route() {
        assert_eq!(
            accepted_fields(DesktopApiRoute::HumanTakeover),
            &["api_version"]
        );
        assert!(!accepted_fields(DesktopApiRoute::Status).contains(&"device_id"));
        assert!(!accepted_fields(DesktopApiRoute::Connect).contains(&"destination_epoch"));
        assert!(accepted_fields(DesktopApiRoute::Submit).contains(&"action"));
        assert!(accepted_fields(DesktopApiRoute::AuditSummary).contains(&"actor_id"));
    }
}
