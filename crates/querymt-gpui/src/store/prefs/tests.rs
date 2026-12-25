use super::*;

#[test]
fn a_pick_is_recorded_per_mode_and_recent() {
    let mut prefs = Prefs::default();
    prefs.record_pick("a", Some("plan"), "m1");
    prefs.record_pick("a", Some("build"), "m2");
    // A pick without a mode only joins the recent list.
    prefs.record_pick("a", None, "m3");
    prefs.record_pick("b", Some("plan"), "other");

    assert_eq!(prefs.mode_picks["a"]["plan"], "m1");
    assert_eq!(prefs.mode_picks["a"]["build"], "m2");
    assert_eq!(prefs.recent_models["a"], ["m3", "m2", "m1"]);
    assert_eq!(prefs.recent_models["b"], ["other"]);

    // A repeated pick moves to the front once; the list keeps ten.
    prefs.record_pick("a", Some("plan"), "m1");
    assert_eq!(prefs.recent_models["a"], ["m1", "m3", "m2"]);
    for n in 0..RECENT_MODELS + 2 {
        prefs.record_pick("a", None, &format!("x{n}"));
    }
    assert_eq!(prefs.recent_models["a"].len(), RECENT_MODELS);
    assert_eq!(
        prefs.recent_models["a"][0],
        format!("x{}", RECENT_MODELS + 1)
    );
    // The mode's own pick is not forgotten when it leaves the recent list.
    assert_eq!(prefs.mode_picks["a"]["plan"], "m1");
}

#[test]
fn workspaces_are_unique_and_ordered() {
    let mut prefs = Prefs::default();
    assert!(prefs.add_workspace("/a".into()));
    assert!(prefs.add_workspace("/b".into()));
    assert!(!prefs.add_workspace("/a".into()), "saved before");
    // Newest first.
    assert_eq!(prefs.workspaces, ["/b", "/a"]);

    assert!(!prefs.remove_workspace("/missing"));
    assert!(prefs.remove_workspace("/b"));
    assert_eq!(prefs.workspaces, ["/a"]);
}

#[test]
fn setters_report_whether_anything_changed() {
    let mut prefs = Prefs::default();
    let enabled = prefs.quick.enabled;
    assert!(prefs.set_quick_enabled(!enabled));
    assert!(!prefs.set_quick_enabled(!enabled));
    assert!(prefs.set_quick_shortcut("Alt+Space"));
    assert!(!prefs.set_quick_shortcut("Alt+Space"));
    assert!(prefs.set_cwd("/w".into()));
    assert!(!prefs.set_cwd("/w".into()));
    assert!(prefs.set_schedule_timezone("Europe/Berlin".into()));
    assert!(!prefs.set_schedule_timezone("Europe/Berlin".into()));

    prefs.set_remote_session_peer("n1", true);
    prefs.set_remote_session_peer("n1", true);
    assert_eq!(prefs.remote_session_peers, ["n1"]);
    prefs.set_remote_session_peer("n1", false);
    assert!(prefs.remote_session_peers.is_empty());
}

#[test]
fn send_shortcut_decides_which_enter_sends() {
    assert!(SendShortcut::Enter.submits(false, false));
    assert!(!SendShortcut::Enter.submits(true, false));
    assert!(SendShortcut::ShiftEnter.submits(true, false));
    assert!(!SendShortcut::ShiftEnter.submits(false, false));
    assert!(SendShortcut::SecondaryEnter.submits(false, true));
    assert!(!SendShortcut::SecondaryEnter.submits(false, false));
}

// ---- models per mode (change `gpui-mode-models`) ----

#[test]
fn old_prefs_load_with_quick_defaults() {
    // Saved before the quick panel existed.
    let prefs: Prefs = serde_json::from_str(r#"{"dark":true,"primary_agent":"a"}"#).unwrap();
    assert_eq!(prefs.quick, QuickPrefs::default());
    assert!(!prefs.quick.enabled);
    assert!(prefs.quick.shortcut.is_empty());
    // Settings saved before the picker had layouts open in the list.
    assert_eq!(prefs.quick.picker_layout, PickerLayout::List);
    let before_layouts: Prefs = serde_json::from_str(
        r#"{"dark":null,"primary_agent":null,"quick":{"enabled":true,"shortcut":"alt+KeyK"}}"#,
    )
    .unwrap();
    assert_eq!(before_layouts.quick.picker_layout, PickerLayout::List);
    // A saved choice survives a round trip.
    let json = serde_json::to_string(&Prefs {
        quick: QuickPrefs {
            enabled: true,
            shortcut: "alt+KeyK".into(),
            picker_layout: PickerLayout::Grid,
            positions: [(
                "display-1".to_string(),
                QuickPosition {
                    left: 10,
                    top: 20,
                    bottom: 84,
                },
            )]
            .into(),
        },
        ..prefs
    })
    .unwrap();
    assert!(json.contains(r#""picker_layout":"grid""#));
    let back: Prefs = serde_json::from_str(&json).unwrap();
    assert!(back.quick.enabled);
    assert_eq!(back.quick.shortcut, "alt+KeyK");
    assert_eq!(back.quick.picker_layout, PickerLayout::Grid);
    // A place left on a display survives a restart.
    assert_eq!(back.quick.positions["display-1"].bottom, 84);
    // A partial `quick` object fills in the rest.
    let partial: Prefs =
        serde_json::from_str(r#"{"dark":null,"primary_agent":null,"quick":{"enabled":true}}"#)
            .unwrap();
    assert!(partial.quick.enabled && partial.quick.shortcut.is_empty());
}

#[test]
fn prefs_without_image_mode_default_to_native_images() {
    let prefs: Prefs = serde_json::from_str(r#"{"dark":null,"primary_agent":null}"#).unwrap();
    assert_eq!(prefs.sending.image_send_mode, ImageSendMode::Image);
    let json = serde_json::to_string(&Prefs {
        sending: SendPrefs {
            image_send_mode: ImageSendMode::Resource,
            ..Default::default()
        },
        ..prefs
    })
    .unwrap();
    assert!(json.contains(r#""image_send_mode":"resource""#));
}

/// Both widths are keys of the preferences themselves, as the turn diff's
/// was before the sidebar had one.
#[test]
fn pane_widths_are_saved_beside_the_other_preferences() {
    let saved = serde_json::json!({ "turn_diff_width": 480.0, "sidebar_width": 400.0 });
    let prefs: Prefs = serde_json::from_value(saved).unwrap();
    assert_eq!(prefs.widths.turn_diff_width, Some(480.));
    let saved = serde_json::to_value(&prefs).unwrap();
    assert_eq!(saved["turn_diff_width"], 480.0);
    assert_eq!(saved["sidebar_width"], 400.0);
}
