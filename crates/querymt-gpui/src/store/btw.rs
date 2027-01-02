//! Transient state of /btw requests, independent of the lifetime of a pane.

use gpui_kit::Context;
use serde_json::{Value, json};
use std::collections::HashMap;

use super::{AgentsStore, Attachment, drafts::Draft, wire::prompt_content};
use crate::session::{
    open::SessionKey,
    quotes::{PendingQuote, compose_prompt},
};

pub(crate) const ASK: &str = "querymt/session/btw";
pub(crate) const CANCEL: &str = "querymt/session/btwCancel";
pub(crate) const UPDATE: &str = "querymt/session/btwUpdate";
pub(crate) const ELSEWHERE: &str =
    "This session belongs to another machine, so /btw is unavailable here.";
const FILES: &str =
    "Only pictures, PDFs and text files can go with /btw. Remove the other files and try again.";

/// The exact command token is reserved, even when the agent does not offer it.
pub(crate) fn question(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix("/btw")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim_start())
}

#[derive(Default)]
pub(super) struct SideQuestions(HashMap<SessionKey, Entry>);

#[derive(Default)]
struct Entry {
    pending: Option<Exchange>,
    visible: Option<Exchange>,
    error: Option<String>,
    draft_error: Option<(u64, &'static str)>,
}

#[derive(Clone)]
pub(crate) struct Exchange {
    pub(crate) id: String,
    generation: u64,
    pub(crate) question: String,
    pub(crate) text: String,
    pub(crate) terminal: Option<Terminal>,
    submitted: Option<Box<Submitted>>,
}

#[derive(Clone)]
pub(crate) enum Terminal {
    Done,
    Failed(String),
    Cancelled,
    Interrupted,
}

#[derive(Clone)]
struct Submitted {
    draft: Draft,
    quotes: Vec<PendingQuote>,
}

impl AgentsStore {
    pub(crate) fn btw_active(&self, key: &SessionKey) -> bool {
        self.btw.0.get(key).is_some_and(|entry| {
            entry.pending.is_some() || entry.visible.as_ref().is_some_and(|e| e.terminal.is_none())
        })
    }

    pub(crate) fn btw_visible(&self, key: &SessionKey) -> Option<&Exchange> {
        self.btw.0.get(key)?.visible.as_ref()
    }

    pub(crate) fn btw_error(&self, key: &SessionKey) -> Option<&str> {
        let entry = self.btw.0.get(key)?;
        entry
            .draft_error
            .filter(|(edit, _)| self.draft(key).is_some_and(|draft| draft.edit == *edit))
            .map(|(_, reason)| reason)
            .or(entry.error.as_deref())
    }

    fn btw_draft_note(
        &mut self,
        key: &SessionKey,
        edit: u64,
        reason: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.btw.0.entry(key.clone()).or_default().draft_error = Some((edit, reason));
        cx.notify();
    }

    pub(crate) fn send_btw(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        let Some(draft) = self.draft(key).cloned() else {
            return;
        };
        let Some(text) = question(&draft.text).filter(|text| !text.is_empty()) else {
            self.btw_draft_note(key, draft.edit, "Enter a question after /btw.", cx);
            return;
        };
        let Some(files) = outgoing_files(&draft.attachments) else {
            self.btw_draft_note(key, draft.edit, FILES, cx);
            return;
        };
        let Some(runtime) = self.runtime(key.agent.as_str()) else {
            return;
        };
        let Some(rpc) = runtime.connection.rpc.clone() else {
            return;
        };
        let generation = runtime.connection.generation;
        let quotes = self.quotes(key).to_vec();
        let composed = compose_prompt(text, &quotes);
        let question = text.to_owned();
        let prompt = prompt_content(&composed, &files, self.prefs.sending.image_send_mode);
        let id = crate::session::next_client_id();
        let entry = self.btw.0.entry(key.clone()).or_default();
        entry.error = None;
        entry.draft_error = None;
        entry.pending = Some(Exchange {
            id: id.clone(),
            generation,
            question,
            text: String::new(),
            terminal: None,
            submitted: Some(Box::new(Submitted { draft, quotes })),
        });
        cx.notify();
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let result = rpc
                .request_detailed(
                    "_querymt/session/btw",
                    json!({"sessionId": key.session.as_str(), "requestId": id, "prompt": prompt}),
                )
                .await;
            let accepted = result
                .as_ref()
                .is_ok_and(|value| value["requestId"].as_str() == Some(&id));
            let present = this
                .update(cx, |s, cx| {
                    if s.live(key.agent.as_str(), generation).is_none() {
                        return false;
                    }
                    let Some(entry) = s.btw.0.get_mut(&key) else {
                        return false;
                    };
                    if !entry.pending.as_ref().is_some_and(|e| e.id == id) {
                        return false;
                    }
                    let Some(pending) = entry.pending.take() else {
                        return false;
                    };
                    if accepted {
                        s.accept_btw(&key, pending, cx);
                    } else {
                        let reason = match &result {
                            Err(error) => error
                                .raw()
                                .and_then(|v| v.pointer("/data/message"))
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                                .unwrap_or_else(|| error.to_string()),
                            Ok(_) => "The agent did not acknowledge the /btw question.".into(),
                        };
                        entry.error = Some(reason);
                        cx.notify();
                    }
                    true
                })
                .unwrap_or_default();
            if !present && accepted {
                let _ = rpc
                    .request("_querymt/session/btwCancel", ids(&key, &id))
                    .await;
            }
        })
        .detach();
    }

    fn accept_btw(&mut self, key: &SessionKey, mut exchange: Exchange, cx: &mut Context<Self>) {
        if let Some(sent) = exchange.submitted.as_mut() {
            if self
                .draft(key)
                .is_some_and(|draft| draft.edit == sent.draft.edit)
            {
                self.edit_draft(key, |draft| *draft = Draft::default(), cx);
            }
            for quote in &sent.quotes {
                if self.quotes(key).iter().any(|q| q == quote) {
                    self.remove_quote(key, quote.id, cx);
                }
            }
        }
        if let Some(sent) = recovery(&mut exchange) {
            self.restore_btw(key, *sent, cx);
        }
        self.btw.0.entry(key.clone()).or_default().visible = Some(exchange);
        cx.notify();
    }

    pub(super) fn receive_btw(
        &mut self,
        key: &SessionKey,
        generation: u64,
        params: &Value,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = params["requestId"].as_str() else {
            return;
        };
        let Some(entry) = self.btw.0.get_mut(key) else {
            return;
        };
        let matches =
            |e: &&mut Exchange| e.id == id && e.generation == generation && e.terminal.is_none();
        if let Some(pending) = entry.pending.as_mut().filter(matches) {
            apply_update(pending, params);
        } else if let Some(visible) = entry.visible.as_mut().filter(matches) {
            apply_update(visible, params);
            let recovery = recovery(visible);
            if let Some(sent) = recovery {
                self.restore_btw(key, *sent, cx);
            }
            cx.notify();
        }
    }

    fn restore_btw(&mut self, key: &SessionKey, sent: Submitted, cx: &mut Context<Self>) {
        self.edit_draft(
            key,
            |draft| {
                let text = if draft.text.contains(&sent.draft.text) {
                    String::new()
                } else {
                    sent.draft.text
                };
                let missing = sent
                    .draft
                    .attachments
                    .into_iter()
                    .filter(|old| !draft.attachments.iter().any(|new| new.id == old.id))
                    .collect();
                draft.put_back(text, missing);
            },
            cx,
        );
        self.restore_btw_quotes(key, sent.quotes, cx);
    }

    pub(crate) fn dismiss_btw(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        if let Some(exchange) = self
            .btw
            .0
            .get_mut(key)
            .and_then(|entry| entry.visible.take())
        {
            self.cancel_btw(key, exchange, cx);
            cx.notify();
        }
    }

    pub(crate) fn retire_btw(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        if let Some(entry) = self.btw.0.remove(key) {
            for exchange in [entry.pending, entry.visible].into_iter().flatten() {
                self.cancel_btw(key, exchange, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn disconnect_btw(&mut self, agent: &str, cx: &mut Context<Self>) {
        let mut restore = Vec::new();
        for (key, entry) in &mut self.btw.0 {
            if key.agent.as_str() != agent {
                continue;
            }
            // Before acknowledgement the draft was never consumed. If an update
            // overtook acknowledgement, preserve the visible answer as well.
            if let Some(mut pending) = entry.pending.take()
                && !pending.text.trim().is_empty()
            {
                pending.submitted = None;
                entry.visible = Some(pending);
            }
            if let Some(answer) = entry.visible.as_mut()
                && answer.terminal.is_none()
            {
                answer.terminal = Some(Terminal::Interrupted);
                if let Some(sent) = recovery(answer) {
                    restore.push((key.clone(), sent));
                }
            }
        }
        for (key, sent) in restore {
            self.restore_btw(&key, *sent, cx);
        }
    }

    fn cancel_btw(&mut self, key: &SessionKey, exchange: Exchange, cx: &mut Context<Self>) {
        if exchange.terminal.is_some() {
            return;
        }
        let Some(rpc) = self
            .live(key.agent.as_str(), exchange.generation)
            .and_then(|rt| rt.connection.rpc.clone())
        else {
            return;
        };
        let params = ids(key, &exchange.id);
        cx.spawn(async move |_, _| {
            let _ = rpc.request("_querymt/session/btwCancel", params).await;
        })
        .detach();
    }
}

fn ids(key: &SessionKey, id: &str) -> Value {
    json!({"sessionId": key.session.as_str(), "requestId": id})
}

fn outgoing_files(files: &[Attachment]) -> Option<Vec<Attachment>> {
    files
        .iter()
        .map(|file| {
            let mut file = file.clone();
            if file.mime == "application/json" {
                file.mime = "text/plain".into();
            }
            (file.is_image() || file.mime == "application/pdf" || file.mime.starts_with("text/"))
                .then_some(file)
        })
        .collect()
}

fn apply_update(exchange: &mut Exchange, params: &Value) {
    let update = &params["update"];
    match update["sessionUpdate"].as_str() {
        Some("agent_message_chunk") if update["content"]["type"] == "text" => {
            if let Some(text) = update["content"]["text"].as_str() {
                exchange.text.push_str(text);
            }
        }
        Some("state_update") if update["state"] == "idle" => {
            exchange.terminal = Some(match update["stopReason"].as_str() {
                Some("end_turn") => Terminal::Done,
                Some("cancelled") => Terminal::Cancelled,
                Some("max_tokens") => Terminal::Failed("Answer cut off at the token limit".into()),
                Some("refusal") => {
                    Terminal::Failed("The provider refused the /btw question.".into())
                }
                _ => Terminal::Failed(
                    update["error"]["message"]
                        .as_str()
                        .unwrap_or("The provider could not answer /btw.")
                        .into(),
                ),
            });
        }
        _ => {}
    }
}

fn recovery(exchange: &mut Exchange) -> Option<Box<Submitted>> {
    let blank = exchange.text.trim().is_empty();
    if blank
        && matches!(
            exchange.terminal,
            Some(Terminal::Failed(_) | Terminal::Interrupted)
        )
    {
        return exchange.submitted.take();
    }
    if !blank || exchange.terminal.is_some() {
        exchange.submitted = None;
    }
    None
}
