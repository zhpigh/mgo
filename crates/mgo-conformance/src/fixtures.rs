use crate::model::{AuthorityKind, Direction, ErrorCode, Fixture, TargetKind};
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
struct FixtureIdentity<'a> {
    device_id: Option<&'a str>,
    pairing_id: Option<&'a str>,
    peer_endpoint_owner: Option<&'a str>,
    desktop_authority: Option<&'a str>,
}

fn fixture(
    fixture_id: &str,
    target_kind: TargetKind,
    direction: Direction,
    authority_kind: AuthorityKind,
    authority_scope: &str,
    identity: FixtureIdentity<'_>,
) -> Fixture {
    let session_id = format!("session:{fixture_id}:1");
    let surface_id = format!("surface:{fixture_id}:1");
    Fixture {
        fixture_id: fixture_id.to_string(),
        mock: true,
        target_id: format!("target:{fixture_id}"),
        target_lineage_id: format!("target-lineage:{fixture_id}"),
        target_kind,
        direction,
        mode: direction.default_mode(),
        authority_kind,
        authority_scope: authority_scope.to_string(),
        device_id: identity.device_id.map(str::to_string),
        app_id: (target_kind != TargetKind::ConnectedPhone).then(|| format!("app:{fixture_id}")),
        target_surface_id: (direction == Direction::LocalPhone).then(|| surface_id.clone()),
        session_id,
        surface_id,
        actor_id: format!("actor:{fixture_id}"),
        queue_namespace: format!("queue:{fixture_id}"),
        ledger_namespace: format!("ledger:{fixture_id}"),
        pairing_id: identity.pairing_id.map(str::to_string),
        peer_endpoint_owner: identity.peer_endpoint_owner.map(str::to_string),
        desktop_authority: identity.desktop_authority.map(str::to_string),
    }
}

/// Independent in-memory fixtures. No target, queue, ledger, surface, pairing,
/// or authority namespace is shared between entries. Device identity exists only
/// for the two connected-phone targets.
pub fn standard_fixtures() -> Vec<Fixture> {
    vec![
        fixture(
            "desktop-local-alpha",
            TargetKind::DesktopApp,
            Direction::LocalDesktop,
            AuthorityKind::HostClaim,
            "host:desktop-alpha",
            FixtureIdentity {
                device_id: None,
                pairing_id: None,
                peer_endpoint_owner: None,
                desktop_authority: Some("computer-daemon:desktop-alpha"),
            },
        ),
        fixture(
            "desktop-local-beta",
            TargetKind::DesktopApp,
            Direction::LocalDesktop,
            AuthorityKind::HostClaim,
            "host:desktop-beta",
            FixtureIdentity {
                device_id: None,
                pairing_id: None,
                peer_endpoint_owner: None,
                desktop_authority: Some("computer-daemon:desktop-beta"),
            },
        ),
        fixture(
            "phone-connected-alpha",
            TargetKind::ConnectedPhone,
            Direction::ConnectedPhone,
            AuthorityKind::HostClaim,
            "host:phone-alpha",
            FixtureIdentity {
                device_id: Some("device:phone-alpha"),
                pairing_id: Some("pairing:phone-alpha"),
                peer_endpoint_owner: Some("wp4b"),
                desktop_authority: Some("computer-daemon:phone-alpha"),
            },
        ),
        fixture(
            "phone-connected-beta",
            TargetKind::ConnectedPhone,
            Direction::ConnectedPhone,
            AuthorityKind::HostClaim,
            "host:phone-beta",
            FixtureIdentity {
                device_id: Some("device:phone-beta"),
                pairing_id: Some("pairing:phone-beta"),
                peer_endpoint_owner: Some("wp4b"),
                desktop_authority: Some("computer-daemon:phone-beta"),
            },
        ),
        fixture(
            "phone-local-alpha",
            TargetKind::PhoneAppSurface,
            Direction::LocalPhone,
            AuthorityKind::PhoneResident,
            "phone:resident-alpha",
            FixtureIdentity {
                device_id: None,
                pairing_id: None,
                peer_endpoint_owner: None,
                desktop_authority: Some("phone-resident:alpha"),
            },
        ),
        fixture(
            "phone-local-beta",
            TargetKind::PhoneAppSurface,
            Direction::LocalPhone,
            AuthorityKind::PhoneResident,
            "phone:resident-beta",
            FixtureIdentity {
                device_id: None,
                pairing_id: None,
                peer_endpoint_owner: None,
                desktop_authority: Some("phone-resident:beta"),
            },
        ),
        fixture(
            "computer-daemon-paired-alpha",
            TargetKind::DesktopApp,
            Direction::ConnectedComputer,
            AuthorityKind::ComputerDaemon,
            "host:paired-computer-alpha",
            FixtureIdentity {
                device_id: None,
                pairing_id: Some("pairing:paired-computer-alpha"),
                peer_endpoint_owner: Some("wp4b"),
                desktop_authority: Some("computer-daemon:paired-computer-alpha"),
            },
        ),
        fixture(
            "computer-daemon-paired-beta",
            TargetKind::DesktopApp,
            Direction::ConnectedComputer,
            AuthorityKind::ComputerDaemon,
            "host:paired-computer-beta",
            FixtureIdentity {
                device_id: None,
                pairing_id: Some("pairing:paired-computer-beta"),
                peer_endpoint_owner: Some("wp4b"),
                desktop_authority: Some("computer-daemon:paired-computer-beta"),
            },
        ),
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixtureSet {
    pub fixtures: Vec<Fixture>,
}

impl FixtureSet {
    pub fn standard() -> Self {
        Self {
            fixtures: standard_fixtures(),
        }
    }

    pub fn validate(&self) -> Result<(), ErrorCode> {
        let mut ids = BTreeSet::new();
        let mut targets = BTreeSet::new();
        let mut lineages = BTreeSet::new();
        let mut devices = BTreeSet::new();
        let mut sessions = BTreeSet::new();
        let mut surfaces = BTreeSet::new();
        let mut actors = BTreeSet::new();
        let mut pairings = BTreeSet::new();
        let mut queues = BTreeSet::new();
        let mut ledgers = BTreeSet::new();
        let mut authorities = BTreeSet::new();
        for fixture in &self.fixtures {
            fixture.validate()?;
            if !ids.insert(&fixture.fixture_id)
                || !targets.insert(&fixture.target_id)
                || !lineages.insert(&fixture.target_lineage_id)
                || !sessions.insert(&fixture.session_id)
                || !surfaces.insert(&fixture.surface_id)
                || !actors.insert(&fixture.actor_id)
                || !queues.insert(&fixture.queue_namespace)
                || !ledgers.insert(&fixture.ledger_namespace)
                || !authorities.insert(&fixture.authority_scope)
            {
                return Err(ErrorCode::InvalidRequest);
            }
            if let Some(device_id) = &fixture.device_id {
                if !devices.insert(device_id) {
                    return Err(ErrorCode::InvalidRequest);
                }
            }
            if let Some(pairing_id) = &fixture.pairing_id {
                if !pairings.insert(pairing_id) {
                    return Err(ErrorCode::InvalidRequest);
                }
            }
        }
        Ok(())
    }

    pub fn get(&self, fixture_id: &str) -> Option<&Fixture> {
        self.fixtures
            .iter()
            .find(|item| item.fixture_id == fixture_id)
    }

    pub fn by_direction(&self, direction: Direction) -> Vec<&Fixture> {
        self.fixtures
            .iter()
            .filter(|item| item.direction == direction)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixtures_are_mock_and_isolated() {
        let set = FixtureSet::standard();
        set.validate().unwrap();
        assert!(set.fixtures.iter().all(|fixture| fixture.mock));
        assert_eq!(
            set.fixtures
                .iter()
                .filter(|fixture| fixture.device_id.is_some())
                .count(),
            2
        );
        for direction in Direction::ALL {
            assert!(!set.by_direction(direction).is_empty());
        }
    }
}
