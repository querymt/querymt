//! Peer sharing on the Mesh page: every peer row says what this machine
//! shares with the peer and what the peer shares back; the row opens (like a
//! provider in Settings) into the editor for this machine's side: No access,
//! Custom (sessions, files, providers and models) or Full, plus token limits
//! per provider and model. The peer's side is read-only.
//!
//! Grant edits are a draft saved with the revision they started from; a
//! change made elsewhere meanwhile is shown, never overwritten. Limits,
//! resets and "Stop sharing" write at once, against the latest revision.

use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit::ButtonExt as _;
use super::mesh::short_peer;
use super::{QmtApp, kit};
use crate::store::mesh_access::{
    self as access, AccessError, GrantDraft, Incoming, ModelSelection, Outgoing, PeerAccess,
    PeerGrant, PeerQuota, PeerSharing, QuotaLimit, QuotaScope, QuotaWindow, ShareableProvider,
    TokenUnit, Write,
};
use crate::theme::{Palette, palette};
use crate::util::now_ms;

/// One write the page started, by what it changes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Op {
    Grant,
    Stop,
    Quota(QuotaScope),
    Reset(QuotaScope),
}

/// The limit being edited.
struct QuotaEdit {
    peer: String,
    scope: QuotaScope,
    window: QuotaWindow,
    /// Unit of the amount field.
    unit: TokenUnit,
    /// The saved limit the owner is changing: when the editor opened, or as
    /// last shown after it changed elsewhere.
    existing: Option<QuotaLimit>,
}

/// A limit a reset or change was refused for because a request was using
/// it. Only reads that started after the refusal tell when that is over:
/// the state the app had then may be old.
#[derive(Clone, Debug, PartialEq)]
struct Hold {
    /// Reads numbered from this one started after the refusal.
    fresh_from: u64,
    /// What the first of them showed: the window, and the tokens still
    /// reserved, to watch until released.
    seen: Option<(Option<String>, u64)>,
}

impl Hold {
    fn new(fresh_from: u64) -> Self {
        Self {
            fresh_from,
            seen: None,
        }
    }

    /// Follow the limit as read by read number `read` (`None`: no such
    /// limit now). True once the request that held it is over: nothing is
    /// reserved any more, the window moved on, or the limit is gone.
    fn follow(&mut self, quota: Option<&PeerQuota>, read: u64) -> bool {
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

pub(super) struct SharingPage {
    /// The agent the state below belongs to; another one starts afresh.
    agent: Option<String>,
    /// Bumped when the agent changes: writes started before then are
    /// another agent's and must not touch this state.
    epoch: u64,
    /// The limit editor was drawn this frame (else it closes: its peer was
    /// closed, or its limit is not shown any more).
    edit_drawn: std::cell::Cell<bool>,
    /// The peer whose dialog is open.
    open: Option<String>,
    /// Focus of each machine row, so closing its dialog returns to it.
    rows: std::cell::RefCell<HashMap<String, FocusHandle>>,
    /// A dialog was closed: the row of this peer takes the focus at the
    /// next frame.
    refocus: Option<String>,
    drafts: HashMap<String, GrantDraft>,
    busy: HashSet<(String, Op)>,
    errors: HashMap<(String, Op), String>,
    /// Refused as stale: the outgoing state the write was based on, until
    /// the re-read shows what changed instead.
    stale: HashMap<(String, Op), Outgoing>,
    /// Refused while a request was using the limit: its usage then. Once
    /// that request is over the notice goes.
    busy_refusals: HashMap<(String, Op), Hold>,
    edit: Option<QuotaEdit>,
    amount: Entity<InputState>,
    /// The model picker that is open: `(peer, provider)`.
    models_modal: Option<(String, String)>,
    models_query: Entity<InputState>,
}

impl SharingPage {
    pub(super) fn new(window: &mut Window, cx: &mut Context<QmtApp>) -> Self {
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
        }
    }

    /// Enter saves the limit being edited; the model search filters as typed.
    pub(super) fn subscribe(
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
    pub(super) fn open_models_modal_for_test(&mut self, peer: &str, provider: &str) {
        self.models_modal = Some((peer.into(), provider.into()));
    }

    /// The machine sheet shows `peer`.
    pub(super) fn open_machine(&mut self, peer: &str) {
        self.open = Some(peer.to_owned());
    }

    /// A row was pressed: its sheet opens, or closes when it was open.
    pub(super) fn toggle_machine(&mut self, peer: &str) {
        self.open = (self.open.as_deref() != Some(peer)).then(|| peer.to_owned());
    }

    /// Escape, after the editors above it: the sheet closes. Whether it was
    /// open.
    pub(super) fn close_machine(&mut self) -> bool {
        let open = self.open.take();
        let closed = open.is_some();
        if open.is_some() {
            self.refocus = open;
        }
        closed
    }

    /// A layer of the machine dialog is open: the models dialog, a limit
    /// editor, or the dialog itself.
    pub(super) fn editor_open(&self) -> bool {
        self.models_modal.is_some() || self.edit.is_some() || self.open.is_some()
    }

    /// Escape closes the topmost layer only (design D6): the models dialog,
    /// else the limit editor, else the machine dialog. A draft survives.
    pub(super) fn close_editor(&mut self) -> bool {
        self.models_modal.take().is_some() || self.edit.take().is_some() || self.close_machine()
    }

    /// The dialog of a machine was closed: its row takes the focus back,
    /// when that row is still listed (`listed`). Shared by both lists; runs
    /// before the list borrows the store, since focusing needs `&mut App`.
    pub(super) fn restore_row_focus(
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
    pub(super) fn row_focus(&self, peer: &str, cx: &App) -> FocusHandle {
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
    pub(super) fn open_for_test(&self) -> Option<String> {
        self.open.clone()
    }

    #[cfg(test)]
    pub(super) fn row_focus_for_test(&self, peer: &str, cx: &App) -> FocusHandle {
        self.row_focus(peer, cx)
    }

    /// Follow what `agent` now has saved: drafts rebase or show a change
    /// made elsewhere; stale writes say what changed. Another agent than
    /// before starts afresh: drafts, editors and notices were for the
    /// previous one's peers.
    fn sync(&mut self, agent: &str, sharing: &HashMap<String, PeerSharing>) {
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
struct PeerView<'a> {
    id: &'a str,
    name: String,
    online: bool,
    active_sessions: u64,
    /// `None` until the first read of its sharing.
    sharing: Option<&'a PeerSharing>,
}

impl<'a> PeerView<'a> {
    fn new(rt: &'a crate::store::AgentRuntime, id: &'a str, online: bool) -> Self {
        PeerView {
            name: rt.peer_name(id),
            active_sessions: rt
                .mesh_nodes
                .iter()
                .find(|n| n.id == id)
                .map_or(0, |n| n.active_sessions),
            sharing: rt.sharing.get(id),
            online,
            id,
        }
    }

    fn access(&self) -> Option<&'a PeerAccess> {
        self.sharing.and_then(|s| s.access.as_ref())
    }

    fn error(&self) -> Option<&'a str> {
        self.sharing.and_then(|s| s.error.as_deref())
    }

    fn limit_reached(&self) -> bool {
        self.sharing.is_some_and(PeerSharing::limit_reached)
    }
}

fn mode_of(grant: &PeerGrant) -> &'static str {
    match grant {
        PeerGrant::None => "none",
        PeerGrant::Full => "full",
        PeerGrant::Custom { .. } => "custom",
    }
}

fn shared<'a>(grant: &'a PeerGrant, provider: &str) -> Option<&'a ModelSelection> {
    match grant {
        PeerGrant::Custom { providers, .. } => providers
            .iter()
            .find(|p| p.provider_id == provider)
            .map(|p| &p.models),
        _ => None,
    }
}

/// Where a limit is managed: in its provider's block when that block can
/// draw it (the provider is shared and offered here, and so is the model),
/// else under Saved limits. Each limit is in exactly one of the two.
fn in_provider_row(catalog: &[ShareableProvider], grant: &PeerGrant, scope: &QuotaScope) -> bool {
    let Some(selection) = shared(grant, &scope.provider_id) else {
        return false;
    };
    let Some(provider) = catalog.iter().find(|c| c.provider_id == scope.provider_id) else {
        return false;
    };
    match &scope.model_id {
        None => true,
        Some(model) => {
            provider.models.iter().any(|m| &m.model_id == model)
                && match selection {
                    ModelSelection::All => true,
                    ModelSelection::Selected { model_ids } => model_ids.contains(model),
                }
        }
    }
}

/// Width of the scope column (provider, or one of its models) of a
/// provider's limit lines, so every usage bar starts at the same x.
const SCOPE_W: f32 = 200.;
/// Width of the machine dialog.
const MODAL_W: f32 = 600.;
/// Height of the machine dialog (capped to the window).
const MODAL_H: f32 = 640.;

/// One chip per thing the saved grant lets the peer use here; the shell (and
/// Full access, which includes it) in the warning tone.
fn access_chips(grant: &PeerGrant, p: &Palette) -> Vec<Div> {
    match grant {
        PeerGrant::None => Vec::new(),
        PeerGrant::Full => vec![kit::icon_tone_chip(
            IconName::SquareTerminal,
            "Full access",
            p.warn,
        )],
        PeerGrant::Custom {
            sessions,
            filesystem,
            shell,
            providers,
        } => {
            let mut chips = Vec::new();
            if !providers.is_empty() {
                chips.push(kit::icon_chip(IconName::Boxes, "Models", p));
            }
            if *sessions {
                chips.push(kit::icon_chip(IconName::MessagesSquare, "Sessions", p));
            }
            if *filesystem {
                chips.push(kit::icon_chip(IconName::Folder, "Files", p));
            }
            if *shell {
                chips.push(kit::icon_tone_chip(
                    IconName::SquareTerminal,
                    "Shell",
                    p.warn,
                ));
            }
            chips
        }
    }
}

fn subtle_text(p: &Palette) -> Div {
    div().text_xs().text_color(p.muted)
}

impl QmtApp {
    /// Write `write` for `peer` against the latest saved state; `op` owns
    /// the progress and the error.
    fn sharing_write(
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
    fn sharing_write_at(
        &mut self,
        agent: &str,
        peer: &str,
        op: Op,
        write: &Write,
        expected: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let key = (peer.to_string(), op);
        if self.sharing.busy.contains(&key) {
            return;
        }
        let before = self
            .store
            .read(cx)
            .peer_sharing(agent, peer)
            .and_then(|s| s.access.as_ref())
            .map(|a| a.outgoing.clone());
        self.sharing.busy.insert(key.clone());
        self.sharing.errors.remove(&key);
        self.sharing.busy_refusals.remove(&key);
        let task = self.store.update(cx, |s, cx| {
            s.write_peer_sharing(agent, peer, write, expected, cx)
        });
        let (epoch, agent) = (self.sharing.epoch, agent.to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                // Started for another agent: its drafts and editors are gone.
                if this.sharing.epoch != epoch {
                    return;
                }
                this.sharing.busy.remove(&key);
                match result {
                    Ok(()) => match &key.1 {
                        Op::Grant | Op::Stop => {
                            this.sharing.drafts.remove(&key.0);
                        }
                        Op::Quota(scope) => {
                            if this
                                .sharing
                                .edit
                                .as_ref()
                                .is_some_and(|e| e.peer == key.0 && &e.scope == scope)
                            {
                                this.sharing.edit = None;
                            }
                        }
                        Op::Reset(_) => {}
                    },
                    Err(AccessError::Conflict) => {
                        this.sharing
                            .errors
                            .insert(key.clone(), AccessError::Conflict.message());
                        if let Some(before) = before {
                            this.sharing.stale.insert(key, before);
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
                            this.sharing
                                .busy_refusals
                                .insert(key.clone(), Hold::new(fresh_from));
                        }
                        this.sharing.errors.insert(key.clone(), err.message());
                        // Show the reservation that is holding it.
                        this.store
                            .update(cx, |s, cx| s.load_peer_sharing(&agent, &peer, cx));
                    }
                    Err(err) => {
                        this.sharing.errors.insert(key, err.message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn sharing_draft(&mut self, peer: &str, cx: &App) -> Option<&mut GrantDraft> {
        let store = self.store.read(cx);
        let outgoing = &store
            .peer_sharing(store.primary_agent_id()?, peer)?
            .access
            .as_ref()?
            .outgoing;
        Some(
            self.sharing
                .drafts
                .entry(peer.to_string())
                .or_insert_with(|| GrantDraft::new(outgoing)),
        )
    }

    /// Edit `peer`'s draft (created from the saved grant on first edit).
    fn edit_draft(&mut self, peer: &str, cx: &mut Context<Self>, f: impl FnOnce(&mut GrantDraft)) {
        // A grant write running (Save or Stop sharing) would drop the edit.
        let writing = [Op::Grant, Op::Stop]
            .into_iter()
            .any(|op| self.sharing.busy.contains(&(peer.to_string(), op)));
        if writing {
            return;
        }
        if let Some(draft) = self.sharing_draft(peer, cx) {
            f(draft);
        }
        self.sharing.errors.remove(&(peer.to_string(), Op::Grant));
        cx.notify();
    }

    /// Stop sharing: No access now. The draft goes once that is saved; a
    /// refusal keeps it.
    fn stop_sharing(&mut self, agent: &str, peer: &str, cx: &mut Context<Self>) {
        self.sharing_write(agent, peer, Op::Stop, &Write::Grant(PeerGrant::None), cx);
    }

    /// Save `peer`'s draft. It first follows what is saved now (as the next
    /// frame would): a change elsewhere blocks the save for the owner to
    /// decide, and the write names the revision the draft was made from, so
    /// a change the app has not seen yet is refused rather than overwritten.
    fn save_grant(&mut self, agent: &str, peer: &str, cx: &mut Context<Self>) {
        let saved = self
            .store
            .read(cx)
            .peer_sharing(agent, peer)
            .and_then(|s| s.access.as_ref())
            .map(|a| a.outgoing.clone());
        let Some(draft) = self.sharing.drafts.get_mut(peer) else {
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

    fn save_quota(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.sharing.edit.as_ref() else {
            return;
        };
        let Some(agent) = self.store.read(cx).primary_agent() else {
            return;
        };
        let (peer, scope) = (edit.peer.clone(), edit.scope.clone());
        let key = (peer.clone(), Op::Quota(scope.clone()));
        let tokens = match access::parse_amount(&self.sharing.amount.read(cx).value(), edit.unit) {
            Ok(tokens) => tokens,
            Err(err) => {
                self.sharing.errors.insert(key, err);
                cx.notify();
                return;
            }
        };
        // Changed elsewhere since the owner looked: show what it is now and
        // let them decide again, rather than changing (or restarting) a
        // limit they have not seen.
        let saved = self
            .store
            .read(cx)
            .peer_sharing(&agent, &peer)
            .and_then(|s| s.access.as_ref())
            .and_then(|a| a.outgoing.quota(&scope))
            .map(|q| q.limit.clone())
            .filter(|l| *l != QuotaLimit::Unlimited);
        let seen = edit
            .existing
            .clone()
            .filter(|l| *l != QuotaLimit::Unlimited);
        if saved != seen {
            let now = saved
                .as_ref()
                .map_or_else(|| "no limit".to_string(), QuotaLimit::label);
            self.sharing.errors.insert(
                key,
                format!(
                    "Not saved: this limit changed elsewhere and is now {now}. \
                     Check it and save again."
                ),
            );
            if let Some(edit) = self.sharing.edit.as_mut() {
                edit.existing = saved;
            }
            cx.notify();
            return;
        }
        let limit = QuotaLimit::Finite {
            limit_tokens: tokens,
            window: edit.window,
        };
        let operation = access::quota_operation(edit.existing.as_ref(), &limit);
        self.sharing_write(
            &agent,
            &peer,
            Op::Quota(scope.clone()),
            &Write::Quota {
                scope,
                operation,
                limit,
            },
            cx,
        );
    }

    fn open_quota_editor(
        &mut self,
        peer: &str,
        scope: QuotaScope,
        existing: Option<QuotaLimit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (text, win, unit) = match &existing {
            Some(QuotaLimit::Finite {
                limit_tokens,
                window,
            }) => {
                let unit = TokenUnit::for_tokens(*limit_tokens);
                (access::amount_text(*limit_tokens, unit), *window, unit)
            }
            _ => (String::new(), QuotaWindow::Daily, TokenUnit::M),
        };
        self.sharing
            .errors
            .remove(&(peer.to_string(), Op::Quota(scope.clone())));
        self.sharing.edit = Some(QuotaEdit {
            peer: peer.to_string(),
            scope,
            window: win,
            unit,
            existing,
        });
        self.sharing.amount.update(cx, |s, cx| {
            s.set_value(SharedString::from(text), window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// The Nodes list with sharing: online peers, then offline peers with
    /// a saved policy.
    pub(super) fn render_sharing_nodes(
        &mut self,
        agent: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The dialog of a machine was closed: its row takes the focus back.
        let store = &self.store;
        self.sharing.restore_row_focus(
            |id, cx| {
                store
                    .read(cx)
                    .runtime(agent)
                    .is_some_and(|rt| access::peer_ids(rt).any(|(p, _)| p == id))
            },
            window,
            cx,
        );
        let p = *palette(cx);
        let Some(rt) = self.store.read(cx).runtime(agent) else {
            return div().into_any_element();
        };
        self.sharing.sync(agent, &rt.sharing);
        let rows: Vec<AnyElement> = access::peer_ids(rt)
            .enumerate()
            .map(|(ix, (id, online))| {
                let peer = PeerView::new(rt, id, online);
                let open = self.sharing.open.as_deref() == Some(id);
                super::mesh::findable_row(
                    || format!("machine-{}", peer.name),
                    self.peer_row(agent, &peer, ix == 0, open, &p, cx),
                )
            })
            .collect();
        if rows.is_empty() {
            self.sharing.edit = None;
            return super::mesh::no_machines(&p);
        }
        kit::card(&p)
            .children(rows)
            .child(kit::card_mask(&p))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn peer_row(
        &self,
        agent: &str,
        peer: &PeerView,
        first: bool,
        open: bool,
        p: &Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let (_, hover) = kit::subtle(p);
        let mono = kit::mono_family(cx);
        let access = peer.access();
        let unsaved = self.sharing.drafts.contains_key(peer.id);
        // Same wording and arrows as the two blocks of the open panel.
        let direction = |outgoing: bool, value: String| {
            h_flex()
                .gap_1()
                .min_w_0()
                .overflow_hidden()
                .child(kit::icon(direction_icon(outgoing), 12., p.dim))
                .child(
                    div()
                        .text_color(p.dim)
                        .child(direction_label(outgoing, &peer.name) + ":"),
                )
                .child(div().truncate().text_color(p.muted).child(value))
        };
        let summary = match access {
            Some(a) => h_flex()
                .gap_3()
                .min_w_0()
                .child(direction(true, access::grant_summary(&a.outgoing.grant)))
                .child(direction(
                    false,
                    access::incoming_summary(a.incoming.as_ref()),
                )),
            None if peer.error().is_some() => h_flex()
                .gap_1()
                .text_color(p.warn)
                .child(kit::icon(IconName::TriangleAlert, 12., p.warn))
                .child("Could not read sharing"),
            None => h_flex().text_color(p.dim).child("Checking sharing…"),
        };
        let id = peer.id.to_owned();
        let a = agent.to_string();
        let row_focus = self.sharing.row_focus(peer.id, cx);
        kit::card_row(first, p)
            .id(kit::keyed("peer", peer.id.to_owned()))
            .track_focus(&row_focus)
            .debug_selector({
                let id = peer.id.to_owned();
                move || format!("peer-row-{id}")
            })
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .when(open, |el| el.bg(hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.sharing.open.as_deref() == Some(id.as_str()) {
                    this.sharing.open = None;
                } else {
                    this.sharing.open = Some(id.clone());
                    // Fresh state for the editor, the peer's side included.
                    this.store
                        .update(cx, |s, cx| s.load_peer_sharing(&a, &id, cx));
                }
                cx.notify();
            }))
            .child(
                div()
                    .when(!peer.online, |el| el.opacity(0.55))
                    .child(kit::identicon(peer.id, 22.)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(div().text_sm().font_semibold().child(peer.name.clone()))
                            .child({
                                let (state, chip) = if !peer.online {
                                    ("offline", kit::icon_chip(IconName::WifiOff, "Offline", p))
                                } else if peer.active_sessions > 0 {
                                    (
                                        "active",
                                        kit::tone_chip(
                                            format!("{} active", peer.active_sessions),
                                            p.success,
                                        ),
                                    )
                                } else {
                                    ("idle", kit::chip("idle", p))
                                };
                                let id = peer.id.to_owned();
                                div()
                                    .debug_selector(move || format!("peer-{state}-{id}"))
                                    .child(chip)
                            })
                            // What the peer may use here (You → peer), led by
                            // the same arrow as that direction.
                            .children({
                                let chips = access
                                    .map(|a| access_chips(&a.outgoing.grant, p))
                                    .unwrap_or_default();
                                let limit = peer.limit_reached();
                                (!chips.is_empty() || limit).then(|| {
                                    let name = &peer.name;
                                    let mut tip = format!(
                                        "{}: what {name} may use on this machine.",
                                        direction_label(true, name)
                                    );
                                    if limit {
                                        tip.push_str(&format!(" {name} used up a limit you set."));
                                    }
                                    h_flex()
                                        .id(kit::keyed("peer-access-chips", peer.id.to_owned()))
                                        .gap_1()
                                        .child(kit::icon(direction_icon(true), 12., p.dim))
                                        .children(chips)
                                        .when(limit, |el| {
                                            el.child(kit::icon_tone_chip(
                                                IconName::Gauge,
                                                "Limit reached",
                                                p.warn,
                                            ))
                                        })
                                        .tooltip(move |window, cx| {
                                            kit::wrap_tip(tip.clone()).build(window, cx)
                                        })
                                })
                            })
                            .when(unsaved, |el| {
                                el.child(
                                    div()
                                        .debug_selector({
                                            let id = peer.id.to_owned();
                                            move || format!("peer-unsaved-{id}")
                                        })
                                        .child(kit::chip("Unsaved changes", p)),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .min_w_0()
                            .text_xs()
                            .text_color(p.muted)
                            // The title is the ID when no name is known.
                            .when(peer.name != short_peer(peer.id), |el| {
                                el.child(div().font_family(mono.clone()).child(short_peer(peer.id)))
                            })
                            .child(kit::copy_button(
                                kit::keyed("copy-node", peer.id.to_owned()),
                                peer.id.to_owned(),
                                "Copy peer ID",
                            ))
                            .child("·")
                            .child(div().flex_1().min_w_0().overflow_hidden().child(summary)),
                    ),
            )
            .child(
                div()
                    .size(px(28.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .child(kit::icon(IconName::ChevronRight, 15., p.muted)),
            )
    }

    /// The machine dialog: the opened machine in a centered modal over the
    /// page (no slide: it appears and disappears at once), with its `Show
    /// their sessions` setting and (for an agent that manages sharing) the
    /// editor of what each side may use. `None` while no row is open.
    pub(super) fn render_machine_modal(
        &mut self,
        radii: Corners<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // Set again below if the editor is drawn.
        self.sharing.edit_drawn.set(false);
        // Owned: the editor below takes `&mut self`.
        let open = self.sharing.open.clone();
        let store = self.store.read(cx);
        let (Some(peer_id), Some(agent)) = (open, store.primary_agent_id()) else {
            self.sharing.edit = None;
            return None;
        };
        let p = *palette(cx);
        let rt = store.runtime(agent)?;
        let managed = store.mesh_access_supported(agent);
        let online = rt.mesh_nodes.iter().any(|n| n.id == peer_id);
        let peer = PeerView::new(rt, &peer_id, online);
        let hostname = rt
            .mesh
            .as_ref()
            .and_then(|m| m.hostname.as_deref())
            .unwrap_or("this machine");
        let show_remote = store.prefs.show_remote_sessions;
        let included = store.prefs.remote_session_peers.contains(&peer_id);
        let (divider, surface) = kit::subtle(&p);

        let include_id = peer_id.clone();
        let sessions_row = h_flex()
            .gap_3()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(divider)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().font_semibold().child("Show their sessions"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .when(!show_remote, |el| {
                                el.debug_selector(|| "machine-sessions-disabled-reason".into())
                            })
                            .child(if show_remote {
                                format!("Sessions of {} appear in Sessions.", peer.name)
                            } else {
                                "Turn on Show remote sessions first.".to_string()
                            }),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "machine-show-sessions".into())
                    .child(
                        Switch::new("sheet-include")
                            .when(show_remote, |s| s.cursor_pointer())
                            .checked(included)
                            .small()
                            .disabled(!show_remote)
                            .on_click(cx.listener(move |this, v: &bool, _, cx| {
                                let v = *v;
                                this.store.update(cx, |s, cx| {
                                    s.set_remote_session_peer(&include_id, v, cx)
                                });
                            })),
                    ),
            );

        let body = if managed {
            self.sharing_panel(agent, &peer, hostname, &p, window, cx)
                .border_t_0()
                .bg(gpui_kit::transparent_black())
                .into_any_element()
        } else {
            self.sharing.edit = None;
            div()
                .p_4()
                .text_sm()
                .text_color(p.muted)
                .child("This agent can't choose what each machine may use.")
                .into_any_element()
        };
        if !self.sharing.edit_drawn.get() {
            self.sharing.edit = None;
        }

        let name = peer.name;
        let card = v_flex()
            .debug_selector(|| "machine-dialog".into())
            .w(px(MODAL_W))
            // Fixed height, so choosing Custom (which adds controls) does not
            // grow the card and move it: the body scrolls instead.
            .h(px(MODAL_H))
            .max_h(relative(0.92))
            .overflow_hidden()
            .rounded(px(16.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .child(
                h_flex()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(divider)
                    .bg(surface.opacity(0.5))
                    .child(kit::identicon(peer.id, 26.))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_semibold().truncate().child(name))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.muted)
                                    .font_family(kit::mono_family(cx))
                                    .child(short_peer(peer.id)),
                            ),
                    )
                    .child(if online {
                        kit::tone_chip("Online", p.success)
                    } else {
                        kit::icon_chip(IconName::WifiOff, "Offline", &p)
                    })
                    .child(
                        kit::flat_icon_btn("machine-modal-close", IconName::X, "Close", &p)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sharing.close_machine();
                                cx.notify();
                            })),
                    ),
            )
            .child(sessions_row)
            .child(
                div()
                    .id("machine-modal-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            );
        Some(self.centered(
            super::agents::modal_scrim("scrim-machine", radii, &p),
            card,
            cx,
        ))
    }

    /// The opened peer: this machine's side (editable), then the peer's.
    fn sharing_panel(
        &mut self,
        agent: &str,
        peer: &PeerView,
        hostname: &str,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Div {
        let (divider, surface) = kit::subtle(p);
        let panel = v_flex()
            .gap_4()
            .px(px(14.4))
            .pt_3()
            .pb_4()
            .border_t_1()
            .border_color(divider)
            .bg(surface.opacity(0.35));
        let Some(access) = peer.access() else {
            let a = agent.to_string();
            let id = peer.id.to_owned();
            return panel.child(match &peer.error() {
                Some(err) => h_flex()
                    .gap_2()
                    .text_sm()
                    .child(kit::icon(IconName::TriangleAlert, 14., p.warn))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(format!("Could not read sharing: {err}")),
                    )
                    .child(
                        kit::flat_btn(
                            kit::keyed("sharing-retry", peer.id.to_owned()),
                            true,
                            true,
                            p,
                        )
                        .child("Try again")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.store
                                .update(cx, |s, cx| s.load_peer_sharing(&a, &id, cx))
                        })),
                    ),
                None => h_flex()
                    .gap_2()
                    .text_sm()
                    .text_color(p.muted)
                    .child(kit::spinner(
                        kit::keyed("sharing-spin", peer.id.to_owned()),
                        13.,
                        p.muted,
                    ))
                    .child("Checking what you share…"),
            });
        };
        // A refresh failed: what shows is the last read, maybe out of date.
        let stale = peer.error().map(|err| {
            let (a, id) = (agent.to_string(), peer.id.to_owned());
            h_flex()
                .debug_selector(|| "sharing-refresh-error".into())
                .gap_2()
                .text_xs()
                .text_color(p.warn)
                .child(kit::icon(IconName::TriangleAlert, 13., p.warn))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .child(format!("Could not refresh, this may be out of date: {err}")),
                )
                .child(
                    kit::flat_btn(
                        kit::keyed("sharing-refresh", peer.id.to_owned()),
                        true,
                        true,
                        p,
                    )
                    .child("Try again")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store
                            .update(cx, |s, cx| s.load_peer_sharing(&a, &id, cx))
                    })),
                )
        });
        // Two separate blocks, one per direction, so a banner or a usage
        // counter can only be read as part of its own direction.
        panel
            .gap_3()
            .children(stale)
            .child(
                direction_block(p)
                    .child(self.outgoing_editor(agent, peer, access, hostname, p, window, cx)),
            )
            .child(direction_block(p).child(incoming_view(peer, access, p)))
    }

    #[allow(clippy::too_many_arguments)]
    fn outgoing_editor(
        &mut self,
        agent: &str,
        peer: &PeerView,
        access: &PeerAccess,
        hostname: &str,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Div {
        let saved = &access.outgoing;
        let draft = self.sharing.drafts.get(peer.id).cloned();
        let grant = draft.as_ref().map_or(&saved.grant, |d| &d.grant).clone();
        let mode = mode_of(&grant);
        let grant_key = (peer.id.to_owned(), Op::Grant);
        let stop_key = (peer.id.to_owned(), Op::Stop);
        let stopping = self.sharing.busy.contains(&stop_key);
        // Stop sharing writes the grant too: no edits while either runs.
        let saving = self.sharing.busy.contains(&grant_key) || stopping;
        let name = peer.name.clone();

        // ---- header: which direction this is, and the quick way out
        let header = h_flex()
            .gap_3()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(direction_title(true, &name, p))
                    .child(subtle_text(p).child(format!(
                        "What {name} may use on {hostname}. {}",
                        match saved.source.as_ref().and_then(|s| s.defaults_label()) {
                            // Nothing saved for the peer: the host defaults apply.
                            Some(defaults) if defaults.is_empty() => format!(
                                "Nothing is saved for {name}, so this machine's default \
                                 applies; a change here saves a setting for it."
                            ),
                            Some(defaults) => format!(
                                "Nothing is saved for {name}: this machine's default for \
                                 {defaults} applies. A change here saves a setting for it."
                            ),
                            None if peer.online => {
                                "Saved here by peer ID; changes apply to new requests.".into()
                            }
                            None =>
                                "Offline now; the saved setting applies when it reconnects.".into(),
                        }
                    ))),
            )
            .when(saved.grant != PeerGrant::None, |el| {
                let (a, id) = (agent.to_string(), peer.id.to_owned());
                el.child(
                    kit::flat_btn(
                        kit::keyed("stop-sharing", peer.id.to_owned()),
                        !stopping,
                        true,
                        p,
                    )
                    .text_color(p.danger)
                    .when(stopping, |el| {
                        el.child(kit::spinner(
                            kit::keyed("stop-spin", peer.id.to_owned()),
                            13.,
                            p.danger,
                        ))
                    })
                    .when(!stopping, |el| {
                        el.child(kit::icon(IconName::Ban, 14., p.danger))
                    })
                    .child("Stop sharing")
                    .tooltip(|window, cx| {
                        kit::wrap_tip(
                            "Set No access now. Limits stay saved; work already running stops \
                                 at its next step.",
                        )
                        .build(window, cx)
                    })
                    .when(!stopping, |el| {
                        el.on_click(
                            cx.listener(move |this, _, _, cx| this.stop_sharing(&a, &id, cx)),
                        )
                    }),
                )
            });

        // ---- mode
        let segment = |m: &'static str, label: &'static str, icon: IconName, this: &Self| {
            let id = peer.id.to_owned();
            let _ = this;
            kit::segment(
                kit::keyed("share-mode", format!("{}-{m}", peer.id)),
                mode == m,
                p,
            )
            .icon(icon)
            .label(label)
            .inactive(saving)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.edit_draft(&id, cx, |d| d.set_mode(m));
            }))
        };
        let modes = h_flex()
            .gap_3()
            .child(
                kit::segment_bar(p)
                    .child(segment("none", "No access", IconName::CircleOff, self))
                    .child(segment(
                        "custom",
                        "Custom",
                        IconName::SlidersHorizontal,
                        self,
                    ))
                    .child(segment(
                        "full",
                        "Full access",
                        IconName::SquareTerminal,
                        self,
                    )),
            )
            .child(subtle_text(p).flex_1().min_w_0().child(match mode {
                "none" => format!("{name} can see this machine in the mesh, nothing more."),
                "custom" => "Only the tools and models you choose below.".to_string(),
                _ => String::new(),
            }));

        let body = match &grant {
            PeerGrant::None => None,
            PeerGrant::Full => Some(full_warning(&name, hostname, p)),
            PeerGrant::Custom {
                sessions,
                filesystem,
                shell,
                ..
            } => Some(self.custom_editor(
                agent,
                peer,
                access,
                &grant,
                (*sessions, *filesystem, *shell),
                saving,
                p,
                window,
                cx,
            )),
        };

        // ---- changed elsewhere while editing
        let conflict = draft
            .as_ref()
            .filter(|d| !d.changed_elsewhere.is_empty())
            .map(|d| {
                let (keep, theirs) = (peer.id.to_owned(), peer.id.to_owned());
                v_flex()
                    .gap_2()
                    .px_3()
                    .py_2p5()
                    .rounded(px(10.))
                    .bg(p.warn.opacity(0.08))
                    .border_1()
                    .border_color(p.warn.opacity(0.25))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .text_sm()
                            .font_semibold()
                            .child(kit::icon(IconName::TriangleAlert, 14., p.warn))
                            .child("Changed elsewhere while you were editing"),
                    )
                    .children(
                        d.changed_elsewhere
                            .iter()
                            .map(|c| subtle_text(p).child(c.clone())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                kit::flat_btn(
                                    kit::keyed("use-theirs", peer.id.to_owned()),
                                    true,
                                    true,
                                    p,
                                )
                                .child("Use the saved version")
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.sharing.drafts.remove(&theirs);
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                kit::flat_btn(
                                    kit::keyed("keep-mine", peer.id.to_owned()),
                                    true,
                                    true,
                                    p,
                                )
                                .child("Keep my changes")
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        let Some(agent) = this.store.read(cx).primary_agent()
                                        else {
                                            return;
                                        };
                                        let saved = this
                                            .store
                                            .read(cx)
                                            .peer_sharing(&agent, &keep)
                                            .and_then(|s| s.access.as_ref())
                                            .map(|a| a.outgoing.clone());
                                        if let (Some(saved), Some(d)) =
                                            (saved, this.sharing.drafts.get_mut(&keep))
                                        {
                                            d.keep_mine(&saved);
                                        }
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
            });

        // ---- save bar
        let footer = draft.as_ref().filter(|d| d.dirty()).map(|d| {
            let problem = d.problem().filter(|_| d.changed_elsewhere.is_empty());
            let can_save = d.can_save() && !saving;
            let full = d.grant == PeerGrant::Full;
            let (discard, save) = (peer.id.to_owned(), peer.id.to_owned());
            let a = agent.to_string();
            h_flex()
                .gap_2()
                .child(
                    subtle_text(p)
                        .flex_1()
                        .min_w_0()
                        .child(problem.unwrap_or_else(|| {
                            format!("Saved now: {}", access::grant_summary(&saved.grant))
                        })),
                )
                .child(
                    kit::flat_btn(kit::keyed("discard", peer.id.to_owned()), !saving, true, p)
                        .child("Discard")
                        .when(!saving, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                this.sharing.drafts.remove(&discard);
                                this.sharing.errors.remove(&(discard.clone(), Op::Grant));
                                cx.notify();
                            }))
                        }),
                )
                .child(
                    if full {
                        kit::danger_btn(kit::keyed("save-grant", peer.id.to_owned()), can_save, p)
                    } else {
                        kit::accent_btn(
                            kit::keyed("save-grant", peer.id.to_owned()),
                            can_save,
                            true,
                            p,
                        )
                    }
                    .when(saving, |el| {
                        el.child(kit::spinner(
                            kit::keyed("save-spin", peer.id.to_owned()),
                            13.,
                            p.muted,
                        ))
                    })
                    .child(match (saving, full) {
                        (true, _) => "Saving…",
                        (false, true) => "Grant full access",
                        (false, false) => "Save changes",
                    })
                    .when(can_save, |el| {
                        el.on_click(
                            cx.listener(move |this, _, _, cx| this.save_grant(&a, &save, cx)),
                        )
                    }),
                )
        });

        let error = |key: &(String, Op)| {
            self.sharing.errors.get(key).map(|e| {
                h_flex()
                    .gap_1p5()
                    .items_start()
                    .text_xs()
                    .text_color(p.danger)
                    .child(kit::icon(IconName::CircleAlert, 13., p.danger))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .child(e.clone()),
                    )
            })
        };
        let grant_error = error(&grant_key);
        let stop_error = error(&stop_key);

        // ---- saved limits that do not apply right now
        let idle_limits = self.idle_limits(agent, peer, access, &grant, p, window, cx);

        v_flex()
            .gap_3()
            .child(header)
            .children(stop_error)
            .child(modes)
            .children(body)
            .children(conflict)
            .children(grant_error)
            .children(footer)
            .children(idle_limits)
    }

    /// Sessions, Files and Shell as one row of pills: each needs the one
    /// before it, so they read as a ladder.
    fn capability_row(
        &self,
        peer: &PeerView,
        (sessions, filesystem, shell): (bool, bool, bool),
        saving: bool,
        p: &Palette,
        cx: &Context<Self>,
    ) -> Div {
        // Sessions, Files and Shell are a ladder (each needs the one before),
        // so they are one choice of level rather than three toggles.
        let level: u8 = match (sessions, filesystem, shell) {
            (true, true, true) => 3,
            (true, true, false) => 2,
            (true, false, _) => 1,
            _ => 0,
        };
        let segment = |lvl: u8, name: &'static str, icon: IconName, label: &'static str| {
            let id = peer.id.to_owned();
            kit::segment(kit::keyed(name, peer.id.to_owned()), level == lvl, p)
                .icon(icon)
                .label(label)
                .inactive(saving)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit_draft(&id, cx, |d| d.set_tool_level(lvl));
                }))
        };
        let summary = match level {
            0 => format!("{} can only use the models you share below.", peer.name),
            1 => format!(
                "{} can list, open, start and prompt sessions here.",
                peer.name
            ),
            2 => format!(
                "{} can run sessions and change files inside their workspace.",
                peer.name
            ),
            _ => format!(
                "{} can run sessions, change workspace files, and use the unsandboxed shell.",
                peer.name
            ),
        };
        v_flex()
            .gap_2()
            .child(
                v_flex()
                    .child(div().text_sm().font_medium().child("Tools"))
                    .child(subtle_text(p).child(format!(
                        "What {} may do here besides using models. Each level includes the ones before it.",
                        peer.name
                    ))),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex().child(
                            kit::segment_bar(p)
                                .child(segment(
                                    0,
                                    "share-models-only",
                                    IconName::Boxes,
                                    "Models only",
                                ))
                                .child(segment(
                                    1,
                                    "share-sessions",
                                    IconName::MessagesSquare,
                                    "Sessions",
                                ))
                                .child(segment(2, "share-files", IconName::Folder, "+ Files"))
                                .child(segment(
                                    3,
                                    "share-shell",
                                    IconName::SquareTerminal,
                                    "+ Shell",
                                )),
                        ),
                    )
                    // What the chosen level allows, as the selector's subtitle.
                    .child(subtle_text(p).whitespace_normal().child(summary)),
            )
    }

    /// "Add provider": a menu of the catalog providers not shared yet.
    fn add_provider_menu(
        &self,
        peer: &PeerView,
        available: &[&ShareableProvider],
        order: &[String],
        saving: bool,
        p: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
        let enabled = !saving && !available.is_empty();
        let trigger = kit::flat_menu_btn(
            kit::keyed("add-provider", peer.id.to_owned()),
            Some(IconName::Plus),
            "Add provider",
            p,
            cx,
        );
        if !enabled {
            return trigger
                .inactive(true)
                .when(available.is_empty() && !saving, |b| {
                    b.tooltip("Every provider on this machine is shared already.")
                })
                .into_any_element();
        }
        let app = cx.entity().downgrade();
        let peer_id = peer.id.to_owned();
        let order = order.to_vec();
        let items: Vec<(String, usize)> = available
            .iter()
            .map(|c| (c.provider_id.clone(), c.models.len()))
            .collect();
        trigger
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for (pid, count) in &items {
                    let (app, peer_id, order, id) =
                        (app.clone(), peer_id.clone(), order.clone(), pid.clone());
                    menu = menu.item(
                        PopupMenuItem::new(format!(
                            "{pid}  ·  {count} model{}",
                            if *count == 1 { "" } else { "s" }
                        ))
                        .on_click(move |_, _, cx| {
                            let _ = app.update(cx, |this, cx| {
                                this.edit_draft(&peer_id, cx, |d| {
                                    d.set_provider(&id, true, &order)
                                });
                            });
                        }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn custom_editor(
        &mut self,
        agent: &str,
        peer: &PeerView,
        access: &PeerAccess,
        grant: &PeerGrant,
        capabilities: (bool, bool, bool),
        saving: bool,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let catalog: Vec<ShareableProvider> = access.shareable_catalog.clone().unwrap_or_default();
        let order: Vec<String> = catalog.iter().map(|c| c.provider_id.clone()).collect();
        let caps = self.capability_row(peer, capabilities, saving, p, cx);

        let shared_ids: Vec<String> = match grant {
            PeerGrant::Custom { providers, .. } => {
                providers.iter().map(|pg| pg.provider_id.clone()).collect()
            }
            _ => Vec::new(),
        };
        // Providers the grant names that this machine no longer offers.
        let missing: Vec<String> = shared_ids
            .iter()
            .filter(|id| !order.contains(id))
            .cloned()
            .collect();
        let available: Vec<&ShareableProvider> = catalog
            .iter()
            .filter(|c| !shared_ids.contains(&c.provider_id))
            .collect();
        let shared: Vec<&ShareableProvider> = catalog
            .iter()
            .filter(|c| shared_ids.contains(&c.provider_id))
            .collect();
        let header = h_flex()
            .gap_3()
            .items_start()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().font_medium().child("Models"))
                    .child(subtle_text(p).child(format!(
                        "Providers set up on this machine that {} may use.",
                        peer.name
                    ))),
            )
            .when(!catalog.is_empty(), |el| {
                el.child(self.add_provider_menu(peer, &available, &order, saving, p, cx))
            });
        let list: AnyElement = if catalog.is_empty() {
            subtle_text(p)
                .px_3()
                .py_2()
                .rounded(px(8.))
                .bg(p.chip)
                .child("This machine has no models to share yet. Set up a provider in Settings → Providers.")
                .into_any_element()
        } else if shared.is_empty() && missing.is_empty() {
            subtle_text(p)
                .px_3()
                .py_2()
                .rounded(px(8.))
                .bg(p.chip)
                .child(format!(
                    "No providers shared yet: {} cannot use any model here. Add one above.",
                    peer.name
                ))
                .into_any_element()
        } else {
            let mut rows: Vec<AnyElement> = Vec::new();
            for provider in &shared {
                rows.push(
                    self.provider_row(
                        agent, peer, access, grant, provider, &order, saving, p, window, cx,
                    )
                    .into_any_element(),
                );
            }
            for id in missing {
                let (pid, order) = (peer.id.to_owned(), order.clone());
                rows.push(
                    h_flex()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(p.border)
                        .bg(p.card)
                        .text_xs()
                        .text_color(p.warn)
                        .child(kit::icon(IconName::TriangleAlert, 12., p.warn))
                        .child(div().flex_1().child(format!(
                            "{id} is shared but not available on this machine right now."
                        )))
                        .child(
                            kit::flat_btn(
                                kit::keyed("drop-provider", format!("{pid}-{id}")),
                                !saving,
                                true,
                                p,
                            )
                            .debug_selector({
                                let id = id.clone();
                                move || format!("drop-provider-{id}")
                            })
                            .child("Stop sharing it")
                            // Not while a save runs: it would not include this.
                            .when(!saving, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.edit_draft(&pid, cx, |d| {
                                        d.set_provider(&id, false, &order)
                                    });
                                }))
                            }),
                        )
                        .into_any_element(),
                );
            }
            // One block per provider: easier to tell apart than rows of a
            // single card once several carry model limits.
            v_flex().gap_2().children(rows).into_any_element()
        };
        v_flex()
            .gap_4()
            .child(caps)
            .child(v_flex().gap_2().child(header).child(list))
            .into_any_element()
    }

    /// One shared provider: its name, which models, its limit, and the
    /// limits of single models underneath.
    #[allow(clippy::too_many_arguments)]
    fn provider_row(
        &mut self,
        agent: &str,
        peer: &PeerView,
        access: &PeerAccess,
        grant: &PeerGrant,
        provider: &ShareableProvider,
        order: &[String],
        saving: bool,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Div {
        use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
        let (divider, _) = kit::subtle(p);
        let mono_family = kit::mono_family(cx);
        let pid = provider.provider_id.clone();
        let selection = shared(grant, &pid).cloned().unwrap_or(ModelSelection::All);
        let count = provider.models.len();
        let all = matches!(selection, ModelSelection::All);
        let picked: Vec<String> = match &selection {
            ModelSelection::All => provider.models.iter().map(|m| m.model_id.clone()).collect(),
            ModelSelection::Selected { model_ids } => model_ids.clone(),
        };
        let models_label = match &selection {
            ModelSelection::All => "All models".to_string(),
            ModelSelection::Selected { model_ids } => {
                format!("{} of {count} models", model_ids.len())
            }
        };
        let row_key = format!("{}/{pid}", peer.id);

        // Header: who, which models, adding a model limit, and stopping
        // the share, kept apart from the limit lines' own actions.
        let (m_peer, m_pid) = (peer.id.to_owned(), pid.clone());
        let models_btn = kit::flat_btn(
            kit::keyed("provider-models", row_key.clone()),
            !saving,
            true,
            p,
        )
        .child(
            div()
                .text_color(if all { p.text } else { p.accent })
                .child(models_label),
        )
        .child(kit::icon(IconName::ChevronDown, 12., p.dim))
        .when(!saving, |el| {
            el.on_click(cx.listener(move |this, _, window, cx| {
                this.open_models_modal(&m_peer, &m_pid, window, cx);
            }))
        });
        // Models of this provider that have a limit of their own.
        let limited = |model: &str| {
            access
                .outgoing
                .quota(&QuotaScope::model(&pid, model))
                .is_some_and(|q| q.limit != QuotaLimit::Unlimited)
        };
        // Add a limit for any other model the peer may use.
        let limitable: Vec<String> = provider
            .models
            .iter()
            .filter(|m| {
                m.finite_quota_supported && picked.contains(&m.model_id) && !limited(&m.model_id)
            })
            .map(|m| m.model_id.clone())
            .collect();
        let add_limit = (!limitable.is_empty() && !saving).then(|| {
            let app = cx.entity().downgrade();
            let (peer_id, pid) = (peer.id.to_owned(), pid.clone());
            kit::flat_menu_btn(
                kit::keyed("limit-model", row_key.clone()),
                Some(IconName::Plus),
                "Limit a model",
                p,
                cx,
            )
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                for model in &limitable {
                    let (app, peer_id, scope) =
                        (app.clone(), peer_id.clone(), QuotaScope::model(&pid, model));
                    menu = menu.item(PopupMenuItem::new(model.clone()).on_click(
                        move |_, window, cx| {
                            let _ = app.update(cx, |this, cx| {
                                this.open_quota_editor(&peer_id, scope.clone(), None, window, cx)
                            });
                        },
                    ));
                }
                menu
            })
        });
        let (r_peer, r_pid, r_order) = (peer.id.to_owned(), pid.clone(), order.to_vec());
        let stop = kit::row_icon_button(
            kit::keyed("provider-remove", row_key.clone()),
            IconName::Trash,
            format!("Stop sharing {pid} with {}", peer.name),
            p,
            cx,
        )
        .label("Stop sharing")
        .px_2()
        .disabled(saving)
        .on_click(cx.listener(move |this, _, _, cx| {
            this.edit_draft(&r_peer, cx, |d| d.set_provider(&r_pid, false, &r_order));
        }));
        let header = h_flex()
            .gap_2()
            .px_3()
            .py_1p5()
            .bg(p.card_hover)
            .border_b_1()
            .border_color(divider)
            .child(kit::provider_icon(&pid, 16., p.text))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_semibold()
                    .text_color(p.text)
                    .child(pid.clone()),
            )
            .child(models_btn)
            .children(add_limit)
            .child(div().flex_1())
            .child(stop);

        // Body: one line per limit, all the same shape (scope, usage,
        // actions). The provider's own limit comes first.
        let scope_label = |text: String, mono: bool, color: Hsla| {
            div()
                .w(px(SCOPE_W))
                .flex_none()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(color)
                .map(|el| {
                    if mono {
                        el.font_family(mono_family.clone())
                    } else {
                        el.font_medium()
                    }
                })
                .child(text)
        };
        let mut lines: Vec<AnyElement> = vec![
            self.quota_line(
                agent,
                peer,
                &access.outgoing,
                &QuotaScope::provider(&pid),
                true,
                scope_label(
                    if all {
                        "All models"
                    } else {
                        "All shared models"
                    }
                    .to_string(),
                    false,
                    p.text,
                ),
                p,
                window,
                cx,
            ),
        ];

        // Single-model limits: only the models the peer may use that have
        // one (or whose limit is being set now). The others' limits are
        // under Saved limits.
        let editing_model = self.sharing.edit.as_ref().and_then(|e| {
            (e.peer == peer.id && e.scope.provider_id == pid)
                .then(|| e.scope.model_id.clone())
                .flatten()
        });
        let catalog = access.shareable_catalog.as_deref().unwrap_or_default();
        for m in &provider.models {
            let scope = QuotaScope::model(&pid, &m.model_id);
            if !in_provider_row(catalog, grant, &scope)
                || (!limited(&m.model_id) && editing_model.as_deref() != Some(m.model_id.as_str()))
            {
                continue;
            }
            lines.push(self.quota_line(
                agent,
                peer,
                &access.outgoing,
                &scope,
                m.finite_quota_supported,
                scope_label(m.model_id.clone(), true, p.text),
                p,
                window,
                cx,
            ));
        }

        // Chosen models this machine no longer lists.
        let gone: Vec<String> = match &selection {
            ModelSelection::Selected { model_ids } => model_ids
                .iter()
                .filter(|s| !provider.models.iter().any(|m| &m.model_id == *s))
                .cloned()
                .collect(),
            ModelSelection::All => Vec::new(),
        };
        for g in gone {
            let (t_peer, t_pid, t_model) = (peer.id.to_owned(), pid.clone(), g.clone());
            lines.push(
                h_flex()
                    .id(kit::keyed("model-gone", format!("{row_key}/{g}")))
                    .min_h(px(28.))
                    .gap_2()
                    .text_xs()
                    .child(kit::icon(IconName::TriangleAlert, 12., p.warn))
                    .child(div().font_family(mono_family.clone()).child(g))
                    .child(div().text_color(p.warn).child(if saving {
                        "not available here now"
                    } else {
                        "not available here now · click to drop"
                    }))
                    // Not while a save runs: it would not include this.
                    .when(!saving, |el| {
                        el.cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.edit_draft(&t_peer, cx, |d| d.toggle_model(&t_pid, &t_model));
                            }))
                    })
                    .into_any_element(),
            );
        }

        let body = v_flex().children(lines.into_iter().enumerate().map(|(ix, line)| {
            div()
                .px_3()
                .py_2()
                .when(ix > 0, |el| el.border_t_1().border_color(divider))
                .child(line)
        }));
        v_flex()
            .rounded(px(10.))
            .overflow_hidden()
            .border_1()
            .border_color(p.border)
            .bg(p.card)
            .child(header)
            .child(body)
    }

    fn open_models_modal(
        &mut self,
        peer: &str,
        provider: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sharing.models_modal = Some((peer.to_string(), provider.to_string()));
        self.sharing.models_query.update(cx, |s, cx| {
            s.set_value(SharedString::default(), window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// The model picker of one shared provider: search, "All models", and
    /// one checkbox row per model. Changes go into the peer's draft.
    pub(super) fn render_share_models_modal(
        &mut self,
        radii: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = *palette(cx);
        let store = self.store.read(cx);
        let (peer, provider_id) = self.sharing.models_modal.as_ref()?;
        // Without its agent or the peer's access there is nothing to pick
        // from: the dialog is closed, not just hidden.
        let Some((agent, access)) = store
            .primary_agent_id()
            .and_then(|agent| Some((agent, store.peer_sharing(agent, peer)?.access.as_ref()?)))
        else {
            self.sharing.models_modal = None;
            return None;
        };
        // Owned once: the listeners below hold them (their clones are cheap).
        let (peer_id, pid) = (
            SharedString::from(peer.clone()),
            SharedString::from(provider_id.clone()),
        );
        let peer_name = store
            .runtime(agent)
            .map_or_else(|| short_peer(&peer_id), |rt| rt.peer_name(&peer_id));
        let models: &[access::ShareableModel] = access
            .shareable_catalog
            .as_ref()
            .and_then(|c| c.iter().find(|c| c.provider_id == *pid))
            .map_or(&[], |c| c.models.as_slice());
        let grant = self
            .sharing
            .drafts
            .get(peer_id.as_ref())
            .map_or(&access.outgoing.grant, |d| &d.grant);
        let selection = shared(grant, &pid);
        let all = matches!(selection, Some(ModelSelection::All));
        let picked: &[String] = match selection {
            Some(ModelSelection::Selected { model_ids }) => model_ids,
            _ => &[],
        };
        let count = models.len();
        let query = self
            .sharing
            .models_query
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let shown: Vec<&str> = models
            .iter()
            .map(|m| m.model_id.as_str())
            .filter(|m| query.is_empty() || m.to_lowercase().contains(&query))
            .collect();

        let close = |this: &mut Self, cx: &mut Context<Self>| {
            this.sharing.models_modal = None;
            cx.notify();
        };
        let (a_peer, a_pid) = (peer_id.clone(), pid.clone());
        let all_row = h_flex()
            .id("share-models-all")
            .gap_3()
            .px_3()
            .py_2()
            .rounded(px(8.))
            .bg(p.card)
            .cursor_pointer()
            .child(
                v_flex()
                    .flex_1()
                    .child(div().text_sm().font_medium().child("All models"))
                    .child(subtle_text(&p).child(format!(
                        "Every one of the {count}, and any {pid} adds later."
                    ))),
            )
            .child(
                kit::switch("share-models-all-switch")
                    .checked(all)
                    .small()
                    .on_click(cx.listener({
                        let (peer_id, pid) = (peer_id.clone(), pid.clone());
                        move |this, v: &bool, _, cx| {
                            let v = *v;
                            this.edit_draft(&peer_id, cx, |d| d.set_all_models(&pid, v, &[]));
                        }
                    })),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.edit_draft(&a_peer, cx, |d| d.set_all_models(&a_pid, !all, &[]));
            }));
        let hover = p.card;
        let mono = kit::mono_family(cx);
        let rows: Vec<AnyElement> = shown
            .iter()
            .map(|&m| {
                let on = all || picked.iter().any(|x| x == m);
                let model = SharedString::from(m.to_owned());
                let (t_peer, t_pid, t_model) = (peer_id.clone(), pid.clone(), model.clone());
                h_flex()
                    .id(kit::keyed("share-model", format!("{peer_id}/{pid}/{m}")))
                    .gap_2p5()
                    .px_3()
                    .py_1p5()
                    .rounded(px(8.))
                    .when(!all, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.edit_draft(&t_peer, cx, |d| d.toggle_model(&t_pid, &t_model));
                            }))
                    })
                    .child(kit::icon(
                        if on {
                            IconName::SquareCheckBig
                        } else {
                            IconName::Square
                        },
                        15.,
                        if all {
                            p.dim
                        } else if on {
                            p.accent
                        } else {
                            p.muted
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_sm()
                            .text_color(if all {
                                p.muted
                            } else if on {
                                p.text
                            } else {
                                p.muted
                            })
                            .child(model),
                    )
                    .into_any_element()
            })
            .collect();
        let footer_text = if all {
            format!("All {count} models")
        } else {
            format!("{} of {count} models", picked.len())
        };
        let search = h_flex()
            .pl_2p5()
            .pr_1()
            .h(px(34.))
            .rounded(px(10.))
            .bg(p.card)
            .border_1()
            .border_color(p.border)
            .child(kit::icon(IconName::Search, 15., p.dim))
            .child(
                Input::new(&self.sharing.models_query)
                    .appearance(false)
                    .flex_1(),
            );
        let card = v_flex()
            .id("share-models-card")
            .w(px(520.))
            .max_h(px(600.))
            .rounded(px(16.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .px_4()
                    .pt_4()
                    .pb_3()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .child(div().font_semibold().child(format!("{pid} models for {peer_name}")))
                            .child(div().text_xs().text_color(p.dim).child(
                                "Which models the peer may use. Limits are set on the provider row.",
                            )),
                    )
                    .child(
                        kit::icon_button("share-models-close", IconName::X, "Close")
                            .on_click(cx.listener(move |this, _, _, cx| close(this, cx))),
                    ),
            )
            .child(v_flex().px_4().gap_2().child(all_row).child(search))
            .child(
                v_flex()
                    .id("share-models-list")
                    .flex_1()
                    .min_h(px(220.))
                    .overflow_y_scroll()
                    .px_2()
                    .py_2()
                    .children(rows)
                    .when(shown.is_empty(), |el| {
                        el.child(
                            div()
                                .p_6()
                                .text_sm()
                                .text_color(p.dim)
                                .text_center()
                                .child(if count == 0 {
                                    "This provider lists no models right now."
                                } else {
                                    "No models match your search."
                                }),
                        )
                    })
                    .map(|el| self.smooth_scroll.region("share-models-list", el)),
            )
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_3()
                    .border_t_1()
                    .border_color(p.border)
                    .child(subtle_text(&p).flex_1().child(footer_text))
                    .child(
                        kit::flat_btn("share-models-done", true, true, &p)
                            .child("Done")
                            .on_click(cx.listener(move |this, _, _, cx| close(this, cx))),
                    ),
            );
        Some(
            div()
                .id("scrim-share-models")
                .absolute()
                .inset_0()
                .rounded_tl(radii.top_left)
                .rounded_tr(radii.top_right)
                .rounded_bl(radii.bottom_left)
                .rounded_br(radii.bottom_right)
                .bg(black().opacity(if p.dark { 0.55 } else { 0.28 }))
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(move |this, _, _, cx| close(this, cx)))
                .child(card)
                .into_any_element(),
        )
    }

    /// One limit: its amount, usage and actions, or its editor.
    #[allow(clippy::too_many_arguments)]
    fn quota_line(
        &mut self,
        agent: &str,
        peer: &PeerView,
        outgoing: &Outgoing,
        scope: &QuotaScope,
        finite_supported: bool,
        label: impl IntoElement,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let quota = outgoing.quota(scope);
        let set_key = (peer.id.to_owned(), Op::Quota(scope.clone()));
        let reset_key = (peer.id.to_owned(), Op::Reset(scope.clone()));
        let busy = self.sharing.busy.contains(&set_key) || self.sharing.busy.contains(&reset_key);
        let error = self
            .sharing
            .errors
            .get(&set_key)
            .or_else(|| self.sharing.errors.get(&reset_key))
            .cloned();
        let editing = self
            .sharing
            .edit
            .as_ref()
            .is_some_and(|e| e.peer == peer.id && e.scope == *scope);
        let finite = quota.is_some_and(|q| matches!(q.limit, QuotaLimit::Finite { .. }));
        // Busy is not a failure: a calm note, not red.
        let waiting = self.sharing.busy_refusals.contains_key(&set_key)
            || self.sharing.busy_refusals.contains_key(&reset_key);
        let tone = if waiting { p.warn } else { p.danger };
        let error_el = error.map(|e| {
            h_flex()
                .gap_1p5()
                .items_start()
                .text_xs()
                .text_color(tone)
                .child(kit::icon(
                    if waiting {
                        IconName::Hourglass
                    } else {
                        IconName::CircleAlert
                    },
                    12.,
                    tone,
                ))
                .child(div().flex_1().min_w_0().whitespace_normal().child(e))
        });
        if editing {
            // Keep the scope label so the editor stays in the value column.
            return h_flex()
                .items_start()
                .gap_2()
                .child(label)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(self.quota_editor(agent, peer, scope, busy, p, window, cx))
                        .children(error_el),
                )
                .into_any_element();
        }
        // One id stem for the line's elements (cheap to clone).
        let key = SharedString::from(format!("{}-{}", peer.id, scope.key()));
        let line = h_flex()
            .gap_2()
            .min_h(px(28.))
            .child(label)
            .child(match quota {
                Some(q) if finite => {
                    let fraction = access::usage_fraction(q).unwrap_or(0.);
                    let bar_color = if q.exhausted() { p.warn } else { p.accent };
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .child(q.limit.label())
                                        .id(kit::keyed("limit-exact", key.clone()))
                                        .tooltip({
                                            let exact = match q.limit {
                                                QuotaLimit::Finite { limit_tokens, .. } => {
                                                    access::exact_tokens(limit_tokens)
                                                }
                                                QuotaLimit::Unlimited => String::new(),
                                            };
                                            move |window, cx| {
                                                kit::wrap_tip(exact.clone()).build(window, cx)
                                            }
                                        }),
                                )
                                .when(q.exhausted(), |el| {
                                    el.child(kit::tone_chip("used up", p.warn))
                                })
                                .when(!q.active, |el| el.child(kit::chip("not applied", p))),
                        )
                        .child(div().h(px(4.)).w_full().rounded_full().bg(p.chip).child(
                            div().h_full().rounded_full().bg(bar_color).w(relative(
                                fraction.max(if fraction > 0. { 0.02 } else { 0. }),
                            )),
                        ))
                        .child(subtle_text(p).child(access::usage_line(q, now_ms())))
                }
                Some(q) => h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .text_xs()
                    .text_color(p.muted)
                    .child("No limit")
                    .when(q.usage.used() > 0, |el| {
                        el.child("·").child(access::usage_line(q, now_ms()))
                    }),
                None => h_flex()
                    .flex_1()
                    .text_xs()
                    .text_color(p.muted)
                    .child("No limit"),
            })
            .when(busy, |el| {
                el.child(kit::spinner(
                    kit::keyed("quota-spin", key.clone()),
                    13.,
                    p.muted,
                ))
            })
            .when(!busy && finite_supported, |el| {
                let (peer_id, s, existing) = (
                    peer.id.to_owned(),
                    scope.clone(),
                    quota.map(|q| q.limit.clone()),
                );
                el.child(
                    kit::flat_btn(kit::keyed("quota-edit", key.clone()), true, true, p)
                        .child(if finite { "Change" } else { "Set limit" })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_quota_editor(
                                &peer_id,
                                s.clone(),
                                existing.clone(),
                                window,
                                cx,
                            )
                        })),
                )
            })
            // Less frequent actions of a limit in one menu; both apply now.
            .when(!busy && finite, |el| {
                use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
                let app = cx.entity().downgrade();
                let (a, peer_id, s) = (agent.to_string(), peer.id.to_owned(), scope.clone());
                el.child(
                    kit::row_icon_button(
                        kit::keyed("quota-menu", key.clone()),
                        IconName::Ellipsis,
                        "Limit actions",
                        p,
                        cx,
                    )
                    .dropdown_menu_with_anchor(
                        Anchor::TopRight,
                        move |menu, _, _| {
                            let (app1, a1, p1, s1) =
                                (app.clone(), a.clone(), peer_id.clone(), s.clone());
                            let (app2, a2, p2, s2) =
                                (app.clone(), a.clone(), peer_id.clone(), s.clone());
                            menu.item(
                                PopupMenuItem::new("Reset usage now")
                                    .icon(Icon::new(IconName::RotateCcw))
                                    .on_click(move |_, _, cx| {
                                        let _ = app1.update(cx, |this, cx| {
                                            this.sharing_write(
                                                &a1,
                                                &p1,
                                                Op::Reset(s1.clone()),
                                                &Write::Reset(s1.clone()),
                                                cx,
                                            )
                                        });
                                    }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new("Remove limit")
                                    .icon(Icon::new(IconName::X))
                                    .on_click(move |_, _, cx| {
                                        let _ = app2.update(cx, |this, cx| {
                                            this.sharing_write(
                                                &a2,
                                                &p2,
                                                Op::Quota(s2.clone()),
                                                &Write::Quota {
                                                    scope: s2.clone(),
                                                    operation: access::QuotaOperation::Reconfigure,
                                                    limit: QuotaLimit::Unlimited,
                                                },
                                                cx,
                                            )
                                        });
                                    }),
                            )
                        },
                    ),
                )
            });
        v_flex()
            .gap_1()
            .child(line)
            .children(error_el)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn quota_editor(
        &self,
        _agent: &str,
        peer: &PeerView,
        scope: &QuotaScope,
        busy: bool,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Div {
        let Some(edit) = self.sharing.edit.as_ref() else {
            return div();
        };
        self.sharing.edit_drawn.set(true);
        let key = format!("{}-{}", peer.id, scope.key());
        let text = self.sharing.amount.read(cx).value().to_string();
        let parsed = access::parse_amount(&text, edit.unit);
        let new_limit = parsed.as_ref().ok().map(|&tokens| QuotaLimit::Finite {
            limit_tokens: tokens,
            window: edit.window,
        });
        let restarts = match (&edit.existing, &new_limit) {
            (Some(QuotaLimit::Finite { .. }), Some(limit)) => {
                access::quota_operation(edit.existing.as_ref(), limit)
                    == access::QuotaOperation::Reconfigure
            }
            _ => false,
        };
        let focused = self
            .sharing
            .amount
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let windows = kit::segment_bar(p).children(QuotaWindow::ALL.into_iter().map(|w| {
            kit::segment(
                kit::keyed("quota-window", format!("{key}-{}", w.label())),
                edit.window == w,
                p,
            )
            .label(w.label())
            .inactive(busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(e) = this.sharing.edit.as_mut() {
                    e.window = w;
                }
                cx.notify();
            }))
        }));
        let hint = match &parsed {
            Ok(tokens) => format!(
                "{} · {}",
                access::exact_tokens(*tokens),
                edit.window.describe()
            ),
            Err(_) if text.trim().is_empty() => edit.window.describe().to_string(),
            Err(err) => err.clone(),
        };
        let units = kit::segment_bar(p).children(TokenUnit::ALL.into_iter().map(|u| {
            kit::segment(
                kit::keyed("quota-unit", format!("{key}-{}", u.label())),
                edit.unit == u,
                p,
            )
            .label(u.label())
            .inactive(busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(e) = this.sharing.edit.as_mut() {
                    e.unit = u;
                }
                cx.notify();
            }))
        }));
        v_flex()
            .gap_2()
            .px_3()
            .py_2p5()
            .rounded(px(8.))
            .bg(p.chip)
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .child(format!("Limit for {}", scope.label())),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        kit::field_shell(focused, p).w(px(120.)).h(px(32.)).child(
                            Input::new(&self.sharing.amount)
                                .appearance(false)
                                .aria_label("Limit amount")
                                .disabled(busy)
                                .flex_1(),
                        ),
                    )
                    .child(units)
                    .child(windows)
                    .child(div().flex_1())
                    .child(
                        kit::flat_btn(kit::keyed("quota-cancel", key.clone()), !busy, true, p)
                            .child("Cancel")
                            .when(!busy, |el| {
                                el.on_click(cx.listener(|this, _, _, cx| {
                                    this.sharing.edit = None;
                                    cx.notify();
                                }))
                            }),
                    )
                    .child(
                        kit::soft_accent_btn(kit::keyed("quota-save", key), !busy && parsed.is_ok(), p)
                            .child(if busy { "Saving…" } else { "Save limit" })
                            .when(!busy && parsed.is_ok(), |el| {
                                el.on_click(cx.listener(|this, _, _, cx| this.save_quota(cx)))
                            }),
                    ),
            )
            .child(
                subtle_text(p)
                    .text_color(if parsed.is_err() && !text.trim().is_empty() {
                        p.warn
                    } else {
                        p.muted
                    })
                    .child(hint),
            )
            .when(restarts, |el| {
                el.child(subtle_text(p).child(
                    "Changing how it resets starts a new period now; usage so far stays in the old one.",
                ))
            })
    }

    /// Saved limits a Custom grant does not apply (the provider or model is
    /// not shared). Hidden under No access and Full access, where limits do
    /// not apply at all and the list would only be noise; they come back
    /// with Custom.
    #[allow(clippy::too_many_arguments)]
    fn idle_limits(
        &mut self,
        agent: &str,
        peer: &PeerView,
        access: &PeerAccess,
        grant: &PeerGrant,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !matches!(grant, PeerGrant::Custom { .. }) {
            return None;
        }
        let catalog = access.shareable_catalog.as_deref().unwrap_or_default();
        let idle: Vec<PeerQuota> = access
            .outgoing
            .quotas
            .iter()
            .filter(|q| {
                q.limit != QuotaLimit::Unlimited && !in_provider_row(catalog, grant, &q.scope)
            })
            .cloned()
            .collect();
        if idle.is_empty() {
            return None;
        }
        let why = "Limits of providers or models that are not shared, or not available here now.";
        let mut rows = Vec::new();
        for q in idle {
            let label = div()
                .w(px(SCOPE_W))
                .flex_none()
                .truncate()
                .text_xs()
                .text_color(p.muted)
                .child(q.scope.label());
            rows.push(self.quota_line(
                agent,
                peer,
                &access.outgoing,
                &q.scope,
                true,
                label,
                p,
                window,
                cx,
            ));
        }
        Some(
            v_flex()
                .gap_2()
                .child(
                    v_flex()
                        .child(div().text_sm().font_medium().child("Saved limits"))
                        .child(subtle_text(p).child(why)),
                )
                .children(rows)
                .into_any_element(),
        )
    }
}

/// Arrow of a direction: up-right for what goes out to the peer, down-left
/// for what comes in from it.
fn direction_icon(outgoing: bool) -> IconName {
    if outgoing {
        IconName::ArrowUpRight
    } else {
        IconName::ArrowDownLeft
    }
}

/// "You → peer" or "peer → you", the same in the row and the open panel.
fn direction_label(outgoing: bool, name: &str) -> String {
    if outgoing {
        format!("You → {name}")
    } else {
        format!("{name} → you")
    }
}

/// Heading of one direction block: its arrow in a small tile, then the label.
fn direction_title(outgoing: bool, name: &str, p: &Palette) -> Div {
    h_flex()
        .gap_2()
        .child(
            div()
                .flex_none()
                .size(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .bg(p.chip)
                .child(kit::icon(direction_icon(outgoing), 13., p.text)),
        )
        .child(
            div()
                .text_sm()
                .font_semibold()
                .child(direction_label(outgoing, name)),
        )
}

/// Bordered block holding one direction of a peer's sharing.
fn direction_block(p: &Palette) -> Div {
    let (_, surface) = kit::subtle(p);
    v_flex()
        .p_3()
        .rounded(px(12.))
        .border_1()
        .border_color(p.border)
        .bg(surface)
}

/// The peer's side: what it lets this machine use. Read-only.
fn incoming_view(peer: &PeerView, access: &PeerAccess, p: &Palette) -> Div {
    let name = peer.name.clone();
    let title = v_flex()
        .gap_0p5()
        .child(direction_title(false, &name, p))
        .child(subtle_text(p).child(format!(
            "What {name} lets you use on it. Set on {name}; read-only here."
        )));
    let body = match &access.incoming {
        Some(Incoming::Granted { effective, quotas }) => {
            let mut can: Vec<&str> = Vec::new();
            if effective.sessions {
                can.push("Sessions");
            }
            if effective.filesystem {
                can.push("Files");
            }
            if effective.shell {
                can.push("Shell");
            }
            let lead = match effective.mode {
                access::AccessMode::Full => format!("Full access to {name}."),
                access::AccessMode::Custom if can.is_empty() && effective.providers.is_empty() => {
                    "Nothing yet.".to_string()
                }
                access::AccessMode::Custom => String::new(),
            };
            v_flex()
                .gap_1p5()
                .when(!lead.is_empty(), |el| el.child(subtle_text(p).child(lead)))
                .when(!can.is_empty(), |el| {
                    el.child(
                        h_flex()
                            .gap_1()
                            .children(can.into_iter().map(|c| kit::chip(c, p))),
                    )
                })
                .children(effective.providers.iter().map(|pg| {
                    let limits: Vec<&PeerQuota> = quotas
                        .iter()
                        .filter(|q| q.scope.provider_id == pg.provider_id)
                        .collect();
                    v_flex()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_2()
                                .text_xs()
                                .child(div().font_semibold().child(pg.provider_id.clone()))
                                .child(div().text_color(p.muted).child(match &pg.models {
                                    ModelSelection::All => "all models".to_string(),
                                    ModelSelection::Selected { model_ids } => model_ids.join(", "),
                                })),
                        )
                        .children(
                            limits
                                .into_iter()
                                .filter(|q| q.limit != QuotaLimit::Unlimited)
                                .map(|q| {
                                    subtle_text(p).child(format!(
                                        "{}: {} · {}",
                                        q.scope
                                            .model_id
                                            .clone()
                                            .unwrap_or_else(|| "All models".into()),
                                        q.limit.label(),
                                        access::usage_line(q, now_ms())
                                    ))
                                }),
                        )
                }))
        }
        Some(Incoming::Denied) => v_flex().child(subtle_text(p).child(format!(
            "Nothing. {name} has not shared anything with this machine."
        ))),
        Some(Incoming::Unavailable) | None => {
            v_flex().child(subtle_text(p).child(if peer.online {
                format!("Could not ask {name} right now.")
            } else {
                format!("Unknown while {name} is offline.")
            }))
        }
        Some(Incoming::Incompatible) => v_flex().child(subtle_text(p).child(format!(
            "{name} runs an older QueryMT that cannot report what it shares."
        ))),
    };
    v_flex().gap_2().child(title).child(body)
}

/// Full, said plainly, naming who may use what so it cannot be read as
/// being about the other direction.
fn full_warning(name: &str, hostname: &str, p: &Palette) -> AnyElement {
    h_flex()
        .debug_selector(|| "full-warning".into())
        .items_start()
        .gap_1p5()
        .px_3()
        .py_2()
        .rounded(px(10.))
        .bg(p.warn.opacity(0.08))
        .border_1()
        .border_color(p.warn.opacity(0.3))
        .text_sm()
        // The icon keeps its size and sits on the first line.
        .child(
            div()
                .flex_none()
                .pt(px(2.))
                .child(kit::icon(IconName::ShieldAlert, 15., p.warn)),
        )
        // Text in a flex row only wraps in a box that may shrink.
        .child(div().flex_1().min_w_0().whitespace_normal().child(format!(
            "Full: {name} may use everything on {hostname}, including the unsandboxed shell, \
             with no limits."
        )))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::{Page, QmtApp};
    use super::Op;
    use crate::store::mesh_access::{GET, PeerGrant, SET_ACCESS, Write};

    struct Harness {
        handle: gpui_kit::AnyWindowHandle,
        app: gpui_kit::Entity<QmtApp>,
        rpc: std::rc::Rc<crate::rpc::RpcClient>,
        requests: async_channel::Receiver<String>,
    }

    impl Harness {
        fn next(&self) -> Value {
            serde_json::from_str(&self.requests.try_recv().expect("a request")).unwrap()
        }

        fn reply(&self, request: &Value, body: Value, cx: &mut gpui_kit::TestAppContext) {
            let mut message = json!({ "id": request["id"] });
            if body.get("code").is_some() {
                message["error"] = body;
            } else {
                message["result"] = body;
            }
            self.rpc.handle(&message.to_string());
            cx.run_until_parked();
        }

        fn render(&self, cx: &mut gpui_kit::TestAppContext) {
            use gpui_kit::AppContext as _;
            use gpui_kit::test::TestWindowExt as _;
            cx.update_window(self.handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
    }

    fn access(revision: &str, grant: Value) -> Value {
        json!({
            "version": 1, "peer_id": "peer-a-id",
            "outgoing": { "revision": revision, "grant": grant, "quotas": [] },
            "incoming": { "status": "unavailable" },
            "shareable_catalog": [{ "provider_id": "codex", "models": [
                { "model_id": "gpt-6.2-sol", "finite_quota_supported": true } ] }]
        })
    }

    /// The Mesh page of an agent with mesh access v1 and one peer, `peer-a`,
    /// whose sharing has loaded (No access, revision `r1`) and is open.
    fn harness(cx: &mut gpui_kit::TestAppContext) -> Harness {
        use gpui_kit::AppContext as _;
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::launch::peer_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        // A peer with a saved policy, so its row and panel render.
        store.runtime_mut_for_test("test-agent").managed_peers = vec!["peer-a-id".into()];
        store.runtime_mut_for_test("test-agent").capabilities = Some(json!({
            "features": { "mesh": true },
            "mesh_access_version": 1,
            "methods": [GET, SET_ACCESS],
        }));
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|_| store);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        let h = Harness {
            handle,
            app,
            rpc,
            requests,
        };
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.page = Page::Mesh;
                app.sharing.open = Some("peer-a-id".into());
                app.store.update(cx, |s, cx| {
                    s.load_peer_sharing("test-agent", "peer-a-id", cx)
                });
            })
        });
        cx.run_until_parked();
        let read = h.next();
        assert_eq!(read["method"], "_querymt/mesh/getPeerAccess");
        h.reply(&read, access("r1", json!({ "mode": "none" })), cx);
        h.render(cx);
        h
    }

    #[gpui_kit::test]
    fn full_access_saves_and_clears_the_draft(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.edit_draft("peer-a-id", cx, |d| d.set_mode("full"));
                assert!(app.sharing.drafts["peer-a-id"].can_save());
            })
        });
        h.render(cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                let grant = app.sharing.drafts["peer-a-id"].grant.clone();
                app.sharing_write(
                    "test-agent",
                    "peer-a-id",
                    Op::Grant,
                    &Write::Grant(grant),
                    cx,
                );
            })
        });
        cx.run_until_parked();
        let write = h.next();
        assert_eq!(write["method"], "_querymt/mesh/setPeerAccess");
        assert_eq!(write["params"]["expected_revision"], "r1");
        assert_eq!(write["params"]["grant"], json!({ "mode": "full" }));
        h.reply(
            &write,
            json!({ "version": 1, "peer_id": "peer-a-id", "outgoing": {
                "revision": "r2", "grant": { "mode": "full" }, "quotas": [] } }),
            cx,
        );
        h.render(cx);
        cx.update(|cx| {
            let app = h.app.read(cx);
            assert!(app.sharing.drafts.is_empty(), "saved: the draft is gone");
            let saved = app
                .store
                .read(cx)
                .peer_sharing("test-agent", "peer-a-id")
                .and_then(|s| s.access.clone())
                .unwrap();
            assert_eq!(saved.outgoing.grant, PeerGrant::Full);
        });
    }

    #[gpui_kit::test]
    fn a_stale_save_shows_what_changed(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.edit_draft("peer-a-id", cx, |d| d.set_mode("custom"));
                app.edit_draft("peer-a-id", cx, |d| d.set_sessions(true));
                let grant = app.sharing.drafts["peer-a-id"].grant.clone();
                app.sharing_write(
                    "test-agent",
                    "peer-a-id",
                    Op::Grant,
                    &Write::Grant(grant),
                    cx,
                );
            })
        });
        cx.run_until_parked();
        let write = h.next();
        h.reply(
            &write,
            json!({ "code": -32000, "message": "grant revision changed", "data": {
                "code": "mesh_access_conflict", "expected_revision": "r1", "actual_revision": "r9" } }),
            cx,
        );
        // Another client granted Full meanwhile: read back, never retried.
        let read = h.next();
        assert_eq!(read["method"], "_querymt/mesh/getPeerAccess");
        h.reply(&read, access("r9", json!({ "mode": "full" })), cx);
        h.render(cx);
        assert!(h.requests.try_recv().is_err(), "no automatic retry");
        cx.update(|cx| {
            let app = h.app.read(cx);
            let draft = &app.sharing.drafts["peer-a-id"];
            assert_eq!(
                draft.changed_elsewhere,
                vec!["Access changed from No access to Full access."]
            );
            assert!(!draft.can_save(), "the owner decides first");
            let error = &app.sharing.errors[&("peer-a-id".to_string(), Op::Grant)];
            assert!(error.starts_with("Not saved: sharing for this peer changed elsewhere."));
            assert!(error.contains("No access to Full access"));
        });
    }

    #[gpui_kit::test]
    fn providers_are_added_and_models_picked_in_the_modal(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.edit_draft("peer-a-id", cx, |d| d.set_mode("custom"));
                // Custom starts with no provider: the list shows only what is shared.
                assert!(matches!(
                    &app.sharing.drafts["peer-a-id"].grant,
                    PeerGrant::Custom { providers, .. } if providers.is_empty()
                ));
                app.edit_draft("peer-a-id", cx, |d| {
                    d.set_provider("codex", true, &["codex".to_string()])
                });
            })
        });
        h.render(cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.sharing.models_modal = Some(("peer-a-id".into(), "codex".into()));
                cx.notify();
            })
        });
        h.render(cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.edit_draft("peer-a-id", cx, |d| d.set_all_models("codex", false, &[]));
                app.edit_draft("peer-a-id", cx, |d| d.toggle_model("codex", "gpt-6.2-sol"));
                assert!(app.sharing.close_editor(), "Escape closes the picker");
                assert!(app.sharing.models_modal.is_none());
            })
        });
        h.render(cx);
        cx.update(|cx| {
            let app = h.app.read(cx);
            assert_eq!(
                crate::store::mesh_access::grant_summary(&app.sharing.drafts["peer-a-id"].grant),
                "codex (gpt-6.2-sol)"
            );
        });
    }

    #[gpui_kit::test]
    fn the_shell_switch_is_saved_and_read_back(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.edit_draft("peer-a-id", cx, |d| d.set_mode("custom"));
                app.edit_draft("peer-a-id", cx, |d| d.set_shell(true));
                let grant = app.sharing.drafts["peer-a-id"].grant.clone();
                app.sharing_write(
                    "test-agent",
                    "peer-a-id",
                    Op::Grant,
                    &Write::Grant(grant),
                    cx,
                );
            })
        });
        h.render(cx);
        cx.run_until_parked();
        let write = h.next();
        let grant = json!({ "mode": "custom", "sessions": true, "filesystem": true,
                            "shell": true, "providers": [] });
        assert_eq!(write["params"]["grant"], grant);
        h.reply(
            &write,
            json!({ "version": 1, "peer_id": "peer-a-id", "outgoing": {
                "revision": "r2", "grant": grant, "quotas": [] } }),
            cx,
        );
        h.render(cx);
        cx.update(|cx| {
            let app = h.app.read(cx);
            assert!(app.sharing.drafts.is_empty(), "saved: the draft is gone");
            let saved = app
                .store
                .read(cx)
                .peer_sharing("test-agent", "peer-a-id")
                .and_then(|s| s.access.clone())
                .unwrap();
            assert_eq!(
                crate::store::mesh_access::grant_summary(&saved.outgoing.grant),
                "Sessions, files, shell"
            );
        });
    }

    use super::{Hold, in_provider_row};
    use crate::store::mesh_access::{
        GrantDraft, ModelSelection, PeerQuota, ProviderGrant, QuotaScope, ShareableProvider,
    };

    /// The saved state moves on before the next frame (`peer-a`, a read
    /// replying `access`), so the draft has not followed it yet.
    fn moved_on(h: &Harness, access: Value, cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.store.update(cx, |s, cx| {
                    s.load_peer_sharing("test-agent", "peer-a-id", cx)
                })
            })
        });
        cx.run_until_parked();
        let read = h.next();
        h.reply(&read, access, cx);
    }

    /// Off the Mesh page: no frame lets the draft follow a change before
    /// Save does (the moment between a change arriving and the next frame).
    fn no_frames(h: &Harness, cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| h.app.update(cx, |app, _| app.page = Page::Inbox));
    }

    fn custom_draft(h: &Harness, cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.edit_draft("peer-a-id", cx, |d| d.set_mode("custom"));
                app.edit_draft("peer-a-id", cx, |d| d.set_sessions(true));
            })
        });
    }

    fn save_grant(h: &Harness, cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            h.app
                .update(cx, |app, cx| app.save_grant("test-agent", "peer-a-id", cx))
        });
        cx.run_until_parked();
    }

    /// Save names the revision the draft was made from. A newer one with
    /// the same grant (a limit changed) is followed; a newer grant is not
    /// overwritten.
    #[gpui_kit::test]
    fn save_names_the_revision_the_draft_follows(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        custom_draft(&h, cx);
        no_frames(&h, cx);
        moved_on(&h, access("r2", json!({ "mode": "none" })), cx);
        save_grant(&h, cx);
        let write = h.next();
        assert_eq!(write["method"], "_querymt/mesh/setPeerAccess");
        assert_eq!(write["params"]["expected_revision"], "r2");
    }

    #[gpui_kit::test]
    fn save_does_not_overwrite_a_grant_it_has_not_shown(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        custom_draft(&h, cx);
        no_frames(&h, cx);
        moved_on(&h, access("r2", json!({ "mode": "full" })), cx);
        save_grant(&h, cx);
        assert!(h.requests.try_recv().is_err(), "nothing written");
        cx.update(|cx| {
            let draft = &h.app.read(cx).sharing.drafts["peer-a-id"];
            assert!(!draft.changed_elsewhere.is_empty());
            assert!(!draft.can_save());
        });
    }

    fn sol() -> QuotaScope {
        QuotaScope::model("codex", "gpt-6.2-sol")
    }

    /// Custom: codex with gpt-6.2-sol, so its limit line is on the page.
    fn codex_shared() -> Value {
        json!({ "mode": "custom", "sessions": false, "filesystem": false, "shell": false,
                "providers": [{ "provider_id": "codex",
                    "models": { "mode": "selected", "model_ids": ["gpt-6.2-sol"] } }] })
    }

    /// Open the limit editor for `sol` with nothing set, and type 5 (M).
    fn edit_limit(h: &Harness, cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        cx.update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.open_quota_editor("peer-a-id", sol(), None, window, cx);
                app.sharing
                    .amount
                    .update(cx, |s, cx| s.set_value("5", window, cx));
            })
        })
        .unwrap();
    }

    /// The limit changed elsewhere while its editor was open: nothing is
    /// saved until the owner has seen it, then the change is based on it.
    #[gpui_kit::test]
    fn a_limit_changed_while_editing_is_shown_first(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        moved_on(&h, access("r1b", codex_shared()), cx);
        edit_limit(&h, cx);
        let mut theirs = access("r2", codex_shared());
        theirs["outgoing"]["quotas"] = json!([{
            "scope": { "provider_id": "codex", "model_id": "gpt-6.2-sol" },
            "limit": { "kind": "finite", "limit_tokens": "2000000", "window": "daily" },
            "active": true,
            "usage": { "known_tokens": "1500000", "estimated_tokens": "0",
                       "has_unknown_usage": false }
        }]);
        moved_on(&h, theirs, cx);
        cx.update(|cx| h.app.update(cx, |app, cx| app.save_quota(cx)));
        cx.run_until_parked();
        assert!(h.requests.try_recv().is_err(), "nothing written");
        cx.update(|cx| {
            let app = h.app.read(cx);
            let error = &app.sharing.errors[&("peer-a-id".to_string(), Op::Quota(sol()))];
            assert!(
                error.contains("changed elsewhere and is now 2M tokens a day"),
                "{error}"
            );
        });
        // Saved again: an update of that limit, which keeps its usage.
        cx.update(|cx| h.app.update(cx, |app, cx| app.save_quota(cx)));
        cx.run_until_parked();
        let write = h.next();
        assert_eq!(write["method"], "_querymt/mesh/setPeerQuota");
        assert_eq!(write["params"]["operation"], "update");
    }

    /// Another agent's page starts afresh, and a write started for the
    /// previous one does not touch it.
    #[gpui_kit::test]
    fn another_agent_starts_afresh(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        custom_draft(&h, cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.stop_sharing("test-agent", "peer-a-id", cx)
            })
        });
        cx.run_until_parked();
        let write = h.next();
        let base = crate::store::mesh_access::Outgoing {
            source: None,
            revision: "o1".into(),
            grant: PeerGrant::None,
            quotas: Vec::new(),
        };
        cx.update(|cx| {
            h.app.update(cx, |app, _| {
                // Off the Mesh page, so no frame switches back meanwhile.
                app.page = Page::Inbox;
                app.sharing.sync("other-agent", &Default::default());
                assert!(app.sharing.drafts.is_empty());
                assert!(app.sharing.busy.is_empty());
                // The other agent's draft for a peer with the same ID.
                let mut draft = GrantDraft::new(&base);
                draft.set_mode("full");
                app.sharing.drafts.insert("peer-a-id".into(), draft);
            })
        });
        h.reply(
            &write,
            json!({ "version": 1, "peer_id": "peer-a-id", "outgoing": {
                "revision": "r2", "grant": { "mode": "none" }, "quotas": [] } }),
            cx,
        );
        cx.update(|cx| {
            let app = h.app.read(cx);
            assert!(app.sharing.drafts.contains_key("peer-a-id"), "untouched");
        });
    }

    /// No edits while Stop sharing runs: its success would drop them.
    #[gpui_kit::test]
    fn no_edits_while_stopping(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        moved_on(&h, access("r2", codex_shared()), cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.stop_sharing("test-agent", "peer-a-id", cx);
                app.edit_draft("peer-a-id", cx, |d| d.set_mode("full"));
                assert!(!app.sharing.drafts.contains_key("peer-a-id"));
            })
        });
    }

    /// Stop sharing refused: the owner's draft is still there.
    #[gpui_kit::test]
    fn a_refused_stop_keeps_the_draft(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        custom_draft(&h, cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.stop_sharing("test-agent", "peer-a-id", cx)
            })
        });
        cx.run_until_parked();
        let write = h.next();
        h.reply(
            &write,
            json!({ "code": -32000, "message": "mesh access store unavailable",
                    "data": { "code": "mesh_access_unavailable" } }),
            cx,
        );
        cx.update(|cx| {
            let app = h.app.read(cx);
            assert!(app.sharing.drafts.contains_key("peer-a-id"));
            assert!(
                app.sharing
                    .errors
                    .contains_key(&("peer-a-id".to_string(), Op::Stop))
            );
        });
    }

    /// A provider no longer offered here cannot be dropped while a save
    /// runs: that save would not include it.
    #[gpui_kit::test]
    fn an_unavailable_provider_waits_for_the_save(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        moved_on(
            &h,
            access(
                "r2",
                json!({ "mode": "custom", "sessions": false, "filesystem": false,
                        "shell": false, "providers": [
                            { "provider_id": "gone", "models": { "mode": "all" } } ] }),
            ),
            cx,
        );
        custom_draft(&h, cx);
        save_grant(&h, cx);
        let _write = h.next();
        h.render(cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(h.handle, cx);
        let at = vcx
            .debug_bounds("drop-provider-gone")
            .expect("the unavailable provider")
            .center();
        vcx.simulate_click(at, gpui_kit::Modifiers::none());
        cx.update(|cx| {
            let draft = &h.app.read(cx).sharing.drafts["peer-a-id"];
            assert!(matches!(&draft.grant, PeerGrant::Custom { providers, .. }
                if providers.iter().any(|p| p.provider_id == "gone")));
        });
    }

    /// A refresh failed: the last read stays, with a note and a retry.
    #[gpui_kit::test]
    fn a_failed_refresh_says_so(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.store.update(cx, |s, cx| {
                    s.load_peer_sharing("test-agent", "peer-a-id", cx)
                })
            })
        });
        cx.run_until_parked();
        let read = h.next();
        h.reply(
            &read,
            json!({ "code": -32000, "message": "mesh access store unavailable",
                    "data": { "code": "mesh_access_unavailable" } }),
            cx,
        );
        h.render(cx);
        let shown = gpui_kit::VisualTestContext::from_window(h.handle, cx)
            .debug_bounds("sharing-refresh-error")
            .is_some();
        assert!(shown);
    }

    /// Editors close with what they belong to: the limit editor with its
    /// peer, the models dialog without the peer's access.
    #[gpui_kit::test]
    fn editors_close_when_their_content_goes(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        moved_on(&h, access("r1b", codex_shared()), cx);
        edit_limit(&h, cx);
        h.render(cx);
        assert!(cx.update(|cx| h.app.read(cx).sharing.edit.is_some()));
        cx.update(|cx| h.app.update(cx, |app, _| app.sharing.open = None));
        h.render(cx);
        assert!(cx.update(|cx| h.app.read(cx).sharing.edit.is_none()));
        cx.update(|cx| {
            h.app.update(cx, |app, _| {
                app.sharing.models_modal = Some(("peer-unknown".into(), "codex".into()));
            })
        });
        h.render(cx);
        assert!(cx.update(|cx| !h.app.read(cx).sharing.editor_open()));
    }

    /// Each finite limit is in one place: its provider's block when that can
    /// draw it, else Saved limits.
    #[test]
    fn each_limit_has_one_place() {
        let catalog: Vec<ShareableProvider> = serde_json::from_value(json!([
            { "provider_id": "codex", "models": [
                { "model_id": "gpt-6.2-sol", "finite_quota_supported": true },
                { "model_id": "gpt-6.2-luna", "finite_quota_supported": true } ] }
        ]))
        .unwrap();
        let grant = |models: ModelSelection| PeerGrant::Custom {
            sessions: false,
            filesystem: false,
            shell: false,
            providers: vec![
                ProviderGrant {
                    provider_id: "codex".into(),
                    models,
                },
                ProviderGrant {
                    provider_id: "gone".into(),
                    models: ModelSelection::All,
                },
            ],
        };
        let picked = grant(ModelSelection::Selected {
            model_ids: vec!["gpt-6.2-sol".into(), "gpt-6.2-retired".into()],
        });
        let here = |scope: QuotaScope| in_provider_row(&catalog, &picked, &scope);
        assert!(here(QuotaScope::provider("codex")));
        assert!(here(QuotaScope::model("codex", "gpt-6.2-sol")));
        // Not picked, not offered here, or its provider not offered here.
        assert!(!here(QuotaScope::model("codex", "gpt-6.2-luna")));
        assert!(!here(QuotaScope::model("codex", "gpt-6.2-retired")));
        assert!(!here(QuotaScope::provider("gone")));
        assert!(!here(QuotaScope::provider("openai")));
        let all = grant(ModelSelection::All);
        assert!(in_provider_row(
            &catalog,
            &all,
            &QuotaScope::model("codex", "gpt-6.2-luna")
        ));
        assert!(!in_provider_row(
            &catalog,
            &PeerGrant::Full,
            &QuotaScope::provider("codex")
        ));
    }

    /// `codex_shared` with a daily limit on gpt-6.2-sol holding `reserved`.
    fn with_limit(revision: &str, reserved: u64) -> Value {
        let mut a = access(revision, codex_shared());
        a["outgoing"]["quotas"] = json!([{
            "scope": { "provider_id": "codex", "model_id": "gpt-6.2-sol" },
            "limit": { "kind": "finite", "limit_tokens": "2000000", "window": "daily" },
            "active": true,
            "usage": { "known_tokens": "100", "estimated_tokens": "0",
                       "has_unknown_usage": false, "reserved_tokens": reserved.to_string(),
                       "window_started_at": "2026-11-29T00:00:00Z" }
        }]);
        a
    }

    /// A reset refused while a request used the limit: the notice ends when
    /// a read after the refusal shows nothing held, even when the state the
    /// app had already showed nothing held.
    #[gpui_kit::test]
    fn the_busy_notice_ends_on_a_fresh_read(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        moved_on(&h, with_limit("r2", 0), cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.sharing_write(
                    "test-agent",
                    "peer-a-id",
                    Op::Reset(sol()),
                    &Write::Reset(sol()),
                    cx,
                )
            })
        });
        cx.run_until_parked();
        let reset = h.next();
        h.reply(
            &reset,
            json!({ "code": -32000, "message": "quota in use", "data": {
                "code": "mesh_quota_in_flight",
                "scope": { "provider_id": "codex", "model_id": "gpt-6.2-sol" } } }),
            cx,
        );
        let key = ("peer-a-id".to_string(), Op::Reset(sol()));
        h.render(cx);
        assert!(cx.update(|cx| h.app.read(cx).sharing.busy_refusals.contains_key(&key)));
        // The read after the refusal: still held.
        let read = h.next();
        h.reply(&read, with_limit("r2", 4000), cx);
        h.render(cx);
        assert!(cx.update(|cx| h.app.read(cx).sharing.errors.contains_key(&key)));
        // Released without settling anything: the notice goes.
        moved_on(&h, with_limit("r2", 0), cx);
        h.render(cx);
        cx.update(|cx| {
            let app = h.app.read(cx);
            assert!(!app.sharing.busy_refusals.contains_key(&key));
            assert!(!app.sharing.errors.contains_key(&key));
        });
        // Released before the first read after another refusal: that read
        // already ends it.
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.sharing_write(
                    "test-agent",
                    "peer-a-id",
                    Op::Reset(sol()),
                    &Write::Reset(sol()),
                    cx,
                )
            })
        });
        cx.run_until_parked();
        let reset = h.next();
        h.reply(
            &reset,
            json!({ "code": -32000, "message": "quota in use", "data": {
                "code": "mesh_quota_in_flight" } }),
            cx,
        );
        let read = h.next();
        h.reply(&read, with_limit("r2", 0), cx);
        h.render(cx);
        assert!(cx.update(|cx| !h.app.read(cx).sharing.errors.contains_key(&key)));
    }

    /// The busy notice lasts while the refused request holds tokens.
    #[test]
    fn the_busy_notice_follows_the_held_tokens() {
        let quota = |used: u64, reserved: u64, window: &str| -> PeerQuota {
            serde_json::from_value(json!({
                "scope": { "provider_id": "codex" },
                "limit": { "kind": "finite", "limit_tokens": "1000", "window": "daily" },
                "active": true,
                "usage": { "known_tokens": used.to_string(), "estimated_tokens": "0",
                           "has_unknown_usage": false,
                           "reserved_tokens": reserved.to_string(),
                           "window_started_at": window }
            }))
            .unwrap()
        };
        // Refused when reads up to 1 were done: read 1 is the old state.
        let mut hold = Hold::new(2);
        assert!(!hold.follow(Some(&quota(10, 0, "d1")), 1), "not fresh");
        // The first fresh read shows the reservation: it is watched.
        assert!(!hold.follow(Some(&quota(10, 50, "d1")), 2));
        // Settled in part, tokens still held: not over.
        assert!(!hold.follow(Some(&quota(20, 30, "d1")), 3));
        // Released without settling anything: over.
        assert!(hold.clone().follow(Some(&quota(20, 0, "d1")), 4));
        // A new window, or the limit gone: over.
        assert!(hold.clone().follow(Some(&quota(20, 30, "d2")), 4));
        assert!(hold.clone().follow(None, 4));
        // Released before the first fresh read (the old state showed nothing
        // held either): that read ends it.
        let mut early = Hold::new(2);
        assert!(!early.follow(Some(&quota(10, 0, "d1")), 1));
        assert!(early.follow(Some(&quota(10, 0, "d1")), 2));
    }

    // ---- the machine dialog (redesign-gpui-mesh-page 4.1, 4.2)

    fn bounds(
        h: &Harness,
        cx: &mut gpui_kit::TestAppContext,
        id: &'static str,
    ) -> Option<gpui_kit::Bounds<gpui_kit::Pixels>> {
        gpui_kit::VisualTestContext::from_window(h.handle, cx).debug_bounds(id)
    }

    /// The Full warning wraps inside the dialog instead of running past its
    /// edge, where the end of the sentence could not be read.
    #[gpui_kit::test]
    fn full_warning_wraps_inside_the_dialog(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.edit_draft("peer-a-id", cx, |d| d.set_mode("full"));
            })
        });
        h.render(cx);
        let warning = bounds(&h, cx, "full-warning").expect("the Full warning");
        // The box is as wide as the dialog either way, so its width shows
        // nothing: text that does not wrap stays on one line (about 40px
        // with padding) and runs past its right edge.
        assert!(
            warning.size.height > gpui_kit::px(50.),
            "one line: {warning:?}"
        );
    }

    fn close_top(h: &Harness, cx: &mut gpui_kit::TestAppContext) -> bool {
        cx.update(|cx| h.app.update(cx, |app, cx| app.close_topmost(cx)))
    }

    /// The page with the machine dialog closed (the harness opens it).
    fn closed(h: &Harness, cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| h.app.update(cx, |app, _| app.sharing.open = None));
        h.render(cx);
    }

    #[gpui_kit::test]
    fn a_machine_opens_in_a_dialog_and_escape_returns_focus(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let h = harness(cx);
        closed(&h, cx);
        assert!(bounds(&h, cx, "machine-dialog").is_none());
        let row = bounds(&h, cx, "peer-row-peer-a-id").expect("the machine's row");
        let mut vcx = gpui_kit::VisualTestContext::from_window(h.handle, cx);
        vcx.simulate_click(row.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        h.render(cx);
        // The dialog is over the page; the list keeps its row.
        assert!(bounds(&h, cx, "machine-dialog").is_some());
        assert!(bounds(&h, cx, "peer-row-peer-a-id").is_some());
        assert!(close_top(&h, cx), "Escape closes the dialog");
        h.render(cx);
        assert!(bounds(&h, cx, "machine-dialog").is_none());
        assert!(bounds(&h, cx, "peer-row-peer-a-id").is_some());
        let focused = cx
            .update_window(h.handle, |_, window, cx| {
                h.app.update(cx, |app, cx| {
                    app.sharing
                        .row_focus_for_test("peer-a-id", cx)
                        .is_focused(window)
                })
            })
            .unwrap();
        assert!(focused, "focus is back on the row");
    }

    #[gpui_kit::test]
    fn a_plain_machine_row_gets_the_focus_back(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let h = harness(cx);
        // An agent without mesh access v1: the plain list.
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.store.update(cx, |s, _| {
                    let rt = s.runtime_mut_for_test("test-agent");
                    rt.capabilities = Some(json!({ "features": { "mesh": true } }));
                    if !rt.mesh_nodes.iter().any(|n| n.id == "peer-a-id") {
                        rt.mesh_nodes.push(crate::store::MeshNode {
                            id: "peer-a-id".into(),
                            label: "thor".into(),
                            active_sessions: 0,
                            capabilities: Vec::new(),
                            transport: String::new(),
                        });
                    }
                });
                app.sharing.open_machine("peer-a-id");
            })
        });
        h.render(cx);
        assert!(close_top(&h, cx), "Escape closes the dialog");
        h.render(cx);
        let focused = cx
            .update_window(h.handle, |_, window, cx| {
                h.app.update(cx, |app, cx| {
                    app.sharing
                        .row_focus_for_test("peer-a-id", cx)
                        .is_focused(window)
                })
            })
            .unwrap();
        assert!(focused, "focus is back on the plain row");
    }

    #[gpui_kit::test]
    fn escape_closes_only_the_top_layer(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update(|cx| {
            h.app.update(cx, |app, _| {
                app.mesh_action = Some(super::super::mesh::MeshAction::Revoke {
                    agent: "test-agent".into(),
                    invite_id: "i1".into(),
                    name: "studio.local".into(),
                });
                app.sharing.models_modal = Some(("peer-a-id".into(), "codex".into()));
            })
        });
        let open = |cx: &mut gpui_kit::TestAppContext| {
            cx.update(|cx| h.app.read(cx).sharing.open.is_some())
        };
        // The confirmation closes first, and only it.
        assert!(close_top(&h, cx));
        assert!(cx.update(|cx| h.app.read(cx).mesh_action.is_none()));
        assert!(open(cx) && cx.update(|cx| h.app.read(cx).sharing.models_modal.is_some()));
        // Then the models dialog, then the machine dialog.
        assert!(close_top(&h, cx));
        assert!(cx.update(|cx| h.app.read(cx).sharing.models_modal.is_none()));
        assert!(open(cx));
        assert!(close_top(&h, cx));
        assert!(!open(cx));
    }

    #[gpui_kit::test]
    fn show_their_sessions_includes_the_peer(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.store
                    .update(cx, |s, cx| s.set_show_remote_sessions(true, cx))
            })
        });
        h.render(cx);
        assert!(bounds(&h, cx, "machine-sessions-disabled-reason").is_none());
        let switch = bounds(&h, cx, "machine-show-sessions").expect("the switch");
        let mut vcx = gpui_kit::VisualTestContext::from_window(h.handle, cx);
        vcx.simulate_click(switch.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        let included = cx.update(|cx| {
            h.app
                .read(cx)
                .store
                .read(cx)
                .prefs
                .remote_session_peers
                .contains(&"peer-a-id".to_string())
        });
        assert!(included);
    }

    #[gpui_kit::test]
    fn their_sessions_switch_says_why_it_is_disabled(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.store
                    .update(cx, |s, cx| s.set_show_remote_sessions(false, cx))
            })
        });
        h.render(cx);
        assert!(bounds(&h, cx, "machine-sessions-disabled-reason").is_some());
        let switch = bounds(&h, cx, "machine-show-sessions").expect("the switch");
        let mut vcx = gpui_kit::VisualTestContext::from_window(h.handle, cx);
        vcx.simulate_click(switch.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        let included = cx.update(|cx| {
            h.app
                .read(cx)
                .store
                .read(cx)
                .prefs
                .remote_session_peers
                .is_empty()
        });
        assert!(included, "a disabled switch changes nothing");
    }

    #[gpui_kit::test]
    fn an_unsaved_draft_survives_closing_the_dialog(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.edit_draft("peer-a-id", cx, |d| d.set_mode("full"));
            })
        });
        h.render(cx);
        assert!(close_top(&h, cx));
        h.render(cx);
        assert!(bounds(&h, cx, "machine-dialog").is_none());
        assert!(cx.update(|cx| h.app.read(cx).sharing.drafts.contains_key("peer-a-id")));
        assert!(
            bounds(&h, cx, "peer-unsaved-peer-a-id").is_some(),
            "the row says it has unsaved changes"
        );
        // Reopened: the draft is still there.
        cx.update(|cx| {
            h.app
                .update(cx, |app, _| app.sharing.open_machine("peer-a-id"))
        });
        h.render(cx);
        assert!(cx.update(|cx| h.app.read(cx).sharing.drafts["peer-a-id"].can_save()));
    }

    #[gpui_kit::test]
    fn choosing_custom_does_not_move_the_machine_dialog(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        let before = bounds(&h, cx, "machine-dialog").expect("the dialog");
        cx.update(|cx| {
            h.app.update(cx, |app, cx| {
                app.edit_draft("peer-a-id", cx, |d| d.set_mode("custom"));
            })
        });
        h.render(cx);
        assert_eq!(bounds(&h, cx, "machine-dialog"), Some(before));
    }
}
