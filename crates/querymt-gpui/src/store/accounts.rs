//! Provider account snapshots (`querymt/auth/account`): plan, usage limits
//! and credits per provider, for Settings > Providers, the model picker and
//! the composer's model button.
//!
//! The agent answers from a 60 s cache and clears it on every auth change, so
//! the app asks again whenever a surface that shows the data opens (the model
//! pill's tooltip included) and the data is older than [`STALE_AFTER_MS`],
//! after every turn (bypassing both caches, see [`TURN_REFRESH_MIN_MS`]), and
//! right after an auth change. The data's age is the agent's `fetched_at`,
//! not when the answer arrived, so a cached answer is not kept another
//! minute. Agents without the method show nothing.

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::Context;
use querymt::plugin::{CreditBalance, ProviderAccount, UsageLimit};
use serde_json::{Value, json};

use super::AgentsStore;
use crate::util::now_ms;

/// The agent method as `_querymt/capabilities` lists it.
pub const ACCOUNT_METHOD: &str = "querymt/auth/account";
/// Pending tag while a request is in flight.
const PENDING: &str = "accounts";
/// Answers older than this are asked for again when a surface opens (the
/// agent's own cache lifetime).
pub const STALE_AFTER_MS: f64 = 60_000.;
/// A finished turn asks the provider again unless the data is younger than
/// this, so quick turns do not poll the provider's usage endpoint.
pub const TURN_REFRESH_MIN_MS: f64 = 15_000.;
/// Bound on one request. Longer than the agent's own bound on a provider's
/// read (credentials included), so the agent's answer normally wins; this
/// only frees the app when the agent never answers.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// From this percentage a limit is shown as close to running out.
pub const WARN_PERCENT: f64 = 80.;

/// One provider's entry of the answer.
#[derive(Clone, Debug, PartialEq)]
pub enum AccountEntry {
    /// The provider reported a snapshot.
    Ok(ProviderAccount),
    /// Show a generic failure; do not retain provider-supplied error text.
    Error,
}

/// The entries of a `querymt/auth/account` answer, by provider. An entry the
/// app cannot read (an unknown status, a malformed snapshot) is skipped, so
/// a newer agent never hides the others.
fn parse_accounts(v: &Value) -> HashMap<String, AccountEntry> {
    v.get("accounts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let provider = e.get("provider")?.as_str()?.to_owned();
            let entry = match e.get("status").and_then(Value::as_str)? {
                "ok" => AccountEntry::Ok(serde_json::from_value(e.get("account")?.clone()).ok()?),
                "error" => AccountEntry::Error,
                _ => return None,
            };
            Some((provider, entry))
        })
        .collect()
}

/// The last `querymt/auth/account` answer of one agent.
#[derive(Default, Clone, Debug)]
pub struct Accounts {
    pub by_provider: HashMap<String, AccountEntry>,
    /// How old the data is: when the oldest snapshot of the last answer was
    /// fetched by the agent, or when the answer arrived if that is earlier
    /// (`util::now_ms`; a remote agent's clock may run ahead).
    pub fetched_ms: Option<f64>,
    /// The request itself failed (not one provider).
    pub failed: bool,
    /// An auth change invalidated the answer currently in flight.
    reload_after_pending: bool,
    /// A refresh was asked for while a request was in flight: ask again,
    /// bypassing caches, once it answers.
    refresh_after_pending: bool,
}

impl Accounts {
    /// The snapshot of `provider`, when the provider reported one.
    pub fn account(&self, provider: &str) -> Option<&ProviderAccount> {
        match self.by_provider.get(provider)? {
            AccountEntry::Ok(account) => Some(account),
            _ => None,
        }
    }

    fn is_fresh(&self, now: f64) -> bool {
        self.younger_than(STALE_AFTER_MS, now)
    }

    fn younger_than(&self, age_ms: f64, now: f64) -> bool {
        self.fetched_ms.is_some_and(|at| now - at < age_ms)
    }

    fn apply(&mut self, answer: &Value, now: f64) {
        self.by_provider = parse_accounts(answer);
        self.fetched_ms = Some(oldest_fetch_ms(answer).map_or(now, |at| at.min(now)));
        self.failed = false;
    }
}

/// The oldest `fetched_at` (Unix seconds) of an answer's entries, in ms.
fn oldest_fetch_ms(answer: &Value) -> Option<f64> {
    answer
        .get("accounts")?
        .as_array()?
        .iter()
        .filter_map(|e| e.get("fetched_at")?.as_i64())
        .min()
        .map(|secs| secs as f64 * 1000.)
}

impl AgentsStore {
    /// Ask agent `id` for every provider's account, unless the last answer is
    /// still fresh (`refresh` also asks the agent to skip its own cache).
    /// Agents without the method or a disconnected agent: nothing.
    /// Concurrent requests are coalesced; a `refresh` asked for meanwhile
    /// follows the one in flight.
    pub fn load_accounts(&mut self, id: &str, refresh: bool, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        if !rt.supports_method(ACCOUNT_METHOD) {
            return;
        }
        if rt.pending.contains(PENDING) {
            rt.auth_state.accounts.refresh_after_pending |= refresh;
            return;
        }
        if !refresh && rt.auth_state.accounts.is_fresh(now_ms()) {
            return;
        }
        let Some(rpc) = rt.connection.rpc.clone().filter(|_| rt.is_connected()) else {
            return;
        };
        let (generation, id) = (rt.connection.generation, id.to_string());
        rt.pending.insert(PENDING.into());
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let request = rpc.request(&format!("_{ACCOUNT_METHOD}"), json!({ "refresh": refresh }));
            let timeout = cx.background_executor().timer(REQUEST_TIMEOUT);
            let answer =
                match futures::future::select(std::pin::pin!(request), std::pin::pin!(timeout))
                    .await
                {
                    futures::future::Either::Left((answer, _)) => answer,
                    futures::future::Either::Right(_) => {
                        Err(format!("no answer after {} s", REQUEST_TIMEOUT.as_secs()))
                    }
                };
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.live(&id, generation) else {
                    return;
                };
                rt.pending.remove(PENDING);
                if std::mem::take(&mut rt.auth_state.accounts.reload_after_pending) {
                    rt.auth_state.accounts.refresh_after_pending = false;
                    s.load_accounts(&id, true, cx);
                } else {
                    match answer {
                        Ok(v) if v.get("accounts").is_some_and(Value::is_array) => {
                            rt.auth_state.accounts.apply(&v, now_ms());
                        }
                        _ => {
                            rt.log_warn("Provider accounts unavailable");
                            let refresh = rt.auth_state.accounts.refresh_after_pending;
                            rt.auth_state.accounts = Accounts {
                                failed: true,
                                refresh_after_pending: refresh,
                                ..Default::default()
                            };
                        }
                    }
                    if std::mem::take(&mut rt.auth_state.accounts.refresh_after_pending) {
                        s.load_accounts(&id, true, cx);
                    }
                }
                cx.notify();
            });
        });
        rt.connection.tasks.push(task);
    }

    /// A turn on agent `id` ended and used some of a provider's budget: ask
    /// past both caches, unless the data is younger than
    /// [`TURN_REFRESH_MIN_MS`].
    pub(super) fn refresh_accounts_after_turn(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.runtime(id).is_some_and(|rt| {
            rt.auth_state
                .accounts
                .younger_than(TURN_REFRESH_MIN_MS, now_ms())
        }) {
            return;
        }
        self.load_accounts(id, true, cx);
    }

    pub(super) fn reload_accounts_after_auth_change(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(rt) = self.runtime.get_mut(id) {
            rt.auth_state.accounts = Accounts::default();
            if rt.pending.contains(PENDING) {
                rt.auth_state.accounts.reload_after_pending = true;
                cx.notify();
                return;
            }
        }
        self.load_accounts(id, true, cx);
    }

    pub(crate) fn accounts_loading(&self, id: &str) -> bool {
        self.is_pending(id, PENDING)
    }
}

impl AgentsStore {
    /// The account behind `model` on agent `agent`: its busiest limit's level
    /// and the snapshot's tooltip lines. `None` for a model a mesh peer serves
    /// (it runs on the peer's account) or a provider without account data.
    pub fn model_usage(
        &self,
        agent: &str,
        model: &super::Model,
    ) -> Option<(Option<UsageLevel>, Vec<String>)> {
        if model.node_id.is_some() {
            return None;
        }
        let account = self
            .runtime(agent)?
            .auth_state
            .accounts
            .account(&model.provider)?;
        let lines = summary_lines(account, now_secs());
        if lines.is_empty() {
            return None;
        }
        Some((headline_limit(account).map(UsageLevel::of), lines))
    }
}

/// How close a limit is to blocking requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum UsageLevel {
    Normal,
    Warning,
    Reached,
}

impl UsageLevel {
    pub fn of(limit: &UsageLimit) -> Self {
        if limit.reached || limit.used_percent >= 95. {
            Self::Reached
        } else if limit.used_percent >= WARN_PERCENT {
            Self::Warning
        } else {
            Self::Normal
        }
    }
}

/// The limit to show when there is room for one: a reached one first, else
/// the most used.
pub fn headline_limit(account: &ProviderAccount) -> Option<&UsageLimit> {
    account.limits.iter().max_by(|a, b| {
        a.reached
            .cmp(&b.reached)
            .then(a.used_percent.total_cmp(&b.used_percent))
    })
}

/// `"42%"`; at least `"1%"` once anything is used, so a sliver never reads 0.
pub fn percent_label(used_percent: f64) -> String {
    let shown = if used_percent > 0. && used_percent < 1. {
        1.
    } else {
        used_percent.round()
    };
    format!("{shown:.0}%")
}

/// A window's name from its length: `5-hour`, `Daily`, `Weekly`, `Monthly`.
fn window_name(seconds: u32) -> Option<String> {
    Some(match seconds {
        86_400 => "Daily".into(),
        604_800 => "Weekly".into(),
        2_419_200..=2_678_400 => "Monthly".into(),
        s if s % 3_600 == 0 && s < 86_400 => format!("{}-hour", s / 3_600),
        s if s % 86_400 == 0 => format!("{}-day", s / 86_400),
        _ => return None,
    })
}

/// A limit's name: the provider's label, else its window, else its id made
/// readable (`code_review` → `Code review`); with the model or product it
/// applies to after a dot.
pub fn limit_label(limit: &UsageLimit) -> String {
    let base = limit
        .label
        .clone()
        .or_else(|| limit.window_seconds.and_then(window_name))
        .unwrap_or_else(|| {
            let id = limit.id.split(':').next().unwrap_or(&limit.id);
            match id {
                "five_hour" => "5-hour".into(),
                "seven_day" => "7-day".into(),
                "weekly" => "Weekly".into(),
                "primary" => "Usage".into(),
                other => {
                    let words = other.replace(['_', '-'], " ");
                    let mut chars = words.chars();
                    chars
                        .next()
                        .map(|c| c.to_uppercase().chain(chars).collect())
                        .unwrap_or_default()
                }
            }
        });
    match &limit.scope {
        Some(scope) if !scope.is_empty() && !base.contains(scope.as_str()) => {
            format!("{base} · {scope}")
        }
        _ => base,
    }
}

/// `"Resets in 1h 10m"`; `None` without a reset time.
pub fn resets_label(resets_at: Option<i64>, now_secs: i64) -> Option<String> {
    let left = reset_countdown(resets_at, now_secs)?;
    Some(match left.as_str() {
        "now" => "Resets now".into(),
        "<1m" => "Resets in under a minute".into(),
        _ => format!("Resets in {left}"),
    })
}

pub fn reset_countdown(resets_at: Option<i64>, now_secs: i64) -> Option<String> {
    let left = resets_at?.saturating_sub(now_secs);
    if left <= 0 {
        return Some("now".into());
    }
    let (days, hours, minutes) = (left / 86_400, left % 86_400 / 3_600, left % 3_600 / 60);
    Some(match (days, hours, minutes) {
        (0, 0, 0) => "<1m".into(),
        (0, 0, m) => format!("{m}m"),
        (0, h, m) => format!("{h}h {m}m"),
        (d, h, _) => format!("{d}d {h}h"),
    })
}

/// `"$12.34"`, `"12.34 EUR"`, `"1250 credits"`, `"Unlimited"`; `None` when
/// there is nothing to say.
pub fn credits_label(credits: &CreditBalance) -> Option<String> {
    if credits.unlimited {
        return Some("Unlimited".into());
    }
    let balance = credits.balance.as_deref()?;
    if credits.currency.is_some() && balance.parse::<f64>() == Ok(0.) {
        return None;
    }
    Some(match credits.currency.as_deref() {
        Some("USD") => match balance.strip_prefix('-') {
            Some(abs) => format!("-${abs}"),
            None => format!("${balance}"),
        },
        Some(code) => format!("{balance} {code}"),
        None => {
            let rounded = balance
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .map(|n| format!("{:.0}", n.round()))
                .unwrap_or_else(|| balance.to_owned());
            let digits = rounded.trim_start_matches('-');
            let mut grouped = String::new();
            if rounded.starts_with('-') {
                grouped.push('-');
            }
            for (i, ch) in digits.char_indices() {
                if i > 0 && (digits.len() - i).is_multiple_of(3) {
                    grouped.push(',');
                }
                grouped.push(ch);
            }
            format!("{grouped} credits")
        }
    })
}

/// The whole snapshot as tooltip lines: plan, each limit with its reset,
/// credits.
pub fn summary_lines(account: &ProviderAccount, now_secs: i64) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(plan) = &account.plan {
        lines.push(format!("Plan: {plan}"));
    }
    for limit in &account.limits {
        let mut line = format!(
            "{}: {}",
            limit_label(limit),
            percent_label(limit.used_percent)
        );
        if let Some(reset) = resets_label(limit.resets_at, now_secs) {
            line.push_str(" · ");
            line.push_str(&reset.to_lowercase());
        }
        lines.push(line);
    }
    if let Some(credits) = account.credits.as_ref().and_then(credits_label) {
        lines.push(format!("Credits: {credits}"));
    }
    lines
}

/// The wall clock in Unix seconds, for reset times.
pub fn now_secs() -> i64 {
    (now_ms() / 1000.) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limit(id: &str, used: f64) -> UsageLimit {
        UsageLimit::new(id, used)
    }

    #[test]
    fn headline_is_a_reached_limit_before_a_busier_one() {
        let mut account = ProviderAccount::new();
        account.push_limit(limit("five_hour", 95.));
        account.push_limit(limit("seven_day", 30.).with_reached(true));
        account.push_limit(limit("x", 50.));

        assert_eq!(
            headline_limit(&account).map(|l| l.id.as_str()),
            Some("seven_day")
        );
        assert_eq!(headline_limit(&ProviderAccount::new()), None);
    }

    #[test]
    fn levels_follow_the_warning_threshold() {
        assert_eq!(UsageLevel::of(&limit("a", 79.9)), UsageLevel::Normal);
        assert_eq!(UsageLevel::of(&limit("a", 80.)), UsageLevel::Warning);
        assert_eq!(UsageLevel::of(&limit("a", 94.9)), UsageLevel::Warning);
        assert_eq!(UsageLevel::of(&limit("a", 95.)), UsageLevel::Reached);
        assert_eq!(
            UsageLevel::of(&limit("a", 10.).with_reached(true)),
            UsageLevel::Reached
        );
    }

    #[test]
    fn labels_read_like_the_window() {
        assert_eq!(
            limit_label(&limit("primary", 1.).with_window_seconds(18_000)),
            "5-hour"
        );
        assert_eq!(
            limit_label(&limit("secondary", 1.).with_window_seconds(604_800)),
            "Weekly"
        );
        assert_eq!(limit_label(&limit("seven_day", 1.)), "7-day");
        assert_eq!(limit_label(&limit("primary", 1.)), "Usage");
        assert_eq!(
            limit_label(&limit("weekly:Api", 1.).with_scope("Api")),
            "Weekly · Api"
        );
        assert_eq!(
            limit_label(&limit("weekly", 1.).with_label("SuperGrok")),
            "SuperGrok"
        );
        assert_eq!(limit_label(&limit("code_review", 1.)), "Code review");
        assert_eq!(percent_label(0.2), "1%");
        assert_eq!(percent_label(42.5), "43%");
        assert_eq!(percent_label(0.), "0%");
    }

    #[test]
    fn resets_read_as_time_left() {
        let now = 1_000_000;
        assert_eq!(resets_label(None, now), None);
        assert_eq!(
            resets_label(Some(now - 5), now).as_deref(),
            Some("Resets now")
        );
        assert_eq!(
            resets_label(Some(now + 30), now).as_deref(),
            Some("Resets in under a minute")
        );
        assert_eq!(
            resets_label(Some(now + 720), now).as_deref(),
            Some("Resets in 12m")
        );
        assert_eq!(
            resets_label(Some(now + 4_200), now).as_deref(),
            Some("Resets in 1h 10m")
        );
        assert_eq!(
            resets_label(Some(now + 3 * 86_400 + 4 * 3_600), now).as_deref(),
            Some("Resets in 3d 4h")
        );
    }

    #[test]
    fn credits_read_in_their_unit() {
        let money = |b: &str, c: Option<&str>| {
            let credits = CreditBalance::new().with_balance(b);
            match c {
                Some(c) => credits.with_currency(c),
                None => credits,
            }
        };
        assert_eq!(
            credits_label(&money("12.34", Some("USD"))).as_deref(),
            Some("$12.34")
        );
        assert_eq!(
            credits_label(&money("-0.05", Some("USD"))).as_deref(),
            Some("-$0.05")
        );
        assert_eq!(
            credits_label(&money("3.10", Some("EUR"))).as_deref(),
            Some("3.10 EUR")
        );
        assert_eq!(
            credits_label(&money("1250", None)).as_deref(),
            Some("1,250 credits")
        );
        assert_eq!(
            credits_label(&CreditBalance::new().with_unlimited(true)).as_deref(),
            Some("Unlimited")
        );
        assert_eq!(credits_label(&CreditBalance::new()), None);
        assert_eq!(credits_label(&money("0.00", Some("USD"))), None);
        assert_eq!(
            credits_label(&money("12132.5127700000", None)).as_deref(),
            Some("12,133 credits")
        );
    }

    #[gpui_kit::test]
    fn auth_change_discards_the_in_flight_answer(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        const ID: &str = "test-agent";
        let mut store = super::super::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test(ID);
        let store = cx.update(|cx| cx.new(|_| store));
        store.update(cx, |s, cx| s.load_accounts(ID, false, cx));
        cx.run_until_parked();
        assert!(requests.try_recv().is_err(), "older agents are not queried");

        store.update(cx, |s, cx| {
            s.runtime_mut_for_test(ID).connection.capabilities =
                Some(json!({"methods": [ACCOUNT_METHOD]}));
            s.load_accounts(ID, false, cx);
            s.load_accounts(ID, false, cx);
            s.reload_accounts_after_auth_change(ID, cx);
        });
        cx.run_until_parked();
        let next = || serde_json::from_str::<Value>(&requests.try_recv().unwrap()).unwrap();
        let first = next();
        assert_eq!(first["method"], "_querymt/auth/account");
        assert_eq!(first["params"]["refresh"], false);
        assert!(requests.try_recv().is_err());
        rpc.handle(
            &json!({"id": first["id"], "result": {"accounts": [
                {"provider": "old", "status": "error"}
            ]}})
            .to_string(),
        );
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.runtime(ID)
                .unwrap()
                .auth_state
                .accounts
                .by_provider
                .is_empty()
        }));
        let second = next();
        assert_eq!(second["params"]["refresh"], true);
        rpc.handle(&json!({"id": second["id"], "result": {"accounts": []}}).to_string());
        cx.run_until_parked();
        store.update(cx, |s, cx| s.load_accounts(ID, false, cx));
        cx.run_until_parked();
        assert!(requests.try_recv().is_err(), "reuse the fresh answer");
    }

    #[test]
    fn age_is_the_agents_fetch_not_the_arrival() {
        let snapshot = |fetched_at: i64| {
            json!({ "accounts": [
                { "provider": "a", "status": "ok", "fetched_at": fetched_at,
                  "account": { "limits": [] } },
                { "provider": "b", "status": "error" },
            ] })
        };
        let now = 100_000_000.;
        let mut accounts = Accounts::default();
        // Served from the agent's cache, 50 s old on arrival.
        accounts.apply(&snapshot(100_000 - 50), now);
        assert!(accounts.is_fresh(now + 9_000.));
        assert!(!accounts.is_fresh(now + 10_000.));
        // An agent clock running ahead counts from the arrival.
        accounts.apply(&snapshot(100_000 + 3_600), now);
        assert!(accounts.is_fresh(now + STALE_AFTER_MS - 1.));
        assert!(!accounts.is_fresh(now + STALE_AFTER_MS));
    }

    /// An agent answering `_querymt/auth/account`, and the store asking it.
    fn account_store(
        cx: &mut gpui_kit::TestAppContext,
    ) -> (
        gpui_kit::Entity<AgentsStore>,
        std::rc::Rc<crate::rpc::RpcClient>,
        impl Fn() -> Option<Value> + use<>,
    ) {
        use gpui_kit::AppContext as _;
        const ID: &str = "test-agent";
        let mut store = super::super::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test(ID);
        store.runtime_mut_for_test(ID).connection.capabilities =
            Some(json!({"methods": [ACCOUNT_METHOD]}));
        let store = cx.update(|cx| cx.new(|_| store));
        let next = move || {
            requests
                .try_recv()
                .ok()
                .map(|r| serde_json::from_str::<Value>(&r).unwrap())
        };
        (store, rpc, next)
    }

    fn answer(rpc: &crate::rpc::RpcClient, request: &Value, fetched_at: i64) {
        rpc.handle(
            &json!({"id": request["id"], "result": {"accounts": [
                {"provider": "a", "status": "ok", "fetched_at": fetched_at,
                 "account": {"limits": [{"id": "five_hour", "used_percent": 40.0, "reached": false}]}}
            ]}})
            .to_string(),
        );
    }

    #[gpui_kit::test]
    fn a_refresh_asked_for_while_loading_follows(cx: &mut gpui_kit::TestAppContext) {
        const ID: &str = "test-agent";
        let (store, rpc, next) = account_store(cx);
        store.update(cx, |s, cx| {
            s.load_accounts(ID, false, cx);
            s.load_accounts(ID, true, cx);
        });
        cx.run_until_parked();
        let first = next().unwrap();
        assert_eq!(first["params"]["refresh"], false);
        assert!(next().is_none(), "one request at a time");
        answer(&rpc, &first, (now_ms() / 1000.) as i64);
        cx.run_until_parked();
        let second = next().expect("the refresh follows the answer");
        assert_eq!(second["params"]["refresh"], true);
        answer(&rpc, &second, (now_ms() / 1000.) as i64);
        cx.run_until_parked();
        assert!(next().is_none());
        assert!(store.read_with(cx, |s, _| {
            s.runtime(ID)
                .unwrap()
                .auth_state
                .accounts
                .account("a")
                .is_some()
        }));
    }

    #[gpui_kit::test]
    fn an_unanswered_request_stops_blocking_reloads(cx: &mut gpui_kit::TestAppContext) {
        const ID: &str = "test-agent";
        let (store, _rpc, next) = account_store(cx);
        store.update(cx, |s, cx| s.load_accounts(ID, false, cx));
        cx.run_until_parked();
        assert!(next().is_some());
        cx.executor().advance_clock(REQUEST_TIMEOUT);
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            !s.accounts_loading(ID) && s.runtime(ID).unwrap().auth_state.accounts.failed
        }));
        store.update(cx, |s, cx| s.load_accounts(ID, false, cx));
        cx.run_until_parked();
        assert!(next().is_some(), "a later surface asks again");
    }

    #[gpui_kit::test]
    fn a_finished_turn_asks_past_the_caches(cx: &mut gpui_kit::TestAppContext) {
        const ID: &str = "test-agent";
        let (store, rpc, next) = account_store(cx);
        let now_secs = (now_ms() / 1000.) as i64;
        store.update(cx, |s, cx| s.load_accounts(ID, false, cx));
        cx.run_until_parked();
        answer(&rpc, &next().unwrap(), now_secs);
        cx.run_until_parked();
        store.update(cx, |s, cx| s.refresh_accounts_after_turn(ID, cx));
        cx.run_until_parked();
        assert!(next().is_none(), "data this young is kept");

        store.update(cx, |s, cx| {
            s.runtime_mut_for_test(ID).auth_state.accounts.fetched_ms =
                Some(now_ms() - TURN_REFRESH_MIN_MS);
            s.refresh_accounts_after_turn(ID, cx);
        });
        cx.run_until_parked();
        assert_eq!(next().unwrap()["params"]["refresh"], true);
    }

    #[test]
    fn answers_are_kept_per_provider_with_their_age() {
        let mut accounts = Accounts::default();
        let answer = json!({ "accounts": [
            { "provider": "codex", "status": "ok", "fetched_at": 1,
              "account": { "limits": [ { "id": "primary", "used_percent": 12.0, "reached": false } ] } },
            { "provider": "openai", "status": "unsupported", "fetched_at": 1 },
            { "provider": "xai", "status": "error", "error": "Could not reach the provider" },
            { "provider": "anthropic", "status": "unauthenticated" },
            { "provider": "newer", "status": "something_new" },
            { "provider": "broken", "status": "ok", "account": { "limits": "no" } },
        ] });

        assert!(!accounts.is_fresh(1_000.));
        accounts.apply(&answer, 1_000.);

        assert!(accounts.is_fresh(1_000. + STALE_AFTER_MS - 1.));
        assert!(!accounts.is_fresh(1_000. + STALE_AFTER_MS));
        assert_eq!(accounts.account("codex").map(|a| a.limits.len()), Some(1));
        assert!(accounts.account("openai").is_none());
        assert!(accounts.account("nope").is_none());
        assert_eq!(accounts.by_provider.get("xai"), Some(&AccountEntry::Error));
        assert!(!accounts.by_provider.contains_key("anthropic"));
        assert!(!accounts.by_provider.contains_key("newer"));
        assert!(!accounts.by_provider.contains_key("broken"));
    }

    #[test]
    fn summary_lists_plan_limits_and_credits() {
        let mut account = ProviderAccount::new().with_plan("pro").with_credits(
            CreditBalance::new()
                .with_balance("5.00")
                .with_currency("USD"),
        );
        account.push_limit(
            limit("primary", 40.)
                .with_window_seconds(18_000)
                .with_resets_at(4_200),
        );

        assert_eq!(
            summary_lines(&account, 0),
            [
                "Plan: pro",
                "5-hour: 40% · resets in 1h 10m",
                "Credits: $5.00"
            ]
        );
    }
}
