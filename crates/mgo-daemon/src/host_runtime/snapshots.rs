//! Source snapshots consumed by this mock-first WP3 implementation.
//!
//! These hashes are evidence of the source contracts reviewed, not compiled or
//! device validation. WP1 remains authoritative for the shared contracts, and
//! WP4b remains authoritative for the sole peer implementation.

pub const WP1_ROOT: &str = "/Users/zhanping/orca/workspaces/mgo/wp1-phase1-domain-wire-impl";

pub const WP1_MANIFEST_SHA256: &str =
    "3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482";
pub const WP1_CHANGED_FILES_SHA256: &str =
    "ffaad820003615d67f6a7aa63e2c625b8e6f3df28f85284e5ffb7a65b783a12b";
pub const WP1_DOWNSTREAM_DELTA_SHA256: &str =
    "3cc765070ca3a283b72f8f8f447ddfbbbe2517cb142b778fe2ff2cfb72e04995";
pub const WP1_FREEZE_RECORD_SHA256: &str =
    "11d7e5cdf8c1609dac893f38b131f527df21cb4ba0fd59da70ef3fcd5e47bcb0";
pub const PEER_PORTS_SHA256: &str =
    "dcc9535cd53af293372af17d25a66e3f4c06f9e37d2e1aedf2ef09e6c27666b4";

pub const WP1_SNAPSHOTS: &[(&str, &str)] = &[
    ("crates/mgo-core/src/peer_ports.rs", PEER_PORTS_SHA256),
    (
        "crates/mgo-core/src/phase1/action.rs",
        "7b7df82e5b1d7c5291f9bc85aa4fa2f02f7c7867092d52268832cbcf1563c5b4",
    ),
    (
        "crates/mgo-core/src/phase1/audit.rs",
        "5e555766cf6b7440eb0992605ac6f8f8ad0bf536af82407958e39cba63c7dfc9",
    ),
    (
        "crates/mgo-core/src/phase1/capability.rs",
        "dd2799a588437896ddd42d85bf81a6ef58a305675f47881ac1feb42a1688ddea",
    ),
    (
        "crates/mgo-core/src/phase1/claim.rs",
        "1b01ff3a292471980e9b67a62b7095c99934525fff0a106aecc29753582d80e6",
    ),
    (
        "crates/mgo-core/src/phase1/domain.rs",
        "444b0630e0cee1178c042fd0ccc0b4953fccc86922f822d39fe441fb2dc86ab5",
    ),
    (
        "crates/mgo-core/src/phase1/error.rs",
        "38ad3485b95caa119063eb7b2e958a98a9fcbce8ccb13d7abcb56038e919e2ac",
    ),
    (
        "crates/mgo-core/src/phase1/human.rs",
        "76cb1b2b147b94df4473e3c36e5b3a5ba9187bef04ce2760f9f5d70b6383f6c0",
    ),
    (
        "crates/mgo-core/src/phase1/identity.rs",
        "7a60d3bdfacdb0a38a799953058e3ff6830e69df4ecfce4a9c4055b39e676f4c",
    ),
    (
        "crates/mgo-core/src/phase1/idempotency.rs",
        "b825db090e94a13ad04a0c7d15eb2820ac85795d09cae5201183df245d80ff59",
    ),
    (
        "crates/mgo-core/src/phase1/result.rs",
        "613e21e85a2d09405e92ae96229fb150672f5643909857ed83563b649a6147b6",
    ),
    (
        "crates/mgo-core/src/phase1/session.rs",
        "12d3fee4362306cdcaba7c479d9159dbba4c10e61fd1086e94805bf7e701e4ba",
    ),
    (
        "crates/mgo-core/src/phase1/delivery.rs",
        "f83b7152c64ccfbf1f663aa0158e236a7ec5e44449472d789e300b781882bb3d",
    ),
    (
        "crates/mgo-core/src/phase1/version.rs",
        "2cd1eb9bd5320fc87aa3b4edacf223f4c2aabda1363d993c826375d8a09f7d51",
    ),
    (
        "crates/mgo-protocol/src/phase1/canonical.rs",
        "c88c06a1099831b2eb8b1bd18b640a2bcec3ad6a31b8065985a48c5a74ea9b4f",
    ),
    (
        "crates/mgo-core/src/phase1/target.rs",
        "7ca70d4177675d653b501786dc3fc08ef183fcf9e4631d220bf55dde13ac7000",
    ),
    (
        "crates/mgo-core/src/phase1/transfer.rs",
        "81d4b90c13f4da48a86a64a710cef9b754c1e7a74ee92432c14b618564b35e62",
    ),
];

pub const WP4B_ROOT: &str = "/Users/zhanping/orca/workspaces/mgo/penguin";

pub const WP4B_SNAPSHOTS: &[(&str, &str)] = &[
    (
        "crates/mgo-peer/src/session/port.rs",
        "24e8586e706131e10aeb29884ef25cedea68e4f88799fc5831f59e0c052b99af",
    ),
    (
        "crates/mgo-peer/src/pairing/ownership_contract_check.py",
        "3addd1a545cd55746bf42c663d609d5bc869f01f23a853e6cea963866d5efdd1",
    ),
];
