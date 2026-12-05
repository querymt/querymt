//! Bridge browser clipboard events and GPUI's editing actions.

use std::{
    cell::RefCell,
    ffi::OsString,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use futures::channel::oneshot;
use gpui_kit::{
    base::input::{self, Copy, Cut},
    web::WebPlatform,
    *,
};
use js_sys::{Function, Promise, Reflect};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{ClipboardEvent, DataTransfer, Document, Element, HtmlElement, HtmlTextAreaElement};

#[derive(Default)]
enum ClipboardWrite {
    #[default]
    Programmatic,
    Native {
        data: DataTransfer,
        written: bool,
    },
    Suppressed,
}

#[derive(Clone, Default)]
pub(crate) struct BrowserClipboard(Rc<RefCell<ClipboardWrite>>);

#[derive(Clone, PartialEq, Action)]
#[action(no_json, no_register)]
pub(crate) struct BrowserImagePaste(pub Vec<(ImageFormat, Vec<u8>)>);

pub(crate) fn application() -> (Application, BrowserClipboard) {
    let clipboard = BrowserClipboard::default();
    // Single-threaded: works without COOP/COEP headers.
    let platform = ClipboardPlatform {
        web: WebPlatform::new(false),
        clipboard: clipboard.clone(),
    };
    (Application::with_platform(Rc::new(platform)), clipboard)
}

pub(crate) fn last_body_child() -> Option<Element> {
    web_sys::window()?.document()?.body()?.last_element_child()
}

impl BrowserClipboard {
    pub(crate) fn install(self, before: Option<Element>, window: AnyWindowHandle, cx: &mut App) {
        if cx.platform_info().is_mac() {
            bind_mac_editing_keys(cx);
        }
        // gpui-pre-web appends its IME textarea synchronously when opening the
        // window. Attach to that new element only, not to the page or other inputs.
        let first = before.and_then(|child| child.next_element_sibling());
        let Some(mirror) = std::iter::successors(first, |child| child.next_element_sibling())
            .find_map(|child| child.dyn_into::<HtmlTextAreaElement>().ok())
        else {
            tracing::warn!("GPUI web input element not found; keeping default clipboard bindings");
            return;
        };

        let copy = self.listen_write(&mirror, "copy", window, cx);
        let cut = self.listen_write(&mirror, "cut", window, cx);
        listen_image_paste(&mirror, window, cx);

        // NoAction removes the GPUI bindings without consuming the browser keys.
        if copy {
            for context in ["Input", "TextView", "Root"] {
                cx.bind_keys([
                    KeyBinding::new("ctrl-c", NoAction, Some(context)),
                    KeyBinding::new("cmd-c", NoAction, Some(context)),
                ]);
            }
        }
        if cut {
            cx.bind_keys([
                KeyBinding::new("ctrl-x", NoAction, Some("Input")),
                KeyBinding::new("cmd-x", NoAction, Some("Input")),
            ]);
        }
        cx.bind_keys([
            KeyBinding::new("ctrl-v", NoAction, Some("Input")),
            KeyBinding::new("cmd-v", NoAction, Some("Input")),
        ]);
    }

    fn listen_write(
        &self,
        mirror: &HtmlTextAreaElement,
        kind: &'static str,
        window: AnyWindowHandle,
        cx: &mut App,
    ) -> bool {
        let clipboard = self.clone();
        let mut app = cx.to_async();
        let listener = Closure::<dyn FnMut(ClipboardEvent)>::new(move |event: ClipboardEvent| {
            if !event.is_trusted() {
                return;
            }
            // Never copy or delete the DOM mirror, which can be stale or truncated.
            event.prevent_default();
            let Some(data) = event.clipboard_data() else {
                return;
            };
            clipboard.0.replace(ClipboardWrite::Native {
                data,
                written: false,
            });
            let result = window.update(&mut app, |_, window, cx| {
                if kind == "cut" {
                    let Some(focus) = window.focused(cx) else {
                        return;
                    };
                    // Upstream Cut always deletes after calling the void platform
                    // writer. Copy first, and only run Cut if setData succeeded.
                    // Both actions use the same rendered focus and selection.
                    focus.dispatch_action(&Copy, window, cx);
                    if matches!(
                        clipboard.0.replace(ClipboardWrite::Suppressed),
                        ClipboardWrite::Native { written: true, .. }
                    ) {
                        focus.dispatch_action(&Cut, window, cx);
                    }
                } else {
                    // This dispatch still runs before the DOM event returns.
                    window.dispatch_action(Box::new(Copy), cx);
                }
            });
            clipboard.0.replace(ClipboardWrite::Programmatic);
            if let Err(error) = result {
                tracing::debug!(%error, kind, "could not dispatch browser clipboard action");
            }
        });
        if let Err(error) =
            mirror.add_event_listener_with_callback(kind, listener.as_ref().unchecked_ref())
        {
            tracing::warn!(?error, kind, "could not install browser clipboard listener");
            return false;
        }
        // The DOM owns the callback for the lifetime of the mirror.
        listener.into_js_value();
        true
    }
}

// Mirror gpui-base 0.11.0's macOS-only Input and TextView bindings. The
// Input/TextView/Root clipboard shortcuts are installed separately as NoAction.
fn bind_mac_editing_keys(cx: &mut App) {
    use input::*;

    const INPUT: Option<&str> = Some("Input");
    cx.bind_keys([
        KeyBinding::new("ctrl-backspace", Backspace, INPUT),
        KeyBinding::new("cmd-backspace", DeleteToBeginningOfLine, INPUT),
        KeyBinding::new("cmd-delete", DeleteToEndOfLine, INPUT),
        KeyBinding::new("alt-backspace", DeleteToPreviousWordStart, INPUT),
        KeyBinding::new("alt-delete", DeleteToNextWordEnd, INPUT),
        KeyBinding::new("cmd-]", Indent, INPUT),
        KeyBinding::new("cmd-[", Outdent, INPUT),
        KeyBinding::new("cmd-alt-up", AddCursorAbove, INPUT),
        KeyBinding::new("cmd-alt-down", AddCursorBelow, INPUT),
        KeyBinding::new("ctrl-shift-a", SelectToStartOfLine, INPUT),
        KeyBinding::new("ctrl-shift-e", SelectToEndOfLine, INPUT),
        KeyBinding::new("shift-cmd-left", SelectToStartOfLine, INPUT),
        KeyBinding::new("shift-cmd-right", SelectToEndOfLine, INPUT),
        KeyBinding::new("alt-shift-left", SelectToPreviousWordStart, INPUT),
        KeyBinding::new("alt-shift-right", SelectToNextWordEnd, INPUT),
        KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, INPUT),
        KeyBinding::new("cmd-a", SelectAll, INPUT),
        KeyBinding::new("ctrl-a", MoveHome, INPUT),
        KeyBinding::new("cmd-left", MoveHome, INPUT),
        KeyBinding::new("ctrl-e", MoveEnd, INPUT),
        KeyBinding::new("cmd-right", MoveEnd, INPUT),
        KeyBinding::new("cmd-z", Undo, INPUT),
        KeyBinding::new("cmd-shift-z", Redo, INPUT),
        KeyBinding::new("cmd-up", MoveToStart, INPUT),
        KeyBinding::new("cmd-down", MoveToEnd, INPUT),
        KeyBinding::new("alt-left", MoveToPreviousWord, INPUT),
        KeyBinding::new("alt-right", MoveToNextWord, INPUT),
        KeyBinding::new("cmd-shift-up", SelectToStart, INPUT),
        KeyBinding::new("cmd-shift-down", SelectToEnd, INPUT),
        KeyBinding::new("cmd-.", ToggleCodeActions, INPUT),
        KeyBinding::new("cmd-f", Search, INPUT),
        KeyBinding::new("cmd-shift-f", Replace, INPUT),
        KeyBinding::new("cmd-a", SelectAll, Some("TextView")),
        KeyBinding::new("ctrl-a", NoAction, Some("TextView")),
    ]);
    // Remove the remaining non-Mac editing bindings selected by wasm's cfgs.
    cx.bind_keys(
        [
            "ctrl-delete",
            "ctrl-]",
            "ctrl-[",
            "shift-alt-up",
            "shift-alt-down",
            "ctrl-home",
            "ctrl-end",
            "ctrl-shift-home",
            "ctrl-shift-end",
            "ctrl-shift-left",
            "ctrl-shift-right",
            "ctrl-left",
            "ctrl-right",
            "ctrl-z",
            "ctrl-y",
            "ctrl-.",
            "ctrl-f",
            "ctrl-h",
        ]
        .map(|key| KeyBinding::new(key, NoAction, INPUT)),
    );
}

fn listen_image_paste(mirror: &HtmlTextAreaElement, window: AnyWindowHandle, cx: &mut App) {
    let app = cx.to_async();
    let listener = Closure::<dyn FnMut(ClipboardEvent)>::new(move |event: ClipboardEvent| {
        if !event.is_trusted() {
            return;
        }
        let Some(data) = event.clipboard_data() else {
            return;
        };
        // File handles have to be collected while clipboardData is readable.
        let items = data.items();
        let files: Vec<_> = (0..items.length())
            .filter_map(|index| {
                let item = items.get(index)?;
                if item.kind() != "file" {
                    return None;
                }
                Some((
                    ImageFormat::from_mime_type(&item.type_())?,
                    item.get_as_file().ok()??,
                ))
            })
            .collect();
        if files.is_empty() {
            return;
        }
        let mut app = app.clone();
        let Ok(Some(focus)) = window.update(&mut app, |_, window, cx| {
            window.focused(cx).filter(|focus| {
                window.is_action_available_in(&BrowserImagePaste(Vec::new()), focus)
            })
        }) else {
            return;
        };
        // Only a composer claims this event. Stop the upstream listener from
        // inserting a text representation of the same clipboard contents.
        event.prevent_default();
        event.stop_immediate_propagation();
        spawn_local(async move {
            let mut images = Vec::new();
            for (format, file) in files {
                match JsFuture::from(file.array_buffer()).await {
                    Ok(buffer) => images.push((format, js_sys::Uint8Array::new(&buffer).to_vec())),
                    Err(error) => tracing::warn!(?error, "could not read pasted browser image"),
                }
            }
            if !images.is_empty() {
                let _ = window.update(&mut app, |_, window, cx| {
                    if focus.is_focused(window) {
                        focus.dispatch_action(&BrowserImagePaste(images), window, cx);
                    }
                });
            }
        });
    });
    match mirror.add_event_listener_with_callback_and_bool(
        "paste",
        listener.as_ref().unchecked_ref(),
        true,
    ) {
        Ok(()) => {
            listener.into_js_value();
        }
        Err(error) => tracing::warn!(?error, "could not install browser image paste listener"),
    }
}

fn write_text(text: &str) -> Result<(), JsValue> {
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("no browser window"))?;
    // The clipboard property is absent on insecure origins. Use caught JS
    // calls for both feature detection and invocation, not the unchecked binding.
    let clipboard = Reflect::get(window.navigator().as_ref(), &"clipboard".into())?;
    if !clipboard.is_undefined()
        && !clipboard.is_null()
        && let Ok(write) = Reflect::get(&clipboard, &"writeText".into())?.dyn_into::<Function>()
    {
        let promise = write
            .call1(&clipboard, &text.into())?
            .dyn_into::<Promise>()?;
        spawn_local(async move {
            if let Err(error) = JsFuture::from(promise).await {
                tracing::warn!(?error, "browser clipboard write rejected");
            }
        });
        return Ok(());
    }
    let document = window
        .document()
        .ok_or_else(|| JsValue::from_str("no browser document"))?;
    copy_via_textarea(&document, text)
}

fn copy_via_textarea(document: &Document, text: &str) -> Result<(), JsValue> {
    let active = document.active_element();
    let selection = active.as_ref().and_then(|element| {
        let textarea = element.dyn_ref::<HtmlTextAreaElement>()?;
        Some((
            textarea,
            textarea.selection_start().ok()??,
            textarea.selection_end().ok()??,
            textarea.selection_direction().ok().flatten(),
        ))
    });
    let body = document
        .body()
        .ok_or_else(|| JsValue::from_str("no document body"))?;
    let temporary = document
        .create_element("textarea")?
        .dyn_into::<HtmlTextAreaElement>()?;
    temporary.set_attribute("style", "position:fixed;left:-10000px;top:0;opacity:0")?;
    temporary.set_read_only(true);
    temporary.set_value(text);
    body.append_child(&temporary)?;

    let copied = (|| {
        temporary.focus()?;
        // If focus stayed on GPUI's IME textarea, its copy listener would
        // re-enter the app from inside this platform call. Do not copy then.
        let focused = document.active_element().is_some_and(|element| {
            AsRef::<JsValue>::as_ref(&element) == AsRef::<JsValue>::as_ref(&temporary)
        });
        if !focused {
            return Err(JsValue::from_str("could not focus the clipboard textarea"));
        }
        temporary.select();
        // The copy event targets this sibling, never GPUI's IME textarea.
        let exec =
            Reflect::get(document.as_ref(), &"execCommand".into())?.dyn_into::<Function>()?;
        if exec.call1(document.as_ref(), &"copy".into())?.as_bool() == Some(true) {
            Ok(())
        } else {
            Err(JsValue::from_str("execCommand('copy') failed"))
        }
    })();
    temporary.remove();
    if let Some(active) = active
        .as_ref()
        .and_then(|element| element.dyn_ref::<HtmlElement>())
        && let Err(error) = active.focus()
    {
        tracing::warn!(
            ?error,
            "could not restore focus after browser clipboard write"
        );
    }
    if let Some((textarea, start, end, direction)) = selection
        && let Err(error) = textarea.set_selection_range_with_direction(
            start,
            end,
            direction.as_deref().unwrap_or("none"),
        )
    {
        tracing::warn!(
            ?error,
            "could not restore selection after browser clipboard write"
        );
    }
    copied
}

struct ClipboardPlatform {
    web: WebPlatform,
    clipboard: BrowserClipboard,
}

// Forward the web backend unchanged except for clipboard writes.
macro_rules! forward {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)*) => {
        $(fn $name(&self, $($arg: $ty),*) $(-> $ret)? {
            self.web.$name($($arg),*)
        })*
    };
}

impl Platform for ClipboardPlatform {
    fn write_to_clipboard(&self, item: ClipboardItem) {
        let Some(text) = item.text() else {
            return;
        };
        match &mut *self.clipboard.0.borrow_mut() {
            ClipboardWrite::Native { data, written } => {
                match data.set_data("text/plain", &text) {
                    Ok(()) => {
                        *written = !text.is_empty()
                            && data.get_data("text/plain").as_deref() == Ok(text.as_str())
                    }
                    Err(error) => {
                        tracing::warn!(?error, "could not write browser clipboard event data")
                    }
                }
                return;
            }
            ClipboardWrite::Suppressed => return,
            ClipboardWrite::Programmatic => {}
        }
        if let Err(error) = write_text(&text) {
            tracing::warn!(?error, "could not write browser clipboard");
        }
    }

    forward! {
        fn platform_info() -> PlatformInfo;
        fn background_executor() -> BackgroundExecutor;
        fn foreground_executor() -> ForegroundExecutor;
        fn text_system() -> Arc<dyn PlatformTextSystem>;
        fn run(on_finish_launching: Box<dyn FnOnce()>);
        fn quit();
        fn restart(binary_path: Option<PathBuf>, arguments: Vec<OsString>);
        fn activate(ignoring_other_apps: bool);
        fn hide();
        fn hide_other_apps();
        fn unhide_other_apps();
        fn displays() -> Vec<Rc<dyn PlatformDisplay>>;
        fn primary_display() -> Option<Rc<dyn PlatformDisplay>>;
        fn on_displays_changed(callback: Box<dyn FnMut()>);
        fn active_window() -> Option<AnyWindowHandle>;
        fn open_window(handle: AnyWindowHandle, options: WindowParams) -> Result<Box<dyn PlatformWindow>>;
        fn window_appearance() -> WindowAppearance;
        fn open_url(url: &str);
        fn on_open_urls(callback: Box<dyn FnMut(Vec<String>)>);
        fn register_url_scheme(url: &str) -> Task<Result<()>>;
        fn prompt_for_paths(options: PathPromptOptions) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>>;
        fn prompt_for_new_path(directory: &Path, suggested_name: Option<&str>) -> oneshot::Receiver<Result<Option<PathBuf>>>;
        fn can_select_mixed_files_and_dirs() -> bool;
        fn reveal_path(path: &Path);
        fn open_with_system(path: &Path);
        fn on_quit(callback: Box<dyn FnMut() -> bool>);
        fn on_reopen(callback: Box<dyn FnMut()>);
        fn on_system_sleep(callback: Box<dyn FnMut()>);
        fn on_system_wake(callback: Box<dyn FnMut()>);
        fn gestures() -> Option<Rc<dyn PlatformGestures>>;
        fn set_menus(menus: Vec<Menu>, keymap: &Keymap);
        fn set_dock_menu(menu: Vec<MenuItem>, keymap: &Keymap);
        fn on_app_menu_action(callback: Box<dyn FnMut(&dyn Action)>);
        fn on_will_open_app_menu(callback: Box<dyn FnMut()>);
        fn on_validate_app_menu_command(callback: Box<dyn FnMut(&dyn Action) -> bool>);
        fn thermal_state() -> ThermalState;
        fn on_thermal_state_change(callback: Box<dyn FnMut()>);
        fn prevent_idle_sleep(reason: &str) -> Task<Result<ActivityGuard>>;
        fn compositor_name() -> &'static str;
        fn app_path() -> Result<PathBuf>;
        fn path_for_auxiliary_executable(name: &str) -> Result<PathBuf>;
        fn set_cursor_style(style: CursorStyle);
        fn hide_cursor_until_mouse_moves();
        fn is_cursor_visible() -> bool;
        fn should_auto_hide_scrollbars() -> bool;
        fn read_from_clipboard() -> Option<ClipboardItem>;
        fn read_from_clipboard_async() -> Task<Result<Option<ClipboardItem>, ClipboardReadError>>;
        fn write_credentials(url: &str, username: &str, password: &[u8]) -> Task<Result<()>>;
        fn read_credentials(url: &str) -> Task<Result<Option<(String, Vec<u8>)>>>;
        fn delete_credentials(url: &str) -> Task<Result<()>>;
        fn keyboard_layout() -> Box<dyn PlatformKeyboardLayout>;
        fn keyboard_mapper() -> Rc<dyn PlatformKeyboardMapper>;
        fn on_keyboard_layout_change(callback: Box<dyn FnMut()>);
    }
}
