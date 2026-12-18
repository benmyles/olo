//! The window: Report, written and then either posted as an issue or
//! worked on by your own agent, with a page to read it all first; and My
//! Work, your issues and pull requests.
//!
//! GitHub is asked as the window opens, when it comes to the front with
//! what it shows more than a few minutes old, and at Refresh; nothing is
//! asked at rest.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use olo_kit::{
    Child, Cx, Element, FontWeight, InteractiveElement as _, IntoElement as _, Menu, MenuBar, MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, ScrollHandle, SharedString, Styled as _,
    View, WindowOptions, div, menu, metrics as m, px, style, theme,
    widgets::{
        Banner, Button, CheckBox, Column, ColumnListView, EmptyState, LinkButton, ListModel, MenuField, ScrollView, SortKey, StringView, TabView, TextControl, TextField, TextFieldEvent, Tone,
        divider_for, inline_error, text_field,
    },
};
use serde::{Deserialize, Serialize};

use crate::{
    demo,
    github::{self, Client, Item},
    report::{self, Crash},
    work::{self, Agent, Place, Work},
};

/// What is shown is asked for again, as the window comes to the front,
/// once it is this old.
const STALE: Duration = Duration::from_secs(5 * 60);
/// The least the form is drawn in; shorter, it scrolls.
const FORM: f32 = 250.0;

pub fn options() -> WindowOptions {
    WindowOptions::new("Contribute", 720.0, 540.0).min_size(340.0, 220.0)
}

/// What is kept from one opening of the window to the next: a report
/// half written isn't lost.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Draft {
    what: String,
    no_system: bool,
    work: bool,
    /// My Work had something in it.
    had_work: bool,
    /// The copy of Olo chosen, where it isn't the one found.
    copy: Option<PathBuf>,
    place: Option<Place>,
}

/// Where the report is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Write,
    /// Read through before it is posted.
    Post,
    /// Read through before an agent is given it.
    Plan,
}

/// What was read from this computer.
#[derive(Clone)]
pub struct Local {
    crashes: Vec<Crash>,
    system: String,
    copy: Option<PathBuf>,
    worktrees: PathBuf,
    agents: Vec<Agent>,
    rex: bool,
    works: Vec<Work>,
}

fn draft_file() -> std::path::PathBuf {
    olo_xdg::state_dir().join("contribute.json")
}

/// The agents started here.
fn works_file() -> PathBuf {
    olo_xdg::state_dir().join("contribute-work.json")
}

/// What GitHub said.
#[derive(Clone)]
pub struct Looked {
    signed_in: bool,
    mine: Result<Vec<Item>, String>,
    issues: Vec<Item>,
}

pub struct Contribute {
    demo: bool,
    /// My Work shows, not Report.
    work: bool,
    /// It had something in it when the window was last open: its tab is
    /// there while GitHub is asked again.
    had_work: bool,
    /// The issue's title, made from what was written.
    title: Child<TextField>,
    what: Child<TextField>,
    what_scroll: ScrollHandle,
    form_scroll: ScrollHandle,
    crashes: Vec<Crash>,
    /// The crash sent with it, by its place in `crashes`.
    crash: Option<usize>,
    system: bool,
    system_text: String,
    similar: Vec<Item>,
    step: Step,
    /// The issue as it will be posted, or what the agent will be told.
    review: Child<TextField>,
    review_scroll: ScrollHandle,
    /// The new branch's name.
    branch: Child<TextField>,
    copy: Option<PathBuf>,
    worktrees: PathBuf,
    agents: Vec<Agent>,
    agent: usize,
    /// None: Rex if it is here, which keeps an agent running with its
    /// window closed, else Terminal.
    place: Option<Place>,
    rex: bool,
    /// Why the place can't be used now.
    missing: Option<String>,
    /// A post, or a start, is under way.
    busy: bool,
    /// The agents started here, the latest first.
    works: Vec<Work>,
    refused: Option<String>,
    posted: Option<Item>,
    /// None until GitHub has first answered.
    signed_in: Option<bool>,
    issues: Vec<Item>,
    items: Vec<Item>,
    list: ListModel,
    looks: u32,
    looking: bool,
    looked: Option<Instant>,
    failed: Option<String>,
}

#[derive(Clone)]
pub enum Msg {
    Tab(usize),
    Typed,
    Crash(usize),
    System(bool),
    Local(Box<Local>),
    Review,
    Plan,
    Agent(usize),
    Place(usize),
    Missing(Place, Option<String>),
    Choose,
    Chosen(Option<PathBuf>),
    Start,
    Started(Result<Work, String>),
    Looks(Vec<(PathBuf, Option<bool>)>),
    Resumed(Result<Work, String>),
    Back,
    Post,
    Posted(Result<Item, String>),
    Refresh,
    Looked(u32, Box<Looked>),
    Open(usize),
    OpenUrl(String),
    Context(usize, Point<Pixels>),
    SignIn,
}

impl Contribute {
    pub fn new(cx: &mut Cx<Contribute>) -> Contribute {
        let demo = std::env::var_os("OLO_CONTRIBUTE_DEMO").is_some();
        let draft: Draft = olo_kit::restored_state().and_then(|s| serde_json::from_str(&s).ok()).or_else(|| (!demo).then(|| olo_kit_base::store::load(&draft_file())).flatten()).unwrap_or_default();
        let mut v = Contribute::of(draft, demo, cx);
        let chosen = v.copy.clone();
        cx.work(
            move || Local {
                crashes: report::crashes(&olo_crash::dir()),
                system: report::system(),
                copy: chosen.as_deref().and_then(work::copy_of_olo).or_else(work::find),
                worktrees: work::worktrees(),
                agents: work::agents(),
                rex: Place::Rex.missing().is_none(),
                works: if demo { demo::works() } else { seen(olo_kit_base::store::load(&works_file()).unwrap_or_default()) },
            },
            |local| Msg::Local(Box::new(local)),
        );
        v.look(cx);
        v
    }

    fn of(draft: Draft, demo: bool, cx: &mut Cx<Contribute>) -> Contribute {
        let (what_scroll, review_scroll) = (ScrollHandle::new(), ScrollHandle::new());
        let title = text_field(cx, |f| f.name("Title").max_len(200));
        let what = text_field(cx, |f| f.name("Description").multiline(false).with_text(draft.what).scrolled_by(&what_scroll));
        let branch = text_field(cx, |f| f.name("Branch").max_len(80));
        let review = text_field(cx, |f| f.name("Full text").multiline(false).scrolled_by(&review_scroll));
        for field in [&title, &what] {
            cx.subscribe(field, |_: &mut Contribute, e: &TextFieldEvent, cx| {
                if matches!(e, TextFieldEvent::Changed) {
                    cx.send(Msg::Typed);
                }
            });
        }
        Contribute {
            demo,
            work: draft.work && draft.had_work,
            had_work: draft.had_work,
            title,
            what,
            what_scroll,
            form_scroll: ScrollHandle::new(),
            crashes: Vec::new(),
            crash: None,
            system: !draft.no_system,
            system_text: String::new(),
            similar: Vec::new(),
            step: Step::Write,
            review,
            review_scroll,
            branch,
            copy: draft.copy,
            worktrees: PathBuf::new(),
            agents: Vec::new(),
            agent: 0,
            place: draft.place,
            rex: false,
            missing: None,
            busy: false,
            works: Vec::new(),
            refused: None,
            posted: None,
            signed_in: None,
            issues: Vec::new(),
            items: Vec::new(),
            list: ListModel::new(false),
            looks: 0,
            looking: false,
            looked: None,
            failed: None,
        }
    }

    fn draft(&self, cx: &Cx<Self>) -> Draft {
        Draft { what: self.what.read(cx).text().to_owned(), no_system: !self.system, work: self.work, had_work: self.has_work(), copy: self.copy.clone(), place: self.place }
    }

    /// Ask GitHub, off the looper.
    fn look(&mut self, cx: &mut Cx<Self>) {
        if self.looking {
            return;
        }
        self.looks += 1;
        self.looking = true;
        let (which, demo) = (self.looks, self.demo);
        cx.work(
            move || {
                if demo {
                    return Looked { signed_in: true, mine: Ok(demo::mine()), issues: demo::issues() };
                }
                match Client::new() {
                    Ok(c) => Looked { signed_in: c.signed_in(), mine: if c.signed_in() { c.mine() } else { Ok(Vec::new()) }, issues: c.issues().unwrap_or_default() },
                    Err(e) => Looked { signed_in: false, mine: Err(e), issues: Vec::new() },
                }
            },
            move |looked| Msg::Looked(which, Box::new(looked)),
        );
    }

    fn ready(&self, cx: &Cx<Self>) -> bool {
        !self.what.read(cx).text().trim().is_empty()
    }

    /// The page that shows all of it before it goes anywhere.
    fn read_through(&mut self, step: Step, cx: &mut Cx<Self>) {
        if !self.ready(cx) {
            return;
        }
        let home = std::env::var("HOME").unwrap_or_default();
        let crash = self.crash.and_then(|i| self.crashes.get(i));
        let mut text = report::markdown(self.what.read(cx).text(), crash, self.system.then_some(self.system_text.as_str()), &home);
        let title = report::title(self.what.read(cx).text());
        if step == Step::Plan {
            text = work::brief(&text);
            let name = work::branch_name(&title);
            self.branch.update(cx, |f, cx| f.set_text(name, cx));
            self.check_place(cx);
        } else {
            self.title.update(cx, |f, cx| f.set_text(title, cx));
        }
        // (Read from its top: the caret goes to the end of a text set.)
        self.review.update(cx, |f, cx| {
            f.set_text(text, cx);
            f.set_selection(0..0, cx);
        });
        self.step = step;
        self.refused = None;
    }

    /// Whether there is a My Work to show: an agent started here, an issue
    /// or a pull request; or there was, and it can't be read now.
    fn has_work(&self) -> bool {
        !self.works.is_empty() || !self.items.is_empty() || self.had_work && (self.signed_in.is_none() || self.failed.is_some())
    }

    /// The width a page has.
    fn room(&self, cx: &Cx<Self>) -> f32 {
        f32::from(cx.viewport_size().width) - 2.0 * (m::WINDOW_INSET + if self.has_work() { m::BOX_INSET } else { 0.0 })
    }

    fn place(&self) -> Place {
        self.place.unwrap_or(if self.rex { Place::Rex } else { Place::Terminal })
    }

    /// Whether the agents started here still run, asked off the looper.
    fn look_at_agents(&self, cx: &mut Cx<Self>) {
        if !self.demo && !self.works.is_empty() {
            let works = self.works.clone();
            cx.work(move || work::look(&works), Msg::Looks);
        }
    }

    fn keep_works(&self) {
        if !self.demo {
            olo_kit_base::store::save(works_file(), &self.works);
        }
    }

    /// Whether the place chosen can be used, asked off the looper.
    fn check_place(&self, cx: &mut Cx<Self>) {
        if !self.demo {
            let place = self.place();
            cx.work(move || place.missing(), move |why| Msg::Missing(place, why));
        }
    }

    /// Makes the worktree and starts the agent in it, off the looper.
    fn start(&mut self, cx: &mut Cx<Self>) {
        if self.busy || self.step != Step::Plan {
            return;
        }
        let (Some(copy), Some(agent)) = (self.copy.clone(), self.agents.get(self.agent).cloned()) else { return };
        let (name, brief, under) = (self.branch.read(cx).text().trim().to_owned(), self.review.read(cx).text().to_owned(), self.worktrees.clone());
        if self.demo {
            self.refused = Some("Nothing is started from the demo.".into());
            return;
        }
        let title = report::title(self.what.read(cx).text());
        self.busy = true;
        self.refused = None;
        let place = self.place();
        cx.work(move || work::begin(place, &agent, &copy, &under, &name, &title, &brief), Msg::Started);
    }

    /// The page empty again: the report has gone where it was going.
    fn clear(&mut self, cx: &mut Cx<Self>) {
        (self.step, self.crash) = (Step::Write, None);
        for field in [&self.title, &self.what, &self.review] {
            field.update(cx, |f, cx| f.set_text("", cx));
        }
        self.similar.clear();
        if !self.demo {
            olo_kit_base::store::save(draft_file(), &self.draft(cx));
        }
    }

    fn post(&mut self, cx: &mut Cx<Self>) {
        if self.busy || self.step != Step::Post {
            return;
        }
        if self.title.read(cx).text().trim().is_empty() {
            return;
        }
        let (title, body) = (self.title.read(cx).text().trim().to_owned(), self.review.read(cx).text().to_owned());
        if self.signed_in != Some(true) {
            // No sign-in of Olo's: GitHub's own page, filled in, where
            // the person posts it themselves.
            match github::new_issue_page(&title, &body) {
                Some(url) => open(url),
                None => {
                    olo_kit::clipboard::write(olo_kit::ClipboardItem::new_string(body));
                    open(format!("https://github.com/{}/issues/new", github::repo()));
                    self.refused = Some(olo_kit::words::tr("The report is too long to hand to the browser, so it was copied. Paste it into GitHub’s page.").into());
                }
            }
            return;
        }
        if self.demo {
            self.refused = Some("Nothing is posted from the demo.".into());
            return;
        }
        self.busy = true;
        self.refused = None;
        cx.work(move || Client::new().and_then(|c| c.post(&title, &body)), Msg::Posted);
    }

    fn menus(&self, cx: &Cx<Self>) -> Vec<Menu> {
        let mut view = Menu::new("View");
        if self.has_work() {
            view = view.item("Report", "report").checked(!self.work).item("My Work", "my-work").checked(self.work).separator();
        }
        let (one, agent) = (self.work && self.chosen().is_some(), self.work && self.chosen_work().is_some());
        vec![
            Menu::new("File")
                .app_items(None)
                .item("Post Issue…", "review")
                .enabled(!self.work && self.step == Step::Write && self.ready(cx))
                .item("Work on It…", "plan")
                .enabled(!self.work && self.step == Step::Write && self.ready(cx))
                .separator()
                .item("Open on GitHub", "open-item")
                .enabled(one)
                .item("Copy Link", "copy-link")
                .enabled(one)
                .separator()
                .item("Open Agent", "open-item")
                .enabled(agent)
                .item("Show in Tracker", "show-folder")
                .enabled(agent)
                .item("Remove from List", "forget")
                .enabled(agent)
                .separator()
                .item("Sign In to GitHub…", "sign-in")
                .enabled(self.signed_in == Some(false))
                .close_quit(),
            view.item("Refresh", "refresh").key("r").enabled(!self.looking),
        ]
    }

    fn chosen(&self) -> Option<&Item> {
        match self.row(self.list.app_row(self.list.selected_row()?))? {
            Row::Item(i) => Some(i),
            Row::Agent(_) => None,
        }
    }

    fn chosen_work(&self) -> Option<&Work> {
        match self.row(self.list.app_row(self.list.selected_row()?))? {
            Row::Agent(w) => Some(w),
            Row::Item(_) => None,
        }
    }

    /// My Work's row `r`: the agents started here, then what is on GitHub.
    fn row(&self, r: usize) -> Option<Row<'_>> {
        match r.checked_sub(self.works.len()) {
            None => self.works.get(r).map(Row::Agent),
            Some(r) => self.items.get(r).map(Row::Item),
        }
    }

    // ---- what it shows --------------------------------------------------

    /// A field of several lines in a well that fills its room. A press
    /// anywhere in the well is in the field, under its last line too.
    fn well(&self, field: &Child<TextField>, scroll: &ScrollHandle, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        let pressed = field.downgrade();
        let well = ScrollView::new(scroll)
            .auto_hide(true)
            .focused(field.read(cx).is_focused())
            .background(p.document_background)
            .margin(m::TIGHT / 2.0, m::TIGHT / 2.0)
            .child(div().flex().flex_col().px(px(m::TIGHT)).child(field));
        div().size_full().on_mouse_down(MouseButton::Left, cx.listener(move |_: &mut Contribute, _: &MouseDownEvent, cx| pressed.focus(cx))).child(well).into_element()
    }

    fn report(&mut self, cx: &mut Cx<Self>) -> Element {
        let width = self.room(cx) - m::TIGHT;
        // (Its fields keep off the bar there is where it scrolls; the foot
        // under it ends where they do.)
        let mut form = div().size_full().min_h(px(FORM)).pr(px(m::TIGHT)).flex().flex_col().gap(px(m::SPACING));
        form = form.child(
            div()
                .flex_1()
                .min_h(px(110.0))
                .flex()
                .flex_col()
                .gap(px(m::TIGHT))
                .child(StringView::new("What went wrong, or what would you like Olo to do?").wrap(true))
                .child(div().flex_1().min_h_0().child(self.well(&self.what, &self.what_scroll, cx))),
        );
        if !self.similar.is_empty() {
            let mut like = div().w_full().flex().flex_col().gap(px(m::TIGHT)).child(StringView::new("Already on GitHub. Is it one of these?").dim(true).wrap(true));
            for i in &self.similar {
                let label = format!("#{} {} ({})", i.number, i.title, olo_kit::words::tr(i.status.words()));
                like = like.child(div().w_full().min_w_0().child(LinkButton::new(label).id(format!("like-{}", i.number)).cut().on_click(cx.msg(Msg::OpenUrl(i.url.clone())))));
            }
            form = form.child(like);
        }
        if !self.crashes.is_empty() {
            let mut names: Vec<SharedString> = vec![olo_kit::words::tr("None").into()];
            names.extend(self.crashes.iter().map(|c| {
                let ago = olo_kit::ago::ago_ms(c.at_ms, olo_kit::ago::long);
                let what: String = c.what.lines().next().unwrap_or_default().chars().take(60).collect();
                SharedString::from(format!("{}, {ago}: {what}", c.name()))
            }));
            form = form.child(MenuField::new("crash", names, self.crash.map_or(0, |i| i + 1)).label("Crash report:").width(width).on_change(cx.msg_with(|i: &usize| Msg::Crash(*i))));
        }
        form = form.child(CheckBox::new("Include the versions of Olo, the system and the kernel", self.system).wrap().on_toggle(cx.msg_with(|on: &bool| Msg::System(*on))));
        let said: Element = match &self.posted {
            Some(i) => LinkButton::new(olo_kit::tr!("Posted as #{}", i.number)).id("posted").cut().on_click(cx.msg(Msg::OpenUrl(i.url.clone()))).into_element(),
            _ => div().into_element(),
        };
        let ready = self.ready(cx);
        let foot = footer(
            said,
            vec![
                Button::new("Work on It…").enabled(ready).on_click(cx.msg(Msg::Plan)).into_element(),
                Button::new("Post Issue…").default(true).enabled(ready).on_click(cx.msg(Msg::Review)).into_element(),
            ],
        );
        let form = ScrollView::new(&self.form_scroll).auto_hide(true).border(false).background(theme::palette().panel_background).child(form);
        div().size_full().flex().flex_col().gap(px(m::SPACING)).child(div().flex_1().min_h_0().child(form)).child(div().w_full().flex_shrink_0().pr(px(m::TIGHT)).child(foot)).into_element()
    }

    /// Where the agent works, which one, and all it is told.
    fn plan(&mut self, cx: &mut Cx<Self>) -> Element {
        let width = self.room(cx) - m::TIGHT;
        let divider = divider_for(&["Copy of Olo:", "Branch:", "Agent:", "Run in:"]);
        let label = |text: &'static str| div().w(px(divider)).flex_shrink_0().child(StringView::new(text));
        let copy = match &self.copy {
            Some(path) => StringView::new(tilde(path)).name(true),
            None => StringView::new("None found").dim(true),
        };
        let choose = Button::new("Choose…").small().enabled(!self.busy).on_click(cx.msg(Msg::Choose));
        let mut form = div()
            .size_full()
            .min_h(px(FORM))
            .pr(px(m::TIGHT))
            .flex()
            .flex_col()
            .gap(px(m::STACK))
            .child(div().w_full().flex().items_center().child(label("Copy of Olo:")).child(div().flex_1().min_w_0().child(copy)).child(choose))
            .child(TextControl::new(cx, &self.branch).label("Branch:").divider(divider));
        form = if self.agents.is_empty() {
            form.child(
                div().w_full().flex().items_center().child(label("Agent:")).child(div().flex_1().min_w_0().child(StringView::new("Install Claude Code, Codex or pi first").dim(true).wrap(true))),
            )
        } else {
            let names: Vec<SharedString> = self.agents.iter().map(|a| a.name.into()).collect();
            form.child(MenuField::new("agent", names, self.agent).label("Agent:").divider(divider).width(width.min(divider + 200.0)).on_change(cx.msg_with(|i: &usize| Msg::Agent(*i))))
        };
        let places: Vec<SharedString> = Place::ALL.iter().map(|p| p.name().into()).collect();
        let place = Place::ALL.iter().position(|p| *p == self.place()).unwrap_or(0);
        form = form.child(MenuField::new("place", places, place).label("Run in:").divider(divider).width(width.min(divider + 200.0)).on_change(cx.msg_with(|i: &usize| Msg::Place(*i))));
        form = form.child(
            div()
                .flex_1()
                .min_h(px(110.0))
                .flex()
                .flex_col()
                .gap(px(m::TIGHT))
                .child(StringView::new("The agent is told this. Change anything you like.").wrap(true))
                .child(div().flex_1().min_h_0().child(self.well(&self.review, &self.review_scroll, cx))),
        );
        let why = match (&self.refused, &self.copy, &self.missing) {
            (Some(why), ..) => Some(why.clone()),
            (_, None, _) => Some(olo_kit::tr!("Clone {} first, or choose the folder it is in.", github::repo())),
            (_, _, missing) => missing.clone(),
        };
        let ready = !self.busy && self.copy.is_some() && !self.agents.is_empty() && self.missing.is_none();
        let foot = footer(
            div().into_element(),
            vec![
                Button::new("Back").enabled(!self.busy).on_click(cx.msg(Msg::Back)).into_element(),
                Button::new(if self.busy { "Starting…" } else { "Start Agent" }).default(true).enabled(ready).on_click(cx.msg(Msg::Start)).into_element(),
            ],
        );
        let form = ScrollView::new(&self.form_scroll).auto_hide(true).border(false).background(theme::palette().panel_background).child(form);
        let mut page = div().size_full().flex().flex_col().gap(px(m::SPACING)).child(div().flex_1().min_h_0().child(form));
        if let Some(why) = why {
            page = page.child(inline_error(why));
        }
        page.child(div().w_full().flex_shrink_0().pr(px(m::TIGHT)).child(foot)).into_element()
    }

    fn reviewed(&mut self, cx: &mut Cx<Self>) -> Element {
        let here = self.signed_in == Some(true);
        let detail = if here {
            olo_kit::tr!("Anyone can read an issue on {}. Take out anything private.", github::repo())
        } else {
            olo_kit::tr!("Olo isn’t signed in to GitHub, so your browser opens with this filled in for {}. Anyone can read it once you submit it there.", github::repo())
        };
        let titled = !self.title.read(cx).text().trim().is_empty();
        let mut page = div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .child(Banner::inline(Tone::Note, "This will be public", detail))
            .child(TextControl::new(cx, &self.title).label("Title:"))
            .child(div().flex_1().min_h(px(40.0)).child(self.well(&self.review, &self.review_scroll, cx)));
        if let Some(why) = &self.refused {
            page = page.child(inline_error(why.clone()));
        }
        let post = match (here, self.busy) {
            (_, true) => "Posting…",
            (true, _) => "Post Issue",
            (false, _) => "Open in Browser",
        };
        page.child(footer(
            div().into_element(),
            vec![
                Button::new("Back").enabled(!self.busy).on_click(cx.msg(Msg::Back)).into_element(),
                Button::new(post).default(true).enabled(!self.busy && titled).on_click(cx.msg(Msg::Post)).into_element(),
            ],
        ))
        .into_element()
    }

    fn my_work(&mut self, cx: &mut Cx<Self>) -> Element {
        let width = f32::from(cx.viewport_size().width);
        let refresh = Button::new("Refresh").enabled(!self.looking).on_click(cx.msg(Msg::Refresh)).into_element();
        if self.items.is_empty() && self.works.is_empty() {
            let compact = f32::from(cx.viewport_size().height) < 360.0;
            let empty = match &self.failed {
                Some(why) => EmptyState::new("Your Work Couldn’t Be Read").icon("github").detail(why.clone()),
                None => EmptyState::new("Asking GitHub…").icon("github"),
            };
            return div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(m::SPACING))
                .child(div().flex_1().min_h_0().child(empty.compact(compact)))
                .child(footer(div().into_element(), vec![refresh]))
                .into_element();
        }
        // (The title takes what the others leave; the kind, then the
        // time, go where the window is narrow.)
        let (kinds, times) = (width >= 620.0, width >= 480.0);
        let fixed = 52.0 + 112.0 + if kinds { 96.0 } else { 0.0 } + if times { 92.0 } else { 0.0 };
        let room = self.room(cx) - fixed - 24.0;
        let mut columns = vec![Column::new("No.", 52.0).right(), Column::new("Title", room.max(90.0)), Column::new("Status", 112.0)];
        // What each column shows: 0 number, 1 title, 2 status, 3 kind, 4 time.
        let mut shows = vec![0, 1, 2];
        if kinds {
            columns.push(Column::new("Kind", 96.0));
            shows.push(3);
        }
        if times {
            columns.push(Column::new("Updated", 92.0));
            shows.push(4);
        }
        let keys = shows.clone();
        let count = self.works.len() + self.items.len();
        let sorts: Vec<[SortKey; 5]> = (0..count)
            .filter_map(|r| self.row(r))
            .map(|row| {
                let (number, rank) = match row {
                    Row::Agent(w) => (0.0, usize::from(!w.running)),
                    Row::Item(i) => (i.number as f64, 2 + i.status.rank() as usize),
                };
                [SortKey::Number(number), SortKey::Text(row.title().to_owned()), SortKey::Rank(rank as _), SortKey::Text(row.kind().to_owned()), SortKey::Time(row.at())]
            })
            .collect();
        self.list.sort_rows(cx, count, |r, column| sorts[r][keys[column]].clone());
        // (Said here, in the body, so the window says them again as they
        // change.)
        let ages: Vec<String> = (0..count).filter_map(|r| self.row(r)).map(|row| olo_kit::ago::ago_secs(row.at(), olo_kit::ago::short)).collect();
        let list = ColumnListView::new(cx, "work", &self.list, columns, count, move |v: &Self, cell, g| {
            let r = v.list.app_row(cell.row);
            let Some(row) = v.row(r) else { return };
            match shows[cell.column] {
                0 => {
                    if let Row::Item(i) = row {
                        cell.text(g, format!("#{}", i.number));
                    }
                }
                1 => cell.text(g, row.title().to_owned()),
                2 => {
                    let bold = matches!(row, Row::Item(i) if i.status.needs_you());
                    let ink = cell.text_color;
                    cell.text_with(g, row.status(), style::ui_font(if bold { FontWeight::BOLD } else { FontWeight::NORMAL }), ink);
                }
                3 => cell.text(g, row.kind()),
                _ => cell.text(g, ages.get(r).cloned().unwrap_or_default()),
            }
        })
        .on_sort(|_, _| {})
        // (Open on GitHub goes by what is chosen.)
        .on_select(cx.listener(|_: &mut Contribute, _: &(), cx| cx.invalidate()))
        .row_key(|v, r| match v.row(v.list.app_row(r)) {
            Some(Row::Item(i)) => i.number,
            // (No issue has a number this high.)
            Some(Row::Agent(w)) => u64::MAX - w.started as u64,
            None => 0,
        })
        .type_select(|v, r| v.row(v.list.app_row(r)).map(|row| row.title().to_owned()).unwrap_or_default().into())
        .on_open(cx.msg_with(|r: &usize| Msg::Open(*r)))
        .on_context(cx.msg_with(|(r, at): &(usize, Point<Pixels>)| Msg::Context(*r, *at)));
        let waiting = self.items.iter().filter(|i| i.status.needs_you()).count();
        let said: Element = match (&self.failed, waiting, self.looking) {
            (Some(why), ..) => inline_error(why.clone()),
            (_, _, true) => StringView::new("Asking GitHub…").dim(true).into_element(),
            (_, 0, _) => StringView::new("Nothing needs you").dim(true).cut(true).into_element(),
            (_, 1, _) => StringView::new("1 needs you").cut(true).into_element(),
            (_, n, _) => StringView::new(olo_kit::tr!("{} need you", n)).cut(true).into_element(),
        };
        let open = match self.chosen_work() {
            Some(w) if w.running => "Open Agent",
            Some(_) => "Continue Agent",
            None => "Open on GitHub",
        };
        let open =
            Button::new(open).default(true).enabled(self.list.selected_row().is_some()).on_click(cx.listener(|v: &mut Contribute, _: &olo_kit::ClickEvent, cx| v.open_chosen(cx))).into_element();
        div().size_full().flex().flex_col().gap(px(m::SPACING)).child(div().flex_1().min_h_0().child(list)).child(footer(said, vec![refresh, open])).into_element()
    }

    fn open_chosen(&self, cx: &mut Cx<Self>) {
        if let Some(w) = self.chosen_work() {
            if !self.demo {
                let work = w.clone();
                cx.work(move || work::resume(&work), Msg::Resumed);
            }
            return;
        }
        if let Some(i) = self.chosen() {
            open(i.url.clone());
        }
    }
}

/// A row of My Work.
enum Row<'a> {
    Agent(&'a Work),
    Item(&'a Item),
}

impl Row<'_> {
    fn title(&self) -> &str {
        match self {
            Row::Agent(w) => &w.title,
            Row::Item(i) => &i.title,
        }
    }

    fn status(&self) -> &'static str {
        olo_kit::words::tr(match self {
            Row::Agent(w) if w.running => "Agent Running",
            Row::Agent(_) => "Agent Stopped",
            Row::Item(i) => i.status.words(),
        })
    }

    fn kind(&self) -> &'static str {
        match self {
            Row::Agent(w) => w.place.name(),
            Row::Item(i) => kind_of(i),
        }
    }

    /// When it last changed, or the agent was started.
    fn at(&self) -> i64 {
        match self {
            Row::Agent(w) => w.started,
            Row::Item(i) => i.updated,
        }
    }
}

/// `works` with whether each runs, those whose folder is gone left out.
fn seen(works: Vec<Work>) -> Vec<Work> {
    let found = work::look(&works);
    works.into_iter().zip(found).filter_map(|(w, (_, running))| Some(Work { running: running?, ..w })).collect()
}

/// `path` with the home folder as `~`.
fn tilde(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    home.and_then(|h| path.strip_prefix(h).ok().map(|rest| format!("~/{}", rest.display()))).unwrap_or_else(|| path.display().to_string())
}

fn kind_of(i: &Item) -> &'static str {
    olo_kit::words::tr(if i.pull_request { "Pull Request" } else { "Issue" })
}

/// Words at the left, buttons at the right.
fn footer(said: Element, buttons: Vec<Element>) -> Element {
    div().w_full().flex_shrink_0().flex().items_center().gap(px(m::SPACING)).child(div().flex_1().min_w_0().child(said)).children(buttons).into_element()
}

/// Open a page in the browser (on a thread of its own).
fn open(url: String) {
    std::thread::spawn(move || {
        if let Err(e) = olo_xdg::open::open(&olo_xdg::open::Target::Url(url)) {
            eprintln!("olo-contribute: open a page: {e}");
        }
    });
}

impl View for Contribute {
    type Message = Msg;

    fn message(&mut self, message: Msg, cx: &mut Cx<Self>) {
        match message {
            Msg::Tab(i) => {
                self.work = i == 1;
                if self.work {
                    self.look_at_agents(cx);
                }
            }
            Msg::Typed => {
                self.posted = None;
                self.similar = report::similar(&report::title(self.what.read(cx).text()), &self.issues);
            }
            Msg::Crash(i) => self.crash = i.checked_sub(1),
            Msg::System(on) => self.system = on,
            Msg::Local(local) => {
                let Local { crashes, system, copy, worktrees, agents, rex, works } = *local;
                (self.crashes, self.system_text, self.copy, self.worktrees, self.agents) = (crashes, system, copy, worktrees, agents);
                (self.rex, self.works) = (rex, works);
            }
            Msg::Review => self.read_through(Step::Post, cx),
            Msg::Plan => self.read_through(Step::Plan, cx),
            Msg::Back => (self.step, self.refused) = (Step::Write, None),
            Msg::Agent(i) => self.agent = i,
            Msg::Place(i) => {
                (self.place, self.missing, self.refused) = (Place::ALL.get(i).copied(), None, None);
                self.check_place(cx);
            }
            Msg::Missing(place, why) if place == self.place() => self.missing = why,
            Msg::Choose => {
                let to = cx.messenger();
                let from = self.copy.clone().or_else(|| std::env::var_os("HOME").map(PathBuf::from)).unwrap_or_else(|| "/".into());
                let _ = olo_kit::file_panel::show_here(cx, "Choose Your Copy of Olo", olo_kit::file_panel::FilePanel::folder(from), move |answer| {
                    if let olo_kit::file_panel::PanelResult::Chosen(path) = answer.result {
                        // (On the panel's looper: looked at on a thread.)
                        std::thread::spawn(move || to.send(Msg::Chosen(work::copy_of_olo(&path))));
                    }
                });
                return;
            }
            Msg::Chosen(Some(copy)) => (self.copy, self.refused) = (Some(copy), None),
            Msg::Chosen(None) => self.refused = Some(olo_kit::tr!("That folder isn’t a clone of {}.", github::repo())),
            Msg::Start => self.start(cx),
            Msg::Started(answer) => {
                self.busy = false;
                match answer {
                    Ok(work) => {
                        self.clear(cx);
                        self.works.insert(0, work);
                        self.keep_works();
                        self.work = true;
                    }
                    Err(why) => self.refused = Some(why),
                }
            }
            Msg::Looks(found) => {
                let had = self.works.len();
                self.works.retain_mut(|w| match found.iter().find(|(folder, _)| *folder == w.folder) {
                    Some((_, None)) => false,
                    Some((_, Some(running))) => {
                        w.running = *running;
                        true
                    }
                    None => true,
                });
                if self.works.len() != had {
                    self.keep_works();
                }
            }
            Msg::Resumed(Ok(work)) => {
                if let Some(w) = self.works.iter_mut().find(|w| w.folder == work.folder) {
                    *w = work;
                }
                self.failed = None;
                self.keep_works();
            }
            Msg::Resumed(Err(why)) => self.failed = Some(why),
            Msg::Post => self.post(cx),
            Msg::Posted(answer) => {
                self.busy = false;
                match answer {
                    Ok(item) => {
                        self.clear(cx);
                        self.items.insert(0, item.clone());
                        github::in_order(&mut self.items);
                        self.posted = Some(item);
                    }
                    Err(why) => self.refused = Some(why),
                }
            }
            Msg::Refresh => {
                self.look(cx);
                self.look_at_agents(cx);
            }
            Msg::Looked(which, looked) if which == self.looks => {
                self.looking = false;
                self.looked = Some(Instant::now());
                self.signed_in = Some(looked.signed_in);
                match looked.mine {
                    Ok(items) => (self.items, self.failed) = (items, None),
                    // What was shown stays, with why it is old.
                    Err(why) => self.failed = Some(why),
                }
                if !looked.issues.is_empty() {
                    self.issues = looked.issues;
                    self.similar = report::similar(&report::title(self.what.read(cx).text()), &self.issues);
                }
            }
            Msg::Open(r) => {
                self.list.select_row(r);
                self.open_chosen(cx);
                return;
            }
            Msg::OpenUrl(url) => return open(url),
            Msg::Context(r, at) => {
                self.list.select_row(r);
                let menu = if self.chosen_work().is_some() {
                    Menu::new("").item("Open Agent", "open-item").item("Show in Tracker", "show-folder").separator().item("Remove from List", "forget")
                } else {
                    Menu::new("").item("Open on GitHub", "open-item").item("Copy Link", "copy-link")
                };
                let view = cx.view_ref();
                menu::context_menu(cx, menu, at, move |command, cx| {
                    let command = command.to_owned();
                    view.update(cx, move |v: &mut Contribute, cx| {
                        v.command(&command, cx);
                    });
                });
            }
            Msg::SignIn => {
                let _ = olo_xdg::spawn_detached("olo-preferences integrations");
                return;
            }
            _ => return,
        }
        // (Its last row gone, so is the tab.)
        self.work &= self.has_work();
        cx.invalidate();
    }

    fn command(&mut self, command: &str, cx: &mut Cx<Self>) -> bool {
        match command {
            "review" => cx.send(Msg::Review),
            "plan" => cx.send(Msg::Plan),
            "sign-in" => cx.send(Msg::SignIn),
            "refresh" => cx.send(Msg::Refresh),
            "report" => cx.send(Msg::Tab(0)),
            "my-work" => cx.send(Msg::Tab(1)),
            "open-item" => self.open_chosen(cx),
            "show-folder" => {
                if let Some(w) = self.chosen_work() {
                    let folder = w.folder.clone();
                    std::thread::spawn(move || olo_xdg::open::open(&olo_xdg::open::Target::Path(folder)));
                }
            }
            "forget" => {
                if let Some(folder) = self.chosen_work().map(|w| w.folder.clone()) {
                    self.works.retain(|w| w.folder != folder);
                    self.keep_works();
                    self.work &= self.has_work();
                    cx.invalidate();
                }
            }
            "copy-link" => {
                if let Some(i) = self.chosen() {
                    olo_kit::clipboard::write(olo_kit::ClipboardItem::new_string(i.url.clone()));
                }
            }
            "close" => cx.close_window(),
            "quit" => olo_kit::quit(),
            _ => return false,
        }
        true
    }

    fn window_activated(&mut self, active: bool, cx: &mut Cx<Self>) {
        // (Signed in meanwhile, in Preferences: asked again at once.)
        if active && self.looked.is_some_and(|at| at.elapsed() > STALE || self.signed_in == Some(false)) {
            self.look(cx);
            cx.invalidate();
        }
        if active && self.work {
            self.look_at_agents(cx);
        }
        // (Set up meanwhile, in its own window.)
        if active && self.step == Step::Plan && self.missing.is_some() {
            self.check_place(cx);
        }
    }

    fn save_state(&mut self, cx: &mut Cx<Self>) -> Option<String> {
        serde_json::to_string(&self.draft(cx)).ok()
    }

    fn window_closing(&mut self, cx: &mut Cx<Self>) {
        if !self.demo {
            olo_kit_base::store::save(draft_file(), &self.draft(cx));
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let bar = MenuBar::of(self, cx, |v, cx| v.menus(cx));
        let page = match (self.work, self.step) {
            (true, _) => self.my_work(cx),
            (_, Step::Post) => self.reviewed(cx),
            (_, Step::Plan) => self.plan(cx),
            (_, Step::Write) => self.report(cx),
        };
        let page = if self.has_work() {
            TabView::new("pages", vec!["Report".into(), "My Work".into()], usize::from(self.work)).on_select(cx.msg_with(|i: &usize| Msg::Tab(*i))).child(page).into_element()
        } else {
            page
        };
        div().size_full().flex().flex_col().child(bar).child(div().flex_1().min_h_0().p(px(m::WINDOW_INSET)).child(page)).into_element()
    }
}

/// A state the window shows, for the layout lint (lint.rs).
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub enum LintState {
    Empty,
    Written,
    Review,
    Plan,
    NoArmada,
    NoCopy,
    Refused,
    SignedOut,
    Work,
    AskingWork,
    WorkFailed,
}

#[cfg(test)]
impl Contribute {
    pub fn for_lint(state: LintState, cx: &mut Cx<Contribute>) -> Contribute {
        let written = Draft {
            what: "Deskbar leaves a wide gap between the date and the time. I put Deskbar along the top.\nThe date and the time stand far apart.\n\nI expected them side by side.".into(),
            ..Draft::default()
        };
        let draft = if matches!(state, LintState::Empty) { Draft::default() } else { written };
        let mut v = Contribute::of(draft, true, cx);
        v.signed_in = Some(true);
        v.system_text = "- Olo: 2026.12.18\n- System: Fedora Linux 44\n- Kernel: 7.3.6 (x86_64)".into();
        v.crashes = vec![Crash {
            file: "olo-deskbar-1-1.json".into(),
            program: "olo-deskbar".into(),
            at_ms: 1_766_000_000_000,
            what: "index out of bounds: the len is 3 but the index is 3".into(),
            place: "apps/deskbar/src/main.rs:100:5".into(),
            thread: "main".into(),
            backtrace: "0: deskbar::main".into(),
        }];
        let refused = "No answer from GitHub (timeout: global). Look in My Work before you post again: the issue may be there.";
        match state {
            LintState::Empty => {}
            LintState::Written => {
                v.similar = demo::issues().into_iter().take(3).collect();
                v.crash = Some(0);
            }
            LintState::Review => v.read_through(Step::Post, cx),
            LintState::Plan => {
                v.copy = Some("/home/zoe/src/olo".into());
                v.agents = vec![Agent { name: "Claude Code", bin: "claude", program: "/usr/bin/claude".into() }];
                v.read_through(Step::Plan, cx);
                v.refused = Some("There is a branch called deskbar-leaves-a-wide-gap already. Choose another name.".into());
            }
            LintState::NoArmada => {
                v.copy = Some("/home/zoe/src/olo".into());
                v.agents = vec![Agent { name: "Claude Code", bin: "claude", program: "/usr/bin/claude".into() }];
                v.read_through(Step::Plan, cx);
                (v.place, v.missing) = (Some(Place::Armada), Some("Armada isn’t running on this computer. Set up this computer as a host in Olo Agent Armada first.".into()));
            }
            LintState::NoCopy => v.read_through(Step::Plan, cx),
            LintState::Refused => {
                v.read_through(Step::Post, cx);
                v.refused = Some(refused.into());
            }
            LintState::SignedOut => {
                v.read_through(Step::Post, cx);
                v.signed_in = Some(false);
            }
            LintState::Work => (v.work, v.items, v.works) = (true, demo::mine(), demo::works()),
            LintState::AskingWork => (v.work, v.had_work, v.signed_in) = (true, true, None),
            LintState::WorkFailed => (v.work, v.had_work, v.failed) = (true, true, Some(refused.into())),
        }
        v
    }
}
