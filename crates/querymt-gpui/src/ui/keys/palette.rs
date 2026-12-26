use super::*;

/// What a command palette entry does.
#[derive(Clone)]
pub(in super::super) enum PaletteTarget {
    NewSession,
    SchedulePrompt,
    ScheduleCurrentSession,
    ToggleSidebar,
    RunSetup,
    Page(Page),
    Session(Box<SessionSummary>),
    /// A slash command of the open session (`name` has no leading `/`).
    /// `blocked` is why the session cannot take it now; such a row stays in
    /// its place and picking it does nothing.
    SlashCommand {
        name: String,
        input: CommandInput,
        blocked: Option<Blocked>,
    },
    /// A subcommand of a slash command of the open session, such as
    /// `worktree list` (design D4). Picking it only puts
    /// `/<command> <subcommand> ` in the composer; nothing is sent.
    /// `blocked` is the parent's: such a row does nothing.
    SlashSubcommand {
        command: String,
        subcommand: String,
        blocked: Option<Blocked>,
    },
    /// "Select theme…": the palette lists the themes instead (design D12).
    SelectTheme,
    /// A row of the theme list.
    Theme(ThemeId),
    /// "Show tools": the tools dialog of the open session.
    ShowTools(SessionKey),
    /// "Text and fonts…": Settings > Appearance, where the Text card is.
    TextSettings,
    /// "Join mesh…": the Join dialog over the current page (design D10).
    JoinMesh,
    /// "Invite machine…": the Invite dialog, only with mesh on.
    InviteMachine,
}

/// What the palette's search lists, set by its first character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum Scope {
    /// No prefix: the sessions of every connected agent.
    Sessions,
    /// `>`: Actions, Slash commands and Go to.
    Commands,
    /// `/` or `>/`: the open session's slash commands only.
    Slash,
}

/// The scope a search shows and the text to match in it (the prefix is not
/// part of it). Leading spaces and the spaces between `>` and `/` are
/// ignored; nothing is stored, so deleting the prefix returns to sessions.
pub(in super::super) fn scope_of(query: &str) -> (Scope, &str) {
    let q = query.trim_start();
    if let Some(rest) = q.strip_prefix('>') {
        let rest = rest.trim_start();
        match rest.strip_prefix('/') {
            Some(slash) => (Scope::Slash, slash),
            None => (Scope::Commands, rest),
        }
    } else if let Some(slash) = q.strip_prefix('/') {
        (Scope::Slash, slash)
    } else {
        (Scope::Sessions, q)
    }
}

/// The search field's placeholder: what the shown list searches.
pub(super) fn placeholder(themes: bool, scope: Scope) -> &'static str {
    match (themes, scope) {
        (true, _) => "Search themes…",
        (false, Scope::Sessions) => "Search sessions…",
        (false, Scope::Commands) => "Search actions, commands and pages…",
        (false, Scope::Slash) => "Search slash commands…",
    }
}

/// State of the command palette: the input and list state, whether it is
/// open, what it lists, the row to highlight and the targets of the rows last
/// drawn. It holds no `Context`: the palette methods call it, then notify.
pub(in super::super) struct PaletteUi {
    /// The palette: sessions (Ctrl/Cmd+P), commands (Ctrl/Cmd+Shift+P or
    /// `>`) and slash commands (`/`).
    pub(in super::super) state: Entity<CommandState>,
    pub(in super::super) open: bool,
    /// What the palette lists: the scoped search, or the theme picker
    /// (design D12).
    pub(in super::super) mode: PaletteMode,
    /// Row to highlight once the list has been drawn (section, row): the
    /// theme in use, or the session before the one shown.
    pub(in super::super) highlight: Option<(usize, usize)>,
    /// The targets of the rows the last frame drew, one list per group, so
    /// Tab and the theme preview need not build the rows again.
    pub(in super::super) rows: Rc<Vec<Vec<PaletteTarget>>>,
}

impl PaletteUi {
    pub(in super::super) fn new(window: &mut Window, cx: &mut App) -> Self {
        Self::with_state(cx.new(|cx| CommandState::new(window, cx)))
    }

    pub(super) fn with_state(state: Entity<CommandState>) -> Self {
        Self {
            state,
            open: false,
            mode: PaletteMode::Search,
            highlight: None,
            rows: Rc::default(),
        }
    }

    /// The palette is open over the page.
    pub(in super::super) fn has_overlay(&self) -> bool {
        self.open
    }
}

/// The most rows the session scope shows.
pub(super) const SESSION_ROWS: usize = 50;

/// What the palette lists (design D12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum PaletteMode {
    /// The scoped list: sessions, commands or slash commands, as the search
    /// says ([`scope_of`]).
    Search,
    /// The theme list. `restore` is what the window showed when it opened:
    /// closing without confirming puts it back.
    Themes { restore: Appearance },
}

/// One palette row: what it shows, what the search matches besides the
/// label, and what picking it does. Built together, so an entry's target can
/// never drift from its row (design D5).
pub(super) struct PaletteEntry {
    pub(super) label: SharedString,
    pub(super) icon: IconName,
    /// A dimmed second line under the label (a slash command's help, or the
    /// reason it is unavailable).
    pub(super) description: Option<SharedString>,
    /// A small word at the end of the first line (`Prompt`).
    pub(super) mark: Option<SharedString>,
    /// The session id of a row whose session is running: the sidebar's
    /// spinner is drawn at the end of the first line.
    pub(super) busy: Option<SharedString>,
    /// Drawn dimmed: the row does nothing now. Not a kit-disabled item, which
    /// would move the highlight to another row (design D4).
    pub(super) dim: bool,
    pub(super) keywords: Vec<String>,
    /// Marked with a check (the theme in use).
    pub(super) checked: bool,
    pub(super) target: PaletteTarget,
}

pub(super) struct PaletteGroup {
    pub(super) label: &'static str,
    pub(super) entries: Vec<PaletteEntry>,
}

/// The groups' entries that match `query`, best first within each group
/// (the app's one matcher, `search::rank_tiered`: every word of the query
/// must match the label or, counting for half, a keyword). Empty groups are
/// dropped, and the groups are ordered by their best entry, so the first row
/// is the best match of the whole palette (Enter runs it); groups that tie
/// keep their order. An empty query keeps everything as it is.
pub(super) fn filter_palette(groups: Vec<PaletteGroup>, query: &str) -> Vec<PaletteGroup> {
    if query.trim().is_empty() {
        return groups;
    }
    let mut found: Vec<(u32, PaletteGroup)> = groups
        .into_iter()
        .filter_map(|group| {
            let ranked = crate::search::rank_tiered(
                query,
                &group.entries,
                |entry| vec![entry.label.to_string()],
                |entry| entry.keywords.clone(),
            );
            // Best first: the head of the ranking is the group's score.
            let best = ranked.first()?.1;
            let mut slots: Vec<Option<PaletteEntry>> =
                group.entries.into_iter().map(Some).collect();
            let entries: Vec<PaletteEntry> = ranked
                .into_iter()
                .filter_map(|(ix, _)| slots[ix].take())
                .collect();
            Some((
                best,
                PaletteGroup {
                    label: group.label,
                    entries,
                },
            ))
        })
        .collect();
    // Stable: equal scores keep the groups' built order.
    found.sort_by_key(|(best, _)| std::cmp::Reverse(*best));
    found.into_iter().map(|(_, group)| group).collect()
}

/// The word the palette search matches a command's source by.
pub(super) fn source_word(source: SlashCommandSource) -> &'static str {
    match source {
        SlashCommandSource::Builtin => "builtin",
        SlashCommandSource::Global => "global",
        SlashCommandSource::Project => "project",
        SlashCommandSource::Configured => "configured",
    }
}

/// The theme list: the dark themes, then the light ones, each in catalogue
/// order, `shown` (the theme in use) marked.
pub(super) fn theme_groups(shown: ThemeId) -> Vec<PaletteGroup> {
    [
        (true, "Dark themes", IconName::Moon),
        (false, "Light themes", IconName::Sun),
    ]
    .into_iter()
    .map(|(dark, label, icon)| PaletteGroup {
        label,
        entries: ThemeId::of_appearance(dark)
            .into_iter()
            .map(|id| {
                PaletteEntry::new(id.label(), icon, PaletteTarget::Theme(id)).checked(id == shown)
            })
            .collect(),
    })
    .collect()
}

pub(super) const PAGES: [(Page, IconName, &str); 8] = [
    (Page::Start, IconName::LayoutDashboard, "Start"),
    (Page::Inbox, IconName::Inbox, "Inbox"),
    (Page::Sessions, IconName::MessagesSquare, "Sessions"),
    (Page::Workspaces, IconName::FolderOpen, "Workspaces"),
    (Page::Agents, IconName::Bot, "Agents"),
    (Page::Mesh, IconName::Network, "Mesh"),
    (Page::Automations, IconName::CalendarClock, "Automations"),
    (Page::Settings, IconName::Settings, "Settings"),
];

impl QmtApp {
    /// The shortcut of `scope` (`Sessions` or `Commands`; design D2).
    /// Closed: open with the scope's prefix. Open in the theme list or
    /// showing `scope`: close. Open in another scope: switch to it.
    pub(in crate::ui) fn toggle_palette(
        &mut self,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prefix = match scope {
            Scope::Commands => ">",
            Scope::Sessions | Scope::Slash => "",
        };
        if self.palette_ui.open {
            let query = self.palette_ui.state.read(cx).query(cx).to_string();
            let same = self.palette_ui.mode == PaletteMode::Search && scope_of(&query).0 == scope;
            if same || self.palette_ui.mode != PaletteMode::Search {
                self.close_palette(cx);
                self.restore_focus(window, cx);
            } else {
                self.set_palette_query(prefix, window, cx);
            }
        } else {
            self.palette_ui.open = true;
            self.model_picker.update(cx, |picker, cx| {
                picker.close(cx);
            });
            self.start.options_open = false;
            self.set_palette_query(prefix, window, cx);
            self.palette_ui
                .state
                .update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// Replace the search with `query`, the cursor after it. The session
    /// scope's highlight rule applies when the new text is in that scope.
    pub(super) fn set_palette_query(
        &mut self,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.palette_ui
            .state
            .update(cx, |s, cx| s.set_query(query.to_owned(), window, cx));
        self.sync_session_highlight(cx);
    }

    /// Highlight the previous session when the session scope has an empty
    /// search (design D6); set again by the next frame's `render_palette`.
    pub(in crate::ui) fn sync_session_highlight(&mut self, cx: &App) {
        if self.palette_ui.mode != PaletteMode::Search {
            return;
        }
        let query = self.palette_ui.state.read(cx).query(cx);
        let (scope, text) = scope_of(&query);
        if scope != Scope::Sessions || !text.trim().is_empty() {
            // A highlight not yet drawn was for the empty session scope.
            self.palette_ui.highlight = None;
            return;
        }
        let rows = self.session_rows(cx);
        let shown = self.main_key(cx).filter(|_| self.page == Page::Session);
        let first_is_shown = rows
            .first()
            .is_some_and(|s| shown == Some(SessionKey::new(&s.agent_id, &s.id)));
        let row = usize::from(first_is_shown && rows.len() > 1);
        self.palette_ui.highlight = Some((0, row));
    }

    /// Close the palette. A theme list that was not confirmed puts the
    /// theme it opened over back (design D12); every way of closing comes
    /// through here, so none can forget it. Returns whether it was open.
    pub(in crate::ui) fn close_palette(&mut self, cx: &mut Context<Self>) -> bool {
        self.palette_ui.highlight = None;
        let was_open = std::mem::take(&mut self.palette_ui.open);
        if let PaletteMode::Themes { restore } =
            std::mem::replace(&mut self.palette_ui.mode, PaletteMode::Search)
        {
            let fonts = self.store.read(cx).prefs().fonts();
            theme::apply_with(restore, &fonts, cx);
            cx.notify();
        }
        was_open
    }

    /// What the window showed, theme and accent, as the preferences say.
    pub(super) fn shown_appearance(&self, cx: &App) -> Appearance {
        Appearance {
            theme: palette(cx).theme,
            accent: self.store.read(cx).prefs().accent_choice(),
        }
    }

    /// "Select theme…": the palette lists the themes, the one shown marked
    /// and highlighted once the list is drawn.
    pub(super) fn open_theme_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let restore = self.shown_appearance(cx);
        self.palette_ui.mode = PaletteMode::Themes { restore };
        // The rows are the dark group, then the light one, as `theme_groups`
        // builds them.
        let dark = restore.theme.dark();
        let row = ThemeId::of_appearance(dark)
            .iter()
            .position(|id| *id == restore.theme);
        self.palette_ui.highlight = row.map(|row| (usize::from(!dark), row));
        self.palette_ui.state.update(cx, |s, cx| {
            s.set_query("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// Show `id` without saving it, with the accent the window had.
    pub(super) fn preview_theme(&mut self, id: ThemeId, cx: &mut Context<Self>) {
        let PaletteMode::Themes { restore } = self.palette_ui.mode else {
            return;
        };
        if palette(cx).theme != id {
            let fonts = self.store.read(cx).prefs().fonts();
            theme::apply_with(
                Appearance {
                    theme: id,
                    accent: restore.accent,
                },
                &fonts,
                cx,
            );
            cx.notify();
        }
    }

    /// Show the highlighted row's theme: the highlight moves by itself when
    /// the search changes the rows.
    pub(super) fn sync_theme_preview(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.palette_ui.mode, PaletteMode::Themes { .. }) {
            return;
        }
        if let Some(PaletteTarget::Theme(id)) = self.highlighted_target(cx) {
            self.preview_theme(id, cx);
        }
    }

    /// Enter on a theme: save it as the theme of its appearance. The mode
    /// follows only when that is not the appearance shown, so System stays
    /// System for a theme of the desktop's appearance.
    pub(super) fn confirm_theme(
        &mut self,
        id: ThemeId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let PaletteMode::Themes { restore } = self.palette_ui.mode else {
            return;
        };
        // Confirmed: nothing to put back.
        self.palette_ui.mode = PaletteMode::Search;
        self.close_palette(cx);
        let dark = id.dark();
        let key = id.key().to_string();
        self.store.update(cx, |s, cx| {
            s.update_prefs(
                |p| {
                    if dark {
                        p.theme_dark = key;
                    } else {
                        p.theme_light = key;
                    }
                    if dark != restore.theme.dark() {
                        p.dark = Some(dark);
                    }
                },
                cx,
            )
        });
        self.apply_theme(window, cx);
        self.restore_focus(window, cx);
    }

    pub(super) fn run_palette(
        &mut self,
        target: PaletteTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            PaletteTarget::SelectTheme => return self.open_theme_list(window, cx),
            PaletteTarget::Theme(id) => return self.confirm_theme(id, window, cx),
            // Unavailable: nothing is sent and the palette stays open.
            PaletteTarget::SlashCommand {
                blocked: Some(_), ..
            }
            | PaletteTarget::SlashSubcommand {
                blocked: Some(_), ..
            } => return,
            _ => {}
        }
        self.close_palette(cx);
        match target {
            // Handled above.
            PaletteTarget::SelectTheme | PaletteTarget::Theme(_) => return,
            PaletteTarget::NewSession => return self.new_session(window, cx),
            PaletteTarget::SchedulePrompt | PaletteTarget::ScheduleCurrentSession => {
                self.open_automation_dialog(
                    matches!(target, PaletteTarget::ScheduleCurrentSession),
                    window,
                    cx,
                );
                cx.notify();
                return;
            }
            PaletteTarget::ShowTools(key) => {
                // The dialog takes the focus and gives it back when it closes.
                super::super::session_tools::open_tools_dialog(self.store.clone(), key, window, cx);
                return;
            }
            PaletteTarget::JoinMesh => {
                self.open_join_dialog(cx);
                return;
            }
            PaletteTarget::InviteMachine => {
                if let Some(agent) = self.store.read(cx).primary_agent() {
                    self.open_invite_dialog(&agent, cx);
                }
                return;
            }
            PaletteTarget::ToggleSidebar => self.toggle_sidebar(cx),
            PaletteTarget::RunSetup => return self.open_setup(None, cx),
            PaletteTarget::Page(page) => self.go(page, cx),
            PaletteTarget::TextSettings => {
                self.settings.tab = super::super::settings::SettingsTab::Appearance;
                self.go(Page::Settings, cx)
            }
            PaletteTarget::Session(s) => self.open_summary(&s, cx),
            PaletteTarget::SlashCommand { name, input, .. } => {
                return self.run_slash_command(&name, input, window, cx);
            }
            PaletteTarget::SlashSubcommand {
                command,
                subcommand,
                ..
            } => return self.prefill_slash_subcommand(&command, &subcommand, window, cx),
        }
        self.restore_focus(window, cx);
        cx.notify();
    }

    /// Picking a slash command in the palette. With no input or an optional
    /// one it is sent as a prompt (`/name`), under the same rules as a typed
    /// one: while a turn runs `send_prompt` queues it. With a required input
    /// the composer gets `/name ` (keeping a draft as the arguments), the
    /// cursor at the end and the focus, so the arguments can be typed.
    pub(in crate::ui) fn run_slash_command(
        &mut self,
        name: &str,
        input: CommandInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The main window's session pane owns the composer.
        self.pane.update(cx, |pane, cx| {
            pane.run_slash_command(name, input, window, cx)
        });
        cx.notify();
    }

    /// Picking a subcommand: the composer gets `/<command> <subcommand> `
    /// and the focus. A draft is kept as the arguments, and a subcommand
    /// already typed after the command is replaced. The cursor ends after the
    /// subcommand when a typed word was replaced and at the end otherwise.
    /// Nothing is sent, whatever the subcommand does.
    pub(super) fn prefill_slash_subcommand(
        &mut self,
        command: &str,
        subcommand: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pane.update(cx, |pane, cx| {
            pane.prefill_slash_subcommand(command, subcommand, window, cx)
        });
        cx.notify();
    }

    /// The target of the highlighted palette row, if any.
    /// Read from the rows the last frame built (design D3), not rebuilt.
    pub(super) fn highlighted_target(&self, cx: &App) -> Option<PaletteTarget> {
        let ix = self.palette_ui.state.read(cx).selected_index()?;
        self.palette_ui.rows.get(ix.section)?.get(ix.row).cloned()
    }

    /// Tab in the palette: put the highlighted slash command in the composer
    /// instead of running it (design D6). Only an available command that
    /// takes input does; on any other row Tab does nothing, and the key is
    /// spent either way so focus cannot leave the search field.
    pub(super) fn palette_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.highlighted_target(cx) {
            Some(PaletteTarget::SlashCommand {
                name,
                input: CommandInput::Optional | CommandInput::Required,
                blocked: None,
            }) => {
                self.close_palette(cx);
                self.pane
                    .update(cx, |pane, cx| pane.prefill_slash(&name, window, cx));
                cx.notify();
            }
            // Tab on an available subcommand does what picking it does.
            Some(PaletteTarget::SlashSubcommand {
                command,
                subcommand,
                blocked: None,
            }) => {
                self.close_palette(cx);
                self.prefill_slash_subcommand(&command, &subcommand, window, cx);
            }
            _ => {}
        }
    }

    /// The command palette overlay, when open.
    pub(in crate::ui) fn render_palette(
        &mut self,
        radii: Corners<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.palette_ui.open {
            return None;
        }
        // The rows are built and filtered once per frame (design D3); the
        // targets stay for `highlighted_target` and the theme preview.
        let query = self.palette_ui.state.read(cx).query(cx).to_string();
        let groups = self.scoped_groups(&query, cx);
        self.palette_ui.rows = Rc::new(
            groups
                .iter()
                .map(|g| g.entries.iter().map(|e| e.target.clone()).collect())
                .collect(),
        );
        let themes = matches!(self.palette_ui.mode, PaletteMode::Themes { .. });
        let highlight = self.palette_ui.highlight.take();
        if themes || highlight.is_some() {
            // After this frame the list's rows exist: highlight the row the
            // list asks for (the theme in use, the previous session), then
            // show the highlighted theme.
            let this = cx.entity().downgrade();
            let state = self.palette_ui.state.clone();
            window.defer(cx, move |window, cx| {
                if let Some((section, row)) = highlight {
                    state.update(cx, |s, cx| {
                        s.set_selected_index(
                            Some(IndexPath::default().section(section).row(row)),
                            window,
                            cx,
                        )
                    });
                }
                if themes {
                    let _ = this.update(cx, |this, cx| this.sync_theme_preview(cx));
                }
            });
        }
        let p = *palette(cx);
        // A short window has less room above it, and for its list.
        let height = window.viewport_size().height;
        let top = kit::ui_px(cx, 96.).min(height * 0.18);
        let room = kit::ui_px(cx, 380.).min(height - top - kit::ui_px(cx, 72.));
        let card = div()
            .id("palette-card")
            .w(kit::rpx(560.))
            .max_w(relative(0.96))
            .p_1()
            .rounded(kit::rpx(16.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .on_click(|_, _, cx| cx.stop_propagation())
            // Tab is bound to an action of the search field, which runs
            // before key-down listeners: catch the action first. The key-down
            // listener covers a keymap that does not bind Tab.
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                this.palette_tab(window, cx);
                cx.stop_propagation();
            }))
            // The kit's Escape first clears a non-empty search. With only a
            // prefix typed (`>` from Cmd+Shift+P) that would drop to the
            // session scope instead of closing, so Escape closes then.
            .capture_action(
                cx.listener(|this, _: &gpui_kit::base::actions::Cancel, window, cx| {
                    let query = this.palette_ui.state.read(cx).query(cx);
                    if this.palette_ui.mode == PaletteMode::Search
                        && !query.is_empty()
                        && scope_of(&query).1.is_empty()
                    {
                        this.close_palette(cx);
                        this.restore_focus(window, cx);
                        cx.notify();
                        cx.stop_propagation();
                    }
                }),
            )
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let m = ev.keystroke.modifiers;
                if ev.keystroke.key != "tab" || m.modified() {
                    return;
                }
                this.palette_tab(window, cx);
                cx.stop_propagation();
            }))
            .child(self.palette_view(groups, &query, room, cx));
        Some(
            div()
                .id("scrim-palette")
                .absolute()
                .inset_0()
                .rounded_tl(radii.top_left)
                .rounded_tr(radii.top_right)
                .rounded_bl(radii.bottom_left)
                .rounded_br(radii.bottom_right)
                .bg(black().opacity(if p.dark { 0.55 } else { 0.28 }))
                .occlude()
                .flex()
                .justify_center()
                .items_start()
                .pt(top)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.close_palette(cx);
                    this.restore_focus(window, cx);
                    cx.notify();
                }))
                .child(card)
                .into_any_element(),
        )
    }

    /// The palette (Ctrl/Cmd+P sessions, Ctrl/Cmd+Shift+P commands), drawn
    /// from `groups`, which `render_palette` built for `query`.
    pub(super) fn palette_view(
        &self,
        groups: Vec<PaletteGroup>,
        query: &str,
        max_h: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The kit does not filter (`filterable(false)`): the groups are
        // built for the current query, and `on_confirm`'s index path counts
        // into exactly these groups, so targets cannot drift from rows.
        let targets = self.palette_ui.rows.clone();
        let themes = matches!(self.palette_ui.mode, PaletteMode::Themes { .. });
        let (scope, text) = scope_of(query);
        let empty_line = (!themes)
            .then(|| self.empty_line(scope, text, !groups.is_empty(), cx))
            .flatten();
        let prefix_hint = !themes && scope == Scope::Sessions && text.trim().is_empty();
        let placeholder = placeholder(themes, scope);
        let p = *palette(cx);
        let this = cx.entity().downgrade();
        let cancel = this.clone();
        let requery = this.clone();
        let selected = this.clone();
        let on_select_targets = targets.clone();
        let mut command = Command::new(&self.palette_ui.state)
            .placeholder(placeholder)
            .max_h(max_h)
            .bordered(false)
            .filterable(false)
            // A new query rebuilds the groups on the next render.
            .on_query(move |_, _, cx| {
                let _ = requery.update(cx, |this, cx| {
                    this.sync_session_highlight(cx);
                    cx.notify()
                });
            })
            // Moving the highlight over the theme list shows that theme.
            .on_select(move |ix: IndexPath, _, cx| {
                let Some(PaletteTarget::Theme(id)) = on_select_targets
                    .get(ix.section)
                    .and_then(|g| g.get(ix.row))
                    .cloned()
                else {
                    return;
                };
                let _ = selected.update(cx, |this, cx| this.preview_theme(id, cx));
            });
        for group in groups {
            command = command.group(CommandGroup::new().label(group.label).items(
                group.entries.into_iter().map(move |e| {
                    let item = CommandItem::new()
                        .label(e.label.clone())
                        .icon(e.icon)
                        .checked(e.checked)
                        .keywords(e.keywords);
                    // The kit draws icon and label only; a description, a
                    // mark or a dimmed row needs a row of our own (the
                    // label and keywords still search).
                    if e.description.is_none() && e.mark.is_none() && e.busy.is_none() && !e.dim {
                        return item;
                    }
                    let (label, icon, description, mark, busy, dim) =
                        (e.label, e.icon, e.description, e.mark, e.busy, e.dim);
                    let (name_color, icon_color) = if dim {
                        (p.dim, p.dim)
                    } else {
                        (p.text, p.muted)
                    };
                    item.child(move |_, _| {
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(icon).size_4().text_color(icon_color))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_sm()
                                                    .text_color(name_color)
                                                    .whitespace_nowrap()
                                                    .truncate()
                                                    .child(label.clone()),
                                            )
                                            .children(mark.clone().map(|mark| {
                                                div()
                                                    .flex_none()
                                                    .text_xs()
                                                    .text_color(p.muted)
                                                    .child(mark)
                                            }))
                                            // The sidebar's running spinner.
                                            .children(busy.clone().map(|id| {
                                                div().flex_none().child(kit::spinner(
                                                    kit::keyed("palette-spin", id),
                                                    13.,
                                                    p.success,
                                                ))
                                            })),
                                    )
                                    .children(description.clone().map(|description| {
                                        div()
                                            .text_xs()
                                            .text_color(p.muted)
                                            .whitespace_nowrap()
                                            .truncate()
                                            .child(description)
                                    })),
                            )
                    })
                }),
            ));
        }
        // While an available command with optional input is highlighted:
        // Enter runs it, Tab adds arguments. The footer is built with the
        // state at render, so it follows the highlight.
        let footer_targets = targets.clone();
        // The footer carries the empty-state line, so the kit's own empty
        // message steps aside when there is one.
        if empty_line.is_some() {
            command = command.empty(|_, _, _| div());
        }
        command = command.footer(move |state, _, _| {
            let optional = state
                .selected_index()
                .and_then(|ix| footer_targets.get(ix.section)?.get(ix.row))
                .is_some_and(|t| {
                    matches!(
                        t,
                        PaletteTarget::SlashCommand {
                            input: CommandInput::Optional,
                            blocked: None,
                            ..
                        }
                    )
                });
            let key = |k: &'static str| {
                Keystroke::parse(k)
                    .ok()
                    .map(gpui_kit::component::kbd::Kbd::new)
            };
            let line = |el: Div| {
                el.flex()
                    .items_center()
                    .gap_1p5()
                    .px_3()
                    .py_1p5()
                    .text_xs()
                    .text_color(p.muted)
            };
            // In this priority: the Enter/Tab hint, the empty-state line,
            // the prefix line.
            if optional {
                line(div().debug_selector(|| "palette-key-hint".into()))
                    .children(key("enter"))
                    .child("to run")
                    .child("·")
                    .children(key("tab"))
                    .child("to add arguments")
            } else if let Some(text) = empty_line {
                line(div().debug_selector(|| "palette-empty".into())).child(text)
            } else if prefix_hint {
                line(div().debug_selector(|| "palette-scope-hint".into()))
                    .child(">")
                    .child("commands")
                    .child("·")
                    .child("/")
                    .child("slash commands")
            } else {
                div()
            }
        });
        command
            .on_confirm(move |ix: IndexPath, window, cx| {
                let Some(target) = targets.get(ix.section).and_then(|g| g.get(ix.row)).cloned()
                else {
                    return;
                };
                let _ = this.update(cx, |this, cx| this.run_palette(target, window, cx));
            })
            .on_cancel(move |window, cx| {
                let _ = cancel.update(cx, |this, cx| {
                    this.close_palette(cx);
                    this.restore_focus(window, cx);
                    cx.notify();
                });
            })
            .into_any_element()
    }

    /// Every group of the command scope for the current state, unfiltered:
    /// Actions, the open session's slash commands (only on the session page,
    /// and only when it advertises some) and Go to; or the theme list while
    /// that is shown. Sessions have a scope of their own
    /// ([`Self::session_groups`]).
    pub(super) fn palette_groups(&self, cx: &App) -> Vec<PaletteGroup> {
        if let PaletteMode::Themes { restore } = self.palette_ui.mode {
            return theme_groups(restore.theme);
        }
        let mut actions = vec![
            PaletteEntry::new("New session", IconName::Plus, PaletteTarget::NewSession),
            PaletteEntry::new(
                "Toggle sidebar",
                IconName::PanelLeftClose,
                PaletteTarget::ToggleSidebar,
            ),
        ];
        for (current, target, label) in [
            (false, PaletteTarget::SchedulePrompt, "Schedule a prompt…"),
            (
                true,
                PaletteTarget::ScheduleCurrentSession,
                "Schedule current session…",
            ),
        ] {
            if self.has_automation_target(current, cx) {
                actions.push(
                    PaletteEntry::new(label, IconName::CalendarClock, target)
                        .keywords(["automation"]),
                );
            }
        }
        if self.page == Page::Session
            && let Some(key) = super::super::session_tools::offered_for(self.pane.read(cx), cx)
        {
            actions.push(
                PaletteEntry::new(
                    "Show tools",
                    IconName::Wrench,
                    PaletteTarget::ShowTools(key),
                )
                .keywords(["mcp", "servers", "inventory"]),
            );
        }
        actions.push(
            PaletteEntry::new("Join mesh…", IconName::Ticket, PaletteTarget::JoinMesh)
                .keywords(["invite", "link", "machine", "qmt"]),
        );
        let mesh_on = {
            let store = self.store.read(cx);
            store
                .primary_agent()
                .and_then(|a| store.runtime(&a))
                .is_some_and(|rt| rt.feature("mesh"))
        };
        if mesh_on {
            actions.push(
                PaletteEntry::new(
                    "Invite machine…",
                    IconName::Plus,
                    PaletteTarget::InviteMachine,
                )
                .keywords(["join", "link", "qr", "mesh"]),
            );
        }
        actions.push(
            PaletteEntry::new(
                "Select theme…",
                IconName::Palette,
                PaletteTarget::SelectTheme,
            )
            .keywords(["colour", "color", "appearance", "dark", "light"]),
        );
        actions.push(
            PaletteEntry::new(
                "Text and fonts…",
                IconName::ALargeSmall,
                PaletteTarget::TextSettings,
            )
            .keywords([
                "font",
                "fonts",
                "text size",
                "font size",
                "zoom",
                "typeface",
                "interface",
                "code font",
                "monospace",
            ]),
        );
        actions.push(
            PaletteEntry::new("Run setup", IconName::Wand, PaletteTarget::RunSetup).keywords([
                "onboarding",
                "first run",
                "providers",
            ]),
        );
        let mut groups = vec![PaletteGroup {
            label: "Actions",
            entries: actions,
        }];
        groups.extend(self.slash_group(cx));
        groups.push(PaletteGroup {
            label: "Go to",
            entries: PAGES
                .iter()
                .map(|(page, icon, label)| {
                    PaletteEntry::new(*label, *icon, PaletteTarget::Page(*page))
                })
                .collect(),
        });
        groups
    }

    /// The open session's slash commands and their subcommands (only on the
    /// session page, and only when it advertises some). The command scope
    /// and the slash scope both list exactly this group.
    pub(super) fn slash_group(&self, cx: &App) -> Option<PaletteGroup> {
        let pane = self.pane.read(cx);
        let commands = pane.slash_commands(cx);
        if self.page != Page::Session || commands.is_empty() {
            return None;
        }
        {
            Some(PaletteGroup {
                label: "Slash commands",
                entries: commands
                    .iter()
                    .flat_map(|c| {
                        let traits = CommandTraits::of(c);
                        let blocked = pane.readiness(Some(c), cx).err();
                        // The bare name: the palette lists commands, it is
                        // not the composer. A required input ends it with
                        // `…`. The second line is the agent's own help text,
                        // or why the session cannot take the command now.
                        let label = if traits.input == CommandInput::Required {
                            format!("{}…", c.name)
                        } else {
                            c.name.clone()
                        };
                        let second: String = blocked.map_or_else(
                            || c.description.clone(),
                            |reason| reason.reason().to_owned(),
                        );
                        let mut entry = PaletteEntry::new(
                            label,
                            IconName::SquareSlash,
                            PaletteTarget::SlashCommand {
                                name: c.name.clone(),
                                input: traits.input,
                                blocked,
                            },
                        )
                        .description(second)
                        .dim(blocked.is_some())
                        .keywords(
                            std::iter::once(c.description.clone())
                                .chain(c.input_hint.clone().filter(|h| !h.is_empty()))
                                .chain(traits.source.map(source_word).map(str::to_owned))
                                .chain(traits.is_prompt().then(|| "prompt".to_owned())),
                        );
                        if traits.is_prompt() {
                            entry = entry.mark("Prompt");
                        }
                        // Each subcommand follows its command, in the
                        // agent's order, with the parent's readiness and
                        // source (design D4).
                        let subcommands = c.subcommands.iter().map(move |sub| {
                            PaletteEntry::new(
                                format!("{} {}…", c.name, sub.name),
                                IconName::SquareSlash,
                                PaletteTarget::SlashSubcommand {
                                    command: c.name.clone(),
                                    subcommand: sub.name.clone(),
                                    blocked,
                                },
                            )
                            .description(blocked.map_or_else(
                                || sub.description.clone(),
                                |reason| reason.reason().to_owned(),
                            ))
                            .dim(blocked.is_some())
                            .keywords(
                                std::iter::once(sub.description.clone())
                                    .chain(traits.source.map(source_word).map(str::to_owned))
                                    .chain(traits.is_prompt().then(|| "prompt".to_owned())),
                            )
                        });
                        std::iter::once(entry).chain(subcommands)
                    })
                    .collect(),
            })
        }
    }

    /// The groups the palette shows for `query`, built and filtered in one
    /// pass: the theme list, or the scope the query's prefix names.
    pub(super) fn scoped_groups(&self, query: &str, cx: &App) -> Vec<PaletteGroup> {
        #[cfg(test)]
        PALETTE_BUILDS.with(|n| n.set(n.get() + 1));
        if let PaletteMode::Themes { restore } = self.palette_ui.mode {
            return filter_palette(theme_groups(restore.theme), query);
        }
        let (scope, text) = scope_of(query);
        match scope {
            Scope::Sessions => self.session_groups(text, cx),
            Scope::Commands => filter_palette(self.palette_groups(cx), text),
            Scope::Slash => filter_palette(self.slash_group(cx).into_iter().collect(), text),
        }
    }

    /// The top-level sessions of the connected agents (a mesh peer's only
    /// when the app lists its sessions), in the order of design D5: last
    /// shown, then recently opened, then open before resolved or archived,
    /// then last update, newest first.
    pub(super) fn session_rows<'a>(&self, cx: &'a App) -> Vec<&'a SessionSummary> {
        let store = self.store.read(cx);
        let shown: crate::util::FastMap<(&str, &str), usize> = self
            .nav
            .shown
            .iter()
            .enumerate()
            .map(|(at, k)| ((k.agent.as_str(), k.session.as_str()), at))
            .collect();
        let recent: crate::util::FastMap<(&str, &str), usize> = store
            .prefs()
            .recent_sessions
            .iter()
            .enumerate()
            .map(|(at, (agent, session))| ((agent.as_str(), session.as_str()), at))
            .collect();
        // Each row's rank is looked up once, not in every comparison: the
        // lookups in the comparator were a third of a frame on a large
        // catalog, and the palette builds its rows every frame it is open.
        let mut rows: Vec<((usize, usize, bool), &SessionSummary)> = store
            .all_sessions()
            .into_iter()
            .filter(|s| s.root)
            .map(|s| {
                let at = (s.agent_id.as_str(), s.id.as_str());
                let rank = (
                    shown.get(&at).copied().unwrap_or(usize::MAX),
                    recent.get(&at).copied().unwrap_or(usize::MAX),
                    !s.open,
                );
                (rank, s)
            })
            .collect();
        rows.sort_by(|(x, a), (y, b)| x.cmp(y).then_with(|| b.updated_at.cmp(&a.updated_at)));
        rows.into_iter().map(|(_, s)| s).collect()
    }

    /// The session scope: one group of at most [`SESSION_ROWS`] rows. A
    /// search ranks every session before the cut (title first, workspace and
    /// agent below); equal matches keep the order of [`Self::session_rows`].
    pub(super) fn session_groups(&self, text: &str, cx: &App) -> Vec<PaletteGroup> {
        let store = self.store.read(cx);
        let rows = self.session_rows(cx);
        let named = store.connected_ids().len() > 1;
        let agent_name = |id: &str| {
            store
                .config(id)
                .map_or_else(|| id.to_owned(), |c| c.name.clone())
        };
        let order: Vec<usize> = if text.trim().is_empty() {
            (0..rows.len().min(SESSION_ROWS)).collect()
        } else {
            crate::search::rank_tiered(
                text,
                &rows,
                |s| vec![s.display_title()],
                |s| vec![workspace_name(&s.cwd).to_string(), agent_name(&s.agent_id)],
            )
            .into_iter()
            .take(SESSION_ROWS)
            .map(|(ix, _)| ix)
            .collect()
        };
        let entries: Vec<PaletteEntry> = order
            .into_iter()
            .map(|ix| {
                let s = rows[ix];
                let workspace = workspace_name(&s.cwd).to_string();
                let agent = agent_name(&s.agent_id);
                let description = if named {
                    format!("{workspace} · {agent}")
                } else {
                    workspace.clone()
                };
                // Marked, not dimmed: these rows open.
                let mark = if s.archived {
                    Some("Archived")
                } else if s.resolved {
                    Some("Resolved")
                } else {
                    None
                };
                let mut entry = PaletteEntry::new(
                    s.display_title(),
                    IconName::MessageSquare,
                    PaletteTarget::Session(Box::new(s.clone())),
                )
                .description(description)
                .keywords([workspace, agent]);
                if let Some(mark) = mark {
                    entry = entry.mark(mark);
                }
                if s.running() {
                    entry = entry.busy(s.id.clone());
                }
                entry
            })
            .collect();
        if entries.is_empty() {
            return Vec::new();
        }
        vec![PaletteGroup {
            label: "Sessions",
            entries,
        }]
    }

    /// What the footer says when the scope lists no row (design D7).
    pub(super) fn empty_line(
        &self,
        scope: Scope,
        text: &str,
        has_rows: bool,
        cx: &App,
    ) -> Option<&'static str> {
        if has_rows {
            return None;
        }
        match scope {
            Scope::Sessions if !text.trim().is_empty() => {
                Some("No session matches. Type > to search commands.")
            }
            // A session still launching has no commands yet: it is not open.
            Scope::Slash if self.slash_group(cx).is_none() => Some(
                if self.page == Page::Session && self.pane.read(cx).session().is_some() {
                    "This session has no commands."
                } else {
                    "Slash commands need an open session."
                },
            ),
            _ => None,
        }
    }
}
