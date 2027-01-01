//! Start page: launch a session on the connected agent, pick up recent work.
//!
//! Composer: workspace path, prompt, attachments (`+`), model picker (modal,
//! grouped by provider with recents, reasoning effort), Options (mode, profile,
//! agent).

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::{Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::mcp_composer::{self, McpHost, McpSection, McpTarget};
use super::model_picker::Target;
use super::{Page, QmtApp, kit};
use crate::session::open::SessionKey;
use crate::store::launch::WorktreeMode;
use crate::store::prefs::LAUNCH_MODES;
use crate::store::{Attachment, Model};
use crate::theme::Palette;
use crate::util::now_ms;

mod regions;
mod state;

pub(super) use state::StartUi;

/// Popover key of the Start composer's Options (see [`kit::Dismissed`]).
const START_OPTIONS: &str = "start-options";

/// Attachment limits, same as the desktop composer.
const MAX_ATTACHMENT_BYTES: u64 = 10 * 1024 * 1024;

fn attachment_size_error(name: &str) -> String {
    format!("{name}: attachments must be 10 MiB or smaller.")
}

#[cfg(any(target_family = "wasm", test))]
pub(crate) fn browser_image_fits(size: f64) -> bool {
    size <= MAX_ATTACHMENT_BYTES as f64
}
const MAX_TOTAL_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
const MAX_IMAGES: usize = 8;

fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or_default().to_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "txt" | "log" | "rs" | "ts" | "js" | "py" | "go" | "toml" | "yaml" | "yml" | "nix"
        | "sh" | "c" | "h" | "cpp" | "java" | "kt" | "swift" | "svelte" | "css" | "sql" | "xml" => {
            "text/plain"
        }
        _ => "application/octet-stream",
    }
}

fn attachment_id() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "att-{}-{}",
        now_ms() as u64,
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

fn read_attachments(paths: Vec<std::path::PathBuf>) -> (Vec<Attachment>, Vec<String>) {
    let mut ok = Vec::new();
    let mut errors = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".into());
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => {
                errors.push(format!(
                    "{name} is a folder; attach the files inside it instead."
                ));
                continue;
            }
            Ok(meta) if meta.len() > MAX_ATTACHMENT_BYTES => {
                errors.push(attachment_size_error(&name));
                continue;
            }
            Err(err) => {
                errors.push(format!("{name}: {err}"));
                continue;
            }
            _ => {}
        }
        match std::fs::read(&path) {
            Ok(bytes) => ok.push(Attachment::from_bytes(
                attachment_id(),
                name.clone(),
                mime_for(&name).to_string(),
                &bytes,
            )),
            Err(err) => errors.push(format!("{name}: {err}")),
        }
    }
    (ok, errors)
}

/// Keep the candidates that fit next to `existing` under the desktop limits.
fn admit(existing: &[Attachment], candidates: Vec<Attachment>) -> (Vec<Attachment>, Vec<String>) {
    let mut total: u64 = existing.iter().map(|a| a.size).sum();
    let mut images = existing.iter().filter(|a| a.is_image()).count();
    let (mut ok, mut errors) = (Vec::new(), Vec::new());
    for a in candidates {
        if a.size > MAX_ATTACHMENT_BYTES {
            errors.push(attachment_size_error(&a.name));
        } else if a.is_image() && images >= MAX_IMAGES {
            errors.push(format!(
                "{}: no more than {MAX_IMAGES} images can be attached.",
                a.name
            ));
        } else if total + a.size > MAX_TOTAL_ATTACHMENT_BYTES {
            errors.push(format!(
                "{}: attachments cannot exceed 20 MiB total.",
                a.name
            ));
        } else {
            total += a.size;
            images += usize::from(a.is_image());
            ok.push(a);
        }
    }
    (ok, errors)
}

/// A surface with a composer that takes attachments: the start page, a
/// session pane.
pub(super) trait AttachmentHost: Sized + 'static {
    fn attachments(&self) -> &[Attachment];
    #[cfg(any(target_family = "wasm", test))]
    fn browser_paste_epoch(&self, cx: &App) -> Option<u64>;

    /// The session whose draft the composer shows; `None`: the chat not
    /// started yet.
    fn shown_draft(&self) -> Option<SessionKey> {
        None
    }
    /// Change the files of the draft of `session`, shown or not.
    fn edit_attachments(
        &mut self,
        session: Option<&SessionKey>,
        edit: impl FnOnce(&mut Vec<Attachment>),
        cx: &mut Context<Self>,
    );
    fn set_attach_error(&mut self, error: Option<String>);
    /// Open the composer's image attachment `id` in the lightbox.
    fn open_attachment_image(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>);
}

/// The trigger of a composer's add menu: `base` (the round toolbar button)
/// with a `+` that turns into a `×` while the menu is open, as the old web
/// UI's did.
#[derive(IntoElement)]
pub(super) struct AddTrigger {
    id: SharedString,
    base: Stateful<Div>,
    colour: Hsla,
    open: bool,
}

impl AddTrigger {
    /// How long the `+` takes to turn.
    const TURN: std::time::Duration = std::time::Duration::from_millis(200);
}

impl gpui_kit::component::Selectable for AddTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl Styled for AddTrigger {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl InteractiveElement for AddTrigger {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl gpui_kit::component::menu::DropdownMenu for AddTrigger {}

impl RenderOnce for AddTrigger {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // Count the menu's openings and closings: the `+` turns on each, and
        // stands still when first drawn closed.
        let turns = window.use_keyed_state(
            SharedString::from(format!("{}-turns", self.id)),
            cx,
            |_, _| (self.open, 0u32),
        );
        let (was, mut generation) = *turns.read(cx);
        if was != self.open {
            generation += 1;
            turns.update(cx, |t, _| *t = (self.open, generation));
        }
        let quarter = std::f32::consts::FRAC_PI_4;
        let open = self.open;
        let icon = kit::icon(IconName::Plus, 17., self.colour);
        let icon: AnyElement = if generation == 0 || cx.reduce_motion() {
            icon.rotate(radians(if open { quarter } else { 0. }))
                .into_any_element()
        } else {
            icon.with_animation(
                SharedString::from(format!("{}-turn-{generation}", self.id)),
                Animation::new(Self::TURN).with_easing(ease_in_out),
                move |icon, t| icon.rotate(radians(quarter * if open { t } else { 1. - t })),
            )
            .into_any_element()
        };
        // Findable by a film scene or a test (inert in a release build).
        self.base.child(icon).test_support()
    }
}

/// A composer's `+`: a menu of what to add to the message: files, and the
/// MCP servers of the session ([`super::mcp_composer`]).
pub(super) fn add_menu<T: McpHost>(
    id: &'static str,
    base: Stateful<Div>,
    p: &Palette,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
    let host = cx.entity().downgrade();
    AddTrigger {
        id: id.into(),
        base: base
            .w(kit::rpx(32.))
            .px_0()
            .justify_center()
            .rounded_full()
            .tooltip(|window, cx| kit::wrap_tip("Add").build(window, cx)),
        colour: p.muted,
        open: false,
    }
    // The composer is low in the window: the menu opens above the `+`.
    .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, cx| {
        // Read when the menu opens: the saved list, the selection and the
        // agent's capabilities can all have changed since the last time.
        let section = host
            .read_with(cx, |host, cx| mcp_composer::menu_section(host, cx))
            .unwrap_or(McpSection::Hidden);
        let files = {
            let host = host.clone();
            PopupMenuItem::new("Attach files")
                .icon(gpui_kit::component::Icon::new(IconName::Paperclip))
                .on_click(move |_, _, cx| {
                    let _ = host.update(cx, |host, cx| attach_files(host, cx));
                })
        };
        // "Show tools" is in the command palette, not here.
        mcp_composer::add_menu_entries(menu.item(files), &section, &host)
    })
}

/// Open the file picker for the host's composer.
pub(super) fn attach_files<T: AttachmentHost>(host: &mut T, cx: &mut Context<T>) {
    if cfg!(target_family = "wasm") {
        host.set_attach_error(Some(
            "Attaching files is not available in the browser yet.".to_string(),
        ));
        cx.notify();
        return;
    }
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some("Attach".into()),
    });
    let session = host.shown_draft();
    // Held until it is answered: the quick panel closes when it opens.
    let this = cx.entity();
    cx.spawn(async move |_, cx| {
        let paths = match rx.await {
            Ok(Ok(Some(paths))) => paths,
            Ok(Err(err)) => {
                this.update(cx, |this, cx| {
                    this.set_attach_error(Some(format!("Could not open the file picker: {err}")));
                    cx.notify();
                });
                return;
            }
            _ => return,
        };
        this.update(cx, |_, cx| attach_paths(session, paths, cx));
    })
    .detach();
}

/// Read files (picker, drop, copied in a file manager) off the UI thread and
/// attach them to the draft of `session`.
fn attach_paths<T: AttachmentHost>(
    session: Option<SessionKey>,
    paths: Vec<std::path::PathBuf>,
    cx: &mut Context<T>,
) {
    if paths.is_empty() {
        return;
    }
    let this = cx.entity();
    cx.spawn(async move |_, cx| {
        let (loaded, errors) = cx
            .background_executor()
            .spawn(async move { read_attachments(paths) })
            .await;
        this.update(cx, |this, cx| {
            add_attachments(this, session, loaded, errors, cx)
        });
    })
    .detach();
}

/// Attach clipboard images (screenshots), named like the browser does (`pasted-image.png`).
pub(super) fn attach_images<T: AttachmentHost>(
    host: &mut T,
    images: Vec<(Vec<u8>, &'static str, &'static str)>,
    cx: &mut Context<T>,
) {
    let count = images.len();
    let loaded = images
        .into_iter()
        .enumerate()
        .map(|(ix, (bytes, mime, ext))| {
            let name = if count > 1 {
                format!("pasted-image-{}.{ext}", ix + 1)
            } else {
                format!("pasted-image.{ext}")
            };
            Attachment::from_bytes(attachment_id(), name, mime.to_string(), &bytes)
        })
        .collect();
    let session = host.shown_draft();
    add_attachments(host, session, loaded, Vec::new(), cx);
}

/// Apply the desktop limits (10 MiB each, 20 MiB total, 8 images) and add what
/// fits to the draft of `session`.
fn add_attachments<T: AttachmentHost>(
    host: &mut T,
    session: Option<SessionKey>,
    loaded: Vec<Attachment>,
    mut errors: Vec<String>,
    cx: &mut Context<T>,
) {
    host.edit_attachments(
        session.as_ref(),
        |list| {
            let (ok, rejected) = admit(list, loaded);
            list.extend(ok);
            errors.extend(rejected);
        },
        cx,
    );
    if host.shown_draft() == session {
        host.set_attach_error((!errors.is_empty()).then(|| errors.join(" ")));
    }
    cx.notify();
}

/// `Textarea::on_paste` hook: images and copied files become attachments;
/// anything else falls through to the normal text paste.
pub(super) fn paste_handler<T: AttachmentHost>(
    cx: &mut Context<T>,
) -> impl Fn(&ClipboardItem, &mut Window, &mut App) -> bool + 'static {
    let this = cx.entity().downgrade();
    move |item, _, cx| {
        let Some(payload) = paste_payload(item) else {
            return false;
        };
        let _ = this.update(cx, |this, cx| match payload {
            PastePayload::Images(images) => attach_images(this, images, cx),
            PastePayload::Paths(paths) => attach_paths(this.shown_draft(), paths, cx),
        });
        true
    }
}

#[cfg(any(target_family = "wasm", test))]
#[derive(Clone, PartialEq, Action)]
#[action(no_json, no_register)]
pub(crate) enum BrowserImagePaste {
    Capture(std::sync::Arc<std::sync::OnceLock<(EntityId, u64)>>),
    Ready {
        origin: (EntityId, u64),
        // None records an oversized file without loading its buffer.
        images: Vec<(ImageFormat, Option<Vec<u8>>)>,
    },
}

#[cfg(target_family = "wasm")]
pub(super) fn web_image_paste<T: AttachmentHost>(
    cx: &mut Context<T>,
) -> impl Fn(&BrowserImagePaste, &mut Window, &mut App) + 'static {
    cx.listener(|this, action: &BrowserImagePaste, _, cx| {
        handle_browser_image_paste(this, action, cx);
    })
}

#[cfg(any(target_family = "wasm", test))]
pub(super) fn handle_browser_image_paste<T: AttachmentHost>(
    host: &mut T,
    action: &BrowserImagePaste,
    cx: &mut Context<T>,
) {
    let Some(epoch) = host.browser_paste_epoch(cx) else {
        return;
    };
    let current = (cx.entity_id(), epoch);
    match action {
        BrowserImagePaste::Capture(target) => {
            let _ = target.set(current);
            cx.stop_propagation();
        }
        BrowserImagePaste::Ready { origin, images } if *origin == current => {
            let (mut loaded, mut errors) = (Vec::new(), Vec::new());
            for (ix, (format, bytes)) in images.iter().enumerate() {
                let ext = format.extension();
                let name = if images.len() > 1 {
                    format!("pasted-image-{}.{ext}", ix + 1)
                } else {
                    format!("pasted-image.{ext}")
                };
                match bytes {
                    Some(bytes) => loaded.push(Attachment::from_bytes(
                        attachment_id(),
                        name,
                        format.mime_type().to_string(),
                        bytes,
                    )),
                    None => errors.push(attachment_size_error(&name)),
                }
            }
            add_attachments(host, host.shown_draft(), loaded, errors, cx);
        }
        BrowserImagePaste::Ready { .. } => {}
    }
}

/// Wrap a composer so files dragged from the desktop can be dropped onto it,
/// highlighted while they hover (desktop's `composer-prompt-zone`).
pub(super) fn drop_zone<T: AttachmentHost>(
    id: &'static str,
    composer: Div,
    p: &Palette,
    cx: &mut Context<T>,
) -> Stateful<Div> {
    let (tint, ring) = (p.accent_dim, p.accent);
    div()
        .id(id)
        .w_full()
        .relative()
        .rounded(kit::rpx(18.))
        .child(composer)
        // A transparent overlay (no `occlude`, so clicks still reach the
        // composer) that tints the composer's own surface while files hover.
        .child(
            div()
                .id((id, 1usize))
                .absolute()
                .inset_0()
                .rounded(kit::rpx(18.))
                .border(kit::rpx(2.))
                .border_color(transparent_black())
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.bg(tint.opacity(0.35)).border_color(ring)
                }),
        )
        .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
            attach_paths(this.shown_draft(), paths.paths().to_vec(), cx);
        }))
}

impl AttachmentHost for QmtApp {
    fn attachments(&self) -> &[Attachment] {
        &self.start.attachments
    }

    #[cfg(any(target_family = "wasm", test))]
    fn browser_paste_epoch(&self, _: &App) -> Option<u64> {
        (self.page == super::Page::Start).then_some(self.start.browser_paste_epoch)
    }

    fn edit_attachments(
        &mut self,
        _: Option<&SessionKey>,
        edit: impl FnOnce(&mut Vec<Attachment>),
        _: &mut Context<Self>,
    ) {
        edit(&mut self.start.attachments);
    }

    fn set_attach_error(&mut self, error: Option<String>) {
        self.start.attach_error = error;
    }

    fn open_attachment_image(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_composer_image(id, window, cx);
    }
}

impl McpHost for QmtApp {
    fn mcp_store(&self) -> &Entity<crate::store::AgentsStore> {
        &self.store
    }

    /// The start page's selection is the next session's, on the agent that
    /// session starts on.
    fn mcp_target(&self, cx: &App) -> Option<McpTarget> {
        self.store.read(cx).primary_agent().map(McpTarget::Launch)
    }
}

/// What a paste contributes as attachments instead of text.
pub(super) enum PastePayload {
    /// Raw images (screenshots, images copied from a browser or viewer): `(bytes, mime, extension)`.
    Images(Vec<(Vec<u8>, &'static str, &'static str)>),
    /// Files copied in a file manager.
    Paths(Vec<std::path::PathBuf>),
}

/// Images or copied files in the clipboard; `None` leaves the paste to the text input.
pub(super) fn paste_payload(item: &ClipboardItem) -> Option<PastePayload> {
    let mut images = Vec::new();
    for entry in item.entries() {
        match entry {
            ClipboardEntry::ExternalPaths(paths) if !paths.paths().is_empty() => {
                return Some(PastePayload::Paths(paths.paths().to_vec()));
            }
            ClipboardEntry::Image(image) => images.push((
                image.bytes.clone(),
                image.format.mime_type(),
                image.format.extension(),
            )),
            ClipboardEntry::String(s) => {
                if let Some(paths) = file_uri_paths(s.text()) {
                    return Some(PastePayload::Paths(paths));
                }
            }
            _ => {}
        }
    }
    (!images.is_empty()).then_some(PastePayload::Images(images))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(h), Some(l)) = (
                bytes.get(i + 1).and_then(|b| hex(*b)),
                bytes.get(i + 2).and_then(|b| hex(*b)),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Local paths of a `file://` URI list (`text/uri-list`, or GNOME's
/// `copy\nfile://…` text), when every line is one.
fn parse_file_uris(text: &str) -> Option<Vec<std::path::PathBuf>> {
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .peekable();
    if matches!(lines.peek(), Some(&"copy" | &"cut")) {
        lines.next();
    }
    let paths = lines
        .map(|l| {
            let rest = l.strip_prefix("file://")?;
            // `file:///p` or `file://localhost/p`.
            let path = if rest.starts_with('/') {
                rest
            } else {
                rest.strip_prefix("localhost")?
            };
            path.starts_with('/')
                .then(|| std::path::PathBuf::from(percent_decode(path)))
        })
        .collect::<Option<Vec<_>>>()?;
    (!paths.is_empty()).then_some(paths)
}

/// Copied files that arrive as text: only when they all exist, so pasting a
/// `file://` URL as text into the prompt still works.
fn file_uri_paths(text: &str) -> Option<Vec<std::path::PathBuf>> {
    parse_file_uris(text).filter(|paths| paths.iter().all(|p| p.exists()))
}

pub(super) fn reasoning_color(level: &str, p: &Palette) -> Hsla {
    let (light, dark) = match level.trim().to_ascii_lowercase().as_str() {
        "low" => (0x0f766e, 0x5eead4),
        "medium" => (0x1d4ed8, 0x93c5fd),
        "high" => (0x92400e, 0xfcd34d),
        "max" => (0x7e22ce, 0xd8b4fe),
        _ => (0x475569, 0xcbd5e1),
    };
    rgb(if p.dark { dark } else { light }).into()
}

/// Desktop `--mode-tone-*`: a mode's colour by its position in the agent's
/// list (an unknown id falls back to an FNV hash of it, like desktop).
pub(super) fn mode_tone<'a>(
    ids: impl IntoIterator<Item = &'a str>,
    current: &str,
    p: &Palette,
) -> Hsla {
    const LIGHT: [u32; 8] = [
        0xc05621, 0x1a5fa8, 0x1a7f47, 0x7c3aad, 0x0f766e, 0xbe185d, 0xa16207, 0x4f46e5,
    ];
    const DARK: [u32; 8] = [
        0xfda36b, 0x93c5fd, 0x86efac, 0xc4b5fd, 0x5eead4, 0xf9a8d4, 0xffd27a, 0xa5b4fc,
    ];
    let ix = ids
        .into_iter()
        .position(|id| id == current)
        .unwrap_or_else(|| {
            let mut hash: u32 = 2166136261;
            for unit in current.encode_utf16() {
                hash ^= u32::from(unit);
                hash = hash.wrapping_mul(16777619);
            }
            hash as usize
        })
        % 8;
    rgb(if p.dark { DARK[ix] } else { LIGHT[ix] }).into()
}

pub(super) fn toolbar_button(id: &'static str, p: &Palette) -> Stateful<Div> {
    let hover = p.card_hover;
    h_flex()
        .id(id)
        .flex_none()
        .gap(kit::rpx(6.72))
        .h(kit::rpx(32.))
        .px(kit::rpx(8.8))
        .border_1()
        .border_color(transparent_black())
        .rounded(kit::rpx(8.))
        .bg(p.card)
        .hover(move |s| s.bg(hover))
        .cursor_pointer()
        .text_size(kit::rpx(12.))
        .line_height(kit::rpx(19.2))
        .font_weight(FontWeight(550.))
}

/// Desktop's split model pill: provider well, divider, label, optional mesh indicator.
pub(super) fn model_toolbar_button(
    id: &'static str,
    label: String,
    model: Option<&Model>,
    pending: bool,
    usage: Option<Hsla>,
    p: &Palette,
) -> Stateful<Div> {
    // The option of a recipe is named after its title.
    let recipe = model.and_then(Model::recipe);
    let (label, option) = match recipe.map(|info| (info.title, info.variant)) {
        Some((title, Some((_, name)))) => (title, Some(name)),
        _ => (label, None),
    };
    toolbar_button(id, p)
        .max_w(kit::rpx(352.))
        .min_w_0()
        .h(kit::rpx(31.44))
        .gap_0()
        .pl(kit::rpx(4.8))
        .pr(kit::rpx(9.6))
        .line_height(kit::rpx(16.))
        .font_medium()
        .child(
            h_flex()
                .flex_none()
                .size(kit::rpx(23.68))
                .justify_center()
                .child(if pending {
                    kit::spinner((id, 0usize), 14., p.muted).into_any_element()
                } else {
                    kit::provider_icon(model.map_or("", |m| m.provider.as_str()), 14., p.muted)
                }),
        )
        .child(
            div()
                .flex_none()
                .w(px(1.))
                .h(kit::rpx(17.28))
                .ml(kit::rpx(3.2))
                .mr(kit::rpx(6.4))
                .bg(p.border.opacity(0.55)),
        )
        .child(
            h_flex()
                .min_w_0()
                .gap(kit::rpx(4.8))
                .child(div().min_w_0().truncate().child(label))
                // Never cut off by a long title.
                .children(option.map(|name| {
                    div()
                        .flex_none()
                        .max_w(kit::rpx(140.))
                        .truncate()
                        .child(format!("· {name}"))
                }))
                .when(model.is_some_and(|m| m.node.is_some()), |el| {
                    el.child(kit::icon(IconName::Network, 12., p.dim))
                })
                // The provider's usage nears or reached its limit.
                .when_some(usage, |el, color| {
                    el.child(
                        div()
                            .flex_none()
                            .size(kit::rpx(6.))
                            .rounded_full()
                            .bg(color),
                    )
                }),
        )
}

/// The usage behind `model`: the busiest limit's level and the account's
/// tooltip lines (a mesh peer's budget when the user pays the peer directly).
fn pill_usage(
    store: &crate::store::AgentsStore,
    agent: Option<&str>,
    model: &Model,
    direct_payer: bool,
) -> Option<(Option<crate::store::accounts::UsageLevel>, Vec<String>)> {
    agent.and_then(|a| match model.node_id {
        Some(_) if direct_payer => store.remote_usage(a, model).map(|u| (u.level(), u.details)),
        Some(_) => None,
        None => store.model_usage(a, model),
    })
}

/// The model pill's tooltip text: the model's description, then its
/// provider's plan, limits and credits.
fn model_tip(
    store: &crate::store::AgentsStore,
    agent: Option<&str>,
    model: &Model,
    direct_payer: bool,
) -> String {
    let mut tip = model.describe();
    if let Some((_, lines)) = pill_usage(store, agent, model, direct_payer) {
        tip.push_str("\n\n");
        tip.push_str(&lines.join("\n"));
    }
    tip
}

/// The model pill's usage dot: only when a limit nears or reached its cap.
pub(super) fn model_usage_dot(
    store: &crate::store::AgentsStore,
    agent: Option<&str>,
    model: Option<&Model>,
    direct_payer: bool,
    p: &Palette,
) -> Option<Hsla> {
    use crate::store::accounts::UsageLevel;
    pill_usage(store, agent, model?, direct_payer)?
        .0
        .filter(|l| *l != UsageLevel::Normal)
        .map(|l| kit::usage_color(l, p))
}

/// The model pill's tooltip ([`model_tip`]). Opening it asks for the local
/// provider accounts (a no-op while the last answer is fresh), and the text
/// is read from the store on every render, so an answer arriving while the
/// tooltip is shown updates it.
pub(super) fn model_tooltip(
    store: Entity<crate::store::AgentsStore>,
    agent: Option<String>,
    model: Model,
    direct_payer: bool,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |window, cx| {
        if let Some(agent) = agent.clone().filter(|_| model.node_id.is_none()) {
            let store = store.clone();
            cx.defer(move |cx| store.update(cx, |s, cx| s.load_accounts(&agent, false, cx)));
        }
        let (store, agent, model) = (store.clone(), agent.clone(), model.clone());
        kit::live_tip(move |cx| {
            model_tip(store.read(cx), agent.as_deref(), &model, direct_payer).into()
        })
        .build(window, cx)
    }
}

impl QmtApp {
    // ---- actions ------------------------------------------------------------

    /// Tab / Shift+Tab in the Start composer: next / previous launch mode.
    pub(super) fn cycle_launch_mode(&mut self, back: bool, cx: &mut Context<Self>) {
        let n = LAUNCH_MODES.len();
        let current = self.store.read(cx).prefs().mode().to_string();
        let at = LAUNCH_MODES
            .iter()
            .position(|(id, _, _)| *id == current)
            .unwrap_or(0);
        let next = if back { (at + n - 1) % n } else { (at + 1) % n };
        self.store
            .update(cx, |s, cx| s.set_launch_mode(LAUNCH_MODES[next].0, cx));
    }

    pub(super) fn open_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start.options_open = false;
        let Some(target) = self.picker_target(cx) else {
            return;
        };
        // The session's model control is busy while a mode change is
        // unconfirmed.
        if let Target::Session(session) = &target
            && self
                .store
                .read(cx)
                .mode_change_pending(&session.read(cx).view)
        {
            return;
        }
        self.model_picker
            .update(cx, |picker, cx| picker.open(target, window, cx));
    }

    /// The model the next session starts on: the launch mode's model.
    pub(super) fn start_model(&self, cx: &App) -> Option<Model> {
        let store = self.store.read(cx);
        let agent = self.picker_agent(cx)?;
        store.launch_model(&agent, store.prefs().mode()).cloned()
    }

    /// The start composer's model pill: the chosen model (with the mesh icon
    /// when another machine serves it), the reasoning badge, and the picker
    /// on click.
    pub(super) fn model_picker_button(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let agent = self.picker_agent(cx);
        let store = self.store.read(cx);
        let has_models = agent
            .as_deref()
            .is_some_and(|a| !store.models(a).is_empty());
        let model = self.start_model(cx);
        let label = match (&model, has_models, agent.is_some()) {
            (Some(m), _, _) => m.label.clone(),
            (None, true, _) => "Choose model".into(),
            (None, false, true) => "Loading models…".into(),
            _ => "No model".into(),
        };
        let level = store.prefs().reasoning().to_string();
        let direct_payer = store.placement().target.is_none();
        let usage = model_usage_dot(store, agent.as_deref(), model.as_ref(), direct_payer, p);
        let tip = model
            .clone()
            .map(|m| model_tooltip(self.store.clone(), agent.clone(), m, direct_payer));
        if direct_payer
            && let (Some(agent), Some(m)) = (
                agent.as_deref(),
                model.as_ref().filter(|m| m.node_id.is_some()),
            )
        {
            let (store, agent, model) = (self.store.clone(), agent.to_owned(), m.clone());
            cx.defer(move |cx| store.update(cx, |s, cx| s.load_remote_usage(&agent, &[model], cx)));
        }
        let button = model_toolbar_button("model-button", label, model.as_ref(), false, usage, p)
            .when_some(tip, |el, tip| el.tooltip(tip))
            .when(has_models, |el| {
                el.on_click(cx.listener(|this, _, window, cx| this.open_model_picker(window, cx)))
            });
        let unused = agent.as_deref().and_then(|agent| {
            crate::ui::model_picker::effort_unused(&self.store, agent, model.as_ref(), cx)
        });
        let color = match unused {
            Some(_) => p.dim,
            None => reasoning_color(&level, p),
        };
        kit::badged_tone(button, &level, color, p, cx).into_any_element()
    }

    /// What the model picker applies to: the open session on the Session
    /// page, the models of the open delegate's owner while a route is being
    /// chosen, else a new session on the primary agent.
    pub(super) fn picker_target(&self, cx: &App) -> Option<Target> {
        if matches!(self.page, Page::Session | Page::Start)
            && let Some(delegate) = self.delegates.picking.clone()
        {
            // The route is reported, not applied to the session. The delegate
            // runs where the owning session runs; those of the next session
            // are chosen for this machine only.
            let key = self.delegates_key(cx)?;
            let local = self.page == Page::Start
                || self
                    .store
                    .read(cx)
                    .session_summary(key.agent.as_str(), key.session.as_str())
                    .is_some_and(|s| s.remote.is_none());
            return Some(Target::Launch {
                agent: key.agent.to_string(),
                local,
                mode: None,
                delegate: Some((key, delegate)),
            });
        }
        if self.page == Page::Session {
            return self.pane.read(cx).session().cloned().map(Target::Session);
        }
        let store = self.store.read(cx);
        let local = store.placement().target.is_none();
        let mode = store.prefs().mode().to_string();
        store.primary_agent().map(|agent| Target::Launch {
            agent,
            local,
            mode: Some(mode),
            delegate: None,
        })
    }

    /// Agent whose models the picker lists.
    pub(super) fn picker_agent(&self, cx: &App) -> Option<String> {
        self.picker_target(cx).map(|target| target.agent(cx))
    }

    /// Point the picker at what this frame shows: its target, and a
    /// delegate's own recent models and chosen route while one is open.
    pub(super) fn aim_model_picker(&mut self, cx: &mut Context<Self>) {
        let target = self.picker_target(cx);
        let recent = self.delegate_recent_models(cx);
        let selected = self.delegate_selected_key(cx);
        self.model_picker.update(cx, |picker, _| {
            picker.set_target(target);
            picker.set_overrides(recent, selected);
        });
    }

    /// A model was chosen in the picker. A session was changed by the picker;
    /// a delegate's row routes that delegate, and a launch choice becomes
    /// the launch preference of the start page.
    pub(super) fn on_model_picked(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.route_delegate_model(key, cx) {
            return;
        }
        if self.page != Page::Session
            && let Some(agent) = self.store.read(cx).primary_agent()
        {
            self.store.update(cx, |s, cx| {
                let mode = s.prefs().mode().to_string();
                s.choose_launch_model(&agent, &mode, key.to_owned(), cx)
            });
        }
        cx.notify();
    }

    // ---- page ---------------------------------------------------------------

    fn render_options_panel(
        &self,
        mode: &str,
        agents: &[(String, String)],
        agent: Option<&str>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // A label with its control beside it, or above it where both do not
        // fit side by side.
        let row = |title: &'static str, control: Div| {
            h_flex()
                .flex_wrap()
                .items_start()
                .gap_x(kit::rpx(10.))
                .child(
                    h_flex()
                        .flex_none()
                        .w(kit::rpx(72.))
                        .min_h(kit::rpx(kit::SEGMENT_H))
                        .text_xs()
                        .font_semibold()
                        .text_color(p.dim)
                        .child(title),
                )
                .child(control.flex_1().min_w(kit::rpx(280.)))
        };
        let describe = |list: &[(&str, &str, &str)], id: &str| {
            list.iter()
                .find(|(v, _, _)| *v == id)
                .map(|(_, _, d)| d.to_string())
                .unwrap_or_default()
        };
        let segment = |items: Vec<AnyElement>| kit::segment_bar(p).children(items);

        let modes: Vec<AnyElement> = LAUNCH_MODES
            .iter()
            .enumerate()
            .map(|(ix, (id, label, _))| {
                let id = id.to_string();
                kit::segment(("opt-mode", ix), mode == id, p)
                    .flex_1()
                    .label(*label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.store.update(cx, |s, cx| s.set_launch_mode(&id, cx));
                        this.restore_focus(window, cx);
                    }))
                    .into_any_element()
            })
            .collect();

        let profile_picker = self.profile_picker(p, cx);
        let peer_note = self.peer_profiles_note(p, cx);
        let target = self.target_picker(p, cx);
        let worktree = self.worktree_section(agent, p, cx);
        let delegates = self.launch_delegates_line(p, cx);

        v_flex()
            .id("options-panel")
            .debug_selector(|| "options-panel".into())
            .w(kit::rpx(424.))
            .max_w_full()
            .p_3()
            .gap_2p5()
            .rounded(kit::rpx(12.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .occlude()
            .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                // A select menu overhangs the panel: a click in it is not outside.
                if this.start.select.menu.is_some()
                    && this.start.select.menu_bounds.get().contains(&ev.position)
                {
                    return;
                }
                this.dismissed.record(START_OPTIONS, ev);
                this.close_option_menu(window, cx);
                this.start.options_open = false;
                this.restore_focus(window, cx);
                cx.notify();
            }))
            .child(row(
                "Mode",
                v_flex().gap_1().child(segment(modes)).child(
                    div()
                        .text_xs()
                        .text_color(p.muted)
                        .child(describe(&LAUNCH_MODES, mode)),
                ),
            ))
            .when_some(profile_picker, |el, picker| {
                let profile = v_flex().gap_1p5().child(picker).children(peer_note);
                el.child(row("Profile", profile.children(delegates)))
            })
            .when_some(target, |el, target| {
                el.child(row("Target", div().child(target)))
            })
            .when_some(worktree, |el, worktree| {
                el.child(row("Workspace", worktree))
            })
            .when(agents.len() > 1, |el| {
                el.child(row(
                    "Agent",
                    v_flex().gap_0p5().children(agents.iter().map(|(id, name)| {
                        let id = id.clone();
                        kit::button(kit::keyed("opt-agent", id.clone()))
                            .xsmall()
                            .ghost()
                            .w_full()
                            .justify_start()
                            .icon(IconName::Bot)
                            .label(name.clone())
                            .selected(agent == Some(id.as_str()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.set_primary_agent(&id, cx))
                            }))
                    })),
                ))
            })
    }

    /// Checkout or a new git worktree (desktop Workspace), for a local
    /// target on an agent with managed worktrees.
    fn worktree_section(
        &self,
        agent: Option<&str>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let store = self.store.read(cx);
        let agent = agent?;
        if !store.can_use_worktree(agent) {
            return None;
        }
        let current = store.launch_worktree(agent);
        let segments = WorktreeMode::ALL
            .iter()
            .enumerate()
            .map(|(ix, (mode, label, _))| {
                let mode = *mode;
                kit::segment(("opt-worktree", ix), current == mode, p)
                    .flex_1()
                    .label(*label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store
                            .update(cx, |s, cx| s.set_launch_worktree(mode, cx))
                    }))
            });
        let description = WorktreeMode::ALL
            .iter()
            .find(|(m, ..)| *m == current)
            .map_or("", |(.., d)| d);
        Some(
            v_flex()
                .gap_1()
                .child(kit::segment_bar(p).children(segments))
                .child(div().text_xs().text_color(p.muted).child(description)),
        )
    }
}

#[cfg(test)]
mod delegate_tests;

#[cfg(test)]
mod tests {
    // Not `super::*`: the gpui glob brings a `test` macro that shadows `#[test]`.
    use super::{Attachment, admit, file_uri_paths, parse_file_uris, paste_payload};
    use gpui_kit::ClipboardItem;

    fn att(name: &str, mime: &str, size: u64) -> Attachment {
        Attachment {
            id: name.into(),
            name: name.into(),
            mime: mime.into(),
            size,
            data: String::new(),
            image: None,
        }
    }

    #[test]
    fn parses_copied_file_uris() {
        let paths =
            parse_file_uris("copy\nfile:///home/me/My%20Shot.png\nfile://localhost/tmp/a.txt\n")
                .unwrap();
        assert_eq!(
            paths,
            vec![
                std::path::PathBuf::from("/home/me/My Shot.png"),
                std::path::PathBuf::from("/tmp/a.txt")
            ]
        );
        assert!(parse_file_uris("# comment\r\nfile:///x\r\n").is_some());
        assert!(parse_file_uris("see file:///x").is_none());
        assert!(parse_file_uris("https://example.com").is_none());
        assert!(parse_file_uris("file://remote-host/x").is_none());
        assert!(parse_file_uris("").is_none());
    }

    #[test]
    fn text_with_missing_files_stays_text() {
        assert!(file_uri_paths("file:///definitely/not/here.png").is_none());
        let item = ClipboardItem::new_string("hello".into());
        assert!(paste_payload(&item).is_none());
    }

    #[test]
    fn admits_within_desktop_limits() {
        let existing: Vec<_> = (0..7)
            .map(|i| att(&format!("i{i}"), "image/png", 1))
            .collect();
        let (ok, errors) = admit(
            &existing,
            vec![
                att("a", "image/png", 1),
                att("b", "image/png", 1),
                att("t", "text/plain", 1),
            ],
        );
        assert_eq!(
            ok.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            ["a", "t"]
        );
        assert!(errors[0].contains("no more than 8 images"));
        let mib = 1024 * 1024;
        let (ok, errors) = admit(
            &[att("big", "text/plain", 9 * mib)],
            vec![
                att("x", "text/plain", 11 * mib),
                att("y", "text/plain", 9 * mib),
                att("z", "text/plain", 3 * mib),
            ],
        );
        assert_eq!(
            ok.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            ["y"]
        );
        assert!(errors[0].contains("10 MiB"));
        assert!(errors[1].contains("20 MiB total"));
    }
}

#[cfg(test)]
mod launch_option_tests {
    use super::{Page, QmtApp};
    use crate::store::launch::WorktreeMode;

    #[gpui_kit::test]
    fn options_offer_target_worktree_and_peer_profiles(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let store = cx.update(|cx| cx.new(|_| crate::store::launch::peer_fixture()));
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store, window, cx))
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Start, cx);
                app.start.options_open = true;
            });
            window.render_frame(cx);
            app.update(cx, |app, cx| {
                let p = *crate::theme::palette(cx);
                assert!(app.worktree_section(Some("test-agent"), &p, cx).is_some());
                app.store.update(cx, |s, cx| {
                    s.set_launch_worktree(WorktreeMode::Worktree, cx)
                });
            });
            // Target is a searchable select: open it, search, Enter picks.
            // (Its trigger is an app button, which the test observer does not
            // register; open it as the click does.)
            app.update(cx, |app, cx| {
                app.open_option_menu(super::super::profile_select::OptionMenu::Target, window, cx)
            });
            window.render_frame(cx);
            app.update(cx, |app, cx| {
                assert!(app.start.select.menu.is_some());
                app.start
                    .select
                    .query
                    .update(cx, |s, cx| s.set_value("tho", window, cx));
            });
            window.render_frame(cx);
            app.update(cx, |app, cx| app.pick_option_at_cursor(window, cx));
            window.render_frame(cx);
            app.update(cx, |app, cx| {
                assert!(app.start.select.menu.is_none());
                assert_eq!(
                    app.store.read(cx).launch_state().target.as_deref(),
                    Some("thor-id")
                );
            });
            app.update(cx, |app, cx| {
                let p = *crate::theme::palette(cx);
                // A peer: no worktrees, and its own profiles.
                assert!(app.worktree_section(Some("test-agent"), &p, cx).is_none());
                let store = app.store.read(cx);
                assert_eq!(store.launch_worktree("test-agent"), WorktreeMode::Local);
                assert!(store.peer_profiles("test-agent", "thor-id").is_some());
            });
        })
        .unwrap();
    }

    /// A machine that says it shares no sessions is listed last and cannot be
    /// chosen, by mouse or keyboard, until it shares them. Losing the
    /// permission keeps the choice, but nothing starts there.
    #[gpui_kit::test]
    fn a_target_without_sessions_cannot_be_chosen(cx: &mut gpui_kit::TestAppContext) {
        use super::super::profile_select::OptionMenu;
        use crate::store::launch::share_for_test;
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        use serde_json::json;

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let store = cx.update(|cx| {
            cx.new(|_| {
                let mut store = crate::store::launch::peer_fixture();
                share_for_test(&mut store, "freya-id", json!({ "status": "denied" }));
                store
            })
        });
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store.clone(), window, cx))
        });
        let open_menu = |cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| {
                    app.go(Page::Start, cx);
                    app.start.options_open = true;
                    app.open_option_menu(OptionMenu::Target, window, cx);
                });
                window.render_frame(cx);
                window.render_frame(cx);
            })
            .unwrap();
        };
        let click = |cx: &mut gpui_kit::TestAppContext, row: &'static str| {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            let bounds = vcx.debug_bounds(row).expect("a row");
            vcx.simulate_click(bounds.center(), gpui_kit::Modifiers::none());
            vcx.run_until_parked();
            bounds
        };
        let target = |cx: &mut gpui_kit::TestAppContext| {
            store.read_with(cx, |s, _| s.launch_state().target.clone())
        };

        open_menu(cx);
        let denied = click(cx, "opt-row-freya-id");
        assert_eq!(target(cx), None, "a click on it does nothing");
        // Local, thor, and around to Local again: the arrows skip it.
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let usable = vcx.debug_bounds("opt-row-thor-id").expect("a row");
        assert!(usable.top() < denied.top(), "usable machines come first");
        vcx.simulate_keystrokes("down down");
        cx.update(|cx| assert_eq!(app.read(cx).start.select.cursor, 0));

        // The permission arrives while the list is open.
        let grant = |sessions: bool| {
            json!({ "status": "granted", "quotas": [], "effective": { "mode": "custom",
                "sessions": sessions, "filesystem": false, "shell": false, "providers": [] } })
        };
        store.update(cx, |s, cx| {
            share_for_test(s, "freya-id", grant(true));
            cx.notify();
        });
        open_menu(cx);
        click(cx, "opt-row-freya-id");
        assert_eq!(target(cx).as_deref(), Some("freya-id"));
        let said = |cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            vcx.debug_bounds("start-target-denied").is_some()
        };
        assert!(!said(cx));

        // And is taken away again: the choice stays, the start is refused.
        store.update(cx, |s, cx| {
            share_for_test(s, "freya-id", grant(false));
            cx.notify();
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.start
                    .cwd
                    .update(cx, |s, cx| s.set_value("/w", window, cx));
                app.start
                    .prompt
                    .update(cx, |s, cx| s.set_value("hi", window, cx));
                app.start_session(window, cx);
                assert!(!app.start.launch.busy, "nothing starts there");
                assert_eq!(app.start.prompt.read(cx).value(), "hi");
            });
        })
        .unwrap();
        assert!(said(cx), "the composer says why");
        assert_eq!(target(cx).as_deref(), Some("freya-id"));
    }

    /// "hello" sent from the start page, and the agent's answer to
    /// `session/new`.
    fn launch(
        cx: &mut gpui_kit::TestAppContext,
        answer: serde_json::Value,
    ) -> gpui_kit::Entity<QmtApp> {
        use gpui_kit::AppContext as _;
        use serde_json::json;

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let store = cx.update(|cx| cx.new(|_| store));
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store, window, cx))
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Start, cx);
                app.start
                    .prompt
                    .update(cx, |s, cx| s.set_value("hello", window, cx));
                app.start
                    .cwd
                    .update(cx, |s, cx| s.set_value("/work", window, cx));
                app.start_session(window, cx);
                assert!(app.start.launch.busy);
                assert_eq!(app.page, Page::Session);
                assert!(app.pane.read(cx).session().is_none());
            });
        })
        .unwrap();

        // The agent creates the session (or not) and answers its setup.
        loop {
            cx.run_until_parked();
            let Ok(text) = requests.try_recv() else { break };
            let request: serde_json::Value = serde_json::from_str(&text).unwrap();
            let mut reply = json!({ "result": {} });
            if request["method"] == "session/new" {
                reply = answer.clone();
            }
            reply["id"] = request["id"].clone();
            rpc.handle(&reply.to_string());
        }
        app
    }

    /// The start page's launch shows the new session in this window, as it
    /// did when the store owned the main window's session.
    #[gpui_kit::test]
    fn browser_image_paste_discards_a_consumed_start_draft(cx: &mut gpui_kit::TestAppContext) {
        use super::{BrowserImagePaste, handle_browser_image_paste};
        use gpui_kit::{AppContext as _, ImageFormat};
        use std::sync::{Arc, OnceLock};

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let _ = store.rpc_for_test("test-agent");
        let store = cx.update(|cx| cx.new(|_| store));
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store, window, cx))
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Start, cx);
                app.start
                    .prompt
                    .update(cx, |s, cx| s.set_value("hello", window, cx));
                app.start
                    .cwd
                    .update(cx, |s, cx| s.set_value("/work", window, cx));
                let origin = Arc::new(OnceLock::new());
                handle_browser_image_paste(app, &BrowserImagePaste::Capture(origin.clone()), cx);
                app.start_session(window, cx);
                assert_eq!(app.page, Page::Session);
                app.go(Page::Start, cx);
                handle_browser_image_paste(
                    app,
                    &BrowserImagePaste::Ready {
                        origin: *origin.get().unwrap(),
                        images: vec![(ImageFormat::Png, Some(vec![1]))],
                    },
                    cx,
                );
                assert!(app.start.attachments.is_empty());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn start_page_launch_shows_the_session_in_the_main_window(cx: &mut gpui_kit::TestAppContext) {
        let created = serde_json::json!({ "result": { "sessionId": "s-new" } });
        launch(cx, created).read_with(cx, |app, cx| {
            assert!(!app.start.launch.busy && app.start.launch.error.is_none());
            let key = crate::session::open::SessionKey::new("test-agent", "s-new");
            assert_eq!(app.main_key(cx), Some(key));
            assert_eq!(app.start.prompt.read(cx).value(), "");
        });
    }

    /// A launch that failed gives the start page its text back.
    #[gpui_kit::test]
    fn a_failed_launch_keeps_the_start_pages_text(cx: &mut gpui_kit::TestAppContext) {
        let refused = serde_json::json!({ "error": { "code": -32000, "message": "no" } });
        launch(cx, refused).read_with(cx, |app, cx| {
            assert!(app.start.launch.error.is_some());
            assert_eq!(app.start.prompt.read(cx).value(), "hello");
        });
    }
}

/// The model of a new session follows the launch mode (change
/// `gpui-mode-models`, capability `mode-models`).
#[cfg(test)]
mod mode_model_tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext, VisualTestContext};

    use super::{Page, QmtApp};
    use crate::store::AgentsStore;

    const SONNET: &str = "anthropic/claude-sonnet-4-5";
    const GPT5: &str = "openai/gpt-5";
    const O3: &str = "openai/o3";

    fn start(
        cx: &mut TestAppContext,
        setup: impl FnOnce(&mut AgentsStore),
    ) -> (AnyWindowHandle, Entity<QmtApp>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
            crate::ui::bind_keys(cx);
        });
        let mut store = crate::store::launch::models_fixture(0);
        let _ = store.rpc_for_test("test-agent");
        setup(&mut store);
        let store = cx.update(|cx| cx.new(|_| store));
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store, window, cx))
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Start, cx);
                let prompt = app.start.prompt.clone();
                prompt.update(cx, |prompt, cx| prompt.focus(window, cx));
            });
            window.render_frame(cx);
        })
        .unwrap();
        (handle, app)
    }

    /// The model the Start page's control shows, by id.
    fn shown(cx: &mut TestAppContext, app: &Entity<QmtApp>) -> Option<String> {
        app.read_with(cx, |app, cx| app.start_model(cx).map(|m| m.id))
    }

    fn mode(cx: &mut TestAppContext, app: &Entity<QmtApp>) -> String {
        app.read_with(cx, |app, cx| app.store.read(cx).prefs().mode().to_string())
    }

    fn press(cx: &mut TestAppContext, handle: AnyWindowHandle, keys: &str) {
        VisualTestContext::from_window(handle, cx).simulate_keystrokes(keys);
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn start_page_shows_the_modes_model(cx: &mut TestAppContext) {
        let (handle, app) = start(cx, |s| {
            s.note_pick("test-agent", Some("build"), O3);
            s.note_pick("test-agent", Some("plan"), SONNET);
        });
        assert_eq!(mode(cx, &app), "build");
        assert_eq!(shown(cx, &app).as_deref(), Some(O3));
        press(cx, handle, "tab");
        assert_eq!(mode(cx, &app), "plan");
        assert_eq!(shown(cx, &app).as_deref(), Some(SONNET));
        press(cx, handle, "shift-tab");
        assert_eq!(mode(cx, &app), "build");
        assert_eq!(shown(cx, &app).as_deref(), Some(O3));
    }

    #[gpui_kit::test]
    fn pick_in_plan_leaves_build_alone(cx: &mut TestAppContext) {
        let (_, app) = start(cx, |s| {
            s.note_pick("test-agent", Some("build"), O3);
            s.prefs_mut().launch_mode = "plan".into();
        });
        app.update(cx, |app, cx| app.on_model_picked(GPT5, cx));
        assert_eq!(shown(cx, &app).as_deref(), Some(GPT5));
        app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| s.set_launch_mode("build", cx))
        });
        assert_eq!(shown(cx, &app).as_deref(), Some(O3));
    }
}
