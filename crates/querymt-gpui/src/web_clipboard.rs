//! Route trusted browser copy events through GPUI's existing selection handlers.

use std::{
    cell::RefCell,
    ffi::OsString,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use futures::channel::oneshot;
use gpui_kit::{base::input::Copy, web::WebPlatform, *};
use wasm_bindgen::{JsCast, closure::Closure};
use web_sys::{ClipboardEvent, DataTransfer, Element, HtmlTextAreaElement};

#[derive(Clone, Default)]
pub(crate) struct BrowserClipboard(Rc<RefCell<Option<DataTransfer>>>);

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
        // gpui-pre-web appends its IME textarea synchronously when opening the
        // window. Attach to that new element only, not to the page or other inputs.
        let first = before.and_then(|child| child.next_element_sibling());
        let Some(mirror) = std::iter::successors(first, |child| child.next_element_sibling())
            .find_map(|child| child.dyn_into::<HtmlTextAreaElement>().ok())
        else {
            tracing::warn!("GPUI web input element not found; keeping default clipboard bindings");
            return;
        };

        let mut app = cx.to_async();
        let copy = Closure::<dyn FnMut(ClipboardEvent)>::new(move |event: ClipboardEvent| {
            if !event.is_trusted() {
                return;
            }
            // Never copy the DOM mirror (even if no GPUI handler writes): it
            // can be stale, truncated, or mirror the selection of a masked input.
            event.prevent_default();
            let Some(data) = event.clipboard_data() else {
                return;
            };
            self.0.replace(Some(data));
            // To the focused element, or the root, as a key binding would.
            // The dispatch is deferred to the end of this update, which still
            // runs before `update` returns and `clipboardData` stops being writable.
            let result = window.update(&mut app, |_, window, cx| {
                window.dispatch_action(Box::new(Copy), cx);
            });
            self.0.replace(None);
            if let Err(error) = result {
                tracing::debug!(%error, "could not dispatch browser copy");
            }
        });
        if let Err(error) =
            mirror.add_event_listener_with_callback("copy", copy.as_ref().unchecked_ref())
        {
            tracing::warn!(?error, "could not install browser copy listener");
            return;
        }
        // The DOM owns the callback for the lifetime of the mirror.
        copy.into_js_value();

        // Leave the actual keys to the browser. gpui-pre-web already consumes
        // native paste events, including text and images, and the listener
        // above runs `Copy` for native copy events. No key binding reaches these
        // actions on the web, so GPUI menus show no shortcut for them.
        for context in ["Input", "TextView", "Root"] {
            cx.bind_keys([
                KeyBinding::new("ctrl-c", NoAction, Some(context)),
                KeyBinding::new("cmd-c", NoAction, Some(context)),
            ]);
        }
        cx.bind_keys([
            KeyBinding::new("ctrl-v", NoAction, Some("Input")),
            KeyBinding::new("cmd-v", NoAction, Some("Input")),
        ]);
    }
}

struct ClipboardPlatform {
    web: WebPlatform,
    clipboard: BrowserClipboard,
}

// Forward the web backend unchanged except for writes during a DOM copy event.
macro_rules! forward {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)*) => {
        $(fn $name(&self, $($arg: $ty),*) $(-> $ret)? {
            self.web.$name($($arg),*)
        })*
    };
}

impl Platform for ClipboardPlatform {
    fn write_to_clipboard(&self, item: ClipboardItem) {
        let data = self.clipboard.0.borrow().clone();
        if let Some(data) = data {
            if let Some(text) = item.text()
                && let Err(error) = data.set_data("text/plain", &text)
            {
                tracing::warn!(?error, "could not write browser copy data");
            }
        } else {
            self.web.write_to_clipboard(item);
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
