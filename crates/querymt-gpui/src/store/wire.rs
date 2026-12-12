use super::*;

pub(super) fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

pub(super) fn config_options(response: &Value) -> Vec<Value> {
    response
        .get("configOptions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

pub(super) fn update_options(options: &mut Vec<Value>, response: &Value) {
    let fresh = config_options(response);
    if !fresh.is_empty() {
        *options = fresh;
    }
}

/// Record a successful `set_config_option`: the agent's fresh option list
/// when it sends one, otherwise the chosen value on the option itself.
pub(super) fn apply_option_value(
    options: &mut Vec<Value>,
    response: &Value,
    id: &str,
    value: &str,
) {
    if !config_options(response).is_empty() {
        update_options(options, response);
    } else if let Some(o) = options
        .iter_mut()
        .find(|o| o.get("id").and_then(Value::as_str) == Some(id))
    {
        o["currentValue"] = Value::String(value.to_string());
    }
}

/// Find a select config option by id/category/name alias; returns its id and choice values.
pub(super) fn find_option(options: &[Value], aliases: &[&str]) -> Option<(String, Vec<String>)> {
    let norm = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .map(|s| s.to_lowercase().replace(['-', ' '], "_"))
    };
    let option = options.iter().find(|o| {
        ["id", "category", "name"]
            .iter()
            .filter_map(|k| norm(o.get(*k)))
            .any(|v| aliases.contains(&v.as_str()))
    })?;
    let id = option.get("id")?.as_str()?.to_string();
    let mut values = Vec::new();
    for entry in option
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match entry.get("options").and_then(Value::as_array) {
            Some(group) => values.extend(
                group
                    .iter()
                    .filter_map(|e| e.get("value")?.as_str().map(str::to_owned)),
            ),
            None => values.extend(
                entry
                    .get("value")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            ),
        }
    }
    Some((id, values))
}

pub(super) fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Copyable report for a failed `session/load`: what was asked, of whom, and
/// the agent's raw JSON-RPC error (its `data` usually carries the real cause).
pub(crate) fn load_error_report(
    agent: &str,
    params: &Value,
    err: &crate::rpc::RpcError,
    elapsed_ms: f64,
) -> String {
    let pretty = |v: &Value| serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string());
    let raw = err.raw().map_or_else(
        || "(none: the request failed before the agent answered)".to_string(),
        pretty,
    );
    format!(
        "QueryMT GPUI {version} · session/load failed\n\
         Session: {session}\n\
         Workspace: {cwd}\n\
         Agent: {agent}\n\
         Time: {time} ({elapsed:.0} ms)\n\
         Error: {err}\n\n\
         Agent error (JSON-RPC):\n{raw}\n\n\
         Request params:\n{params}\n",
        version = crate::util::APP_VERSION,
        session = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("?"),
        cwd = params.get("cwd").and_then(Value::as_str).unwrap_or("?"),
        time = crate::util::rfc3339_now(),
        elapsed = elapsed_ms,
        params = pretty(params),
    )
}

/// ACP prompt blocks: text plus attachments. Images are native `image` blocks
/// unless `image_mode` asks for resources; other files are always embedded resources.
/// Serialized size of a value, counted without building the string.
pub(crate) fn json_size(value: &Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

pub(crate) fn prompt_content(
    prompt: &str,
    attachments: &[Attachment],
    image_mode: ImageSendMode,
) -> Vec<Value> {
    let mut content = Vec::new();
    if !prompt.is_empty() {
        content.push(json!({ "type": "text", "text": prompt }));
    }
    for a in attachments {
        let meta =
            json!({ "querymt": { "attachment_id": a.id, "filename": a.name, "size": a.size } });
        if a.is_image() && image_mode == ImageSendMode::Image {
            content.push(
                json!({ "type": "image", "data": a.data, "mimeType": a.mime, "_meta": meta }),
            );
        } else {
            content.push(json!({
                "type": "resource",
                "_meta": meta,
                "resource": {
                    "uri": format!("attachment:///{}/{}", percent_encode(&a.id), percent_encode(&a.name)),
                    "blob": a.data,
                    "mimeType": a.mime,
                    "_meta": meta,
                },
            }));
        }
    }
    content
}

pub(super) fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applied_reasoning_level_reaches_the_new_session_options() {
        let option = |current: &str| {
            json!({ "id": "reasoning_effort", "type": "select", "currentValue": current,
                    "options": [{ "value": "auto" }, { "value": "high" }] })
        };
        // The agent acknowledges without an option list: set the value ourselves.
        let mut options = vec![option("auto")];
        apply_option_value(&mut options, &json!({}), "reasoning_effort", "high");
        assert_eq!(options[0]["currentValue"], "high");
        // The agent returns fresh options: trust them.
        let mut options = vec![option("auto")];
        let resp = json!({ "configOptions": [option("high")] });
        apply_option_value(&mut options, &resp, "reasoning_effort", "low");
        assert_eq!(options[0]["currentValue"], "high");
    }

    fn attachment(name: &str, mime: &str) -> Attachment {
        Attachment {
            id: format!("id-{name}"),
            name: name.into(),
            mime: mime.into(),
            size: 3,
            data: "AAA".into(),
            image: None,
        }
    }

    #[test]
    fn image_send_mode_controls_how_images_are_encoded() {
        let files = [
            attachment("a.png", "image/png"),
            attachment("b.txt", "text/plain"),
        ];
        let kinds = |mode| -> Vec<String> {
            prompt_content("hi", &files, mode)
                .iter()
                .map(|b| b["type"].as_str().unwrap_or_default().to_string())
                .collect()
        };
        assert_eq!(kinds(ImageSendMode::Image), ["text", "image", "resource"]);
        assert_eq!(
            kinds(ImageSendMode::Resource),
            ["text", "resource", "resource"]
        );
    }
}
