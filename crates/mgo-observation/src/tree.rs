use std::collections::BTreeMap;

use mgo_core::phase1::{
    capability::EvidenceReference,
    identity::{IdentityConfidence, TimestampMs, TreeId, UiGeneration, UiRevision},
    observation::{
        DeviceBounds, TreeInvalidated, UiNodeReference, UiTreeCachePolicy, UiTreeSnapshot,
    },
};
use serde::{Deserialize, Serialize};

use crate::{
    error::{ObservationError, ObservationResult},
    scope::{ObservationScope, ObservationSource},
};

/// Adapter-issued identity that may persist across revisions of one UI
/// generation. It is deliberately not constructible from bounds, role, text or
/// array position; geometry is evidence, never identity.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StableElementId(String);

impl StableElementId {
    pub fn new(value: impl Into<String>) -> ObservationResult<Self> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 128
            || !value.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':')
            })
        {
            return Err(ObservationError::InvalidRequest);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElementProvenance {
    pub source: ObservationSource,
    pub evidence: EvidenceReference,
    pub identity_confidence: IdentityConfidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StableUiElement {
    pub stable_id: StableElementId,
    pub node_id: mgo_core::phase1::identity::NodeId,
    pub parent_stable_id: Option<StableElementId>,
    pub role: String,
    pub bounds: Option<DeviceBounds>,
    pub provenance: ElementProvenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopedUiTree {
    pub scope: ObservationScope,
    pub snapshot: UiTreeSnapshot,
    pub elements: Vec<StableUiElement>,
}

impl ScopedUiTree {
    pub fn new(
        scope: ObservationScope,
        snapshot: UiTreeSnapshot,
        elements: Vec<StableUiElement>,
    ) -> ObservationResult<Self> {
        scope.validate()?;
        mgo_core::phase1::observation::validate_ui_tree(&snapshot)
            .map_err(|_| ObservationError::InvalidRequest)?;
        if snapshot.device_id != scope.device_id || snapshot.session_id != scope.session_id {
            return Err(ObservationError::ScopeMismatch);
        }
        let mut stable_ids = std::collections::BTreeSet::new();
        let mut node_ids = std::collections::BTreeSet::new();
        for element in &elements {
            if !stable_ids.insert(element.stable_id.clone())
                || !node_ids.insert(element.node_id.clone())
                || element.bounds
                    != snapshot
                        .nodes
                        .iter()
                        .find(|node| node.node_id == element.node_id)
                        .and_then(|node| node.bounds)
            {
                return Err(ObservationError::InvalidRequest);
            }
            let node = snapshot
                .nodes
                .iter()
                .find(|node| node.node_id == element.node_id)
                .ok_or(ObservationError::InvalidRequest)?;
            if node.role != element.role
                || !node.text_redacted
                || !matches!(
                    element.provenance.identity_confidence,
                    IdentityConfidence::Verified | IdentityConfidence::Provisional
                )
            {
                return Err(ObservationError::InvalidRequest);
            }
        }
        if node_ids.len() != snapshot.nodes.len() {
            return Err(ObservationError::InvalidRequest);
        }
        for element in &elements {
            let node = snapshot
                .nodes
                .iter()
                .find(|node| node.node_id == element.node_id)
                .expect("node coverage checked");
            let expected_parent = node
                .parent_id
                .as_ref()
                .and_then(|parent_id| {
                    elements
                        .iter()
                        .find(|element| &element.node_id == parent_id)
                })
                .map(|element| element.stable_id.clone());
            if element.parent_stable_id != expected_parent {
                return Err(ObservationError::InvalidRequest);
            }
        }
        Ok(Self {
            scope,
            snapshot,
            elements,
        })
    }

    pub fn reference(
        &self,
        node_id: &mgo_core::phase1::identity::NodeId,
        expires_at: TimestampMs,
    ) -> ObservationResult<ScopedUiNodeReference> {
        let element = self
            .elements
            .iter()
            .find(|element| &element.node_id == node_id)
            .ok_or(ObservationError::Stale)?;
        Ok(ScopedUiNodeReference {
            reference: UiNodeReference {
                device_id: self.snapshot.device_id.clone(),
                session_id: self.snapshot.session_id.clone(),
                tree_id: self.snapshot.tree_id.clone(),
                revision: self.snapshot.revision,
                node_id: node_id.clone(),
                expires_at,
            },
            scope: self.scope.clone(),
            stable_element_id: element.stable_id.clone(),
            provenance: element.provenance.clone(),
        })
    }

    pub fn element(&self, stable_id: &StableElementId) -> Option<&StableUiElement> {
        self.elements
            .iter()
            .find(|element| &element.stable_id == stable_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopedUiNodeReference {
    pub reference: UiNodeReference,
    pub scope: ObservationScope,
    pub stable_element_id: StableElementId,
    pub provenance: ElementProvenance,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedUiElement<'a> {
    pub element: &'a StableUiElement,
    pub tree: &'a ScopedUiTree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiTreeCacheConfig {
    pub maximum_ttl_ms: u64,
    pub maximum_snapshots: u32,
    pub maximum_invalidations: u32,
    pub maximum_scopes: u32,
    pub maximum_history_bytes: u64,
}

impl Default for UiTreeCacheConfig {
    fn default() -> Self {
        Self {
            maximum_ttl_ms: 30_000,
            maximum_snapshots: 4,
            maximum_invalidations: 32,
            maximum_scopes: 64,
            maximum_history_bytes: 1024 * 1024,
        }
    }
}

impl UiTreeCacheConfig {
    pub fn validate(&self) -> ObservationResult<()> {
        if self.maximum_ttl_ms == 0
            || self.maximum_snapshots == 0
            || self.maximum_invalidations == 0
            || self.maximum_scopes == 0
            || self.maximum_history_bytes == 0
        {
            Err(ObservationError::InvalidRequest)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone)]
struct CachedTree {
    tree: ScopedUiTree,
    cached_at: TimestampMs,
}

#[derive(Debug, Clone, Default)]
struct InvalidationHistory {
    entries: std::collections::VecDeque<TreeInvalidated>,
    bytes: u64,
}

impl InvalidationHistory {
    fn push(&mut self, event: TreeInvalidated, maximum_entries: u32, maximum_bytes: u64) {
        let bytes = serialized_size(&event).unwrap_or(usize::MAX) as u64;
        self.entries.push_back(event);
        self.bytes = self.bytes.saturating_add(bytes);
        while self.entries.len() as u32 > maximum_entries || self.bytes > maximum_bytes {
            if let Some(removed) = self.entries.pop_front() {
                self.bytes = self
                    .bytes
                    .saturating_sub(serialized_size(&removed).unwrap_or(0) as u64);
            } else {
                break;
            }
        }
    }
}

fn serialized_size(value: &TreeInvalidated) -> Option<usize> {
    serde_json::to_vec(value).ok().map(|bytes| bytes.len())
}

#[derive(Debug, Clone)]
struct RevisionFloor {
    revision: UiRevision,
    generation: UiGeneration,
}

/// Bounded in-memory cache of redacted snapshots. It has no text persistence,
/// coordinate fallback or cross-session lookup path.
#[derive(Debug, Clone)]
pub struct UiTreeCache {
    config: UiTreeCacheConfig,
    cache_policy: UiTreeCachePolicy,
    trees: BTreeMap<(ObservationScope, TreeId), CachedTree>,
    revision_floors: BTreeMap<(ObservationScope, TreeId), RevisionFloor>,
    invalidations: InvalidationHistory,
    last_touch: BTreeMap<(ObservationScope, TreeId), TimestampMs>,
}

impl Default for UiTreeCache {
    fn default() -> Self {
        Self::with_config(UiTreeCacheConfig::default())
    }
}

impl UiTreeCache {
    pub fn with_config(config: UiTreeCacheConfig) -> Self {
        Self {
            config,
            cache_policy: UiTreeCachePolicy::default(),
            trees: BTreeMap::new(),
            revision_floors: BTreeMap::new(),
            invalidations: InvalidationHistory::default(),
            last_touch: BTreeMap::new(),
        }
    }

    pub fn config(&self) -> UiTreeCacheConfig {
        self.config
    }

    pub fn cache_policy(&self) -> &UiTreeCachePolicy {
        &self.cache_policy
    }

    pub fn insert(&mut self, tree: ScopedUiTree, now: TimestampMs) -> ObservationResult<()> {
        self.config.validate()?;
        // Revalidate at the cache boundary; fields are public so callers may
        // have mutated a value after its original construction.
        ScopedUiTree::new(
            tree.scope.clone(),
            tree.snapshot.clone(),
            tree.elements.clone(),
        )?;
        mgo_core::phase1::observation::validate_ui_tree_cache_policy(&self.cache_policy)
            .map_err(|_| ObservationError::InvalidRequest)?;
        if now < tree.snapshot.captured_at {
            return Err(ObservationError::Stale);
        }
        let key = (tree.scope.clone(), tree.snapshot.tree_id.clone());
        if let Some(floor) = self.revision_floors.get(&key)
            && (tree.snapshot.ui_generation < floor.generation
                || (tree.snapshot.ui_generation == floor.generation
                    && tree.snapshot.revision <= floor.revision
                    && !self
                        .trees
                        .get(&key)
                        .is_some_and(|cached| cached.tree == tree)))
        {
            return Err(ObservationError::TreeInvalidated);
        }
        if let Some(existing) = self.trees.get(&key) {
            if tree.snapshot.ui_generation < existing.tree.snapshot.ui_generation
                || (tree.snapshot.ui_generation == existing.tree.snapshot.ui_generation
                    && tree.snapshot.revision < existing.tree.snapshot.revision)
                || (tree.snapshot.ui_generation == existing.tree.snapshot.ui_generation
                    && tree.snapshot.revision == existing.tree.snapshot.revision
                    && tree != existing.tree)
            {
                return Err(ObservationError::Stale);
            }
            if tree.snapshot.ui_generation == existing.tree.snapshot.ui_generation {
                ensure_identity_continuity(&existing.tree, &tree)?;
            }
        }
        self.prune(now)?;
        let active_scopes: std::collections::BTreeSet<_> =
            self.trees.keys().map(|(scope, _)| scope.clone()).collect();
        if !active_scopes.contains(&tree.scope)
            && active_scopes.len() as u32 >= self.config.maximum_scopes
        {
            self.evict_oldest_scope()?;
        }
        if !self.trees.contains_key(&key) {
            while self.trees.len() as u32 >= self.config.maximum_snapshots {
                self.evict_oldest_tree()?;
            }
        }
        // Replace the exact key atomically. Older revisions can never be
        // resurrected after a newer revision has been accepted.
        self.trees.insert(
            key.clone(),
            CachedTree {
                tree,
                cached_at: now,
            },
        );
        self.revision_floors.insert(
            key.clone(),
            RevisionFloor {
                revision: self
                    .trees
                    .get(&key)
                    .expect("tree inserted")
                    .tree
                    .snapshot
                    .revision,
                generation: self
                    .trees
                    .get(&key)
                    .expect("tree inserted")
                    .tree
                    .snapshot
                    .ui_generation,
            },
        );
        self.last_touch.insert(key, now);
        Ok(())
    }

    pub fn latest(
        &self,
        scope: &ObservationScope,
        tree_id: &TreeId,
        now: TimestampMs,
    ) -> ObservationResult<&ScopedUiTree> {
        self.config.validate()?;
        let key = (scope.clone(), tree_id.clone());
        let cached = self.trees.get(&key).ok_or(ObservationError::Stale)?;
        if now < cached.tree.snapshot.captured_at || !self.is_fresh(cached, now) {
            return Err(ObservationError::Stale);
        }
        Ok(&cached.tree)
    }

    pub fn resolve(
        &self,
        reference: &ScopedUiNodeReference,
        expected_revision: UiRevision,
        now: TimestampMs,
    ) -> ObservationResult<ResolvedUiElement<'_>> {
        let tree = self.latest(&reference.scope, &reference.reference.tree_id, now)?;
        reference.scope.require_same(&tree.scope)?;
        mgo_core::phase1::observation::validate_ui_reference_with_expected(
            &reference.reference,
            expected_revision,
            &tree.snapshot,
            now,
        )
        .map_err(|_| ObservationError::Stale)?;
        let element = tree
            .element(&reference.stable_element_id)
            .ok_or(ObservationError::Stale)?;
        if element.node_id != reference.reference.node_id
            || element.provenance != reference.provenance
        {
            return Err(ObservationError::Stale);
        }
        Ok(ResolvedUiElement { element, tree })
    }

    pub fn invalidate(
        &mut self,
        event: &TreeInvalidated,
        now: TimestampMs,
    ) -> ObservationResult<u32> {
        self.record_invalidation(event, now)?;
        // Apply the floor even when the affected snapshot has already been
        // evicted. Otherwise a late delivery could resurrect an invalidated
        // revision after an eviction or process-local cache loss.
        let known_keys: Vec<_> = self
            .revision_floors
            .iter()
            .filter(|((scope, tree_id), _)| {
                tree_id == &event.tree_id
                    && scope.device_id == event.device_id
                    && scope.session_id == event.session_id
            })
            .map(|((scope, tree_id), _)| ((*scope).clone(), (*tree_id).clone()))
            .collect();
        for key in known_keys {
            let floor = self
                .revision_floors
                .get_mut(&key)
                .expect("key came from revision floors");
            floor.revision = floor.revision.max(event.invalidated_revision);
        }
        let keys: Vec<_> = self
            .trees
            .keys()
            .filter(|(scope, tree_id)| {
                tree_id == &event.tree_id
                    && scope.device_id == event.device_id
                    && scope.session_id == event.session_id
                    && self
                        .trees
                        .get(&(scope.clone(), tree_id.clone()))
                        .is_some_and(|cached| {
                            cached.tree.snapshot.revision <= event.invalidated_revision
                        })
            })
            .cloned()
            .collect();
        let mut removed = 0;
        for key in keys {
            let floor = self
                .revision_floors
                .entry(key.clone())
                .or_insert(RevisionFloor {
                    revision: event.invalidated_revision,
                    generation: self
                        .trees
                        .get(&key)
                        .expect("key came from trees")
                        .tree
                        .snapshot
                        .ui_generation,
                });
            floor.revision = floor.revision.max(event.invalidated_revision);
            if self.trees.remove(&key).is_some() {
                removed += 1;
            }
            self.last_touch.remove(&key);
        }
        self.prune(now)?;
        self.invalidations.push(
            event.clone(),
            self.config.maximum_invalidations,
            self.config.maximum_history_bytes,
        );
        Ok(removed)
    }

    fn record_invalidation(
        &mut self,
        event: &TreeInvalidated,
        now: TimestampMs,
    ) -> ObservationResult<()> {
        self.config.validate()?;
        mgo_core::phase1::observation::validate_tree_invalidation(event)
            .map_err(|_| ObservationError::InvalidRequest)?;
        if now < event.invalidated_at {
            return Err(ObservationError::InvalidRequest);
        }
        Ok(())
    }

    pub fn invalidations(&self) -> impl Iterator<Item = &TreeInvalidated> {
        self.invalidations.entries.iter()
    }

    pub fn prune(&mut self, now: TimestampMs) -> ObservationResult<()> {
        self.config.validate()?;
        let expired: Vec<_> = self
            .trees
            .iter()
            .filter(|(_, cached)| !self.is_fresh(cached, now))
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            if let Some(cached) = self.trees.remove(&key) {
                let floor = self
                    .revision_floors
                    .entry(key.clone())
                    .or_insert(RevisionFloor {
                        revision: cached.tree.snapshot.revision,
                        generation: cached.tree.snapshot.ui_generation,
                    });
                floor.revision = floor.revision.max(cached.tree.snapshot.revision);
            }
            self.last_touch.remove(&key);
        }
        Ok(())
    }

    fn is_fresh(&self, cached: &CachedTree, now: TimestampMs) -> bool {
        now >= cached.tree.snapshot.captured_at
            && now.0.saturating_sub(cached.tree.snapshot.captured_at.0)
                <= self.config.maximum_ttl_ms
    }

    fn evict_oldest_tree(&mut self) -> ObservationResult<()> {
        let key = self
            .trees
            .keys()
            .min_by_key(|key| {
                self.last_touch
                    .get(*key)
                    .copied()
                    .unwrap_or_else(|| self.trees.get(*key).expect("key exists").cached_at)
            })
            .cloned()
            .ok_or(ObservationError::InvalidRequest)?;
        if let Some(cached) = self.trees.remove(&key) {
            let floor = self
                .revision_floors
                .entry(key.clone())
                .or_insert(RevisionFloor {
                    revision: cached.tree.snapshot.revision,
                    generation: cached.tree.snapshot.ui_generation,
                });
            floor.revision = floor.revision.max(cached.tree.snapshot.revision);
        }
        self.last_touch.remove(&key);
        Ok(())
    }

    fn evict_oldest_scope(&mut self) -> ObservationResult<()> {
        let oldest = self
            .trees
            .keys()
            .map(|key| {
                let cached_at = self.trees.get(key).expect("key exists").cached_at;
                let touched_at = self.last_touch.get(key).copied().unwrap_or(cached_at);
                (key.0.clone(), touched_at)
            })
            .min_by_key(|(_, touched_at)| *touched_at)
            .map(|(scope, _)| scope)
            .ok_or(ObservationError::InvalidRequest)?;
        let keys: Vec<_> = self
            .trees
            .keys()
            .filter(|key| key.0 == oldest)
            .cloned()
            .collect();
        for key in keys {
            if let Some(cached) = self.trees.remove(&key) {
                let floor = self.revision_floors.entry(key).or_insert(RevisionFloor {
                    revision: cached.tree.snapshot.revision,
                    generation: cached.tree.snapshot.ui_generation,
                });
                floor.revision = floor.revision.max(cached.tree.snapshot.revision);
            }
        }
        self.last_touch.retain(|key, _| key.0 != oldest);
        self.revision_floors.retain(|key, _| key.0 != oldest);
        Ok(())
    }
}

fn ensure_identity_continuity(
    previous: &ScopedUiTree,
    next: &ScopedUiTree,
) -> ObservationResult<()> {
    for old in &previous.elements {
        if let Some(new) = next.element(&old.stable_id)
            && (old.role != new.role || old.provenance.source != new.provenance.source)
        {
            return Err(ObservationError::IdentityConflict);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::phase1::{
        capability::{EvidenceKind, Sha256},
        identity::{DeviceId, EvidenceId, FenceEpoch, NodeId, SessionId, TransformGeneration},
        observation::{TreeInvalidationReason, UiNodeSummary},
        version::SchemaVersion,
    };

    const NOW: TimestampMs = TimestampMs(1_000);
    const SPECS: &[(&str, Option<&str>, &str)] = &[
        ("root", None, "window"),
        ("child-a", Some("root"), "button"),
        ("child-b", Some("root"), "list"),
    ];

    fn scope() -> ObservationScope {
        ObservationScope {
            authority_scope: "authority-tree".into(),
            target_id: "target-tree".into(),
            device_id: DeviceId::new("device-tree").unwrap(),
            session_id: SessionId::new("session-tree").unwrap(),
            fence_epoch: FenceEpoch::new(1),
        }
    }

    fn evidence() -> EvidenceReference {
        EvidenceReference {
            evidence_id: EvidenceId::new("evidence-tree").unwrap(),
            kind: EvidenceKind::MockContract,
            source: "mgo-observation-tree-tests".into(),
            source_version: "1".into(),
            observed_at: NOW,
            hash: Sha256::from_bytes([3; 32]),
            interpretation: "deterministic mock UI tree".into(),
        }
    }

    fn parts(
        scope: ObservationScope,
        tree_id: &str,
        revision: u64,
        generation: u64,
        specs: &[(&str, Option<&str>, &str)],
    ) -> (ObservationScope, UiTreeSnapshot, Vec<StableUiElement>) {
        let nodes = specs
            .iter()
            .map(|(stable_id, parent, role)| UiNodeSummary {
                node_id: NodeId::new(*stable_id).unwrap(),
                parent_id: (*parent).map(|parent| NodeId::new(parent).unwrap()),
                bounds: None,
                role: (*role).into(),
                enabled: true,
                visible: true,
                focused: false,
                text_redacted: true,
            })
            .collect();
        let elements = specs
            .iter()
            .map(|(stable_id, parent, role)| StableUiElement {
                stable_id: StableElementId::new(*stable_id).unwrap(),
                node_id: NodeId::new(*stable_id).unwrap(),
                parent_stable_id: (*parent).map(|parent| StableElementId::new(parent).unwrap()),
                role: (*role).into(),
                bounds: None,
                provenance: ElementProvenance {
                    source: ObservationSource::Mock,
                    evidence: evidence(),
                    identity_confidence: IdentityConfidence::Verified,
                },
            })
            .collect();
        let snapshot = UiTreeSnapshot {
            schema_version: SchemaVersion::UI_TREE_V1,
            tree_id: TreeId::new(tree_id).unwrap(),
            device_id: scope.device_id.clone(),
            session_id: scope.session_id.clone(),
            ui_generation: UiGeneration::new(generation),
            revision: UiRevision::new(revision),
            captured_at: NOW,
            transform_generation: TransformGeneration::new(1),
            nodes,
        };
        (scope, snapshot, elements)
    }

    fn make_tree_in(
        scope: ObservationScope,
        tree_id: &str,
        revision: u64,
        generation: u64,
        specs: &[(&str, Option<&str>, &str)],
    ) -> ScopedUiTree {
        let (scope, snapshot, elements) = parts(scope, tree_id, revision, generation, specs);
        ScopedUiTree::new(scope, snapshot, elements).unwrap()
    }

    fn make_tree(
        revision: u64,
        generation: u64,
        specs: &[(&str, Option<&str>, &str)],
    ) -> ScopedUiTree {
        make_tree_in(scope(), "tree-1", revision, generation, specs)
    }

    fn tree_id() -> TreeId {
        TreeId::new("tree-1").unwrap()
    }

    fn cache_config(ttl: u64, snapshots: u32, scopes: u32) -> UiTreeCacheConfig {
        UiTreeCacheConfig {
            maximum_ttl_ms: ttl,
            maximum_snapshots: snapshots,
            maximum_invalidations: 4,
            maximum_scopes: scopes,
            maximum_history_bytes: 4_096,
        }
    }

    #[test]
    fn scoped_tree_builds_expected_structure_and_order() {
        let tree = make_tree(1, 1, SPECS);
        assert_eq!(tree.elements.len(), 3);
        assert_eq!(tree.elements[0].stable_id.as_str(), "root");
        assert!(tree.elements[0].parent_stable_id.is_none());
        assert_eq!(tree.elements[1].stable_id.as_str(), "child-a");
        assert_eq!(
            tree.elements[1]
                .parent_stable_id
                .as_ref()
                .map(StableElementId::as_str),
            Some("root")
        );
        assert_eq!(tree.elements[2].stable_id.as_str(), "child-b");

        let node_id = NodeId::new("child-a").unwrap();
        let reference = tree.reference(&node_id, TimestampMs(2_000)).unwrap();
        assert_eq!(reference.reference.node_id, node_id);
        assert_eq!(reference.reference.device_id, tree.snapshot.device_id);
        assert_eq!(reference.reference.session_id, tree.snapshot.session_id);
        assert_eq!(reference.reference.tree_id, tree.snapshot.tree_id);
        assert_eq!(reference.reference.revision, UiRevision::new(1));
        assert_eq!(reference.reference.expires_at, TimestampMs(2_000));
        assert_eq!(reference.stable_element_id.as_str(), "child-a");
        assert_eq!(reference.scope, tree.scope);
        assert_eq!(reference.provenance, tree.elements[1].provenance);

        assert!(
            tree.element(&StableElementId::new("root").unwrap())
                .is_some()
        );
        assert_eq!(
            tree.reference(&NodeId::new("missing").unwrap(), TimestampMs(2_000))
                .unwrap_err(),
            ObservationError::Stale
        );
    }

    #[test]
    fn scoped_tree_rejects_cyclic_or_malformed_parents() {
        let base_scope = scope();

        let cycle = &[("root", Some("root"), "window")];
        let (cycle_scope, cycle_snapshot, cycle_elements) =
            parts(base_scope.clone(), "tree-1", 1, 1, cycle);
        assert_eq!(
            ScopedUiTree::new(cycle_scope, cycle_snapshot, cycle_elements).unwrap_err(),
            ObservationError::InvalidRequest
        );

        let dangling = &[
            ("root", None, "window"),
            ("child", Some("absent"), "button"),
        ];
        let (dangling_scope, dangling_snapshot, dangling_elements) =
            parts(base_scope.clone(), "tree-1", 1, 1, dangling);
        assert_eq!(
            ScopedUiTree::new(dangling_scope, dangling_snapshot, dangling_elements).unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut tree = make_tree(1, 1, SPECS);
        tree.elements[1].parent_stable_id = None;
        assert_eq!(
            ScopedUiTree::new(
                tree.scope.clone(),
                tree.snapshot.clone(),
                tree.elements.clone(),
            )
            .unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut tree = make_tree(1, 1, SPECS);
        tree.elements.pop();
        assert_eq!(
            ScopedUiTree::new(
                tree.scope.clone(),
                tree.snapshot.clone(),
                tree.elements.clone(),
            )
            .unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut tree = make_tree(1, 1, SPECS);
        tree.elements[1].role = "checkbox".into();
        assert_eq!(
            ScopedUiTree::new(
                tree.scope.clone(),
                tree.snapshot.clone(),
                tree.elements.clone(),
            )
            .unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut tree = make_tree(1, 1, SPECS);
        tree.elements[1].bounds = Some(DeviceBounds {
            x: 0,
            y: 0,
            width: 10,
            height: 10,
        });
        assert_eq!(
            ScopedUiTree::new(
                tree.scope.clone(),
                tree.snapshot.clone(),
                tree.elements.clone(),
            )
            .unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut tree = make_tree(1, 1, SPECS);
        tree.elements[1].stable_id = tree.elements[0].stable_id.clone();
        assert_eq!(
            ScopedUiTree::new(
                tree.scope.clone(),
                tree.snapshot.clone(),
                tree.elements.clone(),
            )
            .unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut tree = make_tree(1, 1, SPECS);
        tree.elements[1].provenance.identity_confidence = IdentityConfidence::Uncertain;
        assert_eq!(
            ScopedUiTree::new(
                tree.scope.clone(),
                tree.snapshot.clone(),
                tree.elements.clone(),
            )
            .unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut tree = make_tree(1, 1, SPECS);
        tree.snapshot.nodes[1].text_redacted = false;
        assert_eq!(
            ScopedUiTree::new(
                tree.scope.clone(),
                tree.snapshot.clone(),
                tree.elements.clone(),
            )
            .unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut tree = make_tree(1, 1, SPECS);
        tree.snapshot.device_id = DeviceId::new("device-other").unwrap();
        assert_eq!(
            ScopedUiTree::new(
                tree.scope.clone(),
                tree.snapshot.clone(),
                tree.elements.clone(),
            )
            .unwrap_err(),
            ObservationError::ScopeMismatch
        );

        let mut bad_scope = scope();
        bad_scope.authority_scope = String::new();
        let tree = make_tree(1, 1, SPECS);
        assert_eq!(
            ScopedUiTree::new(bad_scope, tree.snapshot, tree.elements).unwrap_err(),
            ObservationError::InvalidRequest
        );
    }

    #[test]
    fn stable_element_identity_is_stable_and_the_identifier_is_bounded() {
        assert!(StableElementId::new("tree:node-1_v2.3-x").is_ok());
        let long = "a".repeat(129);
        for invalid in ["", "has space", long.as_str()] {
            assert_eq!(
                StableElementId::new(invalid).unwrap_err(),
                ObservationError::InvalidRequest
            );
        }

        let first = StableElementId::new("node-1").unwrap();
        let second = StableElementId::new("node-1").unwrap();
        assert_eq!(first, second);
        let mut identity_set = std::collections::BTreeSet::new();
        identity_set.insert(first);
        identity_set.insert(second);
        assert_eq!(identity_set.len(), 1);
        assert_ne!(
            StableElementId::new("node-1").unwrap(),
            StableElementId::new("node-2").unwrap()
        );
    }

    #[test]
    fn ui_tree_cache_rejects_stale_revisions_and_honours_ttl() {
        let mut cache = UiTreeCache::with_config(cache_config(100, 4, 4));
        let tree = make_tree(1, 1, SPECS);
        cache.insert(tree.clone(), NOW).unwrap();
        assert_eq!(cache.latest(&scope(), &tree_id(), NOW).unwrap(), &tree);

        cache.insert(tree.clone(), NOW).unwrap();
        assert_eq!(cache.latest(&scope(), &tree_id(), NOW).unwrap(), &tree);

        // The accepted revision is also the revision floor: an older or
        // equal-revision tree with different content is refused as invalidated.
        assert_eq!(
            cache.insert(make_tree(0, 1, SPECS), NOW).unwrap_err(),
            ObservationError::TreeInvalidated
        );
        assert_eq!(
            cache
                .insert(make_tree(1, 1, &[("root", None, "window")]), NOW)
                .unwrap_err(),
            ObservationError::TreeInvalidated
        );

        assert_eq!(
            cache
                .latest(&scope(), &tree_id(), TimestampMs(NOW.0 + 100))
                .unwrap(),
            &tree
        );
        assert_eq!(
            cache
                .latest(&scope(), &tree_id(), TimestampMs(NOW.0 + 101))
                .unwrap_err(),
            ObservationError::Stale
        );
        assert!(
            cache
                .latest(&scope(), &tree_id(), TimestampMs(NOW.0 + 100))
                .is_ok()
        );
    }

    #[test]
    fn ui_tree_cache_applies_invalidation_floors_and_bounded_history() {
        let mut cache = UiTreeCache::with_config(cache_config(30_000, 4, 4));
        cache.insert(make_tree(2, 1, SPECS), NOW).unwrap();

        let event = TreeInvalidated {
            tree_id: tree_id(),
            device_id: scope().device_id.clone(),
            session_id: scope().session_id.clone(),
            invalidated_revision: UiRevision::new(2),
            reason: TreeInvalidationReason::Navigation,
            invalidated_at: NOW,
            replacement_revision: None,
        };
        assert_eq!(cache.invalidate(&event, NOW).unwrap(), 1);
        assert_eq!(
            cache.latest(&scope(), &tree_id(), NOW).unwrap_err(),
            ObservationError::Stale
        );
        assert_eq!(cache.invalidations().count(), 1);

        assert_eq!(
            cache.insert(make_tree(2, 1, SPECS), NOW).unwrap_err(),
            ObservationError::TreeInvalidated
        );
        cache.insert(make_tree(3, 1, SPECS), NOW).unwrap();
        assert_eq!(
            cache
                .latest(&scope(), &tree_id(), NOW)
                .unwrap()
                .snapshot
                .revision,
            UiRevision::new(3)
        );

        let bad_event = TreeInvalidated {
            invalidated_revision: UiRevision::new(3),
            replacement_revision: Some(UiRevision::new(3)),
            ..event.clone()
        };
        assert_eq!(
            cache.invalidate(&bad_event, NOW).unwrap_err(),
            ObservationError::InvalidRequest
        );

        let early_event = TreeInvalidated {
            invalidated_at: TimestampMs(NOW.0 + 10),
            ..event.clone()
        };
        assert_eq!(
            cache.invalidate(&early_event, NOW).unwrap_err(),
            ObservationError::InvalidRequest
        );

        for revision in 10..16 {
            let next_event = TreeInvalidated {
                invalidated_revision: UiRevision::new(revision),
                ..event.clone()
            };
            cache.invalidate(&next_event, NOW).unwrap();
        }
        assert_eq!(cache.invalidations().count(), 4);
    }

    #[test]
    fn ui_tree_cache_evicts_oldest_snapshots_and_scopes() {
        let mut snapshots = UiTreeCache::with_config(cache_config(30_000, 1, 4));
        let first = make_tree_in(scope(), "tree-a", 1, 1, SPECS);
        snapshots.insert(first, NOW).unwrap();
        let second = make_tree_in(scope(), "tree-b", 1, 1, SPECS);
        snapshots
            .insert(second.clone(), TimestampMs(NOW.0 + 1))
            .unwrap();
        assert_eq!(
            snapshots
                .latest(
                    &scope(),
                    &TreeId::new("tree-a").unwrap(),
                    TimestampMs(NOW.0 + 1),
                )
                .unwrap_err(),
            ObservationError::Stale
        );
        assert_eq!(
            snapshots
                .latest(
                    &scope(),
                    &TreeId::new("tree-b").unwrap(),
                    TimestampMs(NOW.0 + 1),
                )
                .unwrap(),
            &second
        );

        let mut scopes = UiTreeCache::with_config(cache_config(30_000, 4, 1));
        let first_scope = scope();
        let mut second_scope = scope();
        second_scope.target_id = "target-2".into();
        scopes
            .insert(
                make_tree_in(first_scope.clone(), "tree-1", 1, 1, SPECS),
                NOW,
            )
            .unwrap();
        scopes
            .insert(
                make_tree_in(second_scope.clone(), "tree-1", 1, 1, SPECS),
                TimestampMs(NOW.0 + 1),
            )
            .unwrap();
        assert_eq!(
            scopes.latest(&first_scope, &tree_id(), NOW).unwrap_err(),
            ObservationError::Stale
        );
        assert_eq!(
            scopes
                .latest(&second_scope, &tree_id(), TimestampMs(NOW.0 + 1))
                .unwrap()
                .scope,
            second_scope
        );
    }

    #[test]
    fn ui_tree_cache_resolves_only_the_exact_scope_revision_and_provenance() {
        let mut cache = UiTreeCache::with_config(cache_config(30_000, 4, 4));
        let tree = make_tree(1, 1, SPECS);
        cache.insert(tree.clone(), NOW).unwrap();

        let reference = tree
            .reference(&NodeId::new("child-a").unwrap(), TimestampMs(5_000))
            .unwrap();
        let resolved = cache.resolve(&reference, UiRevision::new(1), NOW).unwrap();
        assert_eq!(resolved.element.stable_id.as_str(), "child-a");
        assert_eq!(resolved.tree, &tree);

        assert_eq!(
            cache
                .resolve(&reference, UiRevision::new(2), NOW)
                .unwrap_err(),
            ObservationError::Stale
        );
        assert_eq!(
            cache
                .resolve(&reference, UiRevision::new(1), TimestampMs(5_000))
                .unwrap_err(),
            ObservationError::Stale
        );

        let mut wrong_element = reference.clone();
        wrong_element.stable_element_id = StableElementId::new("root").unwrap();
        assert_eq!(
            cache
                .resolve(&wrong_element, UiRevision::new(1), NOW)
                .unwrap_err(),
            ObservationError::Stale
        );

        let mut wrong_provenance = reference.clone();
        wrong_provenance.provenance.identity_confidence = IdentityConfidence::Provisional;
        assert_eq!(
            cache
                .resolve(&wrong_provenance, UiRevision::new(1), NOW)
                .unwrap_err(),
            ObservationError::Stale
        );

        let mut wrong_scope = reference.clone();
        wrong_scope.scope.target_id = "other-target".into();
        assert_eq!(
            cache
                .resolve(&wrong_scope, UiRevision::new(1), NOW)
                .unwrap_err(),
            ObservationError::Stale
        );
    }

    #[test]
    fn ui_tree_cache_rejects_conflicting_stable_identity_across_revisions() {
        let mut cache = UiTreeCache::with_config(cache_config(30_000, 4, 4));
        cache.insert(make_tree(1, 1, SPECS), NOW).unwrap();

        let renamed_role = make_tree(
            2,
            1,
            &[
                ("root", None, "link"),
                ("child-a", Some("root"), "button"),
                ("child-b", Some("root"), "list"),
            ],
        );
        assert_eq!(
            cache.insert(renamed_role, NOW).unwrap_err(),
            ObservationError::IdentityConflict
        );
    }

    #[test]
    fn ui_tree_cache_config_is_fail_closed() {
        UiTreeCacheConfig::default().validate().unwrap();
        let invalid_configs = [
            UiTreeCacheConfig {
                maximum_ttl_ms: 0,
                ..UiTreeCacheConfig::default()
            },
            UiTreeCacheConfig {
                maximum_snapshots: 0,
                ..UiTreeCacheConfig::default()
            },
            UiTreeCacheConfig {
                maximum_invalidations: 0,
                ..UiTreeCacheConfig::default()
            },
            UiTreeCacheConfig {
                maximum_scopes: 0,
                ..UiTreeCacheConfig::default()
            },
            UiTreeCacheConfig {
                maximum_history_bytes: 0,
                ..UiTreeCacheConfig::default()
            },
        ];
        for invalid in invalid_configs {
            assert_eq!(
                invalid.validate().unwrap_err(),
                ObservationError::InvalidRequest
            );
        }

        let mut cache = UiTreeCache::with_config(UiTreeCacheConfig {
            maximum_snapshots: 0,
            ..UiTreeCacheConfig::default()
        });
        assert_eq!(
            cache.insert(make_tree(1, 1, SPECS), NOW).unwrap_err(),
            ObservationError::InvalidRequest
        );
        assert_eq!(cache.config().maximum_snapshots, 0);

        let default_cache = UiTreeCache::default();
        assert_eq!(default_cache.config(), UiTreeCacheConfig::default());
        assert_eq!(default_cache.cache_policy(), &UiTreeCachePolicy::default());
        assert!(!default_cache.cache_policy().persist_node_text);
    }

    #[test]
    fn ui_tree_cache_prune_expires_snapshots() {
        let mut cache = UiTreeCache::with_config(cache_config(100, 4, 4));
        cache.insert(make_tree(1, 1, SPECS), NOW).unwrap();
        cache.prune(TimestampMs(NOW.0 + 101)).unwrap();
        assert_eq!(
            cache.latest(&scope(), &tree_id(), NOW).unwrap_err(),
            ObservationError::Stale
        );
    }
}
