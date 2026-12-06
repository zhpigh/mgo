use mgo_conformance::{Harness, WasDispatched, VECTOR_SCHEMA};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;

#[test]
fn deterministic_mock_suite_passes() {
    let report = Harness::default().run_suite().unwrap();
    assert!(report.mock_only);
    assert_eq!(report.direction_count, 4);
    assert_eq!(report.historical_result_rows, 198);
    assert_eq!(report.effect_delivery_rows, 70);
    assert_eq!(report.retry_rows, 135);
    assert_eq!(report.normative_ready_retry_rows, 15);
    assert_eq!(report.recovery_retry_rows, 120);
    assert_eq!(report.typed_operation_rows, 25);
    assert_eq!(report.final_semantic_rows, 18);
    assert_eq!(report.target_result_rows, 18);
    assert_eq!(report.activation_status_rows, 72);
    assert_eq!(report.second_remediation_rows, 21);
    assert_eq!(report.transfer_crash_boundaries, 22);
    assert_eq!(report.transfer_import_faults, 10);
    assert_eq!(report.adapter_parity.invocation_count, 160);
    assert_eq!(report.scenario_check_count, report.passed_check_count);
}

#[test]
fn every_vector_is_mock_marked_and_schema_versioned() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vectors");
    let mut vector_count = 0;
    let mut case_count = 0;
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|value| value.to_str()) != Some("json")
            || path.file_name().and_then(|value| value.to_str()) == Some("manifest.json")
        {
            continue;
        }
        let value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(value["schema"], VECTOR_SCHEMA);
        assert_eq!(value["mock"], true);
        assert!(value["suite"].as_str().is_some());
        assert_eq!(
            value["contract_snapshot"],
            "reports/wp1-used-contract-snapshot.sha256"
        );
        assert_eq!(
            value["contract_manifest_sha256"],
            "3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482"
        );
        assert_eq!(value["contract_manifest_files"], 174);
        assert_eq!(
            value["architecture_snapshot"],
            "reports/architecture-used-snapshot.sha256"
        );
        case_count += value["cases"].as_array().unwrap().len();
        vector_count += 1;
    }
    assert_eq!(vector_count, 15);
    assert_eq!(case_count, 976);
}

#[test]
fn vector_manifest_lists_every_vector() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vectors");
    let manifest: Value =
        serde_json::from_slice(&fs::read(directory.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["schema"], "mgo.conformance.vector-manifest.v1");
    assert_eq!(manifest["mock"], true);
    assert_eq!(
        manifest["contract_manifest_sha256"],
        "3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482"
    );
    assert_eq!(manifest["contract_manifest_files"], 174);
    assert_eq!(manifest["counts"]["vector_files"], 15);
    assert_eq!(manifest["counts"]["fixture_files"], 4);
    assert_eq!(manifest["counts"]["cases"], 976);
    assert_eq!(manifest["counts"]["activation_status_table_rows"], 72);
    let files = manifest["files"].as_object().unwrap();
    assert_eq!(files.len(), 15);
    for (name, digest) in files {
        assert!(name.ends_with(".json"));
        assert!(digest.as_str().unwrap().len() == 64);
    }
}

#[test]
fn unknown_dispatch_fact_is_json_null() {
    let value = serde_json::to_value(WasDispatched::Unknown).unwrap();
    assert_eq!(value, Value::Null);
    let parsed: WasDispatched = serde_json::from_value(value).unwrap();
    assert_eq!(parsed, WasDispatched::Unknown);
}
