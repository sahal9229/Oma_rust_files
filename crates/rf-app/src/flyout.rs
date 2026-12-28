//! Windows 11 style flyouts with arbitrary content (the "Layout" panel…): a borderless
//! Acrylic popup window under a toolbar button, as tall as its content, closed by clicking
//! elsewhere or Esc. Menus use `fluent_menu`; this is for panels with controls.
//!
//! Opened from a window that shows glass the flyout is drawn on glass itself (`glass_watch::PopupGlass`) and its controls take the
//! liquid look; until the glass runs, and for good if it fails, it paints a plain panel fill.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::glass_watch::{self, PopupGlass};
use crate::theme::Palette;

/// Builds the flyout content on every frame (so it always shows the current state).
pub type Body = Rc<dyn Fn(&Palette, &mut Window, &mut App) -> AnyElement>;

struct OpenFlyout {
    owner: AnyWindowHandle,
    view: Entity<FlyoutView>,
    popup: Option<AnyWindowHandle>,
    restore: Option<FocusHandle>,
}

struct Host {
    open: Option<OpenFlyout>,
    key: &'static str,
    /// When a flyout closed itself (focus left or click-away): a click on its button right after
    /// is the click that closed it, not a request to reopen.
    closed: Option<(&'static str, Instant)>,
}
impl Global for Host {}

fn host(cx: &mut App) -> &mut Host {
    if !cx.has_global::<Host>() {
        cx.set_global(Host { open: None, key: "", closed: None });
    }
    cx.global_mut::<Host>()
}

/// The open in-window flyout, if it belongs to `window`.
pub(crate) fn current(window: &Window, cx: &App) -> Option<Entity<FlyoutView>> {
    let h = cx.try_global::<Host>()?;
    let o = h.open.as_ref()?;
    (o.popup.is_none() && o.owner == window.window_handle()).then(|| o.view.clone())
}

/// Whether a flyout is open (toolbar buttons hide their tooltips meanwhile).
pub fn is_open(cx: &App) -> bool {
    cx.try_global::<Host>().is_some_and(|h| h.open.is_some())
}

/// Closes the open flyout, if any.
pub fn close(cx: &mut App) {
    let Some(o) = host(cx).open.take() else { return };
    if let Some(w) = o.popup {
        crate::platform_ui::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
        let _ = w.update(cx, |_, window, _| window.remove_window());
    } else {
        cx.defer(move |cx| {
            let reopen = cx.try_global::<Host>().is_some_and(|h| h.open.is_some());
            let _ = o.owner.update(cx, |_, window, cx| {
                if !reopen && let Some(f) = &o.restore {
                    window.focus(f, cx);
                }
                window.refresh();
            });
        });
    }
}

/// Opens (or, when the same one is open, closes) the flyout `key` under `pos` (owner window
/// coordinates, the flyout's top-left), `width` logical pixels wide.
pub fn toggle(key: &'static str, pos: Point<Pixels>, width: f32, body: Body, explorer_style: bool, owner: &mut Window, cx: &mut App) {
    let h = host(cx);
    if h.open.is_some() && h.key == key {
        close(cx);
        return;
    }
    if h.closed.is_some_and(|(k, t)| k == key && t.elapsed() < Duration::from_millis(350)) {
        h.closed = None;
        return;
    }
    close(cx);
    let vw = f32::from(owner.viewport_size().width);
    let x = f32::from(pos.x).min(vw - width - 8.).max(8.);
    let owner_handle = owner.window_handle();
    let restore = owner.focused(cx);

    if !crate::fluent_menu::in_window_popups() {
        let mut origin = owner.bounds().origin + point(px(x), pos.y);
        // and inside the owner's display: a window that reaches over onto the next monitor must not take its flyout there (issue 47)
        if let Some(area) = owner.display(cx).map(|d| d.bounds()) {
            let right = area.origin.x + area.size.width - px(width + 8.);
            origin.x = origin.x.min(right).max(area.origin.x + px(8.));
        }
        let dark = Palette::for_window(owner).dark;
        // opened from a window that shows glass (or from a popup that does): on real glass, not Windows' acrylic
        let liquid = !explorer_style && crate::glass::liquid(crate::look::window::hwnd_of(owner));
        // Settings › Appearance › the popup menus' material, when it is not Automatic: this flyout follows it as the menus do (issue
        // 380); an opaque one is drawn as the Explorer look's card
        let material = cx.global::<crate::settings::Settings>().menu_material;
        let chosen = material.for_panel(crate::glass::liquid(crate::look::window::hwnd_of(owner)), explorer_style, crate::settings::materials_available(), crate::settings::glass_available());
        let (liquid, explorer_style_resolved, backdrop) = match chosen {
            Some((liquid, bg, opaque)) => (liquid, opaque, bg),
            None => (liquid, explorer_style, if explorer_style { WindowBackgroundAppearance::Opaque } else { crate::theme::popup_material(liquid) }),
        };
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size(px(width), px(80.))))),
            display_id: crate::theme::popup_display(owner, cx),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: backdrop,
            ..Default::default()
        };
        // the app window keeps its active look (Mica, caption) while the flyout has focus
        crate::platform_ui::KEEP_ACTIVE_LOOK.store(true, std::sync::atomic::Ordering::Relaxed);
        let made: Rc<std::cell::Cell<Option<Entity<FlyoutView>>>> = Rc::default();
        let got = made.clone();
        let body_p = body.clone();
        let r = cx.open_window(opts, move |w, cx| {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(h) = w.window_handle() {
                if let RawWindowHandle::Win32(h) = h.as_raw() {
                    crate::platform::window::set_dark_mode(h.hwnd.get(), dark);
                    crate::glass::keep_out_of_capture(h.hwnd.get());
                }
            }
            let view = cx.new(|cx| FlyoutView::new(key, width, body_p, liquid.then_some(dark), explorer_style_resolved, None, w, cx));
            got.set(Some(view.clone()));
            view
        });
        if let (Ok(w), Some(view)) = (r, made.take()) {
            let h = host(cx);
            h.open = Some(OpenFlyout { owner: owner_handle, view, popup: Some(w.into()), restore });
            h.key = key;
            return;
        }
        crate::platform_ui::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
        log::warn!("flyout popup failed, drawing in-window");
    }

    let view = cx.new(|cx| FlyoutView::new(key, width, body, None, true, Some(point(px(x), pos.y)), owner, cx));
    let h = host(cx);
    h.open = Some(OpenFlyout { owner: owner_handle, view, popup: None, restore });
    h.key = key;
    owner.refresh();
}

pub(crate) struct FlyoutView {
    key: &'static str,
    width: f32,
    body: Body,
    explorer_style: bool,
    in_window: Option<Point<Pixels>>,
    focus: FocusHandle,
    /// The glass behind the flyout, in the liquid look.
    glass: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl FlyoutView {
    /// `liquid`: `Some(dark)` to sit on glass, `None` for the Acrylic flyout.
    #[allow(clippy::too_many_arguments)]
    fn new(
        key: &'static str,
        width: f32,
        body: Body,
        liquid: Option<bool>,
        explorer_style: bool,
        in_window: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subs = vec![cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if window.is_window_active() {
                return;
            }
            let key = this.key;
            cx.defer(move |cx| {
                let h = host(cx);
                if h.key == key && h.open.is_some() {
                    h.closed = Some((key, Instant::now()));
                    close(cx);
                }
            });
        })];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let glass = liquid.map(|dark| PopupGlass::start(crate::look::window::hwnd_of(window), dark));
        let watch = glass.is_some().then(|| glass_watch::watch(cx, |this: &mut Self| this.glass.as_mut()));
        Self { key, width, body, explorer_style, in_window, focus, glass, _watch: watch, _subs: subs }
    }
}

impl Render for FlyoutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let content = (self.body)(&p, window, cx);
        let vh = window.viewport_size().height;
        let width = self.width;
        // over glass a wash, or the plain fill until the glass runs (never a see-through panel with nothing behind it)
        let fill = self.glass.as_ref().map(|g| glass_watch::panel_fill(p.dark, g.fallback())).or_else(|| crate::theme::popup_fill(&p));

        if let Some(pt) = self.in_window {
            let key = self.key;
            return div()
                .id("flyout-layer")
                .absolute()
                .inset_0()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    host(cx).closed = Some((key, Instant::now()));
                    close(cx);
                })
                .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                    host(cx).closed = Some((key, Instant::now()));
                    close(cx);
                })
                .on_scroll(move |_, _, cx| {
                    host(cx).closed = Some((key, Instant::now()));
                    close(cx);
                })
                .child(
                    v_flex()
                        .id("flyout-card")
                        .absolute()
                        .left(pt.x)
                        .top(pt.y)
                        .w(px(width))
                        .rounded(crate::theme::RADIUS)
                        .bg(p.card_bg)
                        .border_1()
                        .border_color(p.border)
                        .shadow_lg()
                        .track_focus(&self.focus)
                        .font_family(gpui_kit::component::theme::Theme::global(cx).font_family.clone())
                        .text_color(p.text)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_key_down(|ev: &KeyDownEvent, _, cx| {
                            if ev.keystroke.key == "escape" {
                                close(cx);
                            }
                        })
                        .child(content),
                )
                .into_any_element();
        }

        v_flex()
            .size_full()
            .when(self.explorer_style, |d| d.rounded(crate::theme::RADIUS).bg(p.card_bg).border_1().border_color(p.border).shadow_lg())
            .when(!self.explorer_style, |d| d.when_some(fill, |d, f| d.bg(f)))
            .track_focus(&self.focus)
            // (a window of its own, opened without the main window's root: the font chosen in Settings is set here, issue 913)
            .font_family(gpui_kit::component::theme::Theme::global(cx).font_family.clone())
            .text_color(p.text)
            .on_key_down(|ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    close(cx);
                }
            })
            .child(
                div().relative().w_full().child(content).child(
                    // the window follows the content's height
                    canvas(
                        move |b, window, _| {
                            let h = b.size.height.ceil();
                            if (f32::from(h) - f32::from(vh)).abs() > 1. {
                                window.on_next_frame(move |w, _| w.resize(size(px(width), h)));
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                ),
            )
            .into_any_element()
    }
}
