use crate::NodeId;
use crate::invite::{InviteError, MembershipToken, PeerEntry};
use crate::peer_access::quota::{QuotaLedger, QuotaRuntime, UnknownUsageCharge};
use crate::peer_access::{
    AccessDefaults, GrantSource, GrantStore, GrantStoreError, PeerGrant, PeerGrantKey,
    PeerGrantState, PolicyChange, PolicyEffect,
};
use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;
use uuid::Uuid;

const STATE_VERSION: u32 = 2;
type SharedMeshState = Arc<RwLock<MeshStateStore>>;
type MeshStateOwners = BTreeMap<PathBuf, Weak<RwLock<MeshStateStore>>>;
static OWNERS: LazyLock<Mutex<MeshStateOwners>> = LazyLock::new(Mutex::default);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshState {
    pub version: u32,
    pub meshes: BTreeMap<String, MeshStateEntry>,
    #[serde(default)]
    peer_access: PeerAccessState,
    /// Peers this node has reached over the LAN transport. No mesh's
    /// membership can vouch that such a peer belongs only to that mesh, so a
    /// leave never forgets their sharing.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    lan_peers: BTreeSet<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct PeerAccessState {
    #[serde(default)]
    grants: BTreeMap<String, BTreeMap<String, PeerGrantState>>,
    /// Rows kept only for their revision and quotas. Their grant follows the
    /// host defaults, like a peer without a row.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    inherited: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    pub(crate) quotas: QuotaLedger,
}

impl PeerAccessState {
    /// The stored row, which is not the effective grant unless it is explicit.
    pub(crate) fn grant(&self, key: &PeerGrantKey) -> PeerGrantState {
        self.grants
            .get(&key.host.as_str())
            .and_then(|peers| peers.get(&key.peer.as_str()))
            .cloned()
            .unwrap_or_default()
    }

    /// Whether the owner saved a grant that replaces the host defaults.
    pub(crate) fn is_explicit(&self, key: &PeerGrantKey) -> bool {
        let (host, peer) = (key.host.as_str(), key.peer.as_str());
        self.grants
            .get(&host)
            .is_some_and(|peers| peers.contains_key(&peer))
            && !self
                .inherited
                .get(&host)
                .is_some_and(|peers| peers.contains(&peer))
    }

    /// The grant in effect: the saved grant, or the current host defaults.
    pub(crate) fn effective(
        &self,
        defaults: &AccessDefaults,
        key: &PeerGrantKey,
    ) -> PeerGrantState {
        let row = self.grant(key);
        if self.is_explicit(key) {
            return row;
        }
        PeerGrantState {
            revision: row.revision,
            grant: defaults.resolve(key).0,
        }
    }

    pub(crate) fn source(&self, defaults: &AccessDefaults, key: &PeerGrantKey) -> GrantSource {
        if self.is_explicit(key) {
            GrantSource::Explicit
        } else {
            defaults.resolve(key).1
        }
    }

    /// Save an explicit grant.
    pub(crate) fn put_grant(&mut self, key: &PeerGrantKey, state: PeerGrantState) {
        self.put_row(key, state, true);
    }

    /// Save a row. A non-explicit row stores No access and follows the defaults.
    pub(crate) fn put_row(
        &mut self,
        key: &PeerGrantKey,
        mut state: PeerGrantState,
        explicit: bool,
    ) {
        let (host, peer) = (key.host.as_str(), key.peer.as_str());
        if explicit {
            if let Some(peers) = self.inherited.get_mut(&host) {
                peers.remove(&peer);
                if peers.is_empty() {
                    self.inherited.remove(&host);
                }
            }
        } else {
            state.grant = PeerGrant::None;
            self.inherited
                .entry(host.clone())
                .or_default()
                .insert(peer.clone());
        }
        self.grants.entry(host).or_default().insert(peer, state);
    }

    /// Remove the row of `key`, saved or inherited. Its quota ledger stays:
    /// slots are never removed, and an inactive quota is not reported.
    pub(crate) fn remove_row(&mut self, key: &PeerGrantKey) -> bool {
        let (host, peer) = (key.host.as_str(), key.peer.as_str());
        if let Some(peers) = self.inherited.get_mut(&host) {
            peers.remove(&peer);
            if peers.is_empty() {
                self.inherited.remove(&host);
            }
        }
        let Some(peers) = self.grants.get_mut(&host) else {
            return false;
        };
        let removed = peers.remove(&peer).is_some();
        if peers.is_empty() {
            self.grants.remove(&host);
        }
        removed
    }
}

impl Default for MeshState {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            meshes: BTreeMap::new(),
            peer_access: PeerAccessState::default(),
            lan_peers: BTreeSet::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MeshStateEntry {
    pub mesh_id: String,
    pub name: Option<String>,
    pub role: MeshLocalRole,
    pub status: MeshStatus,
    pub membership_token: Option<MembershipToken>,
    pub admitted_peers: BTreeMap<String, MembershipToken>,
    pub known_peers: BTreeMap<String, PeerEntry>,
    /// The peers seen in this mesh itself: named at admission or routed in
    /// its scope. Older state lacks it, and its `known_peers` may hold LAN
    /// peers and members of other meshes, so only these (with the admitted
    /// peers and the inviter) count as members when sharing is forgotten.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub member_peers: BTreeSet<String>,
    /// A left mesh whose members' saved sharing is still to be forgotten:
    /// saved with the leave, cleared once forgotten or by a rejoin, and
    /// retried when the agent starts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forget_pending: bool,
    pub invite_ids: Vec<String>,
    pub created_at: u64,
    pub updated_at: u64,
    pub last_connected: Option<u64>,
}

/// An admission the inviter accepted whose membership could not be saved:
/// kept in memory so a retry saves it without spending the invite again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAdmission {
    pub token: MembershipToken,
    pub name: Option<String>,
    pub known_peers: Vec<PeerEntry>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MeshLocalRole {
    Host,
    Member,
    Both,
}

impl MeshLocalRole {
    pub fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Both, _) | (_, Self::Both) => Self::Both,
            (Self::Host, Self::Member) | (Self::Member, Self::Host) => Self::Both,
            (left, _) => left,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MeshStatus {
    Active,
    Left,
    Revoked,
}

pub struct MeshStateStore {
    /// `None` for a store that lives only in memory.
    path: Option<PathBuf>,
    state: MeshState,
    quota_runtime: QuotaRuntime,
    changes: broadcast::Sender<PolicyChange>,
    peer_changes: Mutex<HashMap<PeerGrantKey, broadcast::Sender<PolicyChange>>>,
    usage_changes: broadcast::Sender<PeerGrantKey>,
    /// Accepted admissions whose save failed, by mesh ID (never saved).
    pending_admissions: HashMap<String, PendingAdmission>,
    /// A LAN peer is held in memory but its save failed; the next save of
    /// anything writes it (see [`Self::record_lan_peer`]).
    lan_peers_unsaved: std::sync::atomic::AtomicBool,
}

impl MeshStateStore {
    /// A store without a file. It starts empty, is not entered in the process-wide
    /// owner map (each call is its own owner), and saving does nothing.
    pub fn in_memory() -> SharedMeshState {
        Arc::new(RwLock::new(Self::new_with(MeshState::default(), None)))
    }

    fn new_with(state: MeshState, path: Option<PathBuf>) -> Self {
        Self {
            path,
            state,
            quota_runtime: QuotaRuntime::default(),
            changes: broadcast::channel(64).0,
            peer_changes: Mutex::default(),
            usage_changes: broadcast::channel(64).0,
            pending_admissions: HashMap::new(),
            lan_peers_unsaved: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Open the process-wide owner shared by membership and access writers.
    pub fn shared(path: &Path) -> Result<SharedMeshState, InviteError> {
        let result = (|| {
            let parent = state_parent(path);
            std::fs::create_dir_all(parent)?;
            match path.canonicalize() {
                Ok(canonical) => Ok(canonical),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let name = path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
                    Ok(parent.canonicalize()?.join(name))
                }
                Err(e) => Err(e),
            }
        })();
        let path = result.map_err(|e| {
            InviteError::StoreError(format!("failed to resolve {}: {e}", path.display()))
        })?;
        let mut owners = OWNERS.lock();
        if let Some(owner) = owners.get(&path).and_then(Weak::upgrade) {
            return Ok(owner);
        }
        owners.retain(|_, owner| owner.strong_count() != 0);
        let owner = Arc::new(RwLock::new(Self::load_or_create(&path)?));
        owners.insert(path, Arc::downgrade(&owner));
        Ok(owner)
    }

    pub(crate) fn load_or_create(path: &Path) -> Result<Self, InviteError> {
        let (mut state, initialize) = match std::fs::read(path) {
            Ok(data) => {
                let state: MeshState = serde_json::from_slice(&data).map_err(|e| {
                    InviteError::StoreError(format!("failed to parse {}: {e}", path.display()))
                })?;
                match state.version {
                    1 => (state, true),
                    STATE_VERSION => (state, false),
                    version => {
                        return Err(InviteError::StoreError(format!(
                            "unsupported mesh state version {version}"
                        )));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (MeshState::default(), true),
            Err(e) => {
                return Err(InviteError::StoreError(format!(
                    "failed to read {}: {e}",
                    path.display()
                )));
            }
        };
        if initialize {
            state.version = STATE_VERSION;
            state.peer_access = PeerAccessState::default();
        }
        let store = Self::new_with(state, Some(path.to_path_buf()));
        if initialize {
            store.save()?;
        }
        Ok(store)
    }

    /// The active mesh IDs saved at `path`, read without opening the store: the
    /// file is not created, migrated or written, and no owner is registered.
    /// A missing file has no meshes.
    pub fn peek_active_mesh_ids(path: &Path) -> Result<Vec<String>, InviteError> {
        let data = match std::fs::read(path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(InviteError::StoreError(format!(
                    "failed to read {}: {e}",
                    path.display()
                )));
            }
        };
        let state: MeshState = serde_json::from_slice(&data).map_err(|e| {
            InviteError::StoreError(format!("failed to parse {}: {e}", path.display()))
        })?;
        Ok(state
            .meshes
            .into_values()
            .filter(|entry| entry.status == MeshStatus::Active)
            .map(|entry| entry.mesh_id)
            .collect())
    }

    pub fn active_mesh_ids(&self) -> Vec<String> {
        self.state
            .meshes
            .values()
            .filter(|entry| entry.status == MeshStatus::Active)
            .map(|entry| entry.mesh_id.clone())
            .collect()
    }

    pub fn get(&self, mesh_id: &str) -> Option<&MeshStateEntry> {
        self.state.meshes.get(mesh_id)
    }

    pub fn all(&self) -> impl Iterator<Item = (&str, &MeshStateEntry)> {
        self.state
            .meshes
            .iter()
            .map(|(mesh_id, entry)| (mesh_id.as_str(), entry))
    }

    pub fn upsert_hosted_mesh(
        &mut self,
        mesh_id: String,
        name: Option<String>,
        invite_id: Option<String>,
    ) -> Result<(), InviteError> {
        let now = now_secs();
        let entry = self
            .state
            .meshes
            .entry(mesh_id.clone())
            .or_insert_with(|| MeshStateEntry {
                mesh_id: mesh_id.clone(),
                name: name.clone(),
                role: MeshLocalRole::Host,
                status: MeshStatus::Active,
                membership_token: None,
                admitted_peers: BTreeMap::new(),
                known_peers: BTreeMap::new(),
                member_peers: BTreeSet::new(),
                forget_pending: false,
                invite_ids: Vec::new(),
                created_at: now,
                updated_at: now,
                last_connected: None,
            });
        entry.role = entry.role.merge(MeshLocalRole::Host);
        entry.status = MeshStatus::Active;
        entry.updated_at = now;
        if entry.name.is_none() {
            entry.name = name;
        }
        if let Some(invite_id) = invite_id
            && !entry.invite_ids.contains(&invite_id)
        {
            entry.invite_ids.push(invite_id);
            entry.invite_ids.sort();
        }
        self.save()
    }

    /// Record admission to a mesh; `name` is the mesh name the invite carried
    /// (kept when the mesh already has one).
    ///
    /// When the save fails the membership stays as it was (not active), and
    /// the accepted admission is kept in memory ([`Self::pending_admission`])
    /// so a retry saves it without asking the inviter again.
    pub fn upsert_joined_mesh(
        &mut self,
        token: MembershipToken,
        name: Option<String>,
        known_peers: Vec<PeerEntry>,
    ) -> Result<(), InviteError> {
        let mesh_id = token.mesh_id.clone();
        let pending = PendingAdmission {
            token: token.clone(),
            name: name.clone(),
            known_peers: known_peers.clone(),
        };
        let result = self.write_joined_mesh(token, name, known_peers);
        match &result {
            Ok(()) => {
                self.pending_admissions.remove(&mesh_id);
            }
            Err(_) => {
                self.pending_admissions.insert(mesh_id, pending);
            }
        }
        result
    }

    /// The accepted admission to `mesh_id` whose save failed, if any.
    pub fn pending_admission(&self, mesh_id: &str) -> Option<&PendingAdmission> {
        self.pending_admissions.get(mesh_id)
    }

    /// Drop the accepted admission to `mesh_id` kept for a retry.
    pub fn discard_pending_admission(&mut self, mesh_id: &str) {
        self.pending_admissions.remove(mesh_id);
    }

    fn write_joined_mesh(
        &mut self,
        token: MembershipToken,
        name: Option<String>,
        known_peers: Vec<PeerEntry>,
    ) -> Result<(), InviteError> {
        let now = now_secs();
        let mesh_id = token.mesh_id.clone();
        let previous = self.state.meshes.get(&mesh_id).cloned();
        let entry = self
            .state
            .meshes
            .entry(mesh_id.clone())
            .or_insert_with(|| MeshStateEntry {
                mesh_id: mesh_id.clone(),
                name: None,
                role: MeshLocalRole::Member,
                status: MeshStatus::Active,
                membership_token: None,
                admitted_peers: BTreeMap::new(),
                known_peers: BTreeMap::new(),
                member_peers: BTreeSet::new(),
                forget_pending: false,
                invite_ids: Vec::new(),
                created_at: now,
                updated_at: now,
                last_connected: Some(now),
            });
        entry.role = entry.role.merge(MeshLocalRole::Member);
        entry.status = MeshStatus::Active;
        entry.forget_pending = false;
        if entry.name.is_none() {
            entry.name = name;
        }
        entry.membership_token = Some(token);
        entry.last_connected = Some(now);
        entry.updated_at = now;
        for peer in known_peers {
            entry.member_peers.insert(peer.peer_id.clone());
            entry.known_peers.insert(peer.peer_id.clone(), peer);
        }
        self.save_or_restore(&mesh_id, previous)
    }

    /// Save, or put `mesh_id`'s entry back as it was (`previous`, `None` for
    /// none) so memory never holds a membership the file does not.
    fn save_or_restore(
        &mut self,
        mesh_id: &str,
        previous: Option<MeshStateEntry>,
    ) -> Result<(), InviteError> {
        let result = self.save();
        if result.is_err() {
            match previous {
                Some(entry) => {
                    self.state.meshes.insert(mesh_id.to_string(), entry);
                }
                None => {
                    self.state.meshes.remove(mesh_id);
                }
            }
        }
        result
    }

    pub fn add_admitted_peer(
        &mut self,
        mesh_id: &str,
        token: MembershipToken,
    ) -> Result<(), InviteError> {
        let now = now_secs();
        let entry = self
            .state
            .meshes
            .entry(mesh_id.to_string())
            .or_insert_with(|| MeshStateEntry {
                mesh_id: mesh_id.to_string(),
                name: None,
                role: MeshLocalRole::Host,
                status: MeshStatus::Active,
                membership_token: None,
                admitted_peers: BTreeMap::new(),
                known_peers: BTreeMap::new(),
                member_peers: BTreeSet::new(),
                forget_pending: false,
                invite_ids: Vec::new(),
                created_at: now,
                updated_at: now,
                last_connected: None,
            });
        entry.role = entry.role.merge(MeshLocalRole::Host);
        entry.status = MeshStatus::Active;
        entry.updated_at = now;
        entry.admitted_peers.insert(token.peer_id.clone(), token);
        self.save()
    }

    pub fn update_known_peers(
        &mut self,
        mesh_id: &str,
        peers: Vec<PeerEntry>,
    ) -> Result<(), InviteError> {
        let Some(entry) = self.state.meshes.get_mut(mesh_id) else {
            return Ok(());
        };
        let previous = Some(entry.clone());
        entry.known_peers = peers
            .into_iter()
            .map(|peer| (peer.peer_id.clone(), peer))
            .collect();
        entry.updated_at = now_secs();
        entry.last_connected = Some(now_secs());
        self.save_or_restore(mesh_id, previous)
    }

    /// Add `peers`, seen in `mesh_id` itself (named by its inviter or routed
    /// in its scope), to its known peers and record them as its members.
    /// Peers known before stay, so offline members remain reconnect targets.
    pub fn record_member_peers(
        &mut self,
        mesh_id: &str,
        peers: Vec<PeerEntry>,
    ) -> Result<(), InviteError> {
        // A left mesh records nothing more: its leave saved the members it
        // routed then, and a late observation must not change who a later
        // forgetting removes.
        let Some(entry) = self
            .state
            .meshes
            .get_mut(mesh_id)
            .filter(|entry| entry.status == MeshStatus::Active)
        else {
            return Ok(());
        };
        let previous = Some(entry.clone());
        for peer in peers {
            entry.member_peers.insert(peer.peer_id.clone());
            entry.known_peers.insert(peer.peer_id.clone(), peer);
        }
        entry.updated_at = now_secs();
        entry.last_connected = Some(now_secs());
        self.save_or_restore(mesh_id, previous)
    }

    /// Whether this node has ever reached `peer_id` over the LAN transport.
    pub fn is_lan_peer(&self, peer_id: &str) -> bool {
        self.state.lan_peers.contains(peer_id)
    }

    /// Record that this node reached `peer_id` over the LAN transport;
    /// `Ok(false)` when it was recorded and saved already.
    ///
    /// A LAN observation only ever protects a peer's sharing, so it is kept
    /// in memory even when its save fails, and that save is retried: by the
    /// next call for any LAN peer, by any other save (each writes the whole
    /// state), and before forgetting ([`Self::set_forget_pending`]).
    pub fn record_lan_peer(&mut self, peer_id: &str) -> Result<bool, InviteError> {
        use std::sync::atomic::Ordering;

        let added = self.state.lan_peers.insert(peer_id.to_string());
        if !added && !self.lan_peers_unsaved.load(Ordering::SeqCst) {
            return Ok(false);
        }
        self.lan_peers_unsaved.store(true, Ordering::SeqCst);
        self.save()?;
        Ok(added)
    }

    /// Whether [`Self::record_lan_peer`] has anything to do for `peer_id`:
    /// it is not recorded yet, or a LAN record still waits for its save.
    pub fn needs_lan_record(&self, peer_id: &str) -> bool {
        !self.is_lan_peer(peer_id)
            || self
                .lan_peers_unsaved
                .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn remove_known_peer(&mut self, mesh_id: &str, peer_id: &str) -> Result<bool, InviteError> {
        let Some(entry) = self.state.meshes.get_mut(mesh_id) else {
            return Ok(false);
        };
        let removed = entry.known_peers.remove(peer_id).is_some();
        entry.member_peers.remove(peer_id);
        if removed {
            entry.updated_at = now_secs();
            self.save()?;
        }
        Ok(removed)
    }

    pub fn known_peers_for_mesh(&self, mesh_id: &str) -> Vec<PeerEntry> {
        self.state
            .meshes
            .get(mesh_id)
            .map(|entry| entry.known_peers.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn reconnect_peers_for_mesh(&self, mesh_id: &str) -> Vec<PeerEntry> {
        self.state
            .meshes
            .get(mesh_id)
            .filter(|entry| entry.status == MeshStatus::Active)
            .map(|entry| {
                let mut peers: BTreeMap<String, PeerEntry> = entry.known_peers.clone();
                if matches!(entry.role, MeshLocalRole::Host | MeshLocalRole::Both) {
                    for (peer_id, token) in &entry.admitted_peers {
                        peers.entry(peer_id.clone()).or_insert_with(|| PeerEntry {
                            peer_id: token.peer_id.clone(),
                            addrs: vec![format!("/p2p/{}", token.peer_id)],
                        });
                    }
                }
                peers.into_values().collect()
            })
            .unwrap_or_default()
    }

    pub fn all_reconnect_peers(&self) -> Vec<(String, PeerEntry)> {
        let mut seen = BTreeSet::new();
        let mut peers = Vec::new();
        for (mesh_id, entry) in &self.state.meshes {
            if entry.status != MeshStatus::Active {
                continue;
            }
            for peer in self.reconnect_peers_for_mesh(mesh_id) {
                let key = (mesh_id.clone(), peer.peer_id.clone());
                if seen.insert(key.clone()) {
                    peers.push((key.0, peer));
                }
            }
        }
        peers
    }

    pub fn mark_left(&mut self, mesh_id: &str) -> Result<bool, InviteError> {
        self.mark_left_forgetting(mesh_id, false, Vec::new())
    }

    /// [`Self::mark_left`], saving in the same write whether the members'
    /// sharing is to be forgotten ([`MeshStateEntry::forget_pending`]) and
    /// the peers routed in the mesh at the leave, as confirmed members (after
    /// the leave nothing more is recorded for it).
    pub fn mark_left_forgetting(
        &mut self,
        mesh_id: &str,
        forget_peers: bool,
        routed_members: Vec<PeerEntry>,
    ) -> Result<bool, InviteError> {
        let Some(entry) = self.state.meshes.get_mut(mesh_id) else {
            return Ok(false);
        };
        let previous = Some(entry.clone());
        for peer in routed_members {
            entry.member_peers.insert(peer.peer_id.clone());
            entry.known_peers.insert(peer.peer_id.clone(), peer);
        }
        entry.status = MeshStatus::Left;
        entry.forget_pending = forget_peers;
        entry.updated_at = now_secs();
        // Keep memory and disk in step so the caller can retry.
        self.save_or_restore(mesh_id, previous)?;
        Ok(true)
    }

    /// Record whether the sharing of left mesh `mesh_id`'s members is still
    /// to be forgotten. Saves only on a change; an active mesh is never
    /// marked.
    ///
    /// Marking also saves a LAN record that still waits for its save, so a
    /// forgetting resumed after a restart still knows that peer.
    pub fn set_forget_pending(&mut self, mesh_id: &str, pending: bool) -> Result<(), InviteError> {
        let Some(entry) = self.state.meshes.get_mut(mesh_id) else {
            return Ok(());
        };
        let pending = pending && entry.status != MeshStatus::Active;
        if entry.forget_pending == pending {
            if pending
                && self
                    .lan_peers_unsaved
                    .load(std::sync::atomic::Ordering::SeqCst)
            {
                return self.save();
            }
            return Ok(());
        }
        let previous = Some(entry.clone());
        entry.forget_pending = pending;
        self.save_or_restore(mesh_id, previous)
    }

    /// Left meshes whose members' sharing is still to be forgotten.
    pub fn forget_pending_mesh_ids(&self) -> Vec<String> {
        self.state
            .meshes
            .values()
            .filter(|entry| entry.forget_pending && entry.status != MeshStatus::Active)
            .map(|entry| entry.mesh_id.clone())
            .collect()
    }

    /// Every peer this node knows through `mesh_id`: peers seen in it, peers
    /// it admitted as host, and the inviter that admitted this node.
    pub fn mesh_peer_ids(&self, mesh_id: &str) -> BTreeSet<String> {
        let Some(entry) = self.state.meshes.get(mesh_id) else {
            return BTreeSet::new();
        };
        let mut peers: BTreeSet<String> = entry.known_peers.keys().cloned().collect();
        peers.extend(entry.member_peers.iter().cloned());
        peers.extend(entry.admitted_peers.keys().cloned());
        if let Some(token) = &entry.membership_token {
            peers.insert(token.admitted_by.clone());
            // The token also names this node; it is no peer.
            peers.remove(&token.peer_id);
        }
        peers
    }

    /// The peers known to be members of `mesh_id` itself: those recorded as
    /// seen in it, the peers it admitted as host, and the inviter. Unlike
    /// [`Self::mesh_peer_ids`] this leaves out `known_peers` entries saved
    /// by older versions, which may be LAN peers or members of other meshes.
    pub fn member_peer_ids(&self, mesh_id: &str) -> BTreeSet<String> {
        let Some(entry) = self.state.meshes.get(mesh_id) else {
            return BTreeSet::new();
        };
        let mut peers = entry.member_peers.clone();
        peers.extend(entry.admitted_peers.keys().cloned());
        if let Some(token) = &entry.membership_token {
            peers.insert(token.admitted_by.clone());
            peers.remove(&token.peer_id);
        }
        peers
    }

    /// Confirmed members of `mesh_id` ([`Self::member_peer_ids`]) that no
    /// other active mesh lists (by any evidence, old entries included).
    pub fn peers_only_in(&self, mesh_id: &str) -> BTreeSet<String> {
        let mut peers = self.member_peer_ids(mesh_id);
        for other in self.active_mesh_ids() {
            if other != mesh_id {
                for peer in self.mesh_peer_ids(&other) {
                    peers.remove(&peer);
                }
            }
        }
        peers
    }

    /// Whether `peer_id` is known only through meshes this node left or was
    /// removed from: no active mesh lists it.
    pub fn is_left_mesh_peer(&self, peer_id: &str) -> bool {
        if self.is_lan_peer(peer_id) {
            return false;
        }
        let mut in_inactive = false;
        for entry in self.state.meshes.values() {
            if !self.mesh_peer_ids(&entry.mesh_id).contains(peer_id) {
                continue;
            }
            if entry.status == MeshStatus::Active {
                return false;
            }
            in_inactive = true;
        }
        in_inactive
    }

    /// Whether the saved sharing of `peer_id` may be forgotten after a leave:
    /// no active mesh lists it, and a mesh this node left confirms it as a
    /// member ([`Self::member_peer_ids`]). A peer only an older `known_peers`
    /// list names keeps its sharing, and so does a peer this node has reached
    /// over the LAN ([`Self::is_lan_peer`]): another node's member list may
    /// name it wrongly, and its LAN presence is not tied to any mesh.
    pub fn is_forgettable_left_mesh_peer(&self, peer_id: &str) -> bool {
        if self.is_lan_peer(peer_id) {
            return false;
        }
        let mut confirmed = false;
        for entry in self.state.meshes.values() {
            if entry.status == MeshStatus::Active {
                if self.mesh_peer_ids(&entry.mesh_id).contains(peer_id) {
                    return false;
                }
            } else if self.member_peer_ids(&entry.mesh_id).contains(peer_id) {
                confirmed = true;
            }
        }
        confirmed
    }

    pub fn mesh_ids_for_host(&self, host_peer_id: &str) -> Vec<String> {
        self.state
            .meshes
            .values()
            .filter(|entry| {
                entry.status == MeshStatus::Active
                    && matches!(entry.role, MeshLocalRole::Host | MeshLocalRole::Both)
                    && entry.mesh_id.starts_with(&format!("{host_peer_id}:"))
            })
            .map(|entry| entry.mesh_id.clone())
            .collect()
    }

    fn save(&self) -> Result<(), InviteError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let parent = state_parent(path);
            std::fs::create_dir_all(parent)?;
            let mut temp = tempfile::NamedTempFile::new_in(parent)?;
            serde_json::to_writer_pretty(&mut temp, &self.state)?;
            temp.as_file().sync_all()?;
            temp.persist(path)?;
            Ok(())
        })();
        if result.is_ok() {
            // The whole state was written, the LAN records with it.
            self.lan_peers_unsaved
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
        result
            .map_err(|e| InviteError::StoreError(format!("failed to save {}: {e}", path.display())))
    }

    fn publish_policy_change(&self, change: PolicyChange) {
        if let Some(sender) = self.peer_changes.lock().get(&change.key) {
            let _ = sender.send(change.clone());
        }
        let _ = self.changes.send(change);
    }

    fn save_access(&mut self, access: PeerAccessState) -> Result<(), GrantStoreError> {
        let before = std::mem::replace(&mut self.state.peer_access, access);
        if let Err(error) = self.save() {
            self.state.peer_access = before;
            return Err(store_error(error));
        }
        Ok(())
    }
}

fn state_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn store_error(error: impl std::error::Error + Send + Sync + 'static) -> GrantStoreError {
    GrantStoreError::Backend(Box::new(error))
}

/// Policy and quota interface over the same state owner used by mesh membership.
#[derive(Clone)]
pub struct MeshAccessStore {
    owner: SharedMeshState,
    pub(crate) changes: broadcast::Sender<PolicyChange>,
    pub(crate) usage_changes: broadcast::Sender<PeerGrantKey>,
    pub(crate) unknown_usage_charge: UnknownUsageCharge,
    /// Live defaults for peers without a saved grant. The mesh runtime configures them.
    pub(crate) defaults: AccessDefaults,
}

pub(crate) enum AccessChange {
    Policy(PolicyChange),
    Usage(PeerGrantKey),
}

impl MeshAccessStore {
    pub(crate) fn peer_policy_history(
        &self,
        key: &PeerGrantKey,
    ) -> broadcast::Receiver<PolicyChange> {
        let owner = self.owner.read();
        let mut senders = owner.peer_changes.lock();
        senders.retain(|_, sender| sender.receiver_count() > 0);
        senders
            .entry(key.clone())
            .or_insert_with(|| broadcast::channel(64).0)
            .subscribe()
    }

    pub fn new(owner: SharedMeshState) -> Self {
        let (changes, usage_changes) = {
            let state = owner.read();
            (state.changes.clone(), state.usage_changes.clone())
        };
        let defaults = AccessDefaults::default();
        let weak_owner = Arc::downgrade(&owner);
        let weak_defaults = defaults.downgrade();
        // A default change is a policy change for peers that follow the defaults.
        defaults.set_publisher(Arc::new(move |peer: &NodeId| {
            let (Some(owner), Some(defaults)) = (weak_owner.upgrade(), weak_defaults.upgrade())
            else {
                return;
            };
            let Some(host) = defaults.host() else {
                return;
            };
            let key = PeerGrantKey {
                host,
                peer: peer.clone(),
            };
            let owner = owner.read();
            if owner.state.peer_access.is_explicit(&key) {
                return;
            }
            let grant = defaults.resolve(&key).0;
            owner.publish_policy_change(PolicyChange {
                key,
                effect: PolicyEffect::Grant(grant),
            });
        }));
        Self {
            owner,
            changes,
            usage_changes,
            unknown_usage_charge: UnknownUsageCharge::default(),
            defaults,
        }
    }

    /// The live defaults for peers without a saved grant.
    pub fn defaults(&self) -> &AccessDefaults {
        &self.defaults
    }

    #[must_use]
    pub fn with_unknown_usage_charge(mut self, charge: UnknownUsageCharge) -> Self {
        self.unknown_usage_charge = charge;
        self
    }

    pub(crate) async fn transact<T, E>(
        &self,
        f: impl FnOnce(&mut PeerAccessState, &mut QuotaRuntime) -> Result<(T, bool), E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<GrantStoreError> + Send + 'static,
    {
        self.transact_access(move |access, runtime| {
            let (value, persist) = f(access, runtime)?;
            Ok((value, persist, None))
        })
        .await
    }

    pub(crate) async fn transact_with_usage<T, E>(
        &self,
        f: impl FnOnce(
            &mut PeerAccessState,
            &mut QuotaRuntime,
        ) -> Result<(T, bool, Option<PeerGrantKey>), E>
        + Send
        + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<GrantStoreError> + Send + 'static,
    {
        self.transact_access(move |access, runtime| {
            let (value, persist, usage) = f(access, runtime)?;
            Ok((value, persist, usage.map(AccessChange::Usage)))
        })
        .await
    }

    pub(crate) async fn transact_access<T, E>(
        &self,
        f: impl FnOnce(
            &mut PeerAccessState,
            &mut QuotaRuntime,
        ) -> Result<(T, bool, Option<AccessChange>), E>
        + Send
        + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<GrantStoreError> + Send + 'static,
    {
        self.transact_access_with(move |_, access, runtime| f(access, runtime))
            .await
    }

    /// Remove `key`'s saved policy when `keep_going` agrees, judged on the
    /// mesh state under the same lock as the removal.
    async fn forget_peer_where(
        &self,
        key: &PeerGrantKey,
        keep_going: impl FnOnce(&MeshStateStore, &PeerGrantKey) -> bool + Send + 'static,
    ) -> Result<bool, GrantStoreError> {
        let key = key.clone();
        let defaults = self.defaults.clone();
        self.transact_access_with(move |mesh, state, _| {
            if !keep_going(mesh, &key) || !state.remove_row(&key) {
                return Ok((false, false, None));
            }
            // Work admitted under the saved grant is checked again.
            let grant = state.effective(&defaults, &key).grant;
            let change = AccessChange::Policy(PolicyChange {
                key,
                effect: PolicyEffect::Grant(grant),
            });
            Ok::<_, GrantStoreError>((true, true, Some(change)))
        })
        .await
    }

    /// [`Self::transact_access`] that also reads the mesh state under the
    /// same lock, so a decision about membership and the policy edit it
    /// leads to are one step.
    async fn transact_access_with<T, E>(
        &self,
        f: impl FnOnce(
            &MeshStateStore,
            &mut PeerAccessState,
            &mut QuotaRuntime,
        ) -> Result<(T, bool, Option<AccessChange>), E>
        + Send
        + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<GrantStoreError> + Send + 'static,
    {
        let owner = Arc::clone(&self.owner);
        tokio::task::spawn_blocking(move || {
            let mut state = owner.write();
            let mut access = state.state.peer_access.clone();
            let mut runtime = state.quota_runtime.clone();
            let (value, persist, change) = f(&state, &mut access, &mut runtime)?;
            if persist {
                state.save_access(access)?;
            }
            state.quota_runtime = runtime;
            match change {
                Some(AccessChange::Policy(change)) => {
                    state.publish_policy_change(change);
                }
                Some(AccessChange::Usage(peer)) => {
                    let _ = state.usage_changes.send(peer);
                }
                None => {}
            }
            Ok(value)
        })
        .await
        .map_err(store_error)?
    }
}

#[async_trait]
impl GrantStore for MeshAccessStore {
    async fn grant(&self, key: &PeerGrantKey) -> Result<PeerGrantState, GrantStoreError> {
        Ok(self
            .owner
            .read()
            .state
            .peer_access
            .effective(&self.defaults, key))
    }

    async fn grant_source(&self, key: &PeerGrantKey) -> Result<GrantSource, GrantStoreError> {
        Ok(self
            .owner
            .read()
            .state
            .peer_access
            .source(&self.defaults, key))
    }

    fn access_defaults(&self) -> Option<AccessDefaults> {
        Some(self.defaults.clone())
    }

    async fn replace_grant(
        &self,
        key: &PeerGrantKey,
        expected: Uuid,
        grant: PeerGrant,
    ) -> Result<PeerGrantState, GrantStoreError> {
        grant.validate()?;
        let owner = Arc::clone(&self.owner);
        let defaults = self.defaults.clone();
        let key = key.clone();
        tokio::task::spawn_blocking(move || {
            let mut state = owner.write();
            let current = state.state.peer_access.effective(&defaults, &key);
            if expected != current.revision {
                return Err(GrantStoreError::Conflict {
                    expected,
                    actual: current.revision,
                });
            }
            if grant == current.grant && state.state.peer_access.is_explicit(&key) {
                return Ok(current);
            }
            let mut access = state.state.peer_access.clone();
            let next = PeerGrantState {
                revision: Uuid::now_v7(),
                grant,
            };
            access.put_grant(&key, next.clone());
            state.save_access(access)?;
            state.publish_policy_change(PolicyChange {
                key,
                effect: PolicyEffect::Grant(next.grant.clone()),
            });
            Ok(next)
        })
        .await
        .map_err(store_error)?
    }

    async fn forget_peer(&self, key: &PeerGrantKey) -> Result<bool, GrantStoreError> {
        self.forget_peer_where(key, |_, _| true).await
    }

    async fn forget_left_mesh_peer(&self, key: &PeerGrantKey) -> Result<bool, GrantStoreError> {
        self.forget_peer_where(key, |mesh, key| {
            mesh.is_forgettable_left_mesh_peer(&key.peer.to_string())
        })
        .await
    }

    fn subscribe_changes(&self) -> Option<broadcast::Receiver<PolicyChange>> {
        Some(self.changes.subscribe())
    }

    fn subscribe_peer_changes(
        &self,
        key: &PeerGrantKey,
    ) -> Option<broadcast::Receiver<PolicyChange>> {
        Some(self.peer_policy_history(key))
    }

    async fn managed_peers(&self, host: &NodeId) -> Result<Vec<NodeId>, GrantStoreError> {
        let owner = self.owner.read();
        owner
            .state
            .peer_access
            .grants
            .get(&host.as_str())
            .into_iter()
            .flat_map(BTreeMap::keys)
            .map(|peer| {
                NodeId::parse(peer).map_err(|err| {
                    store_error(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
                })
            })
            .collect()
    }
}

pub fn default_mesh_state_path() -> Result<PathBuf, InviteError> {
    let cfg_dir = querymt_utils::providers::config_dir()
        .map_err(|e| InviteError::StoreError(format!("cannot determine config dir: {e}")))?;
    Ok(cfg_dir.join("mesh_state.json"))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample_peer(peer_id: &str, addr: &str) -> PeerEntry {
        PeerEntry {
            peer_id: peer_id.to_string(),
            addrs: vec![addr.to_string()],
        }
    }

    fn sample_token(mesh_id: &str, peer_id: &str, invite_id: &str) -> MembershipToken {
        MembershipToken {
            version: 1,
            mesh_id: mesh_id.to_string(),
            peer_id: peer_id.to_string(),
            admitted_by: "host-peer".to_string(),
            invite_id: invite_id.to_string(),
            permissions: crate::invite::InvitePermissions::default(),
            issued_at: 1,
            expires_at: 0,
            signature: "sig".to_string(),
        }
    }

    #[tokio::test]
    async fn migrates_v1_and_shares_membership_and_policy_writes() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("mesh_state.json");
        let old = serde_json::json!({
            "version": 1,
            "meshes": {"host:fixture": {
                "mesh_id": "host:fixture", "name": "fixture", "role": "host", "status": "active",
                "membership_token": null, "admitted_peers": {"peer": sample_token("host:fixture", "peer", "invite")},
                "known_peers": {"peer": {"peer_id": "peer", "addrs": ["/ip4/127.0.0.1/tcp/2345"]}},
                "invite_ids": ["invite"], "created_at": 10, "updated_at": 11, "last_connected": null
            }}
        });
        std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let owner = MeshStateStore::shared(&path).unwrap();
        let same = MeshStateStore::shared(&dir.path().join("./mesh_state.json")).unwrap();
        assert!(Arc::ptr_eq(&owner, &same));
        let upgraded: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(upgraded["version"], 2);
        assert_eq!(upgraded["meshes"], old["meshes"]);
        let key = grant_key();
        let access = MeshAccessStore::new(same);
        assert_eq!(access.grant(&key).await.unwrap(), PeerGrantState::default());
        let next = access
            .replace_grant(&key, Uuid::nil(), PeerGrant::Full)
            .await
            .unwrap();
        owner
            .write()
            .upsert_hosted_mesh("host:fixture".into(), None, Some("second".into()))
            .unwrap();
        assert!(
            matches!(access.replace_grant(&key, Uuid::nil(), PeerGrant::None).await, Err(GrantStoreError::Conflict { actual, .. }) if actual == next.revision)
        );
        assert_eq!(
            access.managed_peers(&key.host).await.unwrap(),
            vec![key.peer.clone()]
        );
        drop(access);
        drop(owner);
        let reopened = MeshStateStore::shared(&path).unwrap();
        assert_eq!(
            reopened.read().get("host:fixture").unwrap().invite_ids,
            ["invite", "second"]
        );
        assert_eq!(
            MeshAccessStore::new(reopened).grant(&key).await.unwrap(),
            next
        );
    }

    fn grant_key() -> PeerGrantKey {
        PeerGrantKey {
            host: NodeId::parse("12D3KooWJ5MP5JUR1c8pF37dNHGGrVhCGHEHwrCYyowX6dPJtV6t").unwrap(),
            peer: NodeId::parse("12D3KooWQKkiEPk7f8Sp2LXj7S2BJMAMePSz23RQPYGVBCGiyhJE").unwrap(),
        }
    }

    #[tokio::test]
    // The lock only serializes the working directory under libtest; the test is
    // meant for nextest, which runs each test in its own process.
    #[allow(clippy::await_holding_lock)]
    async fn in_memory_grants_do_not_survive_a_restart() {
        use crate::peer_access::quota::QuotaStore;
        use std::sync::Mutex as StdMutex;
        static CWD: StdMutex<()> = StdMutex::new(());
        let _guard = CWD.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempdir().unwrap();
        let previous = std::env::current_dir().unwrap();
        std::env::set_current_dir(dir.path()).unwrap();
        let key = grant_key();
        let first = MeshStateStore::in_memory();
        let access = MeshAccessStore::new(first.clone());
        let (state, _) = access
            .edit_access(
                &key,
                Uuid::nil(),
                crate::peer_access::quota::AccessEdit::Grant(PeerGrant::Full),
                1_700_000_000,
            )
            .await
            .unwrap();
        assert_eq!(state.grant, PeerGrant::Full);
        assert_eq!(access.grant(&key).await.unwrap().grant, PeerGrant::Full);
        // Each in-memory store is its own owner and is never entered in OWNERS.
        assert!(!Arc::ptr_eq(&first, &MeshStateStore::in_memory()));
        assert!(OWNERS.lock().values().all(|owner| {
            owner
                .upgrade()
                .is_none_or(|owner| !Arc::ptr_eq(&owner, &first))
        }));
        drop(access);
        drop(first);
        // "Restart": a new store holds no grants.
        let restarted = MeshAccessStore::new(MeshStateStore::in_memory());
        assert_eq!(
            restarted.grant(&key).await.unwrap(),
            PeerGrantState::default()
        );
        let entries = std::fs::read_dir(dir.path()).unwrap().count();
        std::env::set_current_dir(previous).unwrap();
        assert_eq!(entries, 0, "in-memory state must not write any file");
    }

    #[tokio::test]
    async fn failed_save_does_not_commit_or_publish_grant() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("mesh_state.json");
        let owner = MeshStateStore::shared(&path).unwrap();
        let access = MeshAccessStore::new(owner);
        let mut changes = access.subscribe_changes().unwrap();
        let key = grant_key();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(matches!(
            access
                .replace_grant(&key, Uuid::nil(), PeerGrant::Full)
                .await,
            Err(GrantStoreError::Backend(_))
        ));
        assert_eq!(access.grant(&key).await.unwrap(), PeerGrantState::default());
        assert!(matches!(
            changes.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn host_defaults_apply_until_the_owner_saves_a_grant() {
        use crate::peer_access::MeshAccessConfig;
        use crate::peer_access::quota::{
            AccessEdit, QuotaEdit, QuotaLimit, QuotaScope, QuotaStore, QuotaWindow,
        };
        let dir = tempdir().unwrap();
        let path = dir.path().join("mesh_state.json");
        let access = MeshAccessStore::new(MeshStateStore::shared(&path).unwrap());
        let key = grant_key();
        let defaults = access.access_defaults().unwrap();
        defaults
            .configure(
                key.host.clone(),
                &MeshAccessConfig {
                    lan: PeerGrant::Full,
                    trust: vec![],
                },
            )
            .unwrap();
        let mut changes = access.subscribe_peer_changes(&key).unwrap();
        defaults.lan_connection_opened(&key.peer);
        let change = tokio::time::timeout(std::time::Duration::from_secs(5), changes.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            change.effect,
            PolicyEffect::Grant(PeerGrant::Full)
        ));
        assert_eq!(access.grant(&key).await.unwrap().grant, PeerGrant::Full);
        assert_eq!(
            access.grant_source(&key).await.unwrap(),
            GrantSource::Default {
                defaults: vec!["lan".into()]
            }
        );

        // Preconfiguring a quota keeps the peer on the defaults.
        let now = 1_700_000_000;
        let scope = QuotaScope {
            provider_id: "fixture".into(),
            model_id: None,
        };
        let limit = QuotaLimit::Finite {
            tokens: 10,
            window: QuotaWindow::Manual,
        };
        let (state, _) = access
            .edit_access(
                &key,
                Uuid::nil(),
                AccessEdit::Quota(scope, QuotaEdit::Reconfigure(limit)),
                now,
            )
            .await
            .unwrap();
        assert_ne!(state.revision, Uuid::nil());
        assert_eq!(state.grant, PeerGrant::Full);
        assert!(matches!(
            access.grant_source(&key).await.unwrap(),
            GrantSource::Default { .. }
        ));

        // A saved grant, even No access, replaces the defaults.
        let (state, _) = access
            .edit_access(
                &key,
                state.revision,
                AccessEdit::Grant(PeerGrant::None),
                now,
            )
            .await
            .unwrap();
        assert_eq!(state.grant, PeerGrant::None);
        assert_eq!(access.grant(&key).await.unwrap().grant, PeerGrant::None);
        assert_eq!(
            access.grant_source(&key).await.unwrap(),
            GrantSource::Explicit
        );

        // Clearing it restores the defaults and survives a reload.
        let (state, _) = access
            .edit_access(&key, state.revision, AccessEdit::Inherit, now)
            .await
            .unwrap();
        assert_eq!(state.grant, PeerGrant::Full);
        let unchanged = access
            .edit_access(&key, state.revision, AccessEdit::Inherit, now)
            .await
            .unwrap()
            .0;
        assert_eq!(unchanged, state);
        let reloaded = MeshStateStore::load_or_create(&path).unwrap();
        assert!(!reloaded.state.peer_access.is_explicit(&key));
        assert!(
            reloaded
                .state
                .peer_access
                .grants
                .get(&key.host.as_str())
                .is_some_and(|peers| peers.contains_key(&key.peer.as_str()))
        );

        // Defaults end with the connection.
        defaults.peer_disconnected(&key.peer);
        assert_eq!(access.grant(&key).await.unwrap().grant, PeerGrant::None);
    }

    #[test]
    fn role_merge_escalates_host_and_member_to_both() {
        assert_eq!(
            MeshLocalRole::Host.merge(MeshLocalRole::Member),
            MeshLocalRole::Both
        );
        assert_eq!(
            MeshLocalRole::Member.merge(MeshLocalRole::Host),
            MeshLocalRole::Both
        );
        assert_eq!(
            MeshLocalRole::Both.merge(MeshLocalRole::Host),
            MeshLocalRole::Both
        );
    }

    #[test]
    fn hosted_and_joined_mesh_merge_into_both_role_and_persist() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("mesh_state.json");
        let mesh_id = "host-peer:team-a";

        let mut store = MeshStateStore::load_or_create(&path).unwrap();
        store
            .upsert_hosted_mesh(
                mesh_id.to_string(),
                Some("Team A".to_string()),
                Some("invite-1".to_string()),
            )
            .unwrap();
        store
            .upsert_joined_mesh(
                sample_token(mesh_id, "member-1", "invite-1"),
                None,
                vec![sample_peer("member-1", "/p2p/member-1")],
            )
            .unwrap();

        let reloaded = MeshStateStore::load_or_create(&path).unwrap();
        let entry = reloaded.get(mesh_id).unwrap();
        assert_eq!(entry.role, MeshLocalRole::Both);
        assert_eq!(entry.status, MeshStatus::Active);
        assert_eq!(entry.name.as_deref(), Some("Team A"));
        assert_eq!(entry.invite_ids, vec!["invite-1".to_string()]);
        assert_eq!(entry.membership_token.as_ref().unwrap().peer_id, "member-1");
        assert!(entry.known_peers.contains_key("member-1"));
    }

    #[test]
    fn a_leave_that_cannot_be_saved_keeps_the_mesh_active() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("mesh_state.json");
        let mesh_id = "host-peer:team-a";
        let mut store = MeshStateStore::load_or_create(&path).unwrap();
        store
            .upsert_joined_mesh(sample_token(mesh_id, "member-1", "invite-1"), None, vec![])
            .unwrap();

        // A file where the parent directory should be makes every save fail.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"").unwrap();
        store.path = Some(blocker.join("mesh_state.json"));

        assert!(store.mark_left(mesh_id).is_err());
        assert_eq!(store.get(mesh_id).unwrap().status, MeshStatus::Active);
        assert_eq!(store.active_mesh_ids(), vec![mesh_id.to_string()]);
    }

    #[test]
    fn hosted_mesh_deduplicates_and_sorts_invite_ids() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("mesh_state.json");
        let mesh_id = "host-peer:team-a";

        let mut store = MeshStateStore::load_or_create(&path).unwrap();
        store
            .upsert_hosted_mesh(mesh_id.to_string(), None, Some("invite-b".to_string()))
            .unwrap();
        store
            .upsert_hosted_mesh(mesh_id.to_string(), None, Some("invite-a".to_string()))
            .unwrap();
        store
            .upsert_hosted_mesh(mesh_id.to_string(), None, Some("invite-b".to_string()))
            .unwrap();

        let entry = store.get(mesh_id).unwrap();
        assert_eq!(
            entry.invite_ids,
            vec!["invite-a".to_string(), "invite-b".to_string()]
        );
    }

    #[test]
    fn update_and_remove_known_peers_round_trip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("mesh_state.json");
        let mesh_id = "host-peer:team-a";

        let mut store = MeshStateStore::load_or_create(&path).unwrap();
        store
            .upsert_hosted_mesh(mesh_id.to_string(), None, None)
            .unwrap();
        store
            .update_known_peers(
                mesh_id,
                vec![
                    sample_peer("peer-a", "/p2p/peer-a"),
                    sample_peer("peer-b", "/p2p/peer-b"),
                ],
            )
            .unwrap();

        let peers = store.known_peers_for_mesh(mesh_id);
        assert_eq!(peers.len(), 2);
        assert!(store.remove_known_peer(mesh_id, "peer-a").unwrap());
        assert!(!store.remove_known_peer(mesh_id, "missing").unwrap());

        let remaining = store.known_peers_for_mesh(mesh_id);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].peer_id, "peer-b");
    }

    #[test]
    fn reconnect_peers_include_known_and_admitted_without_duplicates() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("mesh_state.json");
        let mesh_id = "host-peer:team-a";

        let mut store = MeshStateStore::load_or_create(&path).unwrap();
        store
            .upsert_hosted_mesh(mesh_id.to_string(), None, None)
            .unwrap();
        store
            .update_known_peers(
                mesh_id,
                vec![sample_peer("peer-a", "/ip4/127.0.0.1/tcp/1/p2p/peer-a")],
            )
            .unwrap();
        store
            .add_admitted_peer(mesh_id, sample_token(mesh_id, "peer-a", "invite-a"))
            .unwrap();
        store
            .add_admitted_peer(mesh_id, sample_token(mesh_id, "peer-b", "invite-b"))
            .unwrap();

        let peers = store.reconnect_peers_for_mesh(mesh_id);
        assert_eq!(peers.len(), 2);
        assert!(peers.iter().any(|peer| peer.peer_id == "peer-a"
            && peer.addrs == vec!["/ip4/127.0.0.1/tcp/1/p2p/peer-a".to_string()]));
        assert!(
            peers
                .iter()
                .any(|peer| peer.peer_id == "peer-b"
                    && peer.addrs == vec!["/p2p/peer-b".to_string()])
        );
    }

    #[test]
    fn inactive_meshes_are_excluded_from_active_and_reconnect_views() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("mesh_state.json");
        let mesh_id = "host-peer:team-a";

        let mut store = MeshStateStore::load_or_create(&path).unwrap();
        store
            .upsert_hosted_mesh(mesh_id.to_string(), None, None)
            .unwrap();
        store
            .add_admitted_peer(mesh_id, sample_token(mesh_id, "peer-a", "invite-a"))
            .unwrap();
        assert_eq!(store.active_mesh_ids(), vec![mesh_id.to_string()]);

        assert!(store.mark_left(mesh_id).unwrap());
        assert!(store.active_mesh_ids().is_empty());
        assert!(store.reconnect_peers_for_mesh(mesh_id).is_empty());
        assert!(store.all_reconnect_peers().is_empty());
    }

    #[test]
    fn peers_only_in_a_left_mesh_are_told_apart_from_shared_ones() {
        let mut store = MeshStateStore::new_with(MeshState::default(), None);
        // This node ("me") joined A from "inviter-a" and B from "inviter-b".
        store
            .upsert_joined_mesh(
                MembershipToken {
                    admitted_by: "inviter-a".into(),
                    ..sample_token("inviter-a:a", "me", "invite-a")
                },
                None,
                vec![
                    sample_peer("only-a", "/p2p/only-a"),
                    sample_peer("shared", "/p2p/shared"),
                ],
            )
            .unwrap();
        store
            .upsert_joined_mesh(
                MembershipToken {
                    admitted_by: "inviter-b".into(),
                    ..sample_token("inviter-b:b", "me", "invite-b")
                },
                None,
                vec![sample_peer("shared", "/p2p/shared")],
            )
            .unwrap();

        let only_a: Vec<_> = store.peers_only_in("inviter-a:a").into_iter().collect();
        assert_eq!(only_a, vec!["inviter-a".to_string(), "only-a".to_string()]);
        assert!(!store.mesh_peer_ids("inviter-a:a").contains("me"));
        assert!(!store.is_left_mesh_peer("inviter-a"), "A is still active");

        assert!(store.mark_left("inviter-a:a").unwrap());
        assert!(store.is_left_mesh_peer("inviter-a"));
        assert!(store.is_left_mesh_peer("only-a"));
        assert!(!store.is_left_mesh_peer("shared"), "B still lists it");
        assert!(!store.is_left_mesh_peer("never-seen"));
    }

    #[tokio::test]
    async fn forgetting_a_peer_removes_it_from_managed_peers_and_announces_it() {
        let key = grant_key();
        let access = MeshAccessStore::new(MeshStateStore::in_memory());
        let mut changes = access.subscribe_changes().unwrap();
        access
            .replace_grant(&key, Uuid::nil(), PeerGrant::Full)
            .await
            .unwrap();
        let _ = changes.recv().await.unwrap();
        assert_eq!(
            access.managed_peers(&key.host).await.unwrap(),
            vec![key.peer.clone()]
        );

        assert!(access.forget_peer(&key).await.unwrap());
        assert!(access.managed_peers(&key.host).await.unwrap().is_empty());
        assert_eq!(access.grant(&key).await.unwrap(), PeerGrantState::default());
        let change = changes.recv().await.unwrap();
        assert_eq!(change.key, key);
        assert!(matches!(
            change.effect,
            PolicyEffect::Grant(PeerGrant::None)
        ));
        assert!(
            !access.forget_peer(&key).await.unwrap(),
            "nothing left to forget"
        );
    }

    #[tokio::test]
    async fn only_a_peer_of_left_meshes_alone_is_forgotten_on_leave() {
        let key = grant_key();
        let peer = key.peer.to_string();
        let owner = MeshStateStore::in_memory();
        let access = MeshAccessStore::new(Arc::clone(&owner));
        access
            .replace_grant(&key, Uuid::nil(), PeerGrant::Full)
            .await
            .unwrap();
        let join = |mesh_id: &str| {
            owner
                .write()
                .upsert_joined_mesh(
                    sample_token(mesh_id, "me", "invite"),
                    None,
                    vec![sample_peer(&peer, "/p2p/x")],
                )
                .unwrap();
        };
        join("host-peer:a");

        assert!(
            !access.forget_left_mesh_peer(&key).await.unwrap(),
            "a peer of an active mesh keeps its sharing"
        );
        assert!(owner.write().mark_left("host-peer:a").unwrap());
        // A join of another mesh that lists the peer lands before the forget.
        join("host-peer:b");
        assert!(!access.forget_left_mesh_peer(&key).await.unwrap());
        assert_eq!(
            access.managed_peers(&key.host).await.unwrap(),
            vec![key.peer.clone()]
        );

        assert!(owner.write().mark_left("host-peer:b").unwrap());
        assert!(access.forget_left_mesh_peer(&key).await.unwrap());
        assert!(access.managed_peers(&key.host).await.unwrap().is_empty());
    }

    /// Older versions saved every routed peer (LAN ones too) in each mesh's
    /// `known_peers`: such an entry establishes no membership, so its
    /// sharing is not forgotten when the mesh is left.
    #[test]
    fn only_confirmed_members_of_a_left_mesh_are_forgettable() {
        let mut store = MeshStateStore::new_with(MeshState::default(), None);
        let mesh_id = "inviter-a:a";
        store
            .upsert_joined_mesh(
                MembershipToken {
                    admitted_by: "inviter-a".into(),
                    ..sample_token(mesh_id, "me", "invite-a")
                },
                None,
                vec![sample_peer("named", "/p2p/named")],
            )
            .unwrap();
        store
            .record_member_peers(mesh_id, vec![sample_peer("routed", "/p2p/routed")])
            .unwrap();
        let mut known = store.known_peers_for_mesh(mesh_id);
        known.push(sample_peer("legacy-lan", "/p2p/legacy-lan"));
        store.update_known_peers(mesh_id, known).unwrap();

        let candidates: Vec<_> = store.peers_only_in(mesh_id).into_iter().collect();
        assert_eq!(candidates, ["inviter-a", "named", "routed"]);
        assert!(store.mesh_peer_ids(mesh_id).contains("legacy-lan"));
        assert!(store.mark_left(mesh_id).unwrap());
        for peer in ["inviter-a", "named", "routed"] {
            assert!(store.is_forgettable_left_mesh_peer(peer), "{peer}");
        }
        assert!(!store.is_forgettable_left_mesh_peer("legacy-lan"));
        assert!(!store.is_forgettable_left_mesh_peer("never-seen"));

        // The saved field round-trips, and older state without it loads.
        let json = serde_json::to_value(store.get(mesh_id).unwrap()).unwrap();
        let mut old = json.clone();
        old.as_object_mut().unwrap().remove("member_peers");
        let old: MeshStateEntry = serde_json::from_value(old).unwrap();
        assert!(old.member_peers.is_empty());
        let new: MeshStateEntry = serde_json::from_value(json).unwrap();
        assert_eq!(&new, store.get(mesh_id).unwrap());
    }

    /// A peer this node reached over the LAN is never forgettable, even when
    /// another node named it as a member of the left mesh; and a left mesh
    /// records no more members, beyond those its leave saved.
    #[test]
    fn lan_peers_and_late_observations_do_not_change_what_a_leave_forgets() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("mesh_state.json");
        let mut store = MeshStateStore::new_with(MeshState::default(), Some(path.clone()));
        let mesh_id = "inviter-a:a";
        store
            .upsert_joined_mesh(
                MembershipToken {
                    admitted_by: "inviter-a".into(),
                    ..sample_token(mesh_id, "me", "invite-a")
                },
                None,
                vec![sample_peer("named-lan", "/p2p/named-lan")],
            )
            .unwrap();
        assert!(store.record_lan_peer("named-lan").unwrap());
        assert!(!store.record_lan_peer("named-lan").unwrap(), "saved once");

        assert!(
            store
                .mark_left_forgetting(
                    mesh_id,
                    true,
                    vec![sample_peer("routed-at-leave", "/p2p/routed-at-leave")],
                )
                .unwrap()
        );
        store
            .record_member_peers(mesh_id, vec![sample_peer("late", "/p2p/late")])
            .unwrap();

        assert!(!store.is_forgettable_left_mesh_peer("named-lan"));
        assert!(
            !store.is_left_mesh_peer("named-lan"),
            "listed as any LAN peer"
        );
        assert!(store.is_forgettable_left_mesh_peer("routed-at-leave"));
        assert!(!store.mesh_peer_ids(mesh_id).contains("late"));

        // Saved: a restart keeps the LAN peer protected.
        let reloaded = MeshStateStore::load_or_create(&path).unwrap();
        assert!(reloaded.is_lan_peer("named-lan"));
        assert!(!reloaded.is_forgettable_left_mesh_peer("named-lan"));
    }

    /// A LAN record whose save fails stays in memory (the peer stays
    /// protected) and is saved by the next save; marking a forgetting saves
    /// it even when the mark itself is unchanged.
    #[test]
    fn a_lan_record_whose_save_failed_is_kept_and_saved_later() {
        let dir = tempdir().unwrap();
        let parent = dir.path().join("state");
        std::fs::create_dir(&parent).unwrap();
        let path = parent.join("mesh_state.json");
        let mut store = MeshStateStore::new_with(MeshState::default(), Some(path.clone()));
        let mesh_id = "inviter-a:a";
        store
            .upsert_joined_mesh(
                sample_token(mesh_id, "me", "invite-a"),
                None,
                vec![sample_peer("lan", "/p2p/lan")],
            )
            .unwrap();
        assert!(
            store
                .mark_left_forgetting(mesh_id, true, Vec::new())
                .unwrap()
        );
        // Saves fail: a file takes the state directory's place.
        let block = || {
            std::fs::remove_dir_all(&parent).unwrap();
            std::fs::write(&parent, b"").unwrap();
        };
        let unblock = || {
            std::fs::remove_file(&parent).unwrap();
            std::fs::create_dir(&parent).unwrap();
        };

        block();
        assert!(store.record_lan_peer("lan").is_err());
        assert!(store.is_lan_peer("lan"), "kept in memory");
        assert!(!store.is_forgettable_left_mesh_peer("lan"));
        assert!(store.needs_lan_record("lan"), "its save is retried");
        assert!(
            store.set_forget_pending(mesh_id, true).is_err(),
            "the unchanged mark still saves it"
        );

        unblock();
        store.set_forget_pending(mesh_id, true).unwrap();
        assert!(!store.needs_lan_record("lan"));
        let reloaded = MeshStateStore::load_or_create(&path).unwrap();
        assert!(reloaded.is_lan_peer("lan"));
        assert_eq!(reloaded.forget_pending_mesh_ids(), [mesh_id]);
    }

    #[test]
    fn a_failed_save_leaves_no_membership_in_memory() {
        let dir = tempdir().unwrap();
        // The state file's directory cannot be created: every save fails.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"").unwrap();
        let mut store =
            MeshStateStore::new_with(MeshState::default(), Some(blocker.join("mesh_state.json")));
        let mesh_id = "host-peer:team-a";

        assert!(
            store
                .upsert_joined_mesh(
                    sample_token(mesh_id, "me", "invite-a"),
                    None,
                    vec![sample_peer("peer-a", "/p2p/peer-a")],
                )
                .is_err()
        );
        assert!(store.get(mesh_id).is_none(), "no new entry stays behind");
        assert!(store.active_mesh_ids().is_empty());
        // The accepted admission is kept for a retry, inactive.
        let pending = store.pending_admission(mesh_id).unwrap().clone();
        assert_eq!(pending.token.invite_id, "invite-a");
        assert_eq!(
            pending.known_peers,
            vec![sample_peer("peer-a", "/p2p/peer-a")]
        );
        // Once saves work again the retry saves that same token.
        store.path = Some(dir.path().join("mesh_state.json"));
        store
            .upsert_joined_mesh(pending.token, pending.name, pending.known_peers)
            .unwrap();
        assert!(store.pending_admission(mesh_id).is_none());
        assert_eq!(store.active_mesh_ids(), vec![mesh_id.to_string()]);
        assert!(store.member_peer_ids(mesh_id).contains("peer-a"));

        // A saved left membership stays left when re-joining fails to save.
        let mut source = MeshStateStore::new_with(MeshState::default(), None);
        source
            .upsert_joined_mesh(sample_token(mesh_id, "me", "invite-a"), None, vec![])
            .unwrap();
        assert!(source.mark_left(mesh_id).unwrap());
        let mut store =
            MeshStateStore::new_with(source.state, Some(blocker.join("mesh_state.json")));
        assert!(
            store
                .upsert_joined_mesh(sample_token(mesh_id, "me", "invite-b"), None, vec![])
                .is_err()
        );
        let entry = store.get(mesh_id).unwrap();
        assert_eq!(entry.status, MeshStatus::Left);
        assert_eq!(
            entry
                .membership_token
                .as_ref()
                .map(|t| t.invite_id.as_str()),
            Some("invite-a")
        );
        assert!(
            store
                .update_known_peers(mesh_id, vec![sample_peer("peer-z", "/p2p/peer-z")])
                .is_err()
        );
        assert!(store.get(mesh_id).unwrap().known_peers.is_empty());
    }

    #[test]
    fn all_reconnect_peers_returns_entries_per_active_mesh() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("mesh_state.json");
        let mesh_a = "host-peer:team-a";
        let mesh_b = "host-peer:team-b";

        let mut store = MeshStateStore::load_or_create(&path).unwrap();
        store
            .upsert_hosted_mesh(mesh_a.to_string(), None, None)
            .unwrap();
        store
            .upsert_hosted_mesh(mesh_b.to_string(), None, None)
            .unwrap();
        store
            .add_admitted_peer(mesh_a, sample_token(mesh_a, "peer-a", "invite-a"))
            .unwrap();
        store
            .add_admitted_peer(mesh_b, sample_token(mesh_b, "peer-a", "invite-b"))
            .unwrap();

        let peers = store.all_reconnect_peers();
        assert_eq!(peers.len(), 2);
        assert!(
            peers
                .iter()
                .any(|(mesh_id, peer)| mesh_id == mesh_a && peer.peer_id == "peer-a")
        );
        assert!(
            peers
                .iter()
                .any(|(mesh_id, peer)| mesh_id == mesh_b && peer.peer_id == "peer-a")
        );
    }

    #[test]
    fn mesh_ids_for_host_only_returns_active_hosted_meshes_for_prefix() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("mesh_state.json");

        let mut store = MeshStateStore::load_or_create(&path).unwrap();
        store
            .upsert_hosted_mesh("host-a:team-a".to_string(), None, None)
            .unwrap();
        store
            .upsert_hosted_mesh("host-a:team-b".to_string(), None, None)
            .unwrap();
        store
            .upsert_hosted_mesh("host-b:team-c".to_string(), None, None)
            .unwrap();
        store.mark_left("host-a:team-b").unwrap();

        assert_eq!(
            store.mesh_ids_for_host("host-a"),
            vec!["host-a:team-a".to_string()]
        );
        assert_eq!(
            store.mesh_ids_for_host("host-b"),
            vec!["host-b:team-c".to_string()]
        );
    }
}
