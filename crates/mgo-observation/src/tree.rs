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
