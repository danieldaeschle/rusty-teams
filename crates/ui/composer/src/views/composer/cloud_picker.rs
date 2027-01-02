use app_ui_kit::key_stops::StopScroll;
use app_ui_kit::list_cursor::{
    ListCursor, ListKey, ListMarks, RING_WIDTH, TabStop as _, with_mouse_press,
};
use app_ui_kit::spoken::{SpokenControl as _, counted, joined, read_heading, read_news, read_text};
use chrono::{DateTime, Utc};
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{CloudFile, DriveEntry, DriveFolder, QuickSite};

use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::runtime;
use crate::theme::{self, ElevatedSurface as _};
use crate::views::drive_entry::{entry_badge, modified_text};
use crate::views::widgets::symbol;
use crate::window_corners::WindowCorners as _;

pub const CLOUD_PICKER_TAG: &str = "composer/cloud-picker";
const CLOUD_CURSOR_TAG: &str = "composer/cloud-picker/cursor";
const PANEL_WIDTH: f32 = 1052.;
const PANEL_HEIGHT: f32 = 742.;
const PANEL_MARGIN: f32 = 32.;
const NAV_WIDTH: f32 = 210.;
const NAV_ROW_HEIGHT: f32 = 32.;
const ROW_HEIGHT: f32 = 48.;
const WHEN_WIDTH: f32 = 150.;
const WHO_WIDTH: f32 = 170.;
const CHECK_WIDTH: f32 = 32.;
const PADDING: f32 = 24.;
const NAV_PADDING: f32 = 10.;
const BACKDROP_OPACITY: f32 = 0.55;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Home,
    MyFiles,
    Shared,
    Site(usize),
}

impl Place {
    fn columns(self) -> [String; 3] {
        let keys = match self {
            Place::Home => ["col_name", "col_opened", "col_owner"],
            Place::Shared => ["col_name", "col_shared_date", "col_shared_by"],
            Place::MyFiles | Place::Site(_) => ["col_name", "col_modified", "col_modified_by"],
        };
        keys.map(|key| tr(&format!("composer.cloud.{key}")))
    }
}

struct Crumb {
    name: String,
    folder: DriveFolder,
}

enum Rows {
    Loading,
    Failed,
    Ready(Vec<DriveEntry>),
}

pub enum CloudPickerEvent {
    Attach(Vec<CloudFile>),
    Close,
}

pub struct CloudPicker {
    app: Entity<AppState>,
    place: Place,
    sites: Vec<QuickSite>,
    crumbs: Vec<Crumb>,
    rows: Rows,
    selected: Vec<DriveEntry>,
    generation: u64,
    focus_handle: FocusHandle,
    crumbs_focus: FocusHandle,
    cursor: ListCursor,
    scroll: ScrollHandle,
    sites_scroll: StopScroll,
}

impl EventEmitter<CloudPickerEvent> for CloudPicker {}

impl Focusable for CloudPicker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn recent_row((file, owner): (CloudFile, Option<String>)) -> Option<DriveEntry> {
    Some(DriveEntry {
        drive_id: file.drive_id?,
        id: file.item_id?,
        name: file.name,
        web_url: file.web_url,
        size: file.size,
        modified_at: file.last_opened,
        modified_by: owner,
        child_count: None,
        download_url: None,
        parent_item_id: None,
        e_tag: None,
        folder_color: None,
    })
}

const DEMO_ROOT: &str = "demo-root";
const DEMO_FOLDER: &str = "demo-projects";

fn demo_entry(id: &str, name: &str, hours_ago: i64, child_count: Option<u64>) -> DriveEntry {
    DriveEntry {
        drive_id: "demo-drive".into(),
        id: id.into(),
        name: name.into(),
        web_url: format!("https://example.com/demo/{id}"),
        size: 20_000,
        modified_at: Some(Utc::now() - chrono::Duration::hours(hours_ago)),
        modified_by: Some("Megan Bowen".into()),
        child_count,
        download_url: None,
        parent_item_id: None,
        e_tag: None,
        folder_color: None,
    }
}

fn demo_rows() -> Vec<DriveEntry> {
    vec![
        demo_entry("demo-0", "Q4 planning.pptx", 1, None),
        demo_entry("demo-1", "Budget 2027.xlsx", 4, None),
        demo_entry("demo-2", "Release notes.docx", 7, None),
    ]
}

fn demo_folder_rows(folder: &DriveFolder) -> Vec<DriveEntry> {
    match folder.item_id.as_str() {
        DEMO_ROOT => vec![
            demo_entry(DEMO_FOLDER, "Projects", 2, Some(1)),
            demo_entry("demo-3", "Travel notes.docx", 5, None),
        ],
        DEMO_FOLDER => vec![demo_entry("demo-4", "Roadmap.xlsx", 3, None)],
        _ => Vec::new(),
    }
}

/// Recent files can lie in several drives.
fn row_key(entry: &DriveEntry) -> SharedString {
    format!("{}/{}", entry.drive_id, entry.id).into()
}

pub fn opened_ago(time: DateTime<Utc>, now: DateTime<Utc>) -> Option<String> {
    let minutes = (now - time).num_minutes().max(0);
    match minutes {
        0 => Some(tr("composer.cloud.just_now")),
        1..60 => Some(tr_with(
            "composer.cloud.minutes_ago",
            &[("count", &minutes.to_string())],
        )),
        60..1440 => Some(tr_with(
            "composer.cloud.hours_ago",
            &[("count", &(minutes / 60).to_string())],
        )),
        _ => None,
    }
}

impl CloudPicker {
    pub fn new(app: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let mut picker = CloudPicker {
            app,
            place: Place::Home,
            sites: Vec::new(),
            crumbs: Vec::new(),
            rows: Rows::Loading,
            selected: Vec::new(),
            generation: 0,
            focus_handle: cx.focus_handle(),
            crumbs_focus: cx.focus_handle(),
            cursor: ListCursor::new(CLOUD_CURSOR_TAG, cx),
            scroll: ScrollHandle::new(),
            sites_scroll: StopScroll::default(),
        };
        picker.load_sites(cx);
        picker.open_place(Place::Home, cx);
        picker
    }

    fn load_sites(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.app.read(cx).engine.clone() else {
            return;
        };
        let receiver = runtime::spawn(async move { engine.picker_sites().await });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(sites)) = receiver.await {
                this.update(cx, |this, cx| {
                    this.sites = sites;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn open_place(&mut self, place: Place, cx: &mut Context<Self>) {
        self.place = place;
        self.crumbs.clear();
        let generation = self.wait_for_rows(cx);
        if self.app.read(cx).mode.demo {
            return self.open_demo_place(cx);
        }
        let Some(engine) = self.app.read(cx).engine.clone() else {
            self.rows = Rows::Failed;
            return;
        };
        let site = match place {
            Place::Site(index) => self.sites.get(index).map(|site| site.id.clone()),
            _ => None,
        };
        let receiver = runtime::spawn(async move {
            match place {
                Place::Home => Ok((
                    None,
                    engine
                        .picker_recent()
                        .await?
                        .into_iter()
                        .filter_map(recent_row)
                        .collect(),
                )),
                Place::Shared => Ok((None, engine.picker_shared().await?)),
                Place::MyFiles | Place::Site(_) => {
                    let root = engine.picker_root(site.as_deref()).await?;
                    let entries = engine.picker_folder(&root).await?;
                    Ok((Some(root), entries))
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let result: Option<teams_core::Result<(Option<DriveFolder>, Vec<DriveEntry>)>> =
                receiver.await.ok();
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match result {
                    Some(Ok((root, entries))) => {
                        if let Some(folder) = root {
                            this.crumbs.push(Crumb {
                                name: this.root_name(),
                                folder,
                            });
                        }
                        this.rows = Rows::Ready(entries);
                    }
                    _ => this.rows = Rows::Failed,
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn root_name(&self) -> String {
        match self.place {
            Place::Site(_) => tr("composer.cloud.documents"),
            _ => tr("composer.cloud.my_files"),
        }
    }

    fn open_folder(&mut self, name: String, folder: DriveFolder, cx: &mut Context<Self>) {
        self.crumbs.push(Crumb {
            name,
            folder: folder.clone(),
        });
        self.list_folder(folder, cx);
    }

    fn back_to(&mut self, depth: usize, cx: &mut Context<Self>) {
        self.crumbs.truncate(depth + 1);
        if let Some(crumb) = self.crumbs.last() {
            let folder = crumb.folder.clone();
            self.list_folder(folder, cx);
        }
    }

    fn open_demo_place(&mut self, cx: &mut Context<Self>) {
        match self.place {
            Place::Home => self.rows = Rows::Ready(demo_rows()),
            Place::MyFiles => {
                let root = DriveFolder {
                    drive_id: "demo-drive".into(),
                    item_id: DEMO_ROOT.into(),
                };
                self.open_folder(self.root_name(), root, cx);
            }
            Place::Shared | Place::Site(_) => self.rows = Rows::Ready(Vec::new()),
        }
    }

    /// Gives the generation of the rows that come next.
    fn wait_for_rows(&mut self, cx: &mut Context<Self>) -> u64 {
        self.generation += 1;
        self.rows = Rows::Loading;
        self.cursor.reset();
        self.scroll.set_offset(Point::default());
        cx.notify();
        self.generation
    }

    fn list_folder(&mut self, folder: DriveFolder, cx: &mut Context<Self>) {
        let generation = self.wait_for_rows(cx);
        if self.app.read(cx).mode.demo {
            self.rows = Rows::Ready(demo_folder_rows(&folder));
            return;
        }
        let Some(engine) = self.app.read(cx).engine.clone() else {
            self.rows = Rows::Failed;
            return;
        };
        let receiver = runtime::spawn(async move { engine.picker_folder(&folder).await });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.rows = match result {
                        Ok(Ok(entries)) => Rows::Ready(entries),
                        _ => Rows::Failed,
                    };
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn click_row(&mut self, entry: DriveEntry, cx: &mut Context<Self>) {
        if entry.is_folder() {
            self.open_folder(entry.name.clone(), entry.folder(), cx);
            return;
        }
        match self
            .selected
            .iter()
            .position(|picked| picked.id == entry.id)
        {
            Some(index) => {
                self.selected.remove(index);
            }
            None => self.selected.push(entry),
        }
        cx.notify();
    }

    fn keyed_rows(&self) -> Vec<(SharedString, usize)> {
        let Rows::Ready(entries) = &self.rows else {
            return Vec::new();
        };
        let entries = entries.iter().enumerate();
        entries
            .map(|(index, entry)| (row_key(entry), index))
            .collect()
    }

    fn on_row_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.keyed_rows();
        let Some(key) = self.cursor.key(event, &rows, window) else {
            return;
        };
        cx.stop_propagation();
        cx.notify();
        if let ListKey::Press(pressed) = key
            && let Rows::Ready(entries) = &self.rows
            && let Some(entry) = entries.iter().find(|entry| row_key(entry) == pressed)
        {
            self.click_row(entry.clone(), cx);
        }
    }

    /// What was pressed goes. After a key the keyboard goes on in the files that come now.
    fn focus_rows(&self, press: &ClickEvent, window: &mut Window, cx: &mut App) {
        if press.is_keyboard() || window.is_a11y_active() {
            self.cursor.focus(window, cx);
        } else if !self.cursor.has_focus(window) {
            window.focus(&self.focus_handle, cx);
        }
    }

    fn attach(&mut self, cx: &mut Context<Self>) {
        let files = self
            .selected
            .iter()
            .map(CloudFile::from)
            .collect::<Vec<_>>();
        if !files.is_empty() {
            cx.emit(CloudPickerEvent::Attach(files));
        }
    }

    fn title(&self) -> String {
        match self.place {
            Place::Home => tr("composer.cloud.home"),
            Place::Shared => tr("composer.cloud.shared_with_you"),
            Place::MyFiles | Place::Site(_) => self
                .crumbs
                .last()
                .map_or_else(|| self.root_name(), |crumb| crumb.name.clone()),
        }
    }

    fn nav_row(
        &self,
        id: impl Into<ElementId>,
        glyph: &'static str,
        label: String,
        place: Place,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active = self.place == place;
        h_flex()
            .id(id)
            .role(Role::Tab)
            .aria_label(label.clone())
            .aria_selected(active)
            .tab_stop_with_ring()
            .h(px(NAV_ROW_HEIGHT))
            .flex_none()
            .px(px(NAV_PADDING - RING_WIDTH))
            .gap(px(10.))
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .text_size(theme::text_label())
            .text_color(if active {
                theme::text_strong()
            } else {
                theme::text()
            })
            .when(active, |row| {
                row.bg(theme::selection()).font_weight(FontWeight::SEMIBOLD)
            })
            .hover(|row| row.bg(theme::row_hover()))
            .child(symbol(
                glyph,
                18.,
                if active {
                    theme::accent_text()
                } else {
                    theme::text_soft()
                },
            ))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .on_press(cx.listener(move |this, _, window, cx| {
                if this.crumbs_focus.contains_focused(window, cx) {
                    window.focus(&this.focus_handle, cx);
                }
                this.open_place(place, cx);
            }))
    }

    fn navigation(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let section = |label: String| {
            read_heading("cloud-picker-sites-title", label)
                .pt(px(20.))
                .pb(px(6.))
                .px(px(NAV_PADDING))
                .text_size(theme::text_label())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
        };
        let mut sites = Vec::with_capacity(self.sites.len());
        for (index, site) in self.sites.iter().enumerate() {
            sites.push(self.nav_row(
                ("cloud-picker-site", index),
                "domain",
                site.name.clone(),
                Place::Site(index),
                cx,
            ));
        }
        v_flex()
            .id("cloud-picker-places")
            .role(Role::TabList)
            .aria_label("OneDrive")
            .w(px(NAV_WIDTH))
            .flex_none()
            .h_full()
            .px(px(8.))
            .py(px(PADDING))
            .child(
                div()
                    .px(px(NAV_PADDING))
                    .pb(px(16.))
                    .text_size(theme::text_title())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_strong())
                    .child("OneDrive"),
            )
            .child(
                self.nav_row(
                    "cloud-picker-home",
                    "home",
                    tr("composer.cloud.home"),
                    Place::Home,
                    cx,
                )
                .debug_selector(|| "composer/cloud-picker/home".into()),
            )
            .child(
                self.nav_row(
                    "cloud-picker-mine",
                    "folder",
                    tr("composer.cloud.my_files"),
                    Place::MyFiles,
                    cx,
                )
                .debug_selector(|| "composer/cloud-picker/mine".into()),
            )
            .child(self.nav_row(
                "cloud-picker-shared",
                "group",
                tr("composer.cloud.shared"),
                Place::Shared,
                cx,
            ))
            .when(!self.sites.is_empty(), |nav| {
                nav.child(section(tr("composer.cloud.quick_access"))).child(
                    v_flex()
                        .id("cloud-picker-sites")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .track_scroll(&self.sites_scroll.handle)
                        .child(self.sites_scroll.content(v_flex().children(sites))),
                )
            })
    }

    fn breadcrumb(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let last = self.crumbs.len().saturating_sub(1);
        let mut trail = h_flex()
            .id("cloud-picker-trail")
            .track_focus(&self.crumbs_focus)
            .gap(px(4.))
            .items_center()
            .min_w_0();
        for (depth, crumb) in self.crumbs.iter().enumerate() {
            if depth > 0 {
                trail = trail.child(symbol("chevron_right", 16., theme::text_soft()));
            }
            trail = trail.child(match depth == last {
                true => read_heading("cloud-picker-title", crumb.name.clone())
                    .truncate()
                    .text_size(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_strong()),
                false => self.crumb_button(depth, crumb, cx),
            });
        }
        trail
    }

    fn crumb_button(&self, depth: usize, crumb: &Crumb, cx: &Context<Self>) -> Stateful<Div> {
        div()
            .id(("cloud-picker-crumb", depth))
            .debug_selector(move || format!("composer/cloud-picker/crumb-{depth}"))
            .button_named(crumb.name.clone())
            .tab_stop_with_ring()
            .rounded(px(4.))
            .truncate()
            .cursor_pointer()
            .text_size(px(14.))
            .text_color(theme::text_soft())
            .hover(|crumb| crumb.text_color(theme::text()))
            .child(crumb.name.clone())
            .on_press(cx.listener(move |this, press: &ClickEvent, window, cx| {
                this.focus_rows(press, window, cx);
                this.back_to(depth, cx);
            }))
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let site = match self.place {
            Place::Site(index) => self.sites.get(index).map(|site| site.name.clone()),
            _ => None,
        };
        let title = if self.crumbs.len() > 1 {
            self.breadcrumb(cx)
        } else {
            h_flex().id("cloud-picker-trail").child(
                read_heading("cloud-picker-title", self.title())
                    .text_size(theme::text_title())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_strong()),
            )
        };
        v_flex()
            .gap(px(2.))
            .children(site.map(|name| {
                read_text("cloud-picker-site-name", name)
                    .text_size(theme::text_label())
                    .text_color(theme::text_soft())
            }))
            .child(title)
    }

    fn column_header(&self) -> Div {
        let [name, when, who] = self.place.columns();
        h_flex()
            .h(px(40.))
            .flex_none()
            .px(px(12.))
            .gap(px(12.))
            .items_center()
            .border_b_1()
            .border_color(theme::border())
            .text_size(theme::text_small())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text_soft())
            .child(div().w(px(CHECK_WIDTH)).flex_none())
            .child(div().flex_1().min_w_0().child(name))
            .child(div().w(px(WHEN_WIDTH)).flex_none().child(when))
            .child(div().w(px(WHO_WIDTH)).flex_none().child(who))
    }

    fn when_text(&self, entry: &DriveEntry, now: DateTime<Utc>) -> String {
        match (self.place, entry.modified_at) {
            (Place::Home, Some(opened)) => {
                opened_ago(opened, now).unwrap_or_else(|| modified_text(entry))
            }
            _ => modified_text(entry),
        }
    }

    fn row_words(&self, entry: &DriveEntry, when: &str) -> String {
        let [_, when_title, who_title] = self.place.columns();
        let detail = |title: String, text: &str| match text.is_empty() {
            true => String::new(),
            false => counted(&title, text),
        };
        let folder = entry.is_folder().then(|| tr("shared_tab.upload_folder"));
        joined([
            entry.name.clone(),
            folder.unwrap_or_default(),
            detail(when_title, when),
            detail(who_title, entry.modified_by.as_deref().unwrap_or_default()),
        ])
    }

    fn row(
        &self,
        index: usize,
        entry: &DriveEntry,
        now: DateTime<Utc>,
        marks: &ListMarks,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let picked = self.selected.iter().any(|selected| selected.id == entry.id);
        let folder = entry.is_folder();
        let clicked = entry.clone();
        let when = self.when_text(entry, now);
        let key = row_key(entry);
        let row = h_flex()
            .id(("cloud-picker-row", index))
            .aria_label(self.row_words(entry, &when))
            .map(|row| match folder {
                true => row.role(Role::Button),
                false => row.role(Role::CheckBox).aria_toggled(picked.into()),
            })
            .when(marks.is_on(&key), |row| row.aria_active_descendant())
            .h(px(ROW_HEIGHT))
            .flex_none()
            .px(px(12.))
            .gap(px(12.))
            .items_center()
            .border_b_1()
            .border_color(theme::border())
            .cursor_pointer()
            .text_size(theme::text_label())
            .text_color(theme::text_soft())
            .when(picked, |row| row.bg(theme::selection()))
            .hover(|row| row.bg(theme::row_hover()))
            .child(div().w(px(CHECK_WIDTH)).flex_none().when(!folder, |cell| {
                // The row is the control.
                let drawn = Checkbox::new(("cloud-picker-check", index))
                    .role(None::<Role>)
                    .tab_stop(false);
                cell.child(drawn.checked(picked))
            }))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(10.))
                    .items_center()
                    .child(entry_badge(entry))
                    .child(
                        div()
                            .truncate()
                            .text_color(theme::text())
                            .child(entry.name.clone()),
                    ),
            )
            .child(div().w(px(WHEN_WIDTH)).flex_none().truncate().child(when))
            .child(
                div()
                    .w(px(WHO_WIDTH))
                    .flex_none()
                    .truncate()
                    .child(entry.modified_by.clone().unwrap_or_default()),
            )
            .on_press(cx.listener(move |this, press, window, cx| {
                if folder {
                    this.focus_rows(press, window, cx);
                }
                this.click_row(clicked.clone(), cx);
            }));
        let marked = marks.mark(&key, row.into_any_element());
        with_mouse_press(
            marked.into_any_element(),
            cx.listener(move |this, _, _, _| this.cursor.go_to(key.clone())),
        )
    }

    /// What the table says instead of files.
    fn rows_note(&self) -> Option<Stateful<Div>> {
        let note = match &self.rows {
            Rows::Loading => read_text("cloud-picker-loading", tr("composer.attach.loading")),
            Rows::Failed => read_news("cloud-picker-failed", tr("composer.attach.failed")),
            Rows::Ready(entries) if entries.is_empty() => {
                read_news("cloud-picker-empty", tr("composer.cloud.empty"))
            }
            Rows::Ready(_) => return None,
        };
        Some(
            note.p(px(16.))
                .text_size(theme::text_label())
                .text_color(theme::text_soft()),
        )
    }

    fn row_marks(&mut self, rows: &[(SharedString, usize)], window: &Window) -> ListMarks {
        let has_to_scroll = self.cursor.follow_row(rows, window).is_some();
        let marks = self.cursor.marks(rows, window);
        match has_to_scroll {
            true => marks.reveal_in(&self.scroll),
            false => marks,
        }
    }

    fn row_list(&mut self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let rows = self.keyed_rows();
        let marks = self.row_marks(&rows, window);
        let now = Utc::now();
        let entries = match &self.rows {
            Rows::Ready(entries) => entries.as_slice(),
            _ => &[],
        };
        let drawn: Vec<AnyElement> = (entries.iter().enumerate())
            .map(|(index, entry)| self.row(index, entry, now, &marks, cx))
            .collect();
        let name = ("cloud-picker-files", self.title());
        // Also while they load, so that Tab doesn't go past them.
        let has_rows = matches!(self.rows, Rows::Loading) || !rows.is_empty();
        marks
            .hold(v_flex(), name, has_rows)
            .on_key_down(cx.listener(Self::on_row_key))
            .w_full()
            .children(self.rows_note())
            .children(drawn)
    }

    fn table(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.row_list(window, cx);
        v_flex()
            .flex_1()
            .min_h_0()
            .rounded(px(10.))
            .bg(theme::surface_raised())
            .overflow_hidden()
            .child(self.column_header())
            .child(
                v_flex()
                    .id("cloud-picker-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .track_scroll(&self.scroll)
                    .child(rows),
            )
            .into_any_element()
    }
}

impl Render for CloudPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let width = px(PANEL_WIDTH).min(viewport.width - px(2. * PANEL_MARGIN));
        let height = px(PANEL_HEIGHT).min(viewport.height - px(2. * PANEL_MARGIN));
        let can_attach = !self.selected.is_empty();
        let panel = h_flex()
            .id(CLOUD_PICKER_TAG)
            .debug_selector(|| CLOUD_PICKER_TAG.into())
            .role(Role::Dialog)
            .aria_label(tr("composer.attach.cloud_files"))
            .w(width)
            .h(height)
            .rounded(px(12.))
            .dialog_surface()
            .text_color(theme::text())
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(self.navigation(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .p(px(PADDING))
                    .gap(px(16.))
                    .child(self.header(cx))
                    .child(self.table(window, cx))
                    .child(
                        h_flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                Button::new("cloud-picker-attach")
                                    .primary()
                                    .label(tr("common.attach"))
                                    .disabled(!can_attach)
                                    .on_click(cx.listener(|this, _, _, cx| this.attach(cx))),
                            )
                            .child(
                                Button::new("cloud-picker-cancel")
                                    .label(tr("common.cancel"))
                                    .on_click(
                                        cx.listener(|_, _, _, cx| cx.emit(CloudPickerEvent::Close)),
                                    ),
                            ),
                    ),
            )
            .focus_trap("cloud-picker-trap", &self.focus_handle);
        deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("cloud-picker-backdrop")
                    .window_corners(window, cx)
                    .w(viewport.width)
                    .h(viewport.height)
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(black().opacity(BACKDROP_OPACITY))
                    .occlude()
                    .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            cx.emit(CloudPickerEvent::Close);
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| cx.emit(CloudPickerEvent::Close)),
                    )
                    .child(panel),
            ),
        )
        .with_priority(3)
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone as _, Utc};

    use super::{Place, opened_ago};

    #[test]
    fn home_shows_hours_ago_like_the_onedrive_picker() {
        let _guard = crate::i18n::locale_test_lock();
        let now = Utc.with_ymd_and_hms(2026, 11, 10, 22, 0, 0).unwrap();
        assert_eq!(
            opened_ago(now - chrono::Duration::hours(9), now).as_deref(),
            Some("9h ago")
        );
        assert_eq!(
            opened_ago(now - chrono::Duration::minutes(5), now).as_deref(),
            Some("5m ago")
        );
        assert_eq!(opened_ago(now - chrono::Duration::days(3), now), None);
    }

    #[test]
    fn each_place_has_the_picker_columns() {
        let _guard = crate::i18n::locale_test_lock();
        assert_eq!(Place::Home.columns(), ["Name", "Opened", "Owner"]);
        assert_eq!(
            Place::Shared.columns(),
            ["Name", "Date shared", "Shared by"]
        );
        assert_eq!(
            Place::Site(0).columns(),
            ["Name", "Modified", "Modified By"]
        );
    }
}
