//! Settings → Connectors (desktop `McpServerList`): sign in to the agent's
//! OAuth-protected MCP servers. They share the agent's `_querymt/auth/*`
//! methods with model providers (auth id `mcp:<server>`) but are listed
//! here, apart from the providers.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::Input;
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit::{accent_btn, flat_btn, subtle};
use super::mesh::panel;
use super::{QmtApp, kit};
use crate::store::AgentsStore;
use crate::store::ProviderAuth;
use crate::store::runtime::OAuthFlow;
use crate::theme::Palette;
use gpui_kit::component::input::InputState;

fn signed_in(server: &ProviderAuth) -> bool {
    server.oauth_status.as_deref() == Some("connected")
}

/// Servers to sign in to first, then by name (desktop order).
fn sorted(mut servers: Vec<ProviderAuth>) -> Vec<ProviderAuth> {
    servers.sort_by_cached_key(|s| row_order(!signed_in(s), s.mcp_server()));
    servers
}

/// Where a row of the "MCP servers" list goes: servers to sign in to first,
/// then by name, saved servers and connectors alike.
fn row_order(needs_sign_in: bool, name: &str) -> (bool, String) {
    (!needs_sign_in, name.to_lowercase())
}

/// Finish a running OAuth flow of agent `agent` in place: paste the
/// callback (redirect flows) or confirm the device approval.
pub(super) fn oauth_flow_box(
    store: &Entity<AgentsStore>,
    oauth_code: &Entity<InputState>,
    agent: &str,
    flow: &OAuthFlow,
    key: SharedString,
    p: &Palette,
) -> Div {
    let (a, a2) = (agent.to_string(), agent.to_string());
    let (cancel_store, done_store, code_input) = (store.clone(), store.clone(), oauth_code.clone());
    v_flex()
        .gap_2()
        .p_3()
        .rounded(px(8.))
        .bg(subtle(p).1)
        .child(
            div()
                .text_size(kit::rpx(11.8))
                .text_color(p.muted)
                .child(if flow.needs_code {
                    "A browser window opened. After approving, paste the callback URL or code here."
                } else {
                    "A browser window opened. Approve the device there, then press Done."
                }),
        )
        .child(
            h_flex()
                .gap_2()
                .when(flow.needs_code, |el| {
                    el.child(Input::new(oauth_code).small().flex_1())
                })
                .when(!flow.needs_code, |el| el.child(div().flex_1()))
                .child(
                    flat_btn(kit::keyed("mcp-oauth-cancel", key.clone()), true, true, p)
                        .child("Cancel")
                        .on_click(move |_, _, cx| {
                            cancel_store.update(cx, |s, cx| s.cancel_oauth(&a, cx))
                        }),
                )
                .child(
                    accent_btn(kit::keyed("mcp-oauth-done", key), true, true, p)
                        .child("Done")
                        .on_click(move |_, window, cx| {
                            let code = code_input.read(cx).value().trim().to_string();
                            code_input.update(cx, |s, cx| {
                                s.set_value(SharedString::default(), window, cx)
                            });
                            done_store.update(cx, |s, cx| s.complete_oauth(&a2, code, cx));
                        }),
                ),
        )
}

impl QmtApp {
    /// The tab is shown when the primary agent reports
    /// `features.session_mcp_replace` on a native build (the user's own MCP
    /// servers live there) or when it has MCP servers to sign in to.
    pub(super) fn has_connectors(&self, cx: &App) -> bool {
        self.store.read(cx).primary_can_attach_mcp() || self.has_oauth_connectors(cx)
    }

    /// The primary agent has MCP servers to sign in to.
    fn has_oauth_connectors(&self, cx: &App) -> bool {
        let store = self.store.read(cx);
        store
            .primary_agent()
            .and_then(|a| store.runtime(&a))
            .is_some_and(|rt| !rt.auth_state.mcp_servers.is_empty())
    }

    pub(super) fn settings_connectors(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        if cfg!(target_family = "wasm") {
            return self.oauth_connectors(p, cx);
        }
        let saved_on = self.store.read(cx).primary_can_attach_mcp();
        if !saved_on && !self.has_oauth_connectors(cx) {
            // Neither kind applies to this agent: say so, as the browser does.
            return self.oauth_connectors(p, cx);
        }
        // One list (design D13): the saved servers and the agent's
        // connectors, the ones to sign in to first, then by name.
        let mut rows: Vec<((bool, String), AnyElement)> = Vec::new();
        if saved_on {
            let saved = self.store.read(cx).saved_mcp_servers().to_vec();
            rows.extend(
                super::mcp_servers::saved_server_rows(&self.store, &saved, p)
                    .into_iter()
                    .map(|(name, row)| (row_order(false, &name), row)),
            );
        }
        let (connectors, error) = self.connector_rows(p, cx);
        rows.extend(
            connectors
                .into_iter()
                .map(|(needs_sign_in, name, row)| (row_order(needs_sign_in, &name), row)),
        );
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let checking = {
            let store = self.store.read(cx);
            store
                .primary_agent()
                .is_some_and(|a| store.is_pending(&a, "extras"))
        };
        let (border, _) = subtle(p);
        let list = if rows.is_empty() {
            panel(p)
                .p_4()
                .text_sm()
                .text_color(p.muted)
                .child(if checking {
                    "Checking connectors…"
                } else {
                    "No servers yet."
                })
                .into_any_element()
        } else {
            v_flex()
                .min_w_0()
                .rounded(px(12.))
                .overflow_hidden()
                .bg(p.card)
                .children(rows.into_iter().enumerate().map(|(ix, (_, row))| {
                    div()
                        .min_w_0()
                        .when(ix > 0, |el| el.border_t_1().border_color(border))
                        .child(row)
                }))
                .into_any_element()
        };
        v_flex()
            .gap_3()
            .child(kit::section_header(
                "MCP servers",
                // Without attaching, the + menu has no servers to point to.
                if saved_on {
                    "Servers you attach to sessions from “MCP servers…” in the + menu. Servers the agent's profiles set up with a login are signed in to here."
                } else {
                    "Servers the agent's profiles set up with a login. Sign in to them here."
                },
                saved_on.then(|| super::mcp_servers::add_server_button(&self.store, p)),
                p,
            ))
            .children(error)
            .child(list)
            .into_any_element()
    }

    /// The agent's OAuth-protected MCP servers, to sign in to.
    fn oauth_connectors(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let note = |text: &'static str, p: &Palette| {
            panel(p)
                .p_4()
                .text_sm()
                .text_color(p.muted)
                .child(text)
                .into_any_element()
        };
        let (agent_known, loading) = {
            let store = self.store.read(cx);
            (
                store
                    .primary_agent()
                    .and_then(|a| store.runtime(&a))
                    .is_some(),
                store
                    .primary_agent()
                    .is_some_and(|a| store.is_pending(&a, "extras")),
            )
        };
        if !agent_known {
            return note(
                "The agent is not running, so connectors cannot be shown. Open Agents to start it or see why it failed.",
                p,
            );
        }
        let (rows, error) = self.connector_rows(p, cx);
        if rows.is_empty() {
            return if loading {
                note("Checking connectors…", p)
            } else {
                note(
                    "No OAuth connectors are configured for this agent. Add auth = { type = \"oauth\" } to an HTTP [[mcp]] entry.",
                    p,
                )
            };
        }
        let (subtle_border, _) = subtle(p);
        v_flex()
            .gap(px(12.8))
            .children(error)
            .child(
                v_flex()
                    .min_w_0()
                    .rounded(px(12.))
                    .overflow_hidden()
                    .bg(p.card)
                    .children(rows.into_iter().enumerate().map(|(ix, (_, _, row))| {
                        div()
                            .min_w_0()
                            .when(ix > 0, |el| el.border_t_1().border_color(subtle_border))
                            .child(row)
                    })),
            )
            .into_any_element()
    }

    /// The agent's OAuth-protected MCP servers as rows to sign in to:
    /// (needs sign-in, name, row), in [`sorted`] order, and the agent's
    /// error for the last sign-in action.
    fn connector_rows(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> (Vec<(bool, String, AnyElement)>, Option<AnyElement>) {
        let store = self.store.read(cx);
        let Some((agent, rt)) = store
            .primary_agent()
            .and_then(|a| store.runtime(&a).map(|rt| (a, rt)))
        else {
            return (Vec::new(), None);
        };
        let servers = sorted(rt.auth_state.mcp_servers.clone());
        let oauth = rt.auth_state.oauth.clone();
        let error = rt.action_error.clone();
        let pending: Vec<bool> = servers
            .iter()
            .map(|s| store.is_pending(&agent, &format!("oauth:{}", s.provider)))
            .collect();
        let sign_in_locked = oauth.is_some();
        let rows = servers
            .iter()
            .enumerate()
            .map(|(ix, server)| {
                let key: SharedString = server.provider.clone().into();
                let connected = signed_in(server);
                let busy = pending[ix];
                let signing = oauth
                    .as_ref()
                    .is_some_and(|f| f.provider == server.provider);
                let (a, prov) = (agent.clone(), server.provider.clone());
                let action: AnyElement = if signing {
                    let a = agent.clone();
                    h_flex()
                        .gap_1()
                        .child(
                            flat_btn(kit::keyed("mcp-signing", key.clone()), false, true, p)
                                .child(kit::spinner(
                                    kit::keyed("mcp-spin", key.clone()),
                                    14.,
                                    p.muted,
                                ))
                                .child("Signing in…"),
                        )
                        .child(
                            kit::icon_button(
                                kit::keyed("mcp-cancel", key.clone()),
                                IconName::CircleStop,
                                "Cancel sign-in",
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.store.update(cx, |s, cx| s.cancel_oauth(&a, cx))
                                },
                            )),
                        )
                        .into_any_element()
                } else if connected {
                    flat_btn(kit::keyed("mcp-signout", key.clone()), !busy, true, p)
                        .child(kit::icon(IconName::LogOut, 14., p.text))
                        .child("Sign out")
                        .when(!busy, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                this.store
                                    .update(cx, |s, cx| s.logout_provider(&a, &prov, cx))
                            }))
                        })
                        .into_any_element()
                } else {
                    let enabled = !busy && !sign_in_locked;
                    let selector = format!("mcp-signin-{}", server.mcp_server());
                    flat_btn(kit::keyed("mcp-signin", key.clone()), enabled, true, p)
                        .debug_selector(move || selector)
                        .child(kit::icon(IconName::LogIn, 14., p.text))
                        .child("Sign in")
                        .when(enabled, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.start_oauth(&a, &prov, cx))
                            }))
                        })
                        .into_any_element()
                };
                // Finish the OAuth flow in place, like a provider's.
                let flow = oauth.as_ref().filter(|_| signing).map(|flow| {
                    oauth_flow_box(
                        &self.store,
                        &self.settings.oauth_code,
                        &agent,
                        flow,
                        key.clone(),
                        p,
                    )
                    .mx(px(12.))
                    .mb(px(12.))
                });
                // What the line under the name says: the login state, and
                // the host when the server can be attached.
                let host = server
                    .mcp_url
                    .as_deref()
                    .and_then(|u| url::Url::parse(u).ok())
                    .and_then(|u| u.host_str().map(str::to_owned));
                let state = if connected {
                    "Signed in"
                } else {
                    "Sign-in required"
                };
                let detail = match host {
                    Some(host) => format!("{host} · {state}"),
                    None => state.to_owned(),
                };
                let row_selector = format!("mcp-row-{}", server.mcp_server());
                let row = v_flex()
                    .id(kit::keyed("mcp-row", key))
                    .debug_selector(move || row_selector)
                    .min_w_0()
                    .child(
                        h_flex()
                            .relative()
                            .min_w_0()
                            .gap_3()
                            .pl(px(18.))
                            .pr(px(10.))
                            .py(px(12.))
                            // Signed in: the providers' leading status bar.
                            .when(connected, |el| {
                                el.child(
                                    div()
                                        .absolute()
                                        .left(px(7.))
                                        .top(px(14.))
                                        .bottom(px(14.))
                                        .w(px(3.))
                                        .rounded_full()
                                        .bg(p.success),
                                )
                            })
                            .child(kit::icon(
                                IconName::Plug,
                                15.,
                                if connected { p.success } else { p.muted },
                            ))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(kit::rpx(13.4))
                                            .font_semibold()
                                            .text_color(p.text)
                                            .child(server.mcp_server().to_string()),
                                    )
                                    .child(
                                        div()
                                            .mt(px(3.2))
                                            .truncate()
                                            .text_size(kit::rpx(12.))
                                            .text_color(p.muted)
                                            .child(detail),
                                    ),
                            )
                            .child(action),
                    )
                    .children(flow)
                    .into_any_element();
                (!connected, server.mcp_server().to_owned(), row)
            })
            .collect();
        let error = error.map(|err| {
            let a = agent.clone();
            h_flex()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(px(10.))
                .bg(p.danger.opacity(0.1))
                .text_sm()
                .child(kit::icon(IconName::CircleAlert, 15., p.danger))
                .child(div().flex_1().child(err))
                .child(
                    kit::icon_button("mcp-err", IconName::X, "Dismiss").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.store.update(cx, |s, cx| s.clear_action_error(&a, cx))
                        },
                    )),
                )
                .into_any_element()
        });
        (rows, error)
    }
}

#[cfg(test)]
mod tests {
    use super::sorted;
    use crate::store::ProviderAuth;

    #[gpui_kit::test]
    fn a_skipped_server_gets_a_sign_in_notice(cx: &mut gpui_kit::TestAppContext) {
        use super::super::{Page, QmtApp};
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        use serde_json::{Value, json};
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (_rpc, requests) = store.rpc_for_test("test-agent");
        let main_view = crate::session::SessionView::new("test-agent", "s", "/w", "S");
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|cx| {
                let mut store = store;
                store.install_main_for_test(main_view, cx);
                store
            });
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        let store = cx.update(|cx| app.read(cx).store.clone());
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.go(Page::Session, cx));
            store.update(cx, |s, cx| {
                s.notify_for_test(
                    "test-agent",
                    "_querymt/session/mcpAuthRequired",
                    json!({ "version": 1, "session_id": "s",
                            "server_name": "linear", "provider_id": "mcp:linear" }),
                    cx,
                )
            });
            window.render_frame(cx);
        })
        .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("mcp-notice").is_some(),
            "notice above the composer"
        );
        let sign_in = vcx
            .debug_bounds("mcp-notice-signin-linear")
            .expect("Sign in");
        vcx.simulate_click(sign_in.center(), gpui_kit::Modifiers::none());
        let sent: Vec<Value> = std::iter::from_fn(|| requests.try_recv().ok())
            .map(|r| serde_json::from_str(&r).unwrap())
            .collect();
        let start = sent
            .iter()
            .find(|r| r["method"] == "_querymt/auth/start")
            .expect("sign-in started");
        assert_eq!(start["params"], json!({ "provider": "mcp:linear" }));
        // Once signed in, the notice offers a new session instead.
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.runtime_mut_for_test("test-agent").auth_state.mcp_servers =
                    vec![server("linear", "connected")];
                assert!(s.mcp_signed_in("test-agent", "mcp:linear"));
                let key = crate::session::open::SessionKey::new("test-agent", "s");
                s.dismiss_skipped_mcp(&key, "linear", cx);
                assert!(s.skipped_mcp(&key).is_empty(), "dismissed");
            })
        });
    }

    #[gpui_kit::test]
    fn the_connectors_tab_signs_in_to_a_server(cx: &mut gpui_kit::TestAppContext) {
        use super::super::settings::SettingsTab;
        use super::super::{Page, QmtApp};
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        use serde_json::{Value, json};
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (_rpc, requests) = store.rpc_for_test("test-agent");
        let rt = store.runtime_mut_for_test("test-agent");
        rt.auth_state.mcp_servers = vec![
            server("linear", "not_authenticated"),
            server("notion", "connected"),
        ];
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|_| store);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                assert!(app.has_connectors(cx), "the tab shows for MCP servers");
                app.go(Page::Settings, cx);
                app.settings.tab = SettingsTab::Connectors;
            });
            window.render_frame(cx);
        })
        .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("mcp-signin-notion").is_none(),
            "signed in: Sign out instead"
        );
        let sign_in = vcx.debug_bounds("mcp-signin-linear").expect("Sign in");
        vcx.simulate_click(sign_in.center(), gpui_kit::Modifiers::none());
        // Opening Settings refreshes the sign-in status first.
        let sent: Vec<Value> = std::iter::from_fn(|| requests.try_recv().ok())
            .map(|r| serde_json::from_str(&r).unwrap())
            .collect();
        let start = sent
            .iter()
            .find(|r| r["method"] == "_querymt/auth/start")
            .expect("sign-in started");
        assert_eq!(start["params"], json!({ "provider": "mcp:linear" }));
    }

    /// "Your MCP servers" (and the tab, when the agent has no OAuth
    /// connectors) follows the primary agent's `session_mcp_replace` flag.
    #[gpui_kit::test]
    fn the_saved_servers_section_needs_session_mcp_replace(cx: &mut gpui_kit::TestAppContext) {
        use super::super::settings::SettingsTab;
        use super::super::{Page, QmtApp};
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        use serde_json::json;
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let store = cx.new(|_| crate::store::automations::schedule_ui_fixture());
        let (handle, app) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store.clone(), window, cx))
            })
            .unwrap()
        });
        let render = |cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| {
                    app.go(Page::Settings, cx);
                    app.settings.tab = SettingsTab::Connectors;
                });
                window.render_frame(cx);
            })
            .unwrap();
        };
        // An agent without the flag and without OAuth servers: no tab section.
        render(cx);
        cx.update(|cx| {
            assert!(!store.read(cx).primary_can_attach_mcp());
            assert!(!app.read(cx).has_connectors(cx));
        });
        // With the flag the tab is there on a native build.
        cx.update(|cx| {
            store.update(cx, |s, _| {
                s.runtime_mut_for_test("test-agent").connection.capabilities =
                    Some(json!({ "features": { "session_mcp_replace": true } }));
            })
        });
        render(cx);
        cx.update(|cx| {
            assert!(store.read(cx).primary_can_attach_mcp());
            assert!(app.read(cx).has_connectors(cx));
        });
    }

    /// Design D13: saved servers and connectors are one "MCP servers" list,
    /// the ones to sign in to first, then by name.
    #[gpui_kit::test]
    fn saved_servers_and_connectors_are_one_list(cx: &mut gpui_kit::TestAppContext) {
        use super::super::settings::SettingsTab;
        use super::super::{Page, QmtApp};
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        crate::store::mcp_secrets::testing::install_mock();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let rt = store.runtime_mut_for_test("test-agent");
        rt.connection.capabilities =
            Some(serde_json::json!({ "features": { "session_mcp_replace": true } }));
        // Neither sorting by name alone nor grouping by kind gives the order.
        rt.auth_state.mcp_servers = vec![
            server("alpha", "connected"),
            server("zulu", "not_authenticated"),
        ];
        let store = cx.new(|_| store);
        let saving = cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.save_mcp_server(
                    None,
                    crate::store::mcp_servers::McpForm {
                        name: "docs".into(),
                        command: "/bin/docs".into(),
                        ..Default::default()
                    },
                    cx,
                )
            })
        });
        cx.run_until_parked();
        futures::executor::block_on(saving).expect("saved");
        let (handle, app) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store.clone(), window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Settings, cx);
                app.settings.tab = SettingsTab::Connectors;
            });
            window.render_frame(cx);
        })
        .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let top = |vcx: &mut gpui_kit::VisualTestContext, selector: &'static str| {
            vcx.debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is drawn"))
                .origin
                .y
        };
        let (zulu, alpha, docs) = (
            top(&mut vcx, "mcp-row-zulu"),
            top(&mut vcx, "mcp-row-alpha"),
            top(&mut vcx, "mcp-saved-docs"),
        );
        assert!(zulu < alpha && alpha < docs, "{zulu:?} {alpha:?} {docs:?}");
    }

    fn server(id: &str, status: &str) -> ProviderAuth {
        ProviderAuth {
            provider: format!("mcp:{id}"),
            display_name: format!("mcp:{id}"),
            oauth_status: Some(status.into()),
            supports_oauth: true,
            ..Default::default()
        }
    }

    #[test]
    fn servers_to_sign_in_to_come_first() {
        let order: Vec<String> = sorted(vec![
            server("zeta", "connected"),
            server("Beta", "not_authenticated"),
            server("alpha", "connected"),
            server("gamma", "expired"),
        ])
        .iter()
        .map(|s| s.mcp_server().to_string())
        .collect();
        assert_eq!(order, ["Beta", "gamma", "alpha", "zeta"]);
    }
}
