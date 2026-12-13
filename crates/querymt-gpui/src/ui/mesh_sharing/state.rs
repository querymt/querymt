use super::*;

/// One write the page started, by what it changes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Op {
    Grant,
    Stop,
    Quota(QuotaScope),
    Reset(QuotaScope),
}

/// The limit being edited.
pub(super) struct QuotaEdit {
    pub(super) peer: String,
    pub(super) scope: QuotaScope,
    pub(super) window: QuotaWindow,
    /// Unit of the amount field.
    pub(super) unit: TokenUnit,
    /// The saved limit the owner is changing: when the editor opened, or as
    /// last shown after it changed elsewhere.
    pub(super) existing: Option<QuotaLimit>,
}

/// A limit a reset or change was refused for because a request was using
/// it. Only reads that started after the refusal tell when that is over:
/// the state the app had then may be old.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Hold {
    /// Reads numbered from this one started after the refusal.
    pub(super) fresh_from: u64,
    /// What the first of them showed: the window, and the tokens still
    /// reserved, to watch until released.
    pub(super) seen: Option<(Option<String>, u64)>,
}

impl Hold {
    pub(super) fn new(fresh_from: u64) -> Self {
        Self {
            fresh_from,
            seen: None,
        }
    }

    /// Follow the limit as read by read number `read` (`None`: no such
    /// limit now). True once the request that held it is over: nothing is
    /// reserved any more, the window moved on, or the limit is gone.
    pub(super) fn follow(&mut self, quota: Option<&PeerQuota>, read: u64) -> bool {
        if read < self.fresh_from {
            return false;
        }
        let Some(q) = quota else {
            return true;
        };
        let window = q.usage.window_started_at.clone();
        let reserved = q.usage.reserved_tokens.unwrap_or(0);
        match &self.seen {
            None if reserved > 0 => {
                self.seen = Some((window, reserved));
                false
            }
            // Released before the first fresh read.
            None => true,
            Some((then, _)) => *then != window || reserved == 0,
        }
    }
}

pub(in super::super) struct SharingPage {
    /// The agent the state below belongs to; another one starts afresh.
    pub(super) agent: Option<String>,
    /// Bumped when the agent changes: writes started before then are
    /// another agent's and must not touch this state.
    pub(super) epoch: u64,
    /// The limit editor was drawn this frame (else it closes: its peer was
    /// closed, or its limit is not shown any more).
    pub(super) edit_drawn: std::cell::Cell<bool>,
    /// The peer whose dialog is open.
    pub(super) open: Option<String>,
    /// Focus of each machine row, so closing its dialog returns to it.
    pub(super) rows: std::cell::RefCell<HashMap<String, FocusHandle>>,
    /// A dialog was closed: the row of this peer takes the focus at the
    /// next frame.
    pub(super) refocus: Option<String>,
    pub(super) drafts: HashMap<String, GrantDraft>,
    pub(super) busy: HashSet<(String, Op)>,
    pub(super) errors: HashMap<(String, Op), String>,
    /// Refused as stale: the outgoing state the write was based on, until
    /// the re-read shows what changed instead.
    pub(super) stale: HashMap<(String, Op), Outgoing>,
    /// Refused while a request was using the limit: its usage then. Once
    /// that request is over the notice goes.
    pub(super) busy_refusals: HashMap<(String, Op), Hold>,
    pub(super) edit: Option<QuotaEdit>,
    pub(super) amount: Entity<InputState>,
    /// The model picker that is open: `(peer, provider)`.
    pub(super) models_modal: Option<(String, String)>,
    pub(super) models_query: Entity<InputState>,
    /// Shared providers opened to their controls, `peer/provider`; the
    /// others are one summary line.
    pub(super) open_providers: HashSet<String>,
}

impl SharingPage {
    pub(in crate::ui) fn new(window: &mut Window, cx: &mut App) -> Self {
        let amount = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. 2.5"));
        let models_query = cx.new(|cx| InputState::new(window, cx).placeholder("Search models"));
        Self {
            agent: None,
            epoch: 0,
            edit_drawn: std::cell::Cell::new(false),
            open: None,
            rows: Default::default(),
            refocus: None,
            drafts: HashMap::new(),
            busy: HashSet::new(),
            errors: HashMap::new(),
            stale: HashMap::new(),
            busy_refusals: HashMap::new(),
            edit: None,
            amount,
            models_modal: None,
            models_query,
            open_providers: HashSet::new(),
        }
    }

    /// Enter saves the limit being edited; the model search filters as typed.
    pub(in crate::ui) fn subscribe(
        &self,
        window: &mut Window,
        cx: &mut Context<QmtApp>,
    ) -> Vec<Subscription> {
        vec![
            cx.subscribe_in(
                &self.amount,
                window,
                |this, _, ev: &InputEvent, _, cx| match ev {
                    InputEvent::PressEnter { .. } => this.save_quota(cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &self.models_query,
                window,
                |_, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        cx.notify()
                    }
                },
            ),
        ]
    }

    /// Mark a peer's models dialog open, without drawing it (no data).
    #[cfg(test)]
    pub(in crate::ui) fn open_models_modal_for_test(&mut self, peer: &str, provider: &str) {
        self.models_modal = Some((peer.into(), provider.into()));
    }

    /// The machine sheet shows `peer`.
    pub(in crate::ui) fn open_machine(&mut self, peer: &str) {
        self.open = Some(peer.to_owned());
    }

    /// A row was pressed: its sheet opens, or closes when it was open.
    pub(in crate::ui) fn toggle_machine(&mut self, peer: &str) {
        self.open = (self.open.as_deref() != Some(peer)).then(|| peer.to_owned());
    }

    /// Escape, after the editors above it: the sheet closes. Whether it was
    /// open.
    pub(in crate::ui) fn close_machine(&mut self) -> bool {
        let open = self.open.take();
        let closed = open.is_some();
        if open.is_some() {
            self.refocus = open;
        }
        closed
    }

    /// A layer of the machine dialog is open: the models dialog, a limit
    /// editor, or the dialog itself.
    pub(in crate::ui) fn editor_open(&self) -> bool {
        self.models_modal.is_some() || self.edit.is_some() || self.open.is_some()
    }

    /// Escape closes the topmost layer only (design D6): the models dialog,
    /// else the limit editor, else the machine dialog. A draft survives.
    pub(in crate::ui) fn close_editor(&mut self) -> bool {
        self.models_modal.take().is_some() || self.edit.take().is_some() || self.close_machine()
    }

    /// The dialog of a machine was closed: its row takes the focus back,
    /// when that row is still listed (`listed`). Shared by both lists; runs
    /// before the list borrows the store, since focusing needs `&mut App`.
    pub(in crate::ui) fn restore_row_focus(
        &mut self,
        listed: impl FnOnce(&str, &App) -> bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(peer) = self.refocus.take()
            && listed(&peer, cx)
        {
            self.row_focus(&peer, cx).focus(window, cx);
        }
    }

    /// The focus handle of the row of `peer` (made on its first draw).
    pub(in crate::ui) fn row_focus(&self, peer: &str, cx: &App) -> FocusHandle {
        if let Some(handle) = self.rows.borrow().get(peer) {
            return handle.clone();
        }
        let handle = cx.focus_handle();
        self.rows
            .borrow_mut()
            .insert(peer.to_owned(), handle.clone());
        handle
    }

    #[cfg(test)]
    pub(in crate::ui) fn open_for_test(&self) -> Option<String> {
        self.open.clone()
    }

    #[cfg(test)]
    pub(in crate::ui) fn row_focus_for_test(&self, peer: &str, cx: &App) -> FocusHandle {
        self.row_focus(peer, cx)
    }

    /// Follow what `agent` now has saved: drafts rebase or show a change
    /// made elsewhere; stale writes say what changed. Another agent than
    /// before starts afresh: drafts, editors and notices were for the
    /// previous one's peers.
    pub(super) fn sync(&mut self, agent: &str, sharing: &HashMap<String, PeerSharing>) {
        if self.agent.as_deref() != Some(agent) {
            // The first agent shown inherits nothing to drop.
            if self.agent.replace(agent.to_string()).is_some() {
                self.epoch += 1;
                self.open = None;
                self.drafts.clear();
                self.busy.clear();
                self.errors.clear();
                self.stale.clear();
                self.busy_refusals.clear();
                self.edit = None;
                self.models_modal = None;
            }
        }
        for (peer, draft) in &mut self.drafts {
            if let Some(a) = sharing.get(peer).and_then(|s| s.access.as_ref()) {
                draft.follow(&a.outgoing);
            }
        }
        self.drafts
            .retain(|_, d| d.dirty() || !d.changed_elsewhere.is_empty());
        let mut done = Vec::new();
        for ((peer, op), before) in &self.stale {
            let Some(now) = sharing.get(peer).and_then(|s| s.access.as_ref()) else {
                continue;
            };
            if now.outgoing.revision == before.revision {
                continue;
            }
            let changes = access::outgoing_changes(before, &now.outgoing);
            let mut text = "Not saved: sharing for this peer changed elsewhere.".to_string();
            if !changes.is_empty() {
                text = format!("{text} {}", changes.join(" "));
            }
            if *op != Op::Grant {
                text.push_str(" Check the latest settings and try again.");
            }
            self.errors.insert((peer.clone(), op.clone()), text);
            done.push((peer.clone(), op.clone()));
        }
        for key in done {
            self.stale.remove(&key);
        }
        let over: Vec<(String, Op)> = self
            .busy_refusals
            .iter_mut()
            .filter_map(|((peer, op), hold)| {
                let (Op::Quota(scope) | Op::Reset(scope)) = op else {
                    return None;
                };
                let s = sharing.get(peer)?;
                let access = s.access.as_ref()?;
                hold.follow(access.outgoing.quota(scope), s.read_from())
                    .then(|| (peer.clone(), op.clone()))
            })
            .collect();
        for key in over {
            self.busy_refusals.remove(&key);
            self.errors.remove(&key);
        }
    }
}

/// Everything the page shows of one peer, borrowed from the store.
pub(super) struct PeerView<'a> {
    pub(super) id: &'a str,
    pub(super) name: String,
    pub(super) online: bool,
    pub(super) active_sessions: u64,
    /// `None` until the first read of its sharing.
    pub(super) sharing: Option<&'a PeerSharing>,
}

impl<'a> PeerView<'a> {
    pub(super) fn new(rt: &'a crate::store::AgentRuntime, id: &'a str, online: bool) -> Self {
        PeerView {
            name: rt.peer_name(id),
            active_sessions: rt
                .mesh_state
                .mesh_nodes
                .iter()
                .find(|n| n.id == id)
                .map_or(0, |n| n.active_sessions),
            sharing: rt.mesh_state.sharing.get(id),
            online,
            id,
        }
    }

    pub(super) fn access(&self) -> Option<&'a PeerAccess> {
        self.sharing.and_then(|s| s.access.as_ref())
    }

    pub(super) fn error(&self) -> Option<&'a str> {
        self.sharing.and_then(|s| s.error.as_deref())
    }

    pub(super) fn limit_reached(&self) -> bool {
        self.sharing.is_some_and(PeerSharing::limit_reached)
    }
}

impl QmtApp {
    /// Write `write` for `peer` against the latest saved state; `op` owns
    /// the progress and the error.
    pub(super) fn sharing_write(
        &mut self,
        agent: &str,
        peer: &str,
        op: Op,
        write: &Write,
        cx: &mut Context<Self>,
    ) {
        self.sharing_write_at(agent, peer, op, write, None, cx);
    }

    /// [`Self::sharing_write`] made from the saved state at revision
    /// `expected` (`None`: the latest known).
    pub(super) fn sharing_write_at(
        &mut self,
        agent: &str,
        peer: &str,
        op: Op,
        write: &Write,
        expected: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let key = (peer.to_string(), op);
        if self.mesh.sharing.busy.contains(&key) {
            return;
        }
        let before = self
            .store
            .read(cx)
            .peer_sharing(agent, peer)
            .and_then(|s| s.access.as_ref())
            .map(|a| a.outgoing.clone());
        self.mesh.sharing.busy.insert(key.clone());
        self.mesh.sharing.errors.remove(&key);
        self.mesh.sharing.busy_refusals.remove(&key);
        let task = self.store.update(cx, |s, cx| {
            s.write_peer_sharing(agent, peer, write, expected, cx)
        });
        let (epoch, agent) = (self.mesh.sharing.epoch, agent.to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                // Started for another agent: its drafts and editors are gone.
                if this.mesh.sharing.epoch != epoch {
                    return;
                }
                this.mesh.sharing.busy.remove(&key);
                match result {
                    Ok(()) => match &key.1 {
                        Op::Grant | Op::Stop => {
                            this.mesh.sharing.drafts.remove(&key.0);
                        }
                        Op::Quota(scope) => {
                            if this
                                .mesh
                                .sharing
                                .edit
                                .as_ref()
                                .is_some_and(|e| e.peer == key.0 && &e.scope == scope)
                            {
                                this.mesh.sharing.edit = None;
                            }
                        }
                        Op::Reset(_) => {}
                    },
                    Err(AccessError::Conflict) => {
                        this.mesh
                            .sharing
                            .errors
                            .insert(key.clone(), AccessError::Conflict.message());
                        if let Some(before) = before {
                            this.mesh.sharing.stale.insert(key, before);
                        }
                    }
                    Err(err @ AccessError::InFlight(_)) => {
                        let peer = key.0.clone();
                        // Reads from the next one on started after the
                        // refusal: they tell when it is over.
                        let fresh_from = this
                            .store
                            .read(cx)
                            .peer_sharing(&agent, &peer)
                            .map_or(1, |s| s.next_read());
                        if matches!(key.1, Op::Quota(_) | Op::Reset(_)) {
                            this.mesh
                                .sharing
                                .busy_refusals
                                .insert(key.clone(), Hold::new(fresh_from));
                        }
                        this.mesh.sharing.errors.insert(key.clone(), err.message());
                        // Show the reservation that is holding it.
                        this.store
                            .update(cx, |s, cx| s.load_peer_sharing(&agent, &peer, cx));
                    }
                    Err(err) => {
                        this.mesh.sharing.errors.insert(key, err.message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn sharing_draft(&mut self, peer: &str, cx: &App) -> Option<&mut GrantDraft> {
        let store = self.store.read(cx);
        let outgoing = &store
            .peer_sharing(store.primary_agent_id()?, peer)?
            .access
            .as_ref()?
            .outgoing;
        Some(
            self.mesh
                .sharing
                .drafts
                .entry(peer.to_string())
                .or_insert_with(|| GrantDraft::new(outgoing)),
        )
    }

    /// Edit `peer`'s draft (created from the saved grant on first edit).
    pub(super) fn edit_draft(
        &mut self,
        peer: &str,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut GrantDraft),
    ) {
        // A grant write running (Save or Stop sharing) would drop the edit.
        let writing = [Op::Grant, Op::Stop]
            .into_iter()
            .any(|op| self.mesh.sharing.busy.contains(&(peer.to_string(), op)));
        if writing {
            return;
        }
        if let Some(draft) = self.sharing_draft(peer, cx) {
            f(draft);
        }
        self.mesh
            .sharing
            .errors
            .remove(&(peer.to_string(), Op::Grant));
        cx.notify();
    }

    /// Stop sharing: No access now. The draft goes once that is saved; a
    /// refusal keeps it.
    pub(super) fn stop_sharing(&mut self, agent: &str, peer: &str, cx: &mut Context<Self>) {
        self.sharing_write(agent, peer, Op::Stop, &Write::Grant(PeerGrant::None), cx);
    }

    /// Save `peer`'s draft. It first follows what is saved now (as the next
    /// frame would): a change elsewhere blocks the save for the owner to
    /// decide, and the write names the revision the draft was made from, so
    /// a change the app has not seen yet is refused rather than overwritten.
    pub(super) fn save_grant(&mut self, agent: &str, peer: &str, cx: &mut Context<Self>) {
        let saved = self
            .store
            .read(cx)
            .peer_sharing(agent, peer)
            .and_then(|s| s.access.as_ref())
            .map(|a| a.outgoing.clone());
        let Some(draft) = self.mesh.sharing.drafts.get_mut(peer) else {
            return;
        };
        if let Some(saved) = &saved {
            draft.follow(saved);
        }
        if !draft.can_save() {
            cx.notify();
            return;
        }
        let (grant, revision) = (draft.grant.clone(), draft.base_revision.clone());
        self.sharing_write_at(
            agent,
            peer,
            Op::Grant,
            &Write::Grant(grant),
            Some(revision),
            cx,
        );
    }
}
