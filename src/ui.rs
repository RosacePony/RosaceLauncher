//! The Iced view: black and white theme, sidebar of titles, detail pane.

use crate::core::TitleView;
use crate::patchnotes::{self, Block, Entry, TitleNotes};
use crate::{App, Msg};
use iced::widget::{
    button, checkbox, column, container, image, progress_bar, rich_text, row, scrollable, span, stack, text, Space,
};
use iced::{
    gradient, Alignment, Background, Border, Color, ContentFit, Element, Font, Length, Padding, Shadow, Theme,
};

const BG: Color = Color::from_rgb(0.0, 0.0, 0.0);
const PANEL: Color = Color::from_rgb(0.051, 0.051, 0.051);
const PANEL2: Color = Color::from_rgb(0.11, 0.11, 0.11);
const LINE: Color = Color::from_rgb(0.18, 0.18, 0.18);
const TEXT: Color = Color::from_rgb(0.95, 0.95, 0.95);
const MUTED: Color = Color::from_rgb(0.55, 0.55, 0.55);
const WHITE: Color = Color::WHITE;
const BLACK: Color = Color::BLACK;
const ERR: Color = Color::from_rgb(1.0, 0.42, 0.42);

static COVERS: include_dir::Dir = include_dir::include_dir!("$CARGO_MANIFEST_DIR/assets/covers");
const LOGO: &[u8] = include_bytes!("../assets/logo.png");

/// Banner shipped inside the launcher (`covers/x.jpg` in the catalog).
pub fn embedded_cover(path: &str) -> Option<image::Handle> {
    let name = path.strip_prefix("covers/")?;
    COVERS.get_file(name).map(|f| image::Handle::from_bytes(f.contents().to_vec()))
}

/// Title page tabs. "Patch notes" only exists for titles installed from a GitHub repo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Overview,
    PatchNotes,
}

/// Titles with a builds repo have patch notes (its releases); store-only titles don't.
pub fn has_patch_notes(t: &crate::catalog::Title) -> bool {
    !t.repo.is_empty()
}

/// The tab actually shown for a title (falls back to Overview without patch notes).
pub fn effective_tab(tab: Tab, t: &crate::catalog::Title) -> Tab {
    if has_patch_notes(t) { tab } else { Tab::Overview }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Store,
    Busy,
    Unsupported,
    Available,
    Unavailable,
    Update,
    Installed,
}

pub fn status(app: &App, t: &TitleView) -> Status {
    let id = &t.title.id;
    let rel = app.releases.get(id).and_then(|r| r.as_ref().ok());
    if t.title.store_only() {
        return Status::Store;
    }
    if app.progress.contains_key(id) {
        return Status::Busy;
    }
    if !t.title.installable() {
        // No build for this system: a store page is still worth showing.
        return if t.title.store_url.is_some() { Status::Store } else { Status::Unsupported };
    }
    let Some(installed) = &t.installed else {
        return if rel.is_some() { Status::Available } else { Status::Unavailable };
    };
    match rel {
        Some(r) if r.tag != installed.version => Status::Update,
        _ => Status::Installed,
    }
}

fn mb(n: u64) -> String {
    format!("{:.1} MB", n as f64 / 1_048_576.0)
}

fn bold() -> Font {
    Font { weight: iced::font::Weight::Bold, ..Font::DEFAULT }
}

fn semibold() -> Font {
    Font { weight: iced::font::Weight::Semibold, ..Font::DEFAULT }
}

// ---- button styles -------------------------------------------------------------------------

fn primary_style(_: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered | button::Status::Pressed => Color::from_rgb(0.85, 0.85, 0.85),
        button::Status::Disabled => Color::from_rgb(0.4, 0.4, 0.4),
        _ => WHITE,
    };
    button::Style { background: Some(Background::Color(bg)), text_color: BLACK, border: Border { radius: 6.0.into(), ..Default::default() }, ..Default::default() }
}

fn secondary_style(_: &Theme, status: button::Status) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: Some(Background::Color(PANEL2)),
        text_color: TEXT,
        border: Border { color: if hovered { MUTED } else { LINE }, width: 1.0, radius: 6.0.into() },
        ..Default::default()
    }
}

fn ghost_style(_: &Theme, status: button::Status) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style { background: None, text_color: if hovered { TEXT } else { MUTED }, ..Default::default() }
}

fn danger_style(_: &Theme, status: button::Status) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: Some(Background::Color(if hovered { Color::from_rgb(1.0, 0.55, 0.55) } else { ERR })),
        text_color: BLACK,
        border: Border { radius: 6.0.into(), ..Default::default() },
        ..Default::default()
    }
}

fn item_style(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: (active || hovered).then_some(Background::Color(PANEL2)),
            text_color: TEXT,
            border: Border { radius: 6.0.into(), ..Default::default() },
            ..Default::default()
        }
    }
}

fn kofi_style(_: &Theme, status: button::Status) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: Some(Background::Gradient(gradient::Linear::new(std::f32::consts::FRAC_PI_4).add_stop(0.0, WHITE).add_stop(1.0, Color::from_rgb(0.81, 0.81, 0.81)).into())),
        text_color: BLACK,
        border: Border { color: WHITE, width: 1.0, radius: 10.0.into() },
        shadow: if hovered { Shadow { color: Color { a: 0.35, ..WHITE }, offset: iced::Vector::new(0.0, 4.0), blur_radius: 18.0 } } else { Shadow::default() },
        ..Default::default()
    }
}

fn box_style(bg: Color, border: Option<Color>, radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(bg)),
        border: Border { color: border.unwrap_or(Color::TRANSPARENT), width: if border.is_some() { 1.0 } else { 0.0 }, radius: radius.into() },
        ..Default::default()
    }
}

fn btn<'a>(label: &'a str, msg: Msg, style: fn(&Theme, button::Status) -> button::Style) -> button::Button<'a, Msg> {
    button(text(label).font(semibold())).on_press(msg).padding([10, 22]).style(style)
}

// ---- views ---------------------------------------------------------------------------------

pub fn view(app: &App) -> Element<'_, Msg> {
    let main = row![sidebar(app), detail(app)];
    let mut layers = stack![container(main).width(Length::Fill).height(Length::Fill).style(|_| box_style(BG, None, 0.0))];
    if let Some(u) = &app.launcher_update {
        layers = layers.push(
            container(update_bar(app, u))
                .width(Length::Fill)
                .align_x(Alignment::End)
                .padding(Padding { top: 12.0, right: 16.0, bottom: 0.0, left: 0.0 }),
        );
    }
    layers.into()
}

fn update_bar<'a>(app: &'a App, u: &'a crate::updater::Update) -> Element<'a, Msg> {
    let body: Element<Msg> = if let (false, Some(e)) = (app.launcher_updating, &app.launcher_update_error.as_ref().filter(|e| !e.is_empty())) {
        column![
            text(format!("Update failed: {e}")).color(ERR).size(13),
            button(text("Retry").size(13)).on_press(Msg::DoLauncherUpdate).padding([6, 14]).style(primary_style),
        ]
        .spacing(6)
        .into()
    } else {
        let go = if app.launcher_updating {
            button(text("Updating…").size(13)).padding([6, 14]).style(primary_style)
        } else {
            button(text("Update & restart").size(13).font(semibold())).on_press(Msg::DoLauncherUpdate).padding([6, 14]).style(|t, s| {
                let mut st = primary_style(t, s);
                st.background = Some(Background::Color(BLACK));
                st.text_color = WHITE;
                st
            })
        };
        row![text(format!("Rosace Launcher {} is available.", u.version)).color(BLACK), go].spacing(12).align_y(Alignment::Center).into()
    };
    container(body).padding(Padding { top: 8.0, right: 10.0, bottom: 8.0, left: 16.0 }).style(|_| container::Style {
        background: Some(Background::Color(WHITE)),
        border: Border { radius: 8.0.into(), ..Default::default() },
        shadow: Shadow { color: Color { a: 0.6, ..BLACK }, offset: iced::Vector::new(0.0, 6.0), blur_radius: 24.0 },
        ..Default::default()
    })
    .into()
}

fn sidebar(app: &App) -> Element<'_, Msg> {
    let brand = row![
        image(image::Handle::from_bytes(LOGO)).width(36).height(36),
        text("Rosace Launcher").size(18).font(semibold())
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .padding(Padding { top: 4.0, right: 10.0, bottom: 18.0, left: 10.0 });

    let mut list = column![].spacing(2);
    for (cat, label) in [("game", "GAMES"), ("software", "SOFTWARE")] {
        let group: Vec<&TitleView> = app.titles.iter().filter(|t| t.title.category == cat).collect();
        if group.is_empty() {
            continue;
        }
        list = list.push(container(text(label).size(11).color(MUTED)).padding(Padding { top: 12.0, right: 12.0, bottom: 4.0, left: 12.0 }));
        for t in group {
            list = list.push(item(app, t));
        }
    }
    if app.titles.is_empty() {
        list = list.push(container(text(if app.loading { "Loading…" } else { "No titles in catalog." }).color(MUTED)).padding(12));
    }

    let kofi = button(
        row![
            text("\u{2615}").size(22),
            column![text("Fund my projects").size(14).font(bold()), text("Support me on Ko-fi").size(11).color(Color::from_rgb(0.27, 0.27, 0.27))],
            Space::new().width(Length::Fill),
            text("\u{2665}").size(16),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .on_press(Msg::Kofi)
    .width(Length::Fill)
    .padding([10, 12])
    .style(kofi_style);

    let content = column![
        brand,
        scrollable(list).height(Length::Fill),
        container(kofi).padding([10, 4]),
        container(checkbox(app.settings.auto_update).label("Auto-update").on_toggle(Msg::AutoUpdate).size(16).text_size(13)).padding([4, 12]),
        button(text("Refresh").size(13)).on_press(Msg::Refresh).padding([8, 12]).style(ghost_style),
        container(text(format!("Rosace Launcher v{}", env!("CARGO_PKG_VERSION"))).size(11).color(MUTED)).width(Length::Fill).align_x(Alignment::Center).padding([4, 0]),
    ]
    .spacing(2);

    container(content)
        .width(260)
        .height(Length::Fill)
        .padding([16, 10])
        .style(|_| container::Style {
            background: Some(Background::Color(PANEL)),
            border: Border { color: LINE, width: 1.0, radius: 0.0.into() },
            ..Default::default()
        })
        .into()
}

fn item<'a>(app: &'a App, t: &'a TitleView) -> Element<'a, Msg> {
    let active = app.selected.as_deref() == Some(t.title.id.as_str());
    let badge: Option<Element<Msg>> = match status(app, t) {
        Status::Update => Some(container(text("Update").size(11).color(BLACK)).padding([1, 7]).style(|_| box_style(WHITE, None, 99.0)).into()),
        Status::Installed => Some(container(text("Installed").size(11).color(Color::from_rgb(0.85, 0.85, 0.85))).padding([1, 7]).style(|_| box_style(BG, Some(LINE), 99.0)).into()),
        Status::Busy => Some(container(text("…").size(11).color(MUTED)).padding([1, 7]).style(|_| box_style(BG, Some(LINE), 99.0)).into()),
        Status::Store => Some(container(text(t.title.store_label()).size(11).color(MUTED)).padding([1, 7]).style(|_| box_style(BG, Some(LINE), 99.0)).into()),
        _ => None,
    };
    let mut r = row![text(&t.title.name).size(14), Space::new().width(Length::Fill)].align_y(Alignment::Center);
    if let Some(b) = badge {
        r = r.push(b);
    }
    // The white bar on the left of the selected entry.
    let bar = container(Space::new().width(3).height(Length::Fill)).style(move |_| box_style(if active { WHITE } else { Color::TRANSPARENT }, None, 0.0));
    row![bar, button(r).on_press(Msg::Select(t.title.id.clone())).width(Length::Fill).padding([10, 12]).style(item_style(active))].height(Length::Shrink).into()
}

fn detail(app: &App) -> Element<'_, Msg> {
    if let Some(e) = &app.load_error {
        return container(text(e).color(ERR)).padding(24).width(Length::Fill).into();
    }
    let Some(t) = app.selected.as_ref().and_then(|id| app.titles.iter().find(|t| &t.title.id == id)) else {
        return container(text(if app.loading { "Loading…" } else { "Select a title." }).color(MUTED)).padding(24).width(Length::Fill).into();
    };
    let id = &t.title.id;
    let s = status(app, t);
    let rel = app.releases.get(id).and_then(|r| r.as_ref().ok());
    let rel_err = app.releases.get(id).and_then(|r| r.as_ref().err());

    let mut actions = row![].spacing(10).align_y(Alignment::Center);
    match s {
        Status::Store => {
            let url = t.title.store_url.clone().unwrap_or_default();
            let label = t.title.store_label();
            actions = actions.push(button(text(format!("View on {label}")).size(16).font(semibold())).on_press(Msg::Store(url)).padding([12, 40]).style(primary_style));
            actions = actions.push(text(format!("Available on {label}")).color(MUTED));
        }
        Status::Busy => {
            let p = &app.progress[id];
            let (pct, label) = if p.stage == "check" {
                (0.0, "Checking installed files…".to_string())
            } else if p.stage == "extract" {
                (100.0, "Installing…".to_string())
            } else {
                let pct = if p.total > 0 { p.downloaded as f32 / p.total as f32 * 100.0 } else { 0.0 };
                (pct, format!("Downloading {} / {} ({}%)", mb(p.downloaded), mb(p.total), pct.round() as u32))
            };
            actions = actions.push(
                column![
                    progress_bar(0.0..=100.0, pct).girth(6).style(|_| progress_bar::Style {
                        background: Background::Color(PANEL2),
                        bar: Background::Color(WHITE),
                        border: Border { radius: 99.0.into(), ..Default::default() },
                    }),
                    text(label).color(MUTED).size(13)
                ]
                .spacing(6)
                .width(Length::Fill),
            );
        }
        Status::Installed | Status::Update => {
            let verb = if t.title.category == "software" { "Open" } else { "Play" };
            actions = actions.push(button(text(verb).size(16).font(semibold())).on_press(Msg::Launch(id.clone())).padding([12, 40]).style(primary_style));
            if let (Status::Update, Some(r)) = (s, rel) {
                actions = actions.push(button(text(format!("Update to {}", r.tag)).font(semibold())).on_press(Msg::Install(id.clone())).padding([10, 22]).style(secondary_style));
            }
            actions = actions.push(btn("Open folder", Msg::Folder(id.clone()), secondary_style));
            if app.confirm_uninstall.as_deref() == Some(id.as_str()) {
                actions = actions.push(text(format!("Uninstall {}?", t.title.name)).color(MUTED));
                actions = actions.push(btn("Yes, uninstall", Msg::Uninstall(id.clone()), danger_style));
                actions = actions.push(btn("Cancel", Msg::CancelUninstall, ghost_style));
            } else {
                actions = actions.push(btn("Uninstall", Msg::AskUninstall(id.clone()), ghost_style));
            }
        }
        Status::Available => {
            actions = actions.push(button(text("Install").size(16).font(semibold())).on_press(Msg::Install(id.clone())).padding([12, 40]).style(primary_style));
            if let Some(r) = rel {
                actions = actions.push(text(mb(r.size)).color(MUTED));
            }
        }
        Status::Unsupported => actions = actions.push(text("Not available on this system yet.").color(MUTED)),
        Status::Unavailable => actions = actions.push(text(rel_err.cloned().unwrap_or_else(|| "Checking for releases…".into())).color(MUTED)),
    }
    // Installable titles that are also on a store: a secondary button to the store page.
    if s != Status::Store {
        if let Some(url) = &t.title.store_url {
            let label = if t.title.store_label() == "Steam" { "Steam page" } else { "Store page" };
            actions = actions.push(btn(label, Msg::Store(url.clone()), secondary_style));
        }
    }

    // Banner with the title over a bottom fade; plain panel when the title has no cover.
    let hero_h = 260;
    let title_text = container(text(&t.title.name).size(40).font(semibold()).color(TEXT)).width(Length::Fill).height(hero_h).align_y(Alignment::End).padding(Padding { top: 0.0, right: 36.0, bottom: 28.0, left: 36.0 });
    let hero: Element<Msg> = match app.covers.get(id) {
        Some(h) => stack![
            image(h.clone()).width(Length::Fill).height(hero_h).content_fit(ContentFit::Cover),
            container(Space::new().width(Length::Fill).height(hero_h)).style(|_| container::Style {
                background: Some(Background::Gradient(
                    gradient::Linear::new(std::f32::consts::PI)
                        .add_stop(0.0, Color { a: 0.0, ..BLACK })
                        .add_stop(0.35, Color { a: 0.0, ..BLACK })
                        .add_stop(0.65, Color { a: 0.27, ..BLACK })
                        .add_stop(1.0, Color { a: 0.85, ..BLACK })
                        .into()
                )),
                ..Default::default()
            }),
            title_text,
        ]
        .width(Length::Fill)
        .height(hero_h)
        .into(),
        None => stack![
            container(Space::new().width(Length::Fill).height(hero_h)).style(|_| container::Style {
                background: Some(Background::Gradient(gradient::Linear::new(std::f32::consts::FRAC_PI_4).add_stop(0.0, Color::from_rgb(0.16, 0.16, 0.16)).add_stop(0.7, BLACK).into())),
                ..Default::default()
            }),
            title_text,
        ]
        .width(Length::Fill)
        .height(hero_h)
        .into(),
    };

    let mut body = column![container(actions).width(Length::Fill)].spacing(18).max_width(900);
    if let Some(e) = app.errors.get(id) {
        body = body.push(text(e).color(ERR));
    }
    let notes = app.notes.get(id);
    let installed_version = t.installed.as_ref().map(|i| i.version.as_str());
    let tab = effective_tab(app.tab, &t.title);
    if has_patch_notes(&t.title) {
        let count = notes.map(|n| n.entries.len()).unwrap_or(0);
        let notes_label = if count > 0 { format!("Patch notes ({count})") } else { "Patch notes".to_string() };
        body = body.push(
            column![
                row![tab_button("Overview".to_string(), Tab::Overview, tab), tab_button(notes_label, Tab::PatchNotes, tab)].spacing(4),
                container(Space::new().width(Length::Fill).height(1)).style(|_| box_style(LINE, None, 0.0)),
            ]
            .spacing(0),
        );
    }
    if tab == Tab::PatchNotes {
        body = body.push(patch_notes(notes, installed_version));
        return scrollable(column![hero, container(body).padding([24, 36])]).width(Length::Fill).height(Length::Fill).into();
    }
    body = body.push(text(&t.title.description));
    let mut meta = String::new();
    if let Some(i) = &t.installed {
        meta += &format!("Installed: {} · ", i.version);
    }
    if let Some(r) = rel {
        meta += &format!("Latest: {}", r.name);
        if let Some(d) = &r.published_at {
            meta += &format!(" · {}", d.get(..10).unwrap_or(d));
        }
    }
    if !meta.is_empty() {
        body = body.push(text(meta).color(MUTED));
    }
    // What's new: the newest release, rendered like the Patch notes tab.
    if let Some(e) = notes.and_then(|n| n.entries.iter().find(|e| e.latest)).filter(|e| !e.blocks.is_empty()) {
        body = body.push(row![text("What's new").size(18).font(semibold()), Space::new().width(Length::Fill), button(text("All patch notes").size(13)).on_press(Msg::Tab(Tab::PatchNotes)).padding([4, 8]).style(ghost_style)].align_y(Alignment::Center));
        body = body.push(note_card(e, installed_version));
    } else if let Some(r) = rel.filter(|r| !r.notes.trim().is_empty()) {
        body = body.push(text("What's new").size(18).font(semibold()));
        body = body.push(container(text(&r.notes).size(14)).padding([14, 18]).width(Length::Fill).style(|_| box_style(PANEL, Some(LINE), 6.0)));
    }

    scrollable(column![hero, container(body).padding([24, 36])]).width(Length::Fill).height(Length::Fill).into()
}

// ---- patch notes -------------------------------------------------------------------------

fn tab_button<'a>(label: String, tab: Tab, active: Tab) -> Element<'a, Msg> {
    let on = tab == active;
    let label = text(label).size(14).font(if on { semibold() } else { Font::DEFAULT });
    let underline = container(Space::new().width(Length::Fill).height(2)).style(move |_| box_style(if on { WHITE } else { Color::TRANSPARENT }, None, 0.0));
    button(column![container(label).padding([8, 14]), underline].width(Length::Shrink))
        .on_press(Msg::Tab(tab))
        .padding(0)
        .style(move |_, status| {
            let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style { background: None, text_color: if on || hovered { TEXT } else { MUTED }, ..Default::default() }
        })
        .into()
}

fn pill<'a>(label: &'a str, filled: bool) -> Element<'a, Msg> {
    if filled {
        container(text(label).size(11).color(BLACK)).padding([1, 8]).style(|_| box_style(WHITE, None, 99.0)).into()
    } else {
        container(text(label).size(11).color(Color::from_rgb(0.85, 0.85, 0.85))).padding([1, 8]).style(|_| box_style(BG, Some(MUTED), 99.0)).into()
    }
}

/// "Updated 12 min ago" style age of the saved notes.
pub fn age(fetched_at: u64, now: u64) -> String {
    let s = now.saturating_sub(fetched_at);
    match s {
        _ if fetched_at == 0 => "never".into(),
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86_399 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86_400),
    }
}

fn patch_notes<'a>(notes: Option<&'a TitleNotes>, installed: Option<&'a str>) -> Element<'a, Msg> {
    let mut col = column![].spacing(14);
    let Some(n) = notes else {
        return text("Loading patch notes…").color(MUTED).into();
    };
    let status = if n.loading && n.entries.is_empty() {
        Some(("Loading patch notes…".to_string(), MUTED))
    } else if let Some(e) = n.offline.as_ref().or(n.error.as_ref()).filter(|_| !n.entries.is_empty()) {
        Some((format!("Offline: showing the notes saved {} ({e})", age(n.fetched_at, patchnotes::now())), MUTED))
    } else if let Some(e) = &n.error {
        Some((e.clone(), ERR))
    } else if n.entries.is_empty() {
        Some(("No patch notes yet.".to_string(), MUTED))
    } else if n.loading {
        Some(("Checking for new patch notes…".to_string(), MUTED))
    } else {
        None
    };
    if let Some((s, c)) = status {
        col = col.push(text(s).size(13).color(c));
    }
    for e in &n.entries {
        col = col.push(note_card(e, installed));
    }
    col.into()
}

fn note_card<'a>(e: &'a Entry, installed: Option<&'a str>) -> Element<'a, Msg> {
    let is_installed = e.is_installed(installed);
    let mut head = row![text(&e.title).size(17).font(semibold())].spacing(8).align_y(Alignment::Center);
    if e.latest {
        head = head.push(pill("Latest", true));
    }
    if e.prerelease {
        head = head.push(pill("Preview", false));
    }
    if is_installed {
        head = head.push(pill("Installed", false));
    }
    head = head.push(Space::new().width(Length::Fill));
    if let Some(d) = &e.date {
        head = head.push(text(d).size(13).color(MUTED));
    }
    let content: Element<Msg> = if e.blocks.is_empty() { text("No notes for this release.").size(13).color(MUTED).into() } else { blocks_view(&e.blocks) };
    container(column![head, content].spacing(10))
        .padding([14, 18])
        .width(Length::Fill)
        .style(move |_| box_style(PANEL, Some(if is_installed { MUTED } else { LINE }), 6.0))
        .into()
}

fn spans_view<'a>(spans: &'a [patchnotes::Span], size: f32, font: Option<Font>, color: Color) -> Element<'a, Msg> {
    let parts: Vec<iced::widget::text::Span<'a, String>> = spans
        .iter()
        .map(|s| {
            let f = if s.bold { Some(bold()) } else { font };
            span(s.text.as_str()).font_maybe(f).color(if s.link.is_some() { WHITE } else { color }).underline(s.link.is_some()).link_maybe(s.link.clone())
        })
        .collect();
    rich_text(parts).on_link_click(Msg::OpenNoteLink).size(size).into()
}

fn blocks_view(blocks: &[Block]) -> Element<'_, Msg> {
    let mut col = column![].spacing(6);
    for (i, b) in blocks.iter().enumerate() {
        col = col.push(match b {
            Block::Heading(level, s) => {
                let size = if *level <= 2 { 15.0 } else { 14.0 };
                let top = if i == 0 { 0.0 } else { 8.0 };
                container(spans_view(s, size, Some(semibold()), TEXT)).padding(Padding { top, right: 0.0, bottom: 0.0, left: 0.0 }).into()
            }
            Block::Bullet(depth, s) => row![
                Space::new().width(f32::from(*depth) * 18.0),
                text(if *depth == 0 { "\u{2022}" } else { "\u{25E6}" }).size(14).color(MUTED),
                spans_view(s, 14.0, None, Color::from_rgb(0.85, 0.85, 0.85)),
            ]
            .spacing(8)
            .into(),
            Block::Paragraph(s) => spans_view(s, 14.0, None, Color::from_rgb(0.85, 0.85, 0.85)),
        });
    }
    col.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_notes_tab_for_every_title_with_a_repo() {
        let c = crate::catalog::parse(include_str!("../catalog.json")).unwrap();
        for t in &c.titles {
            assert_eq!(has_patch_notes(t), !t.repo.is_empty(), "{}", t.id);
            assert_eq!(effective_tab(Tab::PatchNotes, t) == Tab::PatchNotes, has_patch_notes(t));
        }
        assert!(c.titles.iter().filter(|t| has_patch_notes(t)).count() >= 4);
        let store = &crate::catalog::parse(r#"{"titles":[{"id":"x","name":"x","store_url":"https://store.steampowered.com/app/1/"}]}"#).unwrap().titles[0];
        assert!(!has_patch_notes(store), "store-only titles: no tab");
        assert_eq!(effective_tab(Tab::PatchNotes, store), Tab::Overview);
    }

    #[test]
    fn ages_read_naturally() {
        assert_eq!(age(0, 100), "never");
        assert_eq!(age(1000, 1010), "just now");
        assert_eq!(age(1000, 1000 + 600), "10 min ago");
        assert_eq!(age(1000, 1000 + 7200), "2 h ago");
        assert_eq!(age(1000, 1000 + 3 * 86_400), "3 days ago");
    }
}
