//! Additive Phase 1 CLI surface.
//!
//! Every subcommand prints exactly one stable JSON object on stdout. The JSON
//! always carries a request id. The exit code follows the shared
//! `mgo-harness` error map: `0` success, `2` invalid request, `4` permission or
//! human authority, `5` protocol version, `6` backend or broker unavailable,
//! `1` any other failure. An uncertain delivery is never reported as success:
//! it exits `1` and carries a reconciliation hint.
//!
//! The CLI holds no claim, session, lease, fence, idempotency, audit, or human
//! authority state. It is a transport and mapping layer over the same shared
//! mapping code the MCP surface uses.

use std::{
    fs,
    io::{self, Read},
    path::PathBuf,
    time::Duration,
};

use mgo_core::phase1::error::ErrorCode;
use mgo_harness::{
    CliAdapter, DeliveryDisposition,
    phase1::{
        self, DEFAULT_PHONE_API_TIMEOUT_MS, Phase1Command, Phase1Error, Phase1Result,
        SurfaceMetadata, UnavailableClient,
    },
};
use serde_json::{Map, Value, json};

/// Maximum size of an inline `--json` argument or an `--input` document.
const MAX_INPUT_BYTES: usize = 65_536;

pub const USAGE: &str = "mgo phase1 — additive Phase 1 phone-control surface

Usage:
  mgo phase1 <command> [options]

Commands:
  negotiate              Negotiate the WP1 protocol version.
  discover               Discover observable targets.
  session                Read one session.
  observe-ui-tree        Read a bounded UI-tree snapshot.
  audit-summary          Read the daemon-owned audit summary.
  claim-open             Open a device claim.
  submit-ai              Submit one AI action with an idempotency key.
  dispatch-next          Dispatch the next daemon-admitted operation.
  human-takeover         Request human takeover.
  submit-human           Submit one human action under a runtime-issued grant.
  release-human-grant    Release a runtime-issued human grant.
  emergency-fence        Advance the emergency fence.
  recover                Recover the daemon runtime.
  capabilities           Report the stable tool set and platform support.

Options:
  --version <major.minor>   Required for WP1 commands. This release: 1.0.
  --api-version <v>         Required for phone commands. Current: 2; legacy actions also accept 1.
  --<field> <value>         Named parameter, kebab-case maps to snake_case.
  --json <object>           Inline JSON object of named parameters.
  --input <path|->          Read a JSON object of named parameters from a file
                            or stdin. Bounded to 64 KiB.
  --mgo-request-id <id>     Surface request identity (default: generated).
  --mgo-correlation-id <id> Surface correlation identity (default: request id).
  --mgo-timeout-ms <ms>     Transport timeout. Phone calls are capped at 10000.

The daemon serves the phone API with --backend phone --phone-api <loopback-addr>
(default 127.0.0.1:8791). The transport address comes from MGO_PHONE_API_ADDR.
A call with no listener still fails closed with exit code 6. No prompt is ever
shown and no credential is ever written to disk.";

/// Fields whose CLI values are integers.
const NUMERIC_FIELDS: &[&str] = &[
    "fence_epoch",
    "session_generation",
    "transport_generation",
    "capability_revision",
    "claim_epoch",
    "expected_fence_epoch",
    "limit",
    "millis",
    "cleanup_timeout_ms",
    "poll_interval_ms",
    "revision",
    "expires_at_ms",
    "issued_at_ms",
    "remote_session_generation",
    "timeout_ms",
    "x",
    "y",
    "x1",
    "y1",
    "x2",
    "y2",
];

/// Fields whose CLI values are booleans.
const BOOLEAN_FIELDS: &[&str] = &["include_unavailable"];

/// Surface metadata flags. The `mgo_` prefix keeps them disjoint from DTO
/// fields such as the `submit_ai` request's own `request_id` and `timeout_ms`.
const METADATA_FLAGS: &[(&str, &str)] = &[
    ("--mgo-request-id", "request_id"),
    ("--mgo-correlation-id", "correlation_id"),
    ("--mgo-timeout-ms", "timeout_ms"),
];

/// Run one Phase 1 CLI command. Returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    let Some((command_name, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return 2;
    };
    if command_name == "--help" || command_name == "-h" {
        println!("{USAGE}");
        return 0;
    }
    let Some(command) = Phase1Command::from_name(command_name) else {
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

    let parsed = match parse_args(command, rest) {
        Ok(parsed) => parsed,
        Err(message) => {
            let result = failure_result(
                command.name(),
                command.api_version(),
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
        .unwrap_or_else(|| Duration::from_millis(DEFAULT_PHONE_API_TIMEOUT_MS));

    // Capabilities are local, and Phase 1 serves no WP1 endpoint: those five
    // tools must fail closed with the specific unserved reason and must not be
    // treated as a missing phone transport.
    let result = if command == Phase1Command::Capabilities || command.is_wp1() {
        phase1::execute_surface(
            &UnavailableClient,
            command,
            &parsed.named,
            parsed.metadata,
            timeout,
            "cli",
        )
    } else {
        match phase1::tcp_transport_from_env(timeout) {
            Ok(transport) => {
                let client = CliAdapter(transport);
                phase1::execute_surface(
                    &client,
                    command,
                    &parsed.named,
                    parsed.metadata,
                    timeout,
                    "cli",
                )
            }
            Err(error) => phase1::standalone_failure(
                command,
                None,
                None,
                error,
                Some("no phone API transport is configured"),
                "cli",
            ),
        }
    };
    print_result(&result);
    result.exit_code() as i32
}

/// One parsed invocation.
struct ParsedArgs {
    named: Value,
    metadata: SurfaceMetadata,
}

/// Named parameters accepted by one Phase 1 subcommand.
///
/// The lists mirror the closed MCP tool schemas in `mgo-mcp`
/// (`phase1::phase1_tools`), which are the same frozen DTO fields the daemon
/// accepts for each route. A flag outside the command's list is rejected while
/// parsing, so an unknown flag never reaches a transport.
fn accepted_fields(command: Phase1Command) -> &'static [&'static str] {
    match command {
        Phase1Command::Negotiate => &["version", "client_version", "client_window"],
        Phase1Command::Discover => &["version", "actor", "include_unavailable", "limit"],
        Phase1Command::Session => &["version", "device_id"],
        Phase1Command::ObserveUiTree => &["version", "device_id", "session_id", "cache_policy"],
        Phase1Command::AuditSummary => &["version", "actor", "operation_id", "limit"],
        Phase1Command::Capabilities => &[],
        Phase1Command::Phone(route) => match route {
            phase1::PhoneApiRoute::ClaimOpen => &[
                "api_version",
                "device_id",
                "session_id",
                "claim_id",
                "actor_id",
                "daemon_instance_id",
                "os_user_id",
                "os_session_id",
                "transport_generation",
                "fence_epoch",
                "session_generation",
                "capability_revision",
                "backend_exclusivity",
            ],
            phase1::PhoneApiRoute::SubmitAi => &[
                "api_version",
                "operation_id",
                "device_id",
                "authority_scope",
                "target_id",
                "surface_id",
                "session_id",
                "claim_id",
                "claim_epoch",
                "fence_epoch",
                "actor",
                "action",
                "preconditions",
                "wait_predicate",
                "postconditions",
                "held_inputs",
                "deadline",
                "timeout_ms",
                "idempotency_key",
                "request_id",
                "correlation_id",
                "cancellation_token",
            ],
            phase1::PhoneApiRoute::DispatchNext => &["api_version"],
            phase1::PhoneApiRoute::HumanTakeover => &["api_version", "actor", "credential"],
            phase1::PhoneApiRoute::SubmitHuman => &[
                "api_version",
                "operation_id",
                "idempotency_key",
                "grant_id",
                "device_id",
                "session_id",
                "claim_id",
                "claim_epoch",
                "expected_fence_epoch",
                "action",
            ],
            phase1::PhoneApiRoute::ReleaseHumanGrant => &["api_version", "grant_id"],
            phase1::PhoneApiRoute::EmergencyFence => &[
                "api_version",
                "actor",
                "device_id",
                "session_id",
                "claim_id",
                "claim_epoch",
            ],
            phase1::PhoneApiRoute::Recover => &["api_version"],
        },
    }
}

/// Parse the command-line arguments into named parameters and surface metadata.
fn parse_args(command: Phase1Command, args: &[String]) -> Result<ParsedArgs, String> {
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
                if !accepted_fields(command).contains(&key.as_str()) {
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
                    "version" | "client_version" => parse_version(&value)?,
                    _ if value.starts_with('{') || value.starts_with('[') => {
                        // Nested frozen DTO objects and arrays are supplied as
                        // JSON so the closed schema is validated as a whole.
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

/// Merge a JSON object into the named parameter map.
fn merge_object(target: &mut Map<String, Value>, source: Map<String, Value>) {
    for (key, value) in source {
        target.insert(key, value);
    }
}

/// Parse a JSON object argument.
fn parse_object(text: &str) -> Result<Map<String, Value>, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    match value {
        Value::Object(object) => Ok(object),
        _ => Err("expected a JSON object".into()),
    }
}

/// Read a bounded JSON document from a file or from stdin.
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

/// Parse a `major.minor` protocol version.
fn parse_version(text: &str) -> Result<Value, String> {
    let (major, minor) = text
        .split_once('.')
        .ok_or_else(|| "version must be major.minor".to_string())?;
    let major = major
        .parse::<u64>()
        .map_err(|_| "version must be major.minor".to_string())?;
    let minor = minor
        .parse::<u64>()
        .map_err(|_| "version must be major.minor".to_string())?;
    Ok(json!({"major": major, "minor": minor}))
}

/// Build a failure envelope for a command-line level error.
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

/// Print exactly one stable JSON object on stdout.
fn print_result(result: &Phase1Result) {
    println!(
        "{}",
        serde_json::to_string(result).unwrap_or_else(|_| "{}".to_string())
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn named_flags_map_to_frozen_dto_field_names() {
        let parsed = parse_args(
            Phase1Command::Phone(phase1::PhoneApiRoute::ClaimOpen),
            &args(&[
                "--device-id",
                "dev-1",
                "--fence-epoch",
                "7",
                "--api-version",
                "1",
            ]),
        )
        .unwrap();
        assert_eq!(parsed.named["device_id"], json!("dev-1"));
        assert_eq!(parsed.named["fence_epoch"], json!(7));
        assert_eq!(parsed.named["api_version"], json!("1"));
    }

    #[test]
    fn surface_metadata_never_collides_with_dto_fields() {
        let parsed = parse_args(
            Phase1Command::Phone(phase1::PhoneApiRoute::SubmitAi),
            &args(&[
                "--request-id",
                "op-1",
                "--mgo-request-id",
                "surface-1",
                "--mgo-timeout-ms",
                "2500",
            ]),
        )
        .unwrap();
        assert_eq!(parsed.named["request_id"], json!("op-1"));
        assert_eq!(parsed.metadata.request_id.as_deref(), Some("surface-1"));
        assert_eq!(parsed.metadata.timeout_ms, Some(2_500));
    }

    #[test]
    fn version_flag_becomes_the_frozen_version_object() {
        let parsed = parse_args(Phase1Command::Negotiate, &args(&["--version", "1.0"])).unwrap();
        assert_eq!(parsed.named["version"], json!({"major": 1, "minor": 0}));
    }

    #[test]
    fn unknown_flags_are_rejected_before_any_transport() {
        let parsed = parse_args(Phase1Command::Negotiate, &args(&["--nope", "1"]));
        assert!(parsed.is_err());
    }
}
