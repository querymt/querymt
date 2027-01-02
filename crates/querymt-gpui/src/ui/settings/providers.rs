//! The Providers settings (`QmtApp::settings_providers`): what the agent
//! reports, the overview, one row per provider and the maintenance strip.

use super::*;
use crate::store::AgentsStore;

fn key_actions(provider: &ProviderAuth, can_set: bool, can_clear: bool) -> (bool, bool) {
    if !provider.scoped_credentials {
        let show_set = can_set
            && provider
                .env_var_name
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty());
        return (
            show_set,
            show_set && can_clear && provider.has_stored_api_key,
        );
    }
    // The agent validates the selected provider's key settings when saving.
    let show_set = can_set
        && !provider.needs_no_credentials()
        && (!provider.supports_oauth
            || provider.env_var_name.is_some()
            || provider.has_stored_api_key);
    (show_set, can_clear && provider.has_stored_api_key)
}

fn key_entry_hint(provider: &ProviderAuth, can_set: bool) -> Option<&'static str> {
    (provider.scoped_credentials
        && key_actions(provider, can_set, false).0
        && !provider.has_stored_api_key
        && provider.env_var_name.is_none())
    .then_some("If this provider accepts a stored key, leave api_key unset and remove auth_type = \"none\" from its configuration before saving here.")
}

/// What the Providers page shows, copied from the primary agent's runtime
/// once per frame.
pub(super) struct ProvView {
    agent: String,
    list_only: bool,
    p: Palette,
    providers: Vec<ProviderAuth>,
    oauth: Option<crate::store::runtime::OAuthFlow>,
    accounts: crate::store::accounts::Accounts,
    pub(super) error: Option<String>,
    maintenance: Option<(String, bool)>,
    failed: Vec<(String, String)>,
    plugin_progress: Option<crate::store::plugins::PluginProgress>,
    model_count: usize,
    can_set_key: bool,
    can_clear_key: bool,
    can_set_method: bool,
    /// Per provider: a request is pending, and the auth method is being set.
    busy: Vec<(bool, bool)>,
    refreshing_models: bool,
    updating_plugins: bool,
    sign_in_locked: bool,
    pub(super) usage_failed: bool,
    subtle_border: Hsla,
    subtle_surface: Hsla,
}

impl QmtApp {
    /// Read the page's inputs from the primary agent; `None` while it is not running.
    pub(super) fn provider_view(
        list_only: bool,
        p: &Palette,
        store: &AgentsStore,
    ) -> Option<ProvView> {
        let agent = store.primary_agent()?;
        let rt = store.runtime(&agent)?;

        // Desktop `sortProvidersByAction`: attention, then setup, then connected.
        let mut providers = rt.auth_state.providers.clone();
        providers.sort_by(|a, b| {
            provider_state(a)
                .rank()
                .cmp(&provider_state(b).rank())
                .then_with(|| {
                    a.display_name
                        .to_lowercase()
                        .cmp(&b.display_name.to_lowercase())
                })
        });
        let oauth = rt.auth_state.oauth.clone();
        let accounts = rt.auth_state.accounts.clone();
        let error = rt.action_error.clone();
        let maintenance = rt.maintenance.clone();
        let failed = rt.failed_plugins.clone();
        let plugin_progress = rt.plugin_progress.clone();
        let model_count = rt.models_state.models.len();
        let (can_set_key, can_clear_key, can_set_method) = (
            rt.supports_method("querymt/auth/setApiToken"),
            rt.supports_method("querymt/auth/clearApiToken"),
            rt.supports_method("querymt/auth/setMethod"),
        );
        let busy: Vec<(bool, bool)> = providers
            .iter()
            .map(|pr| {
                let any = ["key", "oauth", "method"]
                    .iter()
                    .any(|k| store.is_pending(&agent, &format!("{k}:{}", pr.provider)));
                (
                    any,
                    store.is_pending(&agent, &format!("method:{}", pr.provider)),
                )
            })
            .collect();
        let (refreshing_models, updating_plugins) = (
            store.is_pending(&agent, "models"),
            store.is_pending(&agent, "plugins"),
        );
        let sign_in_locked = oauth.is_some();
        let usage_failed = !list_only && accounts.failed && !store.accounts_loading(&agent);

        let (subtle_border, subtle_surface) = subtle(p);
        Some(ProvView {
            agent,
            list_only,
            p: *p,
            providers,
            oauth,
            accounts,
            error,
            maintenance,
            failed,
            plugin_progress,
            model_count,
            can_set_key,
            can_clear_key,
            can_set_method,
            busy,
            refreshing_models,
            updating_plugins,
            sign_in_locked,
            usage_failed,
            subtle_border,
            subtle_surface,
        })
    }

    /// How many providers are connected, need attention and need setup.
    pub(super) fn provider_overview(v: &ProvView) -> Div {
        let (providers, p, model_count) = (&v.providers, &v.p, v.model_count);
        let connected = providers
            .iter()
            .filter(|pr| provider_state(pr) == ProviderState::Connected)
            .count();
        let attention = providers
            .iter()
            .filter(|pr| provider_state(pr) == ProviderState::Attention)
            .count();
        let setup = providers.len() - connected - attention;
        h_flex()
            .gap_2()
            .text_sm()
            .text_color(p.muted)
            .child(format!("{connected} connected · {model_count} models"))
            .when(setup > 0, |el| {
                el.child(kit::chip(format!("{setup} need setup"), p))
            })
            .when(attention > 0, |el| {
                el.child(kit::tone_chip(
                    format!("{attention} need attention"),
                    p.warn,
                ))
            })
    }

    /// The card with one row per provider.
    pub(super) fn provider_rows(&self, v: &ProvView, cx: &mut Context<Self>) -> AnyElement {
        let p = &v.p;
        let rows: Vec<AnyElement> = v
            .providers
            .iter()
            .enumerate()
            .map(|(ix, pr)| self.provider_card(v, ix, pr, cx))
            .collect();
        if rows.is_empty() {
            panel(p)
                .p_4()
                .text_sm()
                .text_color(p.muted)
                .child("No auth-enabled providers reported by this agent.")
                .into_any_element()
        } else {
            v_flex()
                .min_w_0()
                .rounded(kit::rpx(12.))
                .bg(p.card)
                .children(rows)
                .into_any_element()
        }
    }

    /// One provider: its header, and when open the sign-in box and the details.
    fn provider_card(
        &self,
        v: &ProvView,
        ix: usize,
        pr: &ProviderAuth,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = &v.p;
        let subtle_border = v.subtle_border;
        let (providers, accounts, oauth) = (&v.providers, &v.accounts, &v.oauth);
        let list_only = v.list_only;
        let count = providers.len();
        let state = provider_state(pr);
        let entry = (!list_only)
            .then(|| accounts.by_provider.get(&pr.provider))
            .flatten();
        let account = (!list_only)
            .then(|| accounts.account(&pr.provider))
            .flatten();
        let (pending, method_pending) = v.busy[ix];
        let pkey: SharedString = pr.provider.clone().into();
        let open = self.settings.provider_open.contains(&pr.provider);
        let signing = oauth.as_ref().is_some_and(|f| f.provider == pr.provider);
        let primary_el = Self::provider_primary(v, pr, open, pending, signing, cx);
        let oauth_box = self.provider_oauth_box(v, pr, signing, cx);
        let details = open.then(|| self.provider_details(v, pr, pending, method_pending, cx));

        let hover = p.card_hover;
        let strip = match state {
            ProviderState::Connected => Some(p.success),
            ProviderState::Attention => Some(p.warn),
            ProviderState::Setup => None,
        };
        // GPUI's overflow mask is rectangular, so the list can't clip its
        // rows: the first and last rows round their own outer corners.
        let (first, last) = (ix == 0, ix + 1 == count);
        let prov = pr.provider.clone();
        let has_body = oauth_box.is_some() || details.is_some();
        v_flex()
            .id(kit::keyed("prov-row", pkey.clone()))
            .relative()
            .min_w_0()
            .bg(if open { hover } else { p.card })
            .when(first, |el| el.rounded_t(kit::rpx(12.)))
            .when(last, |el| el.rounded_b(kit::rpx(12.)))
            .when(!first, |el| el.border_t_1().border_color(subtle_border))
            .child(
                h_flex()
                    .id(kit::keyed("prov-head", pkey))
                    .relative()
                    .min_w_0()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .cursor_pointer()
                    .when(first, |el| el.rounded_t(kit::rpx(12.)))
                    .when(last && !has_body, |el| el.rounded_b(kit::rpx(12.)))
                    .hover(move |s| s.bg(hover))
                    .child(kit::dot(strip.unwrap_or(p.status_muted)))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .child(
                                div()
                                    .font_semibold()
                                    .text_sm()
                                    .truncate()
                                    .child(pr.display_name.clone()),
                            )
                            .child(kit::chip(provider_summary(pr), p))
                            .when_some(account.and_then(|a| a.plan.as_deref()), |el, plan| {
                                el.child(kit::chip(capitalize(plan), p))
                            }),
                    )
                    .when(!open, |el| {
                        el.children(
                            account
                                .and_then(crate::store::accounts::headline_limit)
                                .map(|limit| kit::account_meter(limit, false, p)),
                        )
                    })
                    .child(primary_el)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.settings.provider_open.remove(&prov) {
                            this.settings.provider_open.insert(prov.clone());
                        }
                        this.settings.method_menu = None;
                        cx.notify();
                    })),
            )
            .when(has_body, |el| {
                el.child(
                    v_flex()
                        .min_w_0()
                        .gap(kit::rpx(7.2))
                        .px(kit::rpx(12.))
                        .pb(kit::rpx(12.))
                        .children(entry.and_then(|entry| provider_usage(Some(entry), p)))
                        .children(oauth_box)
                        .children(details),
                )
            })
            .into_any_element()
    }

    /// The button side of a provider header: signing in, or Reconnect and the chevron.
    fn provider_primary(
        v: &ProvView,
        pr: &ProviderAuth,
        open: bool,
        pending: bool,
        signing: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (agent, p, sign_in_locked) = (&v.agent, &v.p, v.sign_in_locked);
        let pkey: SharedString = pr.provider.clone().into();
        let primary = match provider_state(pr) {
            ProviderState::Attention if pr.supports_oauth => "Reconnect",
            ProviderState::Setup => "Set up",
            _ => "Manage",
        };
        if signing {
            let a = agent.clone();
            h_flex()
                .gap_1()
                .child(
                    flat_btn(kit::keyed("prov-signing", pkey.clone()), false, true, p)
                        .child(kit::spinner(
                            kit::keyed("prov-spin", pkey.clone()),
                            14.,
                            p.muted,
                        ))
                        .child("Signing in…"),
                )
                .child(
                    kit::icon_button(
                        kit::keyed("prov-cancel", pkey.clone()),
                        IconName::CircleStop,
                        "Cancel sign-in",
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.cancel_oauth(&a, cx))
                    })),
                )
                .into_any_element()
        } else {
            // The whole header toggles the details; only an expired OAuth
            // connection keeps an explicit Reconnect action beside the chevron.
            let reconnect = primary == "Reconnect";
            let enabled = !pending && !sign_in_locked;
            let (a, prov) = (agent.clone(), pr.provider.clone());
            h_flex()
                .flex_none()
                .gap_2()
                .when(reconnect, |el| {
                    el.child(
                        flat_btn(kit::keyed("prov-reconnect", pkey.clone()), enabled, true, p)
                            .text_color(p.warn)
                            .child(kit::icon(IconName::LogIn, 14., p.warn))
                            .child("Reconnect")
                            .when(enabled, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.store.update(cx, |s, cx| s.start_oauth(&a, &prov, cx));
                                }))
                            }),
                    )
                })
                .child(
                    div()
                        .size(kit::rpx(28.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(kit::icon(
                            if open {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            },
                            15.,
                            p.muted,
                        )),
                )
                .into_any_element()
        }
    }

    /// Finish an OAuth flow in place (desktop opens a dialog for this).
    fn provider_oauth_box(
        &self,
        v: &ProvView,
        pr: &ProviderAuth,
        signing: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (agent, p, oauth) = (&v.agent, &v.p, &v.oauth);
        let subtle_surface = v.subtle_surface;
        let pkey: SharedString = pr.provider.clone().into();
        oauth.as_ref().filter(|_| signing).map(|flow| {
                let (a, a2) = (agent.clone(), agent.clone());
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(kit::rpx(8.))
                    .bg(subtle_surface)
                    .child(div().text_size(kit::rpx(11.8)).text_color(p.muted).child(if flow.needs_code {
                        "A browser window opened. After approving, paste the callback URL or code here."
                    } else {
                        "A browser window opened. Approve the device there, then press Done."
                    }))
                    .child(
                        h_flex()
                            .gap_2()
                            .when(flow.needs_code, |el| el.child(kit::small_input(&self.settings.oauth_code).flex_1()))
                            .when(!flow.needs_code, |el| el.child(div().flex_1()))
                            .child(kit::button(kit::keyed("oauth-cancel", pkey.clone())).small().label("Cancel").on_click(cx.listener(move |this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.cancel_oauth(&a, cx))
                            })))
                            .child(kit::button(kit::keyed("oauth-done", pkey.clone())).small().primary().label("Done").on_click(cx.listener(move |this, _, window, cx| {
                                let code = this.settings.oauth_code.read(cx).value().trim().to_string();
                                this.settings.oauth_code.update(cx, |s, cx| s.set_value(SharedString::default(), window, cx));
                                this.store.update(cx, |s, cx| s.complete_oauth(&a2, code, cx));
                            }))),
                    )
            })
    }

    /// The authentication-method pill select, with its menu.
    fn provider_method_select(
        &self,
        v: &ProvView,
        pr: &ProviderAuth,
        method_pending: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let (agent, p, can_set_method) = (&v.agent, &v.p, v.can_set_method);
        let pkey: SharedString = pr.provider.clone().into();
        let current = pr.preferred_method.clone().unwrap_or_else(|| "auto".into());
        let mut choices: Vec<(&'static str, &'static str)> =
            vec![("auto", "Auto"), ("api_key", "API key")];
        if pr.supports_oauth {
            choices.push(("oauth", "OAuth"));
        }
        if pr.env_var_name.is_some() {
            choices.push(("env_var", "Env var"));
        }
        let current_label = choices
            .iter()
            .find(|c| c.0 == current)
            .map_or(current.clone(), |c| c.1.to_string());
        let menu_open = self.settings.method_menu.as_deref() == Some(pr.provider.as_str());
        let select_enabled = can_set_method && !method_pending;
        let prov = pr.provider.clone();
        let trigger = flat_btn(
            kit::keyed("prov-method", pkey.clone()),
            select_enabled,
            true,
            p,
        )
        .min_w(kit::rpx(128.))
        .justify_between()
        .child(current_label)
        .child(if method_pending {
            kit::spinner(kit::keyed("prov-method-spin", pkey.clone()), 13., p.muted)
                .into_any_element()
        } else {
            kit::icon(
                if menu_open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                },
                13.,
                p.muted,
            )
            .into_any_element()
        })
        .when(select_enabled, |el| {
            el.on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                if this.dismissed.closed_by(&format!("method:{prov}"), ev) {
                    return;
                }
                this.settings.method_menu =
                    if this.settings.method_menu.as_deref() == Some(prov.as_str()) {
                        None
                    } else {
                        Some(prov.clone())
                    };
                cx.notify();
            }))
        });
        let menu = menu_open.then(|| {
            let hover = p.card_hover;
            let items: Vec<AnyElement> = choices
                .iter()
                .map(|(value, text)| {
                    let (a, prov, value) = (agent.clone(), pr.provider.clone(), value.to_string());
                    let selected = value == current;
                    h_flex()
                        .id(kit::keyed(
                            "prov-method-opt",
                            format!("{}:{value}", pr.provider),
                        ))
                        .h(kit::rpx(30.))
                        .px_2()
                        .gap_2()
                        .rounded(kit::rpx(6.))
                        .cursor_pointer()
                        .text_size(kit::rpx(12.))
                        .hover(move |s| s.bg(hover))
                        .child(div().flex_1().child(*text))
                        .when(selected, |el| {
                            el.child(kit::icon(IconName::Check, 13., p.accent))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.settings.method_menu = None;
                            if !selected {
                                this.store
                                    .update(cx, |s, cx| s.set_auth_method(&a, &prov, &value, cx));
                            }
                            cx.notify();
                        }))
                        .into_any_element()
                })
                .collect();
            deferred(
                v_flex()
                    .id(kit::keyed("prov-method-menu", pkey.clone()))
                    .absolute()
                    .top(kit::rpx(36.))
                    .right_0()
                    .w(kit::rpx(160.))
                    .p_1()
                    .rounded(kit::rpx(10.))
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border)
                    .shadow_lg()
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        if let Some(prov) = this.settings.method_menu.take() {
                            this.dismissed.record(format!("method:{prov}"), ev);
                        }
                        cx.notify();
                    }))
                    .children(items),
            )
            .with_priority(1)
        });
        div().relative().flex_none().child(trigger).children(menu)
    }

    /// The sign-in, key and sign-out buttons of an open provider.
    fn provider_actions(
        &self,
        v: &ProvView,
        pr: &ProviderAuth,
        pending: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let (agent, p, sign_in_locked) = (&v.agent, &v.p, v.sign_in_locked);
        let (can_set_key, can_clear_key) = (v.can_set_key, v.can_clear_key);
        let pkey: SharedString = pr.provider.clone().into();
        let (show_set, show_clear) = key_actions(pr, can_set_key, can_clear_key);
        let oauth_connected = pr.oauth_status.as_deref() == Some("connected");
        let mut actions: Vec<AnyElement> = Vec::new();
        if pr.supports_oauth && !oauth_connected {
            let enabled = !pending && !sign_in_locked;
            let (a, prov) = (agent.clone(), pr.provider.clone());
            actions.push(
                flat_btn(kit::keyed("prov-signin", pkey.clone()), enabled, true, p)
                    .child(kit::icon(IconName::LogIn, 14., p.text))
                    .child(if pr.oauth_status.as_deref() == Some("expired") {
                        "Reconnect OAuth"
                    } else {
                        "Sign in with OAuth"
                    })
                    .when(enabled, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.store.update(cx, |s, cx| s.start_oauth(&a, &prov, cx))
                        }))
                    })
                    .into_any_element(),
            );
        }
        if pr.supports_oauth && oauth_connected {
            let (a, prov) = (agent.clone(), pr.provider.clone());
            actions.push(
                flat_btn(kit::keyed("prov-signout", pkey.clone()), !pending, true, p)
                    .child(kit::icon(IconName::LogOut, 14., p.text))
                    .child("Disconnect OAuth")
                    .when(!pending, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.store
                                .update(cx, |s, cx| s.logout_provider(&a, &prov, cx))
                        }))
                    })
                    .into_any_element(),
            );
        }
        if show_set {
            let prov = pr.provider.clone();
            actions.push(
                flat_btn(kit::keyed("prov-setkey", pkey.clone()), !pending, true, p)
                    .child(kit::icon(IconName::KeyRound, 14., p.text))
                    .child(if pr.has_stored_api_key {
                        "Replace API key"
                    } else {
                        "Set API key"
                    })
                    .when(!pending, |el| {
                        el.on_click(cx.listener(move |this, _, window, cx| {
                            this.settings.key_editing = Some(prov.clone());
                            this.settings.key_input.update(cx, |s, cx| {
                                s.set_value(SharedString::default(), window, cx);
                                s.focus(window, cx);
                            });
                            cx.notify();
                        }))
                    })
                    .into_any_element(),
            );
        }
        if show_clear {
            let (a, prov) = (agent.clone(), pr.provider.clone());
            actions.push(
                danger_btn(kit::keyed("prov-clearkey", pkey.clone()), !pending, p)
                    .child(kit::icon(IconName::Trash, 14., p.danger))
                    .child("Clear API key")
                    .when(!pending, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.store
                                .update(cx, |s, cx| s.clear_api_key(&a, &prov, cx))
                        }))
                    })
                    .into_any_element(),
            );
        }
        actions
    }

    /// The API key field of the provider being edited.
    fn provider_key_editor(
        &self,
        v: &ProvView,
        pr: &ProviderAuth,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let agent = &v.agent;
        let subtle_border = v.subtle_border;
        let pkey: SharedString = pr.provider.clone().into();
        let editing = self.settings.key_editing.as_deref() == Some(pr.provider.as_str());
        editing.then(|| {
            let (a, prov) = (agent.clone(), pr.provider.clone());
            h_flex()
                .gap_2()
                .px(kit::rpx(12.))
                .py(kit::rpx(11.2))
                .border_t_1()
                .border_color(subtle_border)
                .child(
                    kit::small_input(&self.settings.key_input)
                        .flex_1()
                        .mask_toggle(),
                )
                .child(
                    kit::button(kit::keyed("key-cancel", pkey.clone()))
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.settings.key_editing = None;
                            cx.notify();
                        })),
                )
                .child(
                    kit::button(kit::keyed("key-save", pkey.clone()))
                        .small()
                        .primary()
                        .label("Save")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let key = this.settings.key_input.read(cx).value().trim().to_string();
                            if key.is_empty() {
                                return;
                            }
                            this.settings.key_editing = None;
                            this.settings.key_input.update(cx, |s, cx| {
                                s.set_value(SharedString::default(), window, cx)
                            });
                            this.store
                                .update(cx, |s, cx| s.set_api_key(&a, &prov, key, cx));
                        })),
                )
        })
    }

    /// The open provider's details: method, id, environment, actions and key editor.
    fn provider_details(
        &self,
        v: &ProvView,
        pr: &ProviderAuth,
        pending: bool,
        method_pending: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let (p, can_set_method) = (&v.p, v.can_set_method);
        let (subtle_border, subtle_surface) = (v.subtle_border, v.subtle_surface);
        let detail_row = |first: bool| {
            h_flex()
                .min_h(kit::rpx(54.))
                .justify_between()
                .gap_4()
                .px(kit::rpx(12.))
                .py(kit::rpx(10.4))
                .when(!first, |el| el.border_t_1().border_color(subtle_border))
        };
        let label = |title: &'static str, sub: Div| {
            v_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(
                    div()
                        .text_size(kit::rpx(11.8))
                        .font_semibold()
                        .text_color(p.text)
                        .child(title),
                )
                .child(
                    sub.mt(kit::rpx(2.5))
                        .text_size(kit::rpx(11.2))
                        .text_color(p.muted),
                )
        };
        // A provider without credentials has no method to choose.
        let select = (!pr.needs_no_credentials())
            .then(|| self.provider_method_select(v, pr, method_pending, cx));
        let actions = self.provider_actions(v, pr, pending, cx);
        let editor = self.provider_key_editor(v, pr, cx);

        v_flex()
                    .mt_1()
                    .rounded(kit::rpx(8.))
                    .bg(subtle_surface)
                    .child(match select {
                        None => detail_row(true).child(label("Authentication", div().child("No credentials required"))),
                        Some(select) => detail_row(true)
                            .child(label(
                                "Authentication method",
                                div().child(if can_set_method {
                                    "Choose the preferred credential source."
                                } else {
                                    "This agent version does not support changing the preferred auth method."
                                }),
                            ))
                            .child(select),
                    })
                    .child(detail_row(false).child(label("Provider ID", div().font_family(kit::mono_family(cx)).truncate().child(pr.provider.clone()))))
                    .when_some(pr.env_var_name.clone(), |el, env| {
                        el.child(
                            detail_row(false)
                                .child(label("Environment variable", div().font_family(kit::mono_family(cx)).truncate().child(env)))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(kit::rpx(11.2))
                                        .text_color(if pr.has_env_api_key { p.success } else { p.dim })
                                        .child(if pr.has_env_api_key { "Available" } else { "Not set" }),
                                ),
                        )
                    })
                    .when_some(key_entry_hint(pr, v.can_set_key), |el, hint| {
                        el.child(detail_row(false).child(label("Storing an API key", div().child(hint))))
                    })
                    .when(!actions.is_empty(), |el| {
                        el.child(h_flex().flex_wrap().gap(kit::rpx(7.2)).px(kit::rpx(12.)).py(kit::rpx(11.2)).border_t_1().border_color(subtle_border).children(actions))
                    })
                    .children(editor)
    }

    /// Refresh models and update plugins, with progress and failures.
    pub(super) fn provider_maintenance(&self, v: &ProvView, cx: &mut Context<Self>) -> Div {
        let (agent, p) = (&v.agent, &v.p);
        let (subtle_border, subtle_surface) = (v.subtle_border, v.subtle_surface);
        let (refreshing_models, updating_plugins) = (v.refreshing_models, v.updating_plugins);
        let (plugin_progress, maintenance, failed) =
            (&v.plugin_progress, &v.maintenance, &v.failed);
        let (a, a2) = (agent.clone(), agent.clone());
        let refresh = flat_btn("maint-refresh", !refreshing_models, false, p)
            .child(if refreshing_models {
                kit::spinner("maint-refresh-spin", 14., p.muted).into_any_element()
            } else {
                kit::icon(IconName::RefreshCw, 14., p.text).into_any_element()
            })
            .child(if refreshing_models {
                "Refreshing…"
            } else {
                "Refresh models"
            })
            .when(!refreshing_models, |el| {
                el.on_click(cx.listener(move |this, _, _, cx| {
                    this.store.update(cx, |s, cx| s.refresh_models(&a, cx))
                }))
            });
        let update = flat_btn("maint-update", !updating_plugins, false, p)
            .debug_selector(|| "maint-update".into())
            .when(updating_plugins, |el| {
                el.child(kit::spinner("maint-update-spin", 14., p.muted))
            })
            .child(if updating_plugins {
                "Updating…"
            } else {
                "Update plugins"
            })
            .when(!updating_plugins, |el| {
                el.on_click(cx.listener(move |this, _, _, cx| {
                    this.store.update(cx, |s, cx| s.update_plugins(&a2, cx))
                }))
            });
        // Desktop `provider-maintenance-progress`.
        let progress_box = plugin_progress.clone().map(|pr| {
            v_flex()
                .id("maint-progress")
                .debug_selector(|| "maint-progress".into())
                .mx(kit::rpx(14.4))
                .my(kit::rpx(11.2))
                .px_3()
                .py_2()
                .gap(kit::rpx(6.))
                .rounded(kit::rpx(8.))
                .border_1()
                .border_color(subtle_border)
                .bg(subtle_surface)
                .text_size(kit::rpx(12.))
                .child(
                    h_flex()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .font_semibold()
                                .text_color(p.text)
                                .child(pr.plugin.clone()),
                        )
                        .child(div().text_color(p.muted).child(pr.status())),
                )
                .when_some(pr.percent, |el, pct| {
                    el.child(
                        div()
                            .h(kit::rpx(4.))
                            .w_full()
                            .rounded_full()
                            .bg(subtle_border)
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(pct as f32 / 100.))
                                    .rounded_full()
                                    .bg(p.accent),
                            ),
                    )
                })
                .when_some(pr.message, |el, msg| {
                    el.child(div().text_color(p.muted).child(msg))
                })
        });
        let failed_open = self.settings.failed_plugins_open;
        let failed_box = (!failed.is_empty()).then(|| {
            let n = failed.len();
            v_flex()
                .px(kit::rpx(14.4))
                .py(kit::rpx(8.8))
                .border_t_1()
                .border_color(subtle_border)
                .child(
                    h_flex()
                        .id("maint-failed")
                        .justify_between()
                        .gap_4()
                        .cursor_pointer()
                        .text_size(kit::rpx(11.8))
                        .font_semibold()
                        .text_color(p.danger)
                        .child(format!(
                            "{n} plugin {}",
                            if n == 1 {
                                "update needs attention"
                            } else {
                                "updates need attention"
                            }
                        ))
                        .child(kit::icon(
                            if failed_open {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            },
                            14.,
                            p.danger,
                        ))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.settings.failed_plugins_open = !this.settings.failed_plugins_open;
                            cx.notify();
                        })),
                )
                .when(failed_open, |el| {
                    el.child(v_flex().mt(kit::rpx(8.8)).gap(kit::rpx(5.6)).children(
                        failed.iter().map(|(name, msg)| {
                            h_flex()
                                .items_start()
                                .gap(kit::rpx(11.2))
                                .text_size(kit::rpx(11.5))
                                .child(
                                    div()
                                        .min_w(kit::rpx(112.))
                                        .text_color(p.text)
                                        .font_semibold()
                                        .child(name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_color(p.muted)
                                        .child(msg.clone()),
                                )
                        }),
                    ))
                })
        });
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .border_t_1()
                    .border_color(subtle_border)
                    .pt_2()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(p.muted)
                            .child("Maintenance"),
                    )
                    .child(refresh)
                    .child(update),
            )
            .children(progress_box)
            .when_some(maintenance.clone(), |el, (msg, is_err)| {
                let color = if is_err { p.danger } else { p.success };
                el.child(
                    div()
                        .mx(kit::rpx(14.4))
                        .my(kit::rpx(11.2))
                        .px_3()
                        .py_2()
                        .rounded(kit::rpx(8.))
                        .bg(color.opacity(0.1))
                        .text_size(kit::rpx(12.))
                        .text_color(color)
                        .child(msg),
                )
            })
            .children(failed_box)
    }

    /// The last action error of the agent, with a dismiss button.
    pub(super) fn provider_error(v: &ProvView, err: String, cx: &mut Context<Self>) -> Div {
        let (a, p) = (v.agent.clone(), &v.p);
        h_flex()
            .gap_2()
            .px_3()
            .py_2()
            .rounded(kit::rpx(10.))
            .bg(p.danger.opacity(0.1))
            .text_sm()
            .child(kit::icon(IconName::CircleAlert, 15., p.danger))
            .child(div().flex_1().child(err))
            .child(
                kit::icon_button("prov-err", IconName::X, "Dismiss").on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.clear_action_error(&a, cx))
                    },
                )),
            )
    }
}

#[cfg(test)]
mod key_action_tests {
    use super::{ProviderAuth, key_actions, key_entry_hint};

    #[test]
    fn settings_keep_legacy_key_actions_without_scoped_credentials() {
        let mut provider = ProviderAuth {
            has_stored_api_key: true,
            ..Default::default()
        };
        assert_eq!(key_actions(&provider, true, true), (false, false));
        assert!(key_entry_hint(&provider, true).is_none());
        provider.env_var_name = Some("GROQ_API_KEY".into());
        assert_eq!(key_actions(&provider, true, true), (true, true));
        assert_eq!(key_actions(&provider, false, true), (false, false));
        provider.env_var_name = Some("  ".into());
        assert_eq!(key_actions(&provider, true, true), (false, false));
    }

    #[test]
    fn settings_offer_key_entry_for_custom_providers() {
        let mut provider = ProviderAuth {
            provider: "custom".into(),
            scoped_credentials: true,
            ..Default::default()
        };
        assert_eq!(key_actions(&provider, true, true), (true, false));
        let hint = key_entry_hint(&provider, true).unwrap();
        assert!(hint.contains("api_key") && hint.contains("auth_type") && hint.contains("none"));
        assert!(key_entry_hint(&provider, false).is_none());
        provider.has_stored_api_key = true;
        assert_eq!(key_actions(&provider, true, true), (true, true));
        assert!(key_entry_hint(&provider, true).is_none());
        assert_eq!(key_actions(&provider, false, false), (false, false));
        provider.has_stored_api_key = false;
        provider.env_var_name = Some("EXAMPLE_API_KEY".into());
        assert!(key_entry_hint(&provider, true).is_none());
    }
}
