//! Disk usage page (Location::DiskUsage): where the space under a folder or drive goes.
//! The walk is [`crate::platform::diskusage`] (below-normal priority, closing the tab stops it); this
//! file draws the result: the current folder's children as a list, biggest first, and as a
//! squarified treemap (folders show their own children inside them, one level deep). A second tab finds duplicate files under the
//! folder shown (`disk_dupes`, issue 1378).

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_core::format;
use rf_core::treemap::{Rect, squarify};
use crate::platform::diskusage::{DiskScan, DiskTree, Metric};
#[cfg(target_os = "linux")]
use crate::platform::diskusage::{AppStat, CategoryStat, PackageStat, UsageCategory};

use crate::fluent_menu::{self, Item, Menu, MenuIcon};
use crate::icons;
use crate::t;
use crate::theme::{self, Palette};

/// Rows in the list (the biggest ones; the treemap shows the rest by area).
const LIST_MAX: usize = 400;
/// Rectangles smaller than this (either side) are not drawn.
const MIN_RECT: f32 = 3.;
/// Height of a folder's name strip inside the treemap.
const HEAD_H: f32 = 17.;
/// A folder rectangle shows its children when it is at least this big.
const NEST_MIN: (f32, f32) = (70., 46.);

/// Tab and breadcrumb title: "Disk kullanımı — Windows".
pub fn title(root: &std::path::Path) -> String {
    format!("{} — {}", t!("Disk kullanımı"), rf_core::history::display_name(root))
}

pub enum DiskEvent {
    /// Open this path's folder in a normal view with the item selected.
    ShowInFolder(PathBuf),
    /// Open this folder in a new tab, and leave this tab on the analysis (issue 35: "investigating a large subfolder ruins your
    /// current analysis progress because you lose the broader disk usage view and have to trigger a rescan all over again").
    OpenInNewTab(PathBuf),
}

impl EventEmitter<DiskEvent> for DiskUsageView {}

/// The page's two tabs: where the space goes, and the files that are there twice (issue 1378).
/// The page's tabs: where the space goes, categorized usage, per-app usage, largest files, and duplicates (issue 1378).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Usage,
    #[cfg(target_os = "linux")]
    Categories,
    #[cfg(target_os = "linux")]
    Apps,
    #[cfg(target_os = "linux")]
    Files,
    Duplicates,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum AppsSource {
    InFolder,
    Packages,
}

#[cfg(target_os = "linux")]
struct LinuxAnalysis {
    categories: Vec<CategoryStat>,
    top_all: Vec<(u32, u64, UsageCategory)>,
    top_by_cat: std::collections::HashMap<UsageCategory, Vec<(u32, u64, UsageCategory)>>,
    apps: Vec<AppStat>,
}

/// One drawn rectangle of the treemap.
struct Cell {
    id: u32,
    rect: Rect,
    /// A folder's name strip (its children are separate cells inside it).
    head: bool,
    nested: bool,
}

pub struct DiskUsageView {
    root: PathBuf,
    scan: Option<DiskScan>,
    /// (entries, bytes) while walking.
    progress: (u64, u64),
    /// (shared: the Duplicates tab's search reads it on its own thread)
    tree: Option<Arc<DiskTree>>,
    tab: Tab,
    dupes: Option<Entity<crate::disk_dupes::DupesView>>,
    _dupes_sub: Option<Subscription>,
    cur: u32,
    metric: Metric,
    /// Children of `cur`, biggest first.
    kids: Vec<u32>,
    selected: Option<u32>,
    hover: Option<u32>,
    /// Size of the treemap area, measured while drawing.
    area: Size<Pixels>,
    cells: Option<((u32, Metric, i32, i32), Vec<Cell>)>,
    started: std::time::Instant,
    /// The folders the mouse's Back button came up from, the last one first: its Forward button goes down them again (issue 1495).
    ahead: Vec<u32>,
    /// Folder path to re-enter once a rescan (e.g. after deleting/moving an item) finishes.
    restore_path: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    analysis: Option<((u32, Metric), LinuxAnalysis)>,
    #[cfg(target_os = "linux")]
    selected_cat: Option<UsageCategory>,
    #[cfg(target_os = "linux")]
    apps_source: AppsSource,
    #[cfg(target_os = "linux")]
    pacman: Option<Arc<Vec<PackageStat>>>,
    #[cfg(target_os = "linux")]
    pacman_loading: bool,
    _poll: Option<Task<()>>,
}

impl DiskUsageView {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            // on a spinning NTFS disk with the administrator switch on, the file table comes first (#1155); the walk is the fallback
            scan: Some(DiskScan::start_with(root.clone(), crate::admin_helper::fast_tree)),
            root,
            progress: (0, 0),
            tree: None,
            tab: Tab::Usage,
            dupes: None,
            _dupes_sub: None,
            cur: 0,
            metric: Metric::Logical,
            kids: Vec::new(),
            selected: None,
            hover: None,
            area: size(px(600.), px(400.)),
            cells: None,
            started: std::time::Instant::now(),
            ahead: Vec::new(),
            restore_path: None,
            #[cfg(target_os = "linux")]
            analysis: None,
            #[cfg(target_os = "linux")]
            selected_cat: None,
            #[cfg(target_os = "linux")]
            apps_source: AppsSource::InFolder,
            #[cfg(target_os = "linux")]
            pacman: None,
            #[cfg(target_os = "linux")]
            pacman_loading: false,
            _poll: None,
        };
        this.poll(cx);
        this
    }

    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Watches the walk: the counters 20 times a second (they are atomics: reading them costs nothing, and four updates a second
    /// looked stuck next to the copy cards, a Discord report), the finished tree when it arrives.
    fn poll(&mut self, cx: &mut Context<Self>) {
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(50)).await;
                let Ok(done) = this.update(cx, |v, cx| {
                    let Some(scan) = &v.scan else { return true };
                    v.progress = scan.progress();
                    if let Some(t) = scan.take() {
                        v.tree = Some(Arc::new(t));
                        v.scan = None;
                        let mut target_id = 0u32;
                        if let (Some(want), Some(tree)) = (v.restore_path.take(), v.tree.as_ref()) {
                            let mut probe = want.as_path();
                            loop {
                                if let Some(id) = tree.find(probe) {
                                    target_id = id;
                                    break;
                                }
                                match probe.parent() {
                                    Some(par) if par.starts_with(&v.root) => probe = par,
                                    _ => break,
                                }
                            }
                        }
                        v.cur = target_id;
                        v.selected = None;
                        v.hover = None;
                        v.refresh_kids();
                        cx.notify();
                        return true;
                    }
                    cx.notify();
                    false
                }) else {
                    return;
                };
                if done {
                    return;
                }
            }
        }));
    }

    /// What the Duplicates tab searches: the tree, the folder shown, and its path.
    pub(crate) fn search_target(&self) -> Option<(Arc<DiskTree>, u32, PathBuf)> {
        let t = self.tree.as_ref()?;
        Some((t.clone(), self.cur, t.path(self.cur)))
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if tab == Tab::Duplicates && self.dupes.is_none() {
            let me = cx.entity().downgrade();
            let view = cx.new(|_| crate::disk_dupes::DupesView::new(me));
            self._dupes_sub = Some(cx.subscribe(&view, |_, _, ev: &DiskEvent, cx| match ev {
                DiskEvent::ShowInFolder(p) => cx.emit(DiskEvent::ShowInFolder(p.clone())),
                DiskEvent::OpenInNewTab(p) => cx.emit(DiskEvent::OpenInNewTab(p.clone())),
            }));
            self.dupes = Some(view);
        }
        #[cfg(target_os = "linux")]
        if tab == Tab::Apps {
            self.ensure_pacman_loaded(cx);
        }
        self.tab = tab;
        cx.notify();
    }

    #[cfg(target_os = "linux")]
    fn ensure_pacman_loaded(&mut self, cx: &mut Context<Self>) {
        if self.pacman.is_some() || self.pacman_loading {
            return;
        }
        self.pacman_loading = true;
        let task = cx.background_spawn(async { Arc::new(rf_linux::diskusage::pacman_packages()) });
        cx.spawn(async move |this, cx| {
            let pkgs = task.await;
            let _ = this.update(cx, |v, cx| {
                v.pacman = Some(pkgs);
                v.pacman_loading = false;
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(target_os = "linux")]
    fn ensure_analysis(&mut self) -> Option<&LinuxAnalysis> {
        let key = (self.cur, self.metric);
        let needs_build = self.analysis.as_ref().is_none_or(|(k, _)| *k != key);
        if needs_build {
            let t = self.tree.as_ref()?;
            let categories = t.category_totals(self.cur, self.metric);
            let top_all = t.top_files(self.cur, None, self.metric, 250);
            let mut top_by_cat = std::collections::HashMap::new();
            for stat in &categories {
                top_by_cat.insert(stat.category, t.top_files(self.cur, Some(stat.category), self.metric, 200));
            }
            let apps = t.app_usage(self.cur, self.metric);
            if self.selected_cat.is_none_or(|c| !categories.iter().any(|s| s.category == c)) {
                self.selected_cat = categories.first().map(|s| s.category);
            }
            if apps.is_empty() && self.apps_source == AppsSource::InFolder {
                self.apps_source = AppsSource::Packages;
            }
            self.analysis = Some((key, LinuxAnalysis { categories, top_all, top_by_cat, apps }));
        }
        self.analysis.as_ref().map(|(_, a)| a)
    }

    fn refresh_kids(&mut self) {
        self.cells = None;
        #[cfg(target_os = "linux")]
        {
            self.analysis = None;
        }
        self.kids = self.tree.as_ref().map(|t| t.sorted_children(self.cur, self.metric)).unwrap_or_default();
    }

    fn go(&mut self, id: u32, cx: &mut Context<Self>) {
        // a folder picked by hand: the way Back came up no longer leads anywhere
        self.ahead.clear();
        self.cur = id;
        self.selected = None;
        self.refresh_kids();
        cx.notify();
    }

    fn up(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.tree.as_ref().and_then(|t| t.parent(self.cur)) {
            let from = self.cur;
            self.go(p, cx);
            self.selected = Some(from);
        }
    }

    /// The mouse's Back button: up one folder, as the Up button (issue 1495: it did nothing here, while it goes back in a folder view).
    fn back(&mut self, cx: &mut Context<Self>) {
        let from = self.cur;
        let mut ahead = std::mem::take(&mut self.ahead);
        self.up(cx);
        if self.cur != from {
            ahead.push(from);
        }
        self.ahead = ahead;
    }

    /// The mouse's Forward button: down again into the folder Back came up from.
    fn forward(&mut self, cx: &mut Context<Self>) {
        let Some(&next) = self.ahead.last() else { return };
        if self.tree.as_ref().and_then(|t| t.parent(next)) != Some(self.cur) {
            self.ahead.clear();
            return;
        }
        let mut ahead = std::mem::take(&mut self.ahead);
        ahead.pop();
        self.go(next, cx);
        self.ahead = ahead;
    }

    fn set_metric(&mut self, m: Metric, cx: &mut Context<Self>) {
        if self.metric != m {
            self.metric = m;
            self.refresh_kids();
            cx.notify();
        }
    }

    /// Click on a row or rectangle: folders open, files get selected; a double click on a
    /// file opens it.
    fn activate(&mut self, id: u32, clicks: usize, cx: &mut Context<Self>) {
        let Some(t) = &self.tree else { return };
        if t.is_dir(id) {
            self.go(id, cx);
        } else if clicks >= 2 {
            crate::folder_view::open_in_background(t.path(id), cx);
        } else {
            self.selected = Some(id);
            cx.notify();
        }
    }

    fn show_in_folder(&mut self, id: u32, cx: &mut Context<Self>) {
        if let Some(t) = &self.tree {
            cx.emit(DiskEvent::ShowInFolder(t.path(id)));
        }
    }

    /// A folder of the analysis in a tab of its own: from its menu, or a middle click on its row or rectangle. A file has no tab to
    /// open; its folder is what "show in folder" is for.
    fn open_in_new_tab(&mut self, id: u32, cx: &mut Context<Self>) {
        if let Some(t) = &self.tree
            && t.is_dir(id)
        {
            cx.emit(DiskEvent::OpenInNewTab(t.path(id)));
        }
    }

    fn rescan(&mut self, cx: &mut Context<Self>) {
        self.restore_path = self.tree.as_ref().map(|t| t.path(self.cur));
        self.scan = Some(DiskScan::start_with(self.root.clone(), crate::admin_helper::fast_tree));
        self.progress = (0, 0);
        self.tree = None;
        self.cells = None;
        self.kids.clear();
        self.selected = None;
        self.hover = None;
        self.started = std::time::Instant::now();
        #[cfg(target_os = "linux")]
        {
            self.analysis = None;
        }
        self.poll(cx);
        cx.notify();
    }

    fn context_menu(&mut self, id: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = &self.tree else { return };
        let path = t.path(id);
        let is_dir = t.is_dir(id);
        self.selected = Some(id);
        cx.notify();
        self.context_menu_for(Some(id), path, is_dir, window, cx);
    }

    #[cfg(target_os = "linux")]
    fn context_menu_path(&mut self, path: PathBuf, is_dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu_for(None, path, is_dir, window, cx);
    }

    fn context_menu_for(&mut self, node_id: Option<u32>, path: PathBuf, is_dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        use crate::platform::fileops::Transfer;
        let me = cx.entity().downgrade();
        let mut items = Vec::new();
        {
            let me = me.clone();
            let p = path.clone();
            let label = if is_dir { t!("Bu klasöre git") } else { t!("Aç") };
            items.push(Item::action(label, MenuIcon::Lucide(if is_dir { L::FolderOpen } else { L::SquareArrowOutUpRight }), move |_, cx| {
                if let Some(id) = node_id {
                    let _ = me.update(cx, |v, cx| v.activate(id, 2, cx));
                } else if is_dir {
                    let _ = me.update(cx, |_, cx| cx.emit(DiskEvent::OpenInNewTab(p.clone())));
                } else {
                    crate::folder_view::open_in_background(p.clone(), cx);
                }
            }));
        }
        if is_dir {
            let p = path.clone();
            let me = me.clone();
            items.push(Item::action(t!("Yeni sekmede aç"), MenuIcon::Lucide(L::SquarePlus), move |_, cx| {
                if let Some(id) = node_id {
                    let _ = me.update(cx, |v, cx| v.open_in_new_tab(id, cx));
                } else {
                    let _ = me.update(cx, |_, cx| cx.emit(DiskEvent::OpenInNewTab(p.clone())));
                }
            }));
        }
        {
            let p = path.clone();
            let me = me.clone();
            items.push(Item::action(t!("Klasörde göster"), MenuIcon::Lucide(L::FolderSearch), move |_, cx| {
                if let Some(id) = node_id {
                    let _ = me.update(cx, |v, cx| v.show_in_folder(id, cx));
                } else {
                    let _ = me.update(cx, |_, cx| cx.emit(DiskEvent::ShowInFolder(p.clone())));
                }
            }));
        }

        // ---- Direct Cut / Copy / Copy path / Copy to / Move to / Delete actions
        items.push(Item::Separator);
        {
            let p = path.clone();
            items.push(Item::action("Cut", MenuIcon::Lucide(L::Scissors), move |_, cx| {
                let paths = vec![p.clone()];
                crate::cut_marks::cutting(Some(&paths));
                cx.refresh_windows();
                crate::platform::sta::run(move |owner| match crate::platform::clipboard::set_files(owner, &paths, Transfer::Move) {
                    Ok(_) => crate::cut_marks::written(&paths),
                    Err(e) => {
                        crate::cut_marks::cutting(None);
                        log::warn!("disk usage cut: {e:#}");
                    }
                });
            }));
        }
        {
            let p = path.clone();
            items.push(Item::action("Copy", MenuIcon::Lucide(L::Copy), move |_, _| {
                let paths = vec![p.clone()];
                crate::cut_marks::cutting(None);
                crate::platform::sta::run(move |owner| {
                    if let Err(e) = crate::platform::clipboard::set_files(owner, &paths, Transfer::Copy) {
                        log::warn!("disk usage copy: {e:#}");
                    }
                });
            }));
        }
        {
            let p = path.to_string_lossy().into_owned();
            items.push(Item::action("Copy path", MenuIcon::Lucide(L::Link), move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(p.clone()));
            }));
        }

        let targets = transfer_destinations(&path, is_dir, cx);
        items.push(Item::sub("Copy to…", MenuIcon::Lucide(L::CopyPlus), build_transfer_submenu(me.clone(), path.clone(), is_dir, Transfer::Copy, &targets)));
        items.push(Item::sub("Move to…", MenuIcon::Lucide(L::FolderInput), build_transfer_submenu(me.clone(), path.clone(), is_dir, Transfer::Move, &targets)));

        items.push(Item::Separator);
        {
            let p = path.clone();
            let me = me.clone();
            let trash_label = if cfg!(target_os = "linux") { "Move to Trash" } else { "Move to Recycle Bin" };
            items.push(Item::action(trash_label, MenuIcon::Lucide(L::Trash), move |_, cx| {
                let me = me.clone();
                crate::status_center::delete_then(cx, vec![p.clone()], false, move |cx| {
                    let _ = me.update(cx, |v, cx| v.rescan(cx));
                });
            }));
        }
        {
            let p = path.clone();
            let me = me.clone();
            let name = rf_core::history::display_name(&p);
            items.push(Item::action("Delete permanently…", MenuIcon::Tinted(L::Trash, hsla(0.0, 0.78, 0.60, 1.0)), move |window, cx| {
                use crate::prompt::{Button, Kind};
                let target = p.clone();
                let me = me.clone();
                let msg = format!("{}\n\nThis cannot be undone.", target.display());
                let go = Button::new("Delete permanently", Kind::Primary, move |_, _, cx| {
                    let me = me.clone();
                    crate::status_center::delete_then(cx, vec![target.clone()], true, move |cx| {
                        let _ = me.update(cx, |v, cx| v.rescan(cx));
                    });
                    Ok(())
                });
                let cancel = Button::new(t!("İptal"), Kind::Normal, |_, _, _| Ok(()));
                crate::prompt::show(
                    format!("Delete \"{name}\" permanently?"),
                    Some(msg),
                    None,
                    vec![go, cancel],
                    window,
                    cx,
                );
            }));
        }

        fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }

    // ---------- treemap layout

    /// Rectangles for the current folder inside `w` x `h`.
    fn layout(&mut self, w: f32, h: f32) -> &[Cell] {
        let key = (self.cur, self.metric, w as i32, h as i32);
        if self.cells.as_ref().is_none_or(|(k, _)| *k != key) {
            let cells = self.tree.as_ref().map(|t| build_cells(t, self.metric, &self.kids, w, h)).unwrap_or_default();
            self.cells = Some((key, cells));
        }
        self.cells.as_ref().map(|(_, c)| c.as_slice()).unwrap_or(&[])
    }
}

fn build_cells(t: &DiskTree, m: Metric, kids: &[u32], w: f32, h: f32) -> Vec<Cell> {
    let mut out = Vec::new();
    let weights: Vec<u64> = kids.iter().map(|&k| t.weight(k, m)).collect();
    let rects = squarify(&weights, Rect::new(0., 0., w, h));
    for (&id, r) in kids.iter().zip(rects) {
        if r.w < MIN_RECT || r.h < MIN_RECT {
            continue;
        }
        let r = r.inset(1.);
        out.push(Cell { id, rect: r, head: false, nested: false });
        if !t.is_dir(id) || r.w < NEST_MIN.0 || r.h < NEST_MIN.1 {
            continue;
        }
        // the folder's children inside it, below its name strip
        let inner = Rect::new(r.x + 3., r.y + HEAD_H, (r.w - 6.).max(0.), (r.h - HEAD_H - 3.).max(0.));
        let sub = t.sorted_children(id, m);
        let sw: Vec<u64> = sub.iter().map(|&k| t.weight(k, m)).collect();
        out.push(Cell { id, rect: Rect::new(r.x, r.y, r.w, HEAD_H), head: true, nested: false });
        for (&c, cr) in sub.iter().zip(squarify(&sw, inner)) {
            if cr.w >= MIN_RECT && cr.h >= MIN_RECT {
                out.push(Cell { id: c, rect: cr.inset(0.5), head: false, nested: true });
            }
        }
    }
    out
}

fn category_of(t: &DiskTree, id: u32) -> icons::Category {
    if t.is_dir(id) {
        return icons::Category::Folder;
    }
    let name = t.name(id);
    name.rsplit_once('.').map_or(icons::Category::Other, |(_, e)| icons::category_for_ext(&e.to_ascii_lowercase()))
}

fn count(n: u64) -> String {
    crate::bench_view::count(n)
}

impl Render for DiskUsageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let Some(t) = self.tree.clone() else {
            return self.render_scanning(&p).into_any_element();
        };
        let metric = self.metric;
        let cur = self.cur;
        let total = t.weight(cur, metric).max(1);

        // ---- header: up button, path, size, metric switch
        let mut crumbs = Vec::new();
        let mut c = cur;
        loop {
            crumbs.push(c);
            match t.parent(c) {
                Some(par) => c = par,
                None => break,
            }
        }
        crumbs.reverse();
        let root_name = {
            let n = rf_core::history::display_name(&self.root);
            if n.is_empty() { self.root.to_string_lossy().into_owned() } else { n }
        };
        let mut path_row = h_flex().gap_1().items_center().min_w_0().overflow_hidden();
        for (i, &c) in crumbs.iter().enumerate() {
            let label = if i == 0 { root_name.clone() } else { t.name(c).to_string() };
            let last = i + 1 == crumbs.len();
            if i > 0 {
                path_row = path_row.child(Icon::new(L::ChevronRight).size(px(12.)).text_color(p.text_tertiary));
            }
            path_row = path_row.child(
                div()
                    .id(("crumb", i))
                    .px_1p5()
                    .py_0p5()
                    .rounded(theme::RADIUS_SM)
                    .text_sm()
                    .whitespace_nowrap()
                    .when(last, |d| d.font_weight(FontWeight::SEMIBOLD).text_color(p.text))
                    .when(!last, |d| d.text_color(p.text_secondary).cursor_pointer().hover(|s| s.bg(p.hover)).on_click(cx.listener(move |v, _, _, cx| v.go(c, cx))))
                    .child(label),
            );
        }
        let can_up = t.parent(cur).is_some();
        let up_btn = div()
            .id("du-up")
            .size(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .when(can_up, |d| d.cursor_pointer().hover(|s| s.bg(p.hover)).on_click(cx.listener(|v, _, _, cx| v.up(cx))))
            .child(Icon::new(L::ArrowUp).size(px(16.)).text_color(if can_up { p.text } else { p.text_tertiary }));
        let seg = |id: &'static str, label: &'static str, m: Metric| {
            let on = metric == m;
            div()
                .id(id)
                .px_2()
                .py_0p5()
                .rounded(theme::RADIUS_SM)
                .text_xs()
                .cursor_pointer()
                .when(on, |d| d.bg(p.selection).text_color(p.text))
                .when(!on, |d| d.text_color(p.text_secondary).hover(|s| s.bg(p.hover)))
                .on_click(cx.listener(move |v, _, _, cx| v.set_metric(m, cx)))
                .child(label)
        };
        let tab = self.tab;
        let tab_seg = |id: &'static str, label: &'static str, which: Tab| {
            let on = tab == which;
            div()
                .id(id)
                .px_2()
                .py_0p5()
                .rounded(theme::RADIUS_SM)
                .text_xs()
                .cursor_pointer()
                .when(on, |d| d.bg(p.selection).text_color(p.text))
                .when(!on, |d| d.text_color(p.text_secondary).hover(|s| s.bg(p.hover)))
                .on_click(cx.listener(move |v, _, _, cx| v.set_tab(which, cx)))
                .child(label)
        };
        let mut tabs = h_flex()
            .gap_0p5()
            .p_0p5()
            .rounded(theme::RADIUS_SM)
            .bg(p.pressed)
            .child(tab_seg("t-usage", t!("Usage"), Tab::Usage));
        #[cfg(target_os = "linux")]
        {
            tabs = tabs
                .child(tab_seg("t-cats", "Categories", Tab::Categories))
                .child(tab_seg("t-apps", "Apps", Tab::Apps))
                .child(tab_seg("t-files", "Files", Tab::Files));
        }
        tabs = tabs.child(tab_seg("t-dupes", t!("Duplicates"), Tab::Duplicates));
        let summary = format!(
            "{} · {}",
            format::size(t.weight(cur, metric)),
            format!("{} {}", count(t.files(cur) as u64), t!("dosya"))
        );
        let rescan_btn = div()
            .id("du-rescan")
            .size(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .cursor_pointer()
            .hover(|s| s.bg(p.hover))
            .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new("Rescan").build(w, cx))
            .on_click(cx.listener(|v, _, _, cx| v.rescan(cx)))
            .child(Icon::new(L::RotateCw).size(px(15.)).text_color(p.text_secondary));
        let header = h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(tabs)
            .child(up_btn)
            .child(rescan_btn)
            .child(div().flex_1().min_w_0().child(path_row))
            .child(div().text_xs().text_color(p.text_secondary).whitespace_nowrap().child(summary))
            .when(tab == Tab::Usage, |d| d.child(
                h_flex()
                    .gap_0p5()
                    .p_0p5()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.pressed)
                    .child(seg("m-logical", t!("Boyut"), Metric::Logical))
                    .child(seg("m-disk", t!("Diskteki boyut"), Metric::OnDisk)),
            ));
        // the Duplicates tab: the same header (its path is the folder searched), the tab's own view below
        if tab == Tab::Duplicates
            && let Some(d) = self.dupes.clone()
        {
            return v_flex()
                .size_full()
                .on_mouse_down(MouseButton::Navigate(NavigationDirection::Back), cx.listener(|v, _: &MouseDownEvent, _, cx| v.back(cx)))
                .on_mouse_down(MouseButton::Navigate(NavigationDirection::Forward), cx.listener(|v, _: &MouseDownEvent, _, cx| v.forward(cx)))
                .child(header)
                .child(div().flex_1().min_h_0().child(d))
                .into_any_element();
        }

        #[cfg(target_os = "linux")]
        if tab == Tab::Categories {
            return self.render_categories_tab(header, &p, cx).into_any_element();
        }
        #[cfg(target_os = "linux")]
        if tab == Tab::Apps {
            return self.render_apps_tab(header, &p, cx).into_any_element();
        }
        #[cfg(target_os = "linux")]
        if tab == Tab::Files {
            return self.render_files_tab(header, &p, cx).into_any_element();
        }

        #[cfg(target_os = "linux")]
        let category_strip: Option<AnyElement> = {
            let total_w = total;
            self.ensure_analysis().map(|a| render_category_strip(&a.categories, total_w, &p, cx))
        };
        #[cfg(not(target_os = "linux"))]
        let category_strip: Option<AnyElement> = None;

        // ---- list
        let mut list = v_flex().id("du-list").flex_1().min_h_0().overflow_y_scroll().p_1();
        for (i, &id) in self.kids.iter().take(LIST_MAX).enumerate() {
            let w = t.weight(id, metric);
            let frac = w as f32 / total as f32;
            let cat = category_of(&t, id);
            let is_dir = t.is_dir(id);
            let sel = self.selected == Some(id);
            let hov = self.hover == Some(id);
            list = list.child(
                h_flex()
                    .id(("du-row", i))
                    .relative()
                    .h(theme::ROW_H)
                    .px_2()
                    .gap_2()
                    .items_center()
                    .flex_shrink_0()
                    .rounded(theme::RADIUS_SM)
                    .text_sm()
                    .cursor_pointer()
                    .when(sel, |d| d.bg(p.selection).child(theme::selection_pill(&p)))
                    .when(!sel && hov, |d| d.bg(p.hover))
                    .on_hover(cx.listener(move |v, on: &bool, _, cx| {
                        let want = on.then_some(id);
                        if *on && v.hover != want || !*on && v.hover == Some(id) {
                            v.hover = want;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |v, ev: &ClickEvent, _, cx| v.activate(id, ev.click_count(), cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |v, _, window, cx| v.context_menu(id, window, cx)))
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |v, _, _, cx| v.open_in_new_tab(id, cx)))
                    .child(Icon::new(icons::icon_for(cat)).size(px(16.)).text_color(theme::kind_color(cat, p.dark)))
                    .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(t.name(id).to_string()))
                    .child(div().w(px(76.)).flex_shrink_0().text_right().text_color(p.text_secondary).child(format::size(w)))
                    .child(
                        div()
                            .w(px(64.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().h(px(4.)).flex_1().rounded_full().bg(p.pressed).child(div().h_full().rounded_full().bg(p.accent).w(relative(frac.clamp(0.0, 1.0)))))
                            .child(div().w(px(34.)).text_xs().text_right().text_color(p.text_tertiary).child(crate::i18n::pct(frac * 100.))),
                    )
                    .child(div().w(px(54.)).flex_shrink_0().text_xs().text_right().text_color(p.text_tertiary).when(is_dir, |d| d.child(count(t.files(id) as u64)))),
            );
        }
        let hidden = self.kids.len().saturating_sub(LIST_MAX);
        if hidden > 0 {
            list = list.child(div().px_2().py_1().text_xs().text_color(p.text_tertiary).child(format!("+{} {}", count(hidden as u64), t!("öğe daha"))));
        }
        if self.kids.is_empty() {
            list = list.child(div().p_4().text_sm().text_color(p.text_tertiary).child(t!("Bu klasör boş")));
        }

        // ---- treemap
        let (aw, ah) = (f32::from(self.area.width), f32::from(self.area.height));
        let hover = self.hover;
        let selected = self.selected;
        let dark = p.dark;
        let folder_bg = if dark { hsla(0., 0., 1., 0.07) } else { hsla(0., 0., 0., 0.06) };
        let folder_head = if dark { hsla(0., 0., 1., 0.12) } else { hsla(0., 0., 0., 0.10) };
        let cells: Vec<(u32, Rect, bool, bool)> = self.layout(aw, ah).iter().map(|c| (c.id, c.rect, c.head, c.nested)).collect();
        let mut map = div().relative().size_full().overflow_hidden();
        // a folder's label is measured as it is drawn, to tell how much of "name  size  share" fits (issue 1217)
        let xs = px(f32::from(window.rem_size()) * 0.75);
        let style = window.text_style();
        let measure = |s: &str| f32::from(window.text_system().layout_line(s, xs, &[style.to_run(s.len())], None).width);
        for (i, &(id, r, head, nested)) in cells.iter().enumerate() {
            let is_dir = t.is_dir(id);
            let cat = category_of(&t, id);
            let lit = hover == Some(id) || selected == Some(id);
            let base = if is_dir {
                if head { folder_head } else { folder_bg }
            } else {
                let mut c = theme::kind_color(cat, dark);
                c.a = if lit { 1.0 } else { 0.82 };
                c
            };
            let mut cell = div()
                .id(("du-cell", i))
                .absolute()
                .left(px(r.x))
                .top(px(r.y))
                .w(px(r.w))
                .h(px(r.h))
                .rounded(px(if r.w > 14. && r.h > 14. { 4. } else { 1.5 }))
                .overflow_hidden()
                .bg(base)
                // every tile has its 1 px border, clear when it shows none: one added only under the pointer moved the text by a pixel
                // (a Discord report)
                .when(!head, |d| {
                    d.border_1().border_color(if lit {
                        p.text_secondary
                    } else if is_dir && !nested {
                        p.border
                    } else {
                        gpui_kit::transparent_black()
                    })
                })
                .cursor_pointer()
                .on_hover(cx.listener(move |v, on: &bool, _, cx| {
                    let want = on.then_some(id);
                    if *on && v.hover != want || !*on && v.hover == Some(id) {
                        v.hover = want;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |v, ev: &ClickEvent, _, cx| v.activate(id, ev.click_count(), cx)))
                .on_mouse_down(MouseButton::Right, cx.listener(move |v, _, window, cx| v.context_menu(id, window, cx)))
                .on_mouse_down(MouseButton::Middle, cx.listener(move |v, _, _, cx| v.open_in_new_tab(id, cx)));
            // a folder's body sits behind its children: only its strip and the empty part take
            // clicks, which is the same folder either way
            let label_color = if is_dir { p.text } else { gpui::white() };
            let weight = t.weight(id, metric);
            let share = t.parent(id).map(|up| t.weight(up, metric)).and_then(|whole| share_text(weight, whole));
            // a folder shows its size and share after its name as far as they fit, the share first to go (issue 1217); the strip is
            // semibold, measured in the regular weight, hence the slack
            let fits = |room: f32| {
                let (name, size) = (measure(t.name(id)), measure(&format::size(weight)));
                label_parts(name + 4., size, share.as_deref().map_or(f32::INFINITY, measure), 6., room)
            };
            if head {
                let (_, with_share) = fits(r.w - 12.);
                cell = cell.px_1p5().flex().items_center().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(label_color).whitespace_nowrap().child(div().min_w_0().overflow_hidden().text_ellipsis().child(t.name(id).to_string()))
                    // (the size keeps its room: in a narrow column it was the part cut off, issue 1217)
                    .child(div().flex_shrink_0().ml_1p5().child(format::size(weight)))
                    .when_some(share.clone().filter(|_| with_share), |d, s| d.child(div().flex_shrink_0().ml_1p5().opacity(0.7).child(s)));
            } else if !is_dir && r.w > 44. && r.h > 20. {
                // the size first and the name under it when there is room: a small tile showed a cut name and no size (issue 1217)
                let two = r.h > 36.;
                cell = cell
                    .p_1()
                    .text_xs()
                    .text_color(label_color)
                    .child(div().overflow_hidden().whitespace_nowrap().child(format::size(t.weight(id, metric))))
                    .when(two, |d| d.child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().opacity(0.85).child(t.name(id).to_string())));
            } else if is_dir && !head && !cells.iter().any(|&(i2, _, h2, _)| h2 && i2 == id) && r.w > 44. && r.h > 20. {
                // a folder without room for its children (or one inside another folder): its name, and its size and share when they fit
                // (issue 1217: a 40 px high folder read just "z")
                let (with_size, with_share) = fits(r.w - 10.);
                cell = cell
                    .p_1()
                    .flex()
                    .items_start()
                    .text_xs()
                    .text_color(label_color)
                    .whitespace_nowrap()
                    .child(div().min_w_0().overflow_hidden().text_ellipsis().child(t.name(id).to_string()))
                    .when(with_size, |d| d.child(div().flex_shrink_0().ml_1p5().child(format::size(weight))))
                    .when_some(share.clone().filter(|_| with_share), |d, s| d.child(div().flex_shrink_0().ml_1p5().opacity(0.7).child(s)));
            }
            // every tile tells its name, size and share of its folder under the pointer, however small it is (issue 1217)
            let tip = match share {
                Some(share) => format!("{}\n{}  ·  {share}", t.name(id), format::size(weight)),
                None => format!("{}\n{}", t.name(id), format::size(weight)),
            };
            cell = cell.tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(w, cx));
            map = map.child(cell);
        }
        let this = cx.entity();
        let probe = canvas(
            move |bounds, window, cx| {
                let changed = this.update(cx, |v, cx| {
                    let ch = v.area != bounds.size;
                    if ch {
                        v.area = bounds.size;
                        cx.notify();
                    }
                    ch
                });
                if changed {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();

        // ---- footer: what is under the pointer
        let focus = hover.or(selected).unwrap_or(cur);
        let foot = {
            let path = t.path(focus);
            let mut s = format!("{}  ·  {}", path.to_string_lossy(), format::size(t.weight(focus, metric)));
            if t.is_dir(focus) {
                s.push_str(&format!("  ·  {}", format!("{} {}", count(t.files(focus) as u64), t!("dosya"))));
            }
            if t.skipped() > 0 && focus == 0 {
                s.push_str(&format!("  ·  {} {}", t.skipped(), t!("klasör okunamadı")));
            }
            s
        };

        v_flex()
            .size_full()
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Back), cx.listener(|v, _: &MouseDownEvent, _, cx| v.back(cx)))
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Forward), cx.listener(|v, _: &MouseDownEvent, _, cx| v.forward(cx)))
            .child(header)
            .children(category_strip)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(v_flex().w(px(430.)).flex_shrink_0().h_full().border_r_1().border_color(p.divider).child(list))
                    .child(div().relative().flex_1().min_w_0().h_full().p_2().child(div().relative().size_full().child(probe).child(map))),
            )
            .child(
                div()
                    .px_3()
                    .py_1p5()
                    .border_t_1()
                    .border_color(p.divider)
                    .text_xs()
                    .text_color(p.text_secondary)
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(foot),
            )
            .into_any_element()
    }
}

impl DiskUsageView {
    fn render_scanning(&self, p: &Palette) -> impl IntoElement {
        let (entries, bytes) = self.progress;
        let secs = self.started.elapsed().as_secs();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(Icon::new(L::ChartPie).size(px(40.)).text_color(p.accent))
            .child(div().text_color(p.text).child(t!("Disk kullanımı hesaplanıyor…")))
            .child(div().text_sm().text_color(p.text_secondary).child(format!("{} {} · {} · {} s", count(entries), t!("öğe"), format::size(bytes), secs)))
            .child(div().text_xs().text_color(p.text_tertiary).child(t!("Sekmeyi kapatmak taramayı durdurur")))
    }

    #[cfg(target_os = "linux")]
    fn render_categories_tab(&mut self, header: impl IntoElement, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = self.ensure_analysis();
        let t = self.tree.as_ref().expect("tree").clone();
        let cur = self.cur;
        let metric = self.metric;
        let total = t.weight(cur, metric).max(1);
        let cats = self.analysis.as_ref().map(|(_, a)| a.categories.clone()).unwrap_or_default();
        let active = self.selected_cat.or_else(|| cats.first().map(|c| c.category));
        let active_total = active.and_then(|ac| cats.iter().find(|c| c.category == ac)).map(|c| c.bytes.max(1)).unwrap_or(1);
        let files = active
            .and_then(|ac| self.analysis.as_ref().and_then(|(_, a)| a.top_by_cat.get(&ac).cloned()))
            .unwrap_or_default();
        let cur_path = t.path(cur);

        let mut left = v_flex().id("du-cat-list").flex_1().min_h_0().overflow_y_scroll().p_2().gap_1();
        for (i, stat) in cats.iter().enumerate() {
            let (label, icon) = usage_cat_meta(stat.category);
            let color = usage_cat_color(stat.category, p.dark);
            let frac = stat.bytes as f32 / total as f32;
            let sel = active == Some(stat.category);
            let cat = stat.category;
            left = left.child(
                h_flex()
                    .id(("du-cat-row", i))
                    .px_2p5()
                    .py_2()
                    .gap_2p5()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .when(sel, |d| d.bg(p.selection))
                    .when(!sel, |d| d.hover(|s| s.bg(p.hover)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.selected_cat = Some(cat);
                        cx.notify();
                    }))
                    .child(div().size(px(10.)).flex_shrink_0().rounded_full().bg(color))
                    .child(Icon::new(icon).size(px(16.)).flex_shrink_0().text_color(color))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(if sel { FontWeight::SEMIBOLD } else { FontWeight::NORMAL }).child(label))
                                    .child(div().text_sm().text_color(p.text_secondary).whitespace_nowrap().child(format::size(stat.bytes))),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(div().h(px(4.)).flex_1().rounded_full().bg(p.pressed).child(div().h_full().rounded_full().bg(color).w(relative(frac.clamp(0.0, 1.0)))))
                                    .child(div().w(px(38.)).text_xs().text_right().text_color(p.text_tertiary).child(crate::i18n::pct(frac * 100.)))
                                    .child(div().w(px(64.)).text_xs().text_right().text_color(p.text_tertiary).child(format!("{} files", count(stat.files)))),
                            ),
                    ),
            );
        }

        let right_title = active.map(|c| format!("Largest {} files", usage_cat_meta(c).0)).unwrap_or_else(|| "Files".into());
        let mut right = v_flex().id("du-cat-files").flex_1().min_h_0().overflow_y_scroll().p_2().gap_0p5();
        for (i, &(id, bytes, cat)) in files.iter().enumerate() {
            let full = t.path(id);
            let rel = full.strip_prefix(&cur_path).map(|r| r.to_string_lossy().into_owned()).unwrap_or_else(|_| full.to_string_lossy().into_owned());
            let frac = bytes as f32 / active_total as f32;
            let color = usage_cat_color(cat, p.dark);
            right = right.child(
                h_flex()
                    .id(("du-cat-file", i))
                    .h(px(34.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .flex_shrink_0()
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .on_click(cx.listener(move |v, ev: &ClickEvent, _, cx| v.activate(id, ev.click_count(), cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |v, _, window, cx| v.context_menu(id, window, cx)))
                    .child(Icon::new(usage_cat_meta(cat).1).size(px(15.)).flex_shrink_0().text_color(color))
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(rel))
                    .child(div().w(px(80.)).flex_shrink_0().text_right().text_sm().text_color(p.text_secondary).child(format::size(bytes)))
                    .child(div().w(px(46.)).flex_shrink_0().text_right().text_xs().text_color(p.text_tertiary).child(crate::i18n::pct(frac * 100.))),
            );
        }
        if files.is_empty() {
            right = right.child(div().p_4().text_sm().text_color(p.text_tertiary).child("No files in this category."));
        }

        v_flex()
            .size_full()
            .child(header)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .w(px(390.))
                            .flex_shrink_0()
                            .h_full()
                            .border_r_1()
                            .border_color(p.divider)
                            .child(div().px_3().py_2().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(p.text_secondary).border_b_1().border_color(p.divider).child("Storage by category"))
                            .child(left),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(div().px_3().py_2().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(p.text_secondary).border_b_1().border_color(p.divider).child(right_title))
                            .child(right),
                    ),
            )
    }

    #[cfg(target_os = "linux")]
    fn render_apps_tab(&mut self, header: impl IntoElement, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_pacman_loaded(cx);
        let _ = self.ensure_analysis();
        let src = self.apps_source;
        let t = self.tree.as_ref().expect("tree").clone();
        let total_folder = t.weight(self.cur, self.metric).max(1);
        let apps = self.analysis.as_ref().map(|(_, a)| a.apps.clone()).unwrap_or_default();
        let pkgs = self.pacman.clone();

        let switch_btn = |id: &'static str, label: &'static str, which: AppsSource| {
            let on = src == which;
            div()
                .id(id)
                .px_2p5()
                .py_1()
                .rounded(theme::RADIUS_SM)
                .text_xs()
                .cursor_pointer()
                .when(on, |d| d.bg(p.selection).text_color(p.text).font_weight(FontWeight::SEMIBOLD))
                .when(!on, |d| d.text_color(p.text_secondary).hover(|s| s.bg(p.hover)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.apps_source = which;
                    cx.notify();
                }))
                .child(label)
        };

        let subbar = h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(
                h_flex()
                    .gap_0p5()
                    .p_0p5()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.pressed)
                    .child(switch_btn("du-apps-folder", "App data & caches in folder", AppsSource::InFolder))
                    .child(switch_btn("du-apps-pacman", "Installed packages (pacman)", AppsSource::Packages)),
            )
            .child(div().flex_1())
            .child(div().text_xs().text_color(p.text_tertiary).child(match src {
                AppsSource::InFolder => format!("{} apps detected in this folder", apps.len()),
                AppsSource::Packages => match &pkgs {
                    Some(list) => {
                        let sum: u64 = list.iter().map(|pk| pk.size).sum();
                        format!("{} packages · {} total", list.len(), format::size(sum))
                    }
                    None => "Reading /var/lib/pacman/local…".into(),
                },
            }));

        let mut list = v_flex().id("du-apps-list").flex_1().min_h_0().overflow_y_scroll().p_2().gap_1();
        match src {
            AppsSource::InFolder => {
                if apps.is_empty() {
                    list = list.child(div().p_4().text_sm().text_color(p.text_tertiary).child("No app data or install folders found inside this path. Switch to Installed packages (pacman) to inspect installed system apps."));
                } else {
                    let apps_total = apps.iter().map(|a| a.bytes).sum::<u64>().max(1);
                    for (i, app) in apps.iter().enumerate() {
                        let frac = app.bytes as f32 / apps_total as f32;
                        let folder_pct = crate::i18n::pct(app.bytes as f32 * 100. / total_folder as f32);
                        let mut parts = Vec::new();
                        if app.install_bytes > 0 { parts.push(format!("Install: {}", format::size(app.install_bytes))); }
                        if app.data_bytes > 0 { parts.push(format!("Data: {}", format::size(app.data_bytes))); }
                        if app.config_bytes > 0 { parts.push(format!("Config: {}", format::size(app.config_bytes))); }
                        if app.cache_bytes > 0 { parts.push(format!("Cache: {}", format::size(app.cache_bytes))); }
                        let detail = if parts.is_empty() {
                            format!("{} files", count(app.files))
                        } else {
                            format!("{} · {} files", parts.join(" · "), count(app.files))
                        };
                        let primary_path = app.primary_path.clone();
                        let menu_path = app.primary_path.clone();
                        list = list.child(
                            h_flex()
                                .id(("du-app-row", i))
                                .px_3()
                                .py_2()
                                .gap_3()
                                .items_center()
                                .rounded(theme::RADIUS_SM)
                                .cursor_pointer()
                                .hover(|s| s.bg(p.hover))
                                .on_click(cx.listener(move |_, ev: &ClickEvent, _, cx| {
                                    if ev.click_count() >= 2 {
                                        cx.emit(DiskEvent::OpenInNewTab(primary_path.clone()));
                                    }
                                }))
                                .on_mouse_down(MouseButton::Right, cx.listener(move |v, _, window, cx| {
                                    v.context_menu_path(menu_path.clone(), true, window, cx);
                                }))
                                .child(Icon::new(L::AppWindow).size(px(18.)).flex_shrink_0().text_color(usage_cat_color(UsageCategory::Apps, p.dark)))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(FontWeight::MEDIUM).child(app.name.clone()))
                                                .child(div().text_sm().text_color(p.text).whitespace_nowrap().child(format::size(app.bytes)))
                                                .child(div().w(px(48.)).text_xs().text_right().text_color(p.text_tertiary).child(folder_pct)),
                                        )
                                        .child(div().text_xs().text_color(p.text_tertiary).truncate().child(detail))
                                        .child(div().h(px(4.)).w_full().rounded_full().bg(p.pressed).child(div().h_full().rounded_full().bg(p.accent).w(relative(frac.clamp(0.0, 1.0))))),
                                ),
                        );
                    }
                }
            }
            AppsSource::Packages => match &pkgs {
                None => {
                    list = list.child(div().p_4().text_sm().text_color(p.text_secondary).child("Loading installed packages…"));
                }
                Some(pkg_list) if pkg_list.is_empty() => {
                    list = list.child(div().p_4().text_sm().text_color(p.text_tertiary).child("No pacman package database found at /var/lib/pacman/local."));
                }
                Some(pkg_list) => {
                    let max_sz = pkg_list.first().map(|pk| pk.size).unwrap_or(1).max(1);
                    for (i, pk) in pkg_list.iter().take(400).enumerate() {
                        let frac = pk.size as f32 / max_sz as f32;
                        list = list.child(
                            h_flex()
                                .id(("du-pkg-row", i))
                                .px_3()
                                .py_1p5()
                                .gap_3()
                                .items_center()
                                .rounded(theme::RADIUS_SM)
                                .hover(|s| s.bg(p.hover))
                                .child(Icon::new(L::Package).size(px(16.)).flex_shrink_0().text_color(p.accent))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(pk.name.clone()))
                                                .child(div().text_xs().text_color(p.text_tertiary).child(pk.version.clone()))
                                                .child(div().flex_1())
                                                .child(div().text_sm().text_color(p.text_secondary).whitespace_nowrap().child(format::size(pk.size))),
                                        )
                                        .when(!pk.desc.is_empty(), |d| d.child(div().text_xs().text_color(p.text_tertiary).truncate().child(pk.desc.clone())))
                                        .child(div().h(px(3.)).w_full().rounded_full().bg(p.pressed).child(div().h_full().rounded_full().bg(usage_cat_color(UsageCategory::Apps, p.dark)).w(relative(frac.clamp(0.0, 1.0))))),
                                ),
                        );
                    }
                }
            },
        }

        v_flex().size_full().child(header).child(subbar).child(list)
    }

    #[cfg(target_os = "linux")]
    fn render_files_tab(&mut self, header: impl IntoElement, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = self.ensure_analysis();
        let t = self.tree.as_ref().expect("tree").clone();
        let total = t.weight(self.cur, self.metric).max(1);
        let cur_path = t.path(self.cur);
        let files = self.analysis.as_ref().map(|(_, a)| a.top_all.clone()).unwrap_or_default();

        let mut list = v_flex().id("du-top-files").flex_1().min_h_0().overflow_y_scroll().p_2().gap_0p5();
        for (i, &(id, bytes, cat)) in files.iter().enumerate() {
            let full = t.path(id);
            let rel = full.strip_prefix(&cur_path).map(|r| r.to_string_lossy().into_owned()).unwrap_or_else(|_| full.to_string_lossy().into_owned());
            let (cat_label, icon) = usage_cat_meta(cat);
            let color = usage_cat_color(cat, p.dark);
            let frac = bytes as f32 / total as f32;
            list = list.child(
                h_flex()
                    .id(("du-top-row", i))
                    .h(px(34.))
                    .px_2p5()
                    .gap_2p5()
                    .items_center()
                    .flex_shrink_0()
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .on_click(cx.listener(move |v, ev: &ClickEvent, _, cx| v.activate(id, ev.click_count(), cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |v, _, window, cx| v.context_menu(id, window, cx)))
                    .child(Icon::new(icon).size(px(16.)).flex_shrink_0().text_color(color))
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(rel))
                    .child(div().px_1p5().py_0p5().rounded(theme::RADIUS_SM).text_xs().text_color(color).bg(color.opacity(0.14)).whitespace_nowrap().child(cat_label))
                    .child(div().w(px(82.)).flex_shrink_0().text_right().text_sm().text_color(p.text_secondary).child(format::size(bytes)))
                    .child(div().w(px(46.)).flex_shrink_0().text_right().text_xs().text_color(p.text_tertiary).child(crate::i18n::pct(frac * 100.))),
            );
        }
        if files.is_empty() {
            list = list.child(div().p_4().text_sm().text_color(p.text_tertiary).child(t!("Bu klasör boş")));
        }

        v_flex()
            .size_full()
            .child(header)
            .child(div().px_3().py_2().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(p.text_secondary).border_b_1().border_color(p.divider).child(format!("Top {} largest files under {}", files.len(), cur_path.display())))
            .child(list)
    }
}

#[cfg(target_os = "linux")]
fn usage_cat_meta(cat: UsageCategory) -> (&'static str, L) {
    match cat {
        UsageCategory::Videos => ("Videos", L::FileVideoCamera),
        UsageCategory::Images => ("Images", L::FileImage),
        UsageCategory::Audio => ("Audio", L::FileMusic),
        UsageCategory::Documents => ("Documents", L::FileText),
        UsageCategory::Archives => ("Archives", L::FileArchive),
        UsageCategory::Code => ("Code", L::FileCode),
        UsageCategory::Apps => ("Apps", L::AppWindow),
        UsageCategory::AppData => ("App Data & Caches", L::Database),
        UsageCategory::Other => ("Other", L::File),
    }
}

#[cfg(target_os = "linux")]
fn usage_cat_color(cat: UsageCategory, dark: bool) -> Hsla {
    let l = if dark { 0.62 } else { 0.45 };
    match cat {
        UsageCategory::Videos => hsla(0.76, 0.65, l, 1.0),
        UsageCategory::Images => hsla(0.54, 0.72, l, 1.0),
        UsageCategory::Audio => hsla(0.90, 0.68, l, 1.0),
        UsageCategory::Documents => hsla(0.59, 0.74, l, 1.0),
        UsageCategory::Archives => hsla(0.08, 0.78, l, 1.0),
        UsageCategory::Code => hsla(0.39, 0.62, l, 1.0),
        UsageCategory::Apps => hsla(0.01, 0.72, l, 1.0),
        UsageCategory::AppData => hsla(0.13, 0.75, l, 1.0),
        UsageCategory::Other => hsla(0.60, 0.08, if dark { 0.60 } else { 0.48 }, 1.0),
    }
}

#[cfg(target_os = "linux")]
fn render_category_strip(stats: &[CategoryStat], total: u64, p: &Palette, cx: &mut Context<DiskUsageView>) -> AnyElement {
    let total = total.max(1);
    let mut bar = h_flex().w_full().h(px(8.)).rounded_full().overflow_hidden().bg(p.pressed);
    for s in stats {
        let frac = s.bytes as f32 / total as f32;
        if frac > 0.004 {
            bar = bar.child(div().h_full().w(relative(frac)).bg(usage_cat_color(s.category, p.dark)));
        }
    }
    let mut legend = h_flex().flex_wrap().gap_x_3().gap_y_1().items_center();
    for (i, s) in stats.iter().take(9).enumerate() {
        let cat = s.category;
        let (label, _) = usage_cat_meta(cat);
        let color = usage_cat_color(cat, p.dark);
        legend = legend.child(
            h_flex()
                .id(("du-strip-cat", i))
                .gap_1p5()
                .items_center()
                .cursor_pointer()
                .rounded(theme::RADIUS_SM)
                .px_1()
                .hover(|st| st.bg(p.hover))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.selected_cat = Some(cat);
                    v.set_tab(Tab::Categories, cx);
                }))
                .child(div().size(px(8.)).rounded_full().bg(color))
                .child(div().text_xs().text_color(p.text).child(label))
                .child(div().text_xs().text_color(p.text_tertiary).child(format::size(s.bytes))),
        );
    }
    v_flex()
        .px_3()
        .py_2()
        .gap_1p5()
        .border_b_1()
        .border_color(p.divider)
        .child(bar)
        .child(legend)
        .into_any_element()
}

/// Destination folders for Copy to… / Move to… in Disk Usage (user pins + standard folders).
fn transfer_destinations(source: &std::path::Path, is_dir: bool, cx: &App) -> Vec<(String, PathBuf)> {
    let mut raw = Vec::new();
    if let Some(pins) = cx.global::<crate::settings::Settings>().pinned.as_ref() {
        raw.extend(pins.iter().cloned());
    }
    for d in [dirs::home_dir(), dirs::download_dir(), dirs::document_dir(), dirs::picture_dir(), dirs::video_dir(), dirs::audio_dir()] {
        if let Some(p) = d {
            raw.push(p);
        }
    }
    let parent = source.parent();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for dest in raw {
        if !dest.is_dir() || parent == Some(dest.as_path()) || (is_dir && dest.starts_with(source)) {
            continue;
        }
        if seen.insert(dest.clone()) {
            let label = rf_core::history::display_name(&dest);
            let label = if label.is_empty() { dest.to_string_lossy().into_owned() } else { label };
            out.push((label, dest));
        }
    }
    out.truncate(12);
    out
}

fn build_transfer_submenu(
    me: WeakEntity<DiskUsageView>,
    source: PathBuf,
    is_dir: bool,
    kind: crate::platform::fileops::Transfer,
    targets: &[(String, PathBuf)],
) -> Vec<Item> {
    use crate::platform::fileops::Transfer;
    let verb = if kind == Transfer::Move { "Move" } else { "Copy" };
    let default_dest = source.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let mut rows = Vec::new();
    {
        let src = source.clone();
        let me = me.clone();
        rows.push(Item::action("Choose folder…", MenuIcon::Lucide(L::FolderOpen), move |window, cx| {
            use crate::prompt::{Button, Kind};
            let src_go = src.clone();
            let me_go = me.clone();
            let title = format!("{verb} \"{}\" to…", rf_core::history::display_name(&src));
            let go = Button::new(verb, Kind::Primary, move |text, _, cx| {
                let raw = text.unwrap_or_default().trim().to_string();
                let dest = PathBuf::from(&raw);
                if raw.is_empty() || !dest.is_dir() {
                    return Err("Enter an existing destination folder path".into());
                }
                if is_dir && dest.starts_with(&src_go) {
                    return Err("Cannot copy or move a folder into itself".into());
                }
                let me_done = me_go.clone();
                crate::status_center::transfer_then(cx, kind, vec![src_go.clone()], dest, move |_, cx| {
                    if kind == Transfer::Move {
                        let _ = me_done.update(cx, |v, cx| v.rescan(cx));
                    }
                });
                Ok(())
            });
            let cancel = Button::new(t!("İptal"), Kind::Normal, |_, _, _| Ok(()));
            crate::prompt::show(
                title,
                Some("Enter destination folder path.".into()),
                Some((default_dest.clone(), "/path/to/folder".into())),
                vec![go, cancel],
                window,
                cx,
            );
        }));
    }
    if !targets.is_empty() {
        rows.push(Item::Separator);
        let folder_icon = MenuIcon::Tinted(L::Folder, theme::kind_color(icons::Category::Folder, true));
        for (label, dest) in targets {
            let src = source.clone();
            let dest = dest.clone();
            let me = me.clone();
            rows.push(Item::action(label.clone(), folder_icon.clone(), move |_, cx| {
                let me = me.clone();
                crate::status_center::transfer_then(cx, kind, vec![src.clone()], dest.clone(), move |_, cx| {
                    if kind == Transfer::Move {
                        let _ = me.update(cx, |v, cx| v.rescan(cx));
                    }
                });
            }));
        }
    }
    rows
}

/// Which of a folder label's size and share fit in `room` px after its name (widths in px, `gap` before each): the size when the
/// name and it fit, the share only when all three do; a label too short for the size keeps just the name (issue 1217). Pure.
fn label_parts(name: f32, size: f32, share: f32, gap: f32, room: f32) -> (bool, bool) {
    let with_size = name + gap + size;
    let size_fits = with_size <= room;
    (size_fits, size_fits && with_size + gap + share <= room)
}

/// The share `part` has of `whole`, for a tile's tooltip: whole percents written as the list beside writes them (`i18n::pct`), and
/// "<1%" for a sliver that would read 0%.
fn share_text(part: u64, whole: u64) -> Option<String> {
    if whole == 0 {
        return None;
    }
    let pct = part as f64 * 100.0 / whole as f64;
    Some(if part > 0 && pct < 1.0 { format!("<{}", crate::i18n::pct(1.0)) } else { crate::i18n::pct(pct.round() as f32) })
}

#[cfg(test)]
mod share_tests {
    #[test]
    fn a_tile_share_is_in_whole_percents_and_a_sliver_is_not_zero() {
        use super::share_text;
        use crate::i18n::pct;
        assert_eq!(share_text(9, 100), Some(pct(9.0)));
        assert_eq!(share_text(1, 1000), Some(format!("<{}", pct(1.0))));
        assert_eq!(share_text(0, 1000), Some(pct(0.0)));
        assert_eq!(share_text(5, 5), Some(pct(100.0)));
        assert_eq!(share_text(994, 1000), Some(pct(99.0)), "rounded, not cut");
        assert_eq!(share_text(5, 0), None);
    }

    #[test]
    fn a_folder_label_drops_the_share_then_the_size_and_keeps_the_name() {
        use super::label_parts;
        // name 20, size 40, share 20, gaps 6: name+size needs 66, all three 92
        assert_eq!(label_parts(20., 40., 20., 6., 200.), (true, true));
        assert_eq!(label_parts(20., 40., 20., 6., 92.), (true, true), "exactly enough");
        assert_eq!(label_parts(20., 40., 20., 6., 91.), (true, false));
        assert_eq!(label_parts(20., 40., 20., 6., 66.), (true, false));
        assert_eq!(label_parts(20., 40., 20., 6., 65.), (false, false), "too short for both keeps the name");
        assert_eq!(label_parts(20., 40., f32::INFINITY, 6., 1000.), (true, false), "no share to show");
    }
}
