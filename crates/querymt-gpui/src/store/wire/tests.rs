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
