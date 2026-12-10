set shell := ["bash", "-euo", "pipefail", "-c"]

default:
    @just --list

fmt:
    cargo fmt --all -- --check

clippy:
    cargo clippy --workspace --all-targets -- -D warnings

test:
    cargo test --workspace

verify-mock:
    cargo run -p mgo-cli -- verify --mock --json

desktop-smoke:
    cargo run -p mgo-desktop -- --smoke-mock

doctor:
    cargo run -p mgo-cli -- doctor --json

check: fmt clippy test verify-mock desktop-smoke
