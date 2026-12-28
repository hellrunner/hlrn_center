//! The window: groups on the left, programs of the chosen group on the right.
use crate::carry;
use crate::catalog::{Group, Item, Own, Source, parse};
use crate::demo;
use crate::engine::{self, Engine, Found, Here, Job, Search, State, Status, Winget, in_group};
use crate::look::default_home;
use crate::store::{self, Set, Settings};
use crate::theme::*;
use crate::win;
use eframe::egui::{self, Color32, RichText};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, mpsc};
use std::time::Duration;

pub const SIZE: [f32; 2] = [880.0, 640.0];
const LIST: f32 = 220.0;
const GREEN: Color32 = Color32::from_rgb(120, 178, 110);
const AMBER: Color32 = Color32::from_rgb(222, 160, 72);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Page {
    /// None: all programs.
    List(Option<Group>),
    /// Everything in the queue.
    Work,
    /// What is installed on this computer and not in the list.
    Here,
    Settings,
    /// Only for `--demo`: the list with a finished search.
    Search,
}

/// What a click inside the list asks for; done after the list is drawn.
enum Act {
    Tick(String),
    Open(PathBuf),
    Site(String),
    Remove(Item),
    Forget(String),
    Hold(String),
    Notes(String),
    Link(Item),
}

pub struct App {
    demo: bool,
    engine: Engine,
    page: Page,
    ticked: BTreeSet<String>,
    /// The key of a program whose removal was asked for once.
    sure: Option<String>,
    /// The own link being typed.
    own: Own,
    own_error: Option<String>,
    /// The text in the search field.
    find: String,
    /// The key of a program whose news are open.
    notes: Option<String>,
    set_link: String,
    /// Programs whose settings can be saved.
    present: Vec<&'static str>,
    message: Option<(String, Color32)>,
    settings: Settings,
    saved: Settings,
    folder: String,
    home: String,
    /// A file dialog lives in its own thread: true for saving.
    files: (mpsc::Sender<(bool, PathBuf)>, mpsc::Receiver<(bool, PathBuf)>),
    art: Art,
    /// Where to put a picture of the window, see `HLRN_SHOT`.
    shot: Option<PathBuf>,
}

impl App {
    pub fn new(ctx: &egui::Context, demo: bool, page: Page) -> Self {
        let mut app = Self::build(ctx, demo, page);
        if demo && page == Page::Search {
            (app.page, app.find) = (Page::List(None), "fire".into());
            demo::search(&mut app.engine.shared.state());
        }
        app
    }

    fn build(ctx: &egui::Context, demo: bool, page: Page) -> Self {
        setup_style(ctx);
        let dir = if demo { None } else { store::data_dir() };
        let settings = dir.as_deref().map(Settings::load).unwrap_or_default();
        let wake = ctx.clone();
        let engine = Engine { shared: Arc::default(), dir, wake: Arc::new(move || wake.request_repaint()) };
        let settings = if demo { Settings { folder: r"D:\Загрузки".into(), home: r"D:\Программы".into(), ..settings } } else { settings };
        if demo {
            let mut s = engine.shared.state();
            demo::fill(&mut s);
            if page == Page::Work {
                demo::work(&mut s);
            }
        } else {
            let own = engine.dir.as_deref().map(|d| store::load(d, "own.json")).unwrap_or_default();
            {
                let mut s = engine.shared.state();
                s.pending = engine.dir.as_deref().map(|d| store::load(d, "restore.json")).unwrap_or_default();
                s.facts.held = settings.held.clone();
                s.facts.home = settings.home.clone();
                s.set_own(own);
            }
            engine::sweep_all(&settings.home, &engine.dir.as_deref().map(|d| store::load(d, "installed.json")).unwrap_or_default());
            engine.check();
        }
        Self {
            demo,
            engine,
            page,
            ticked: BTreeSet::new(),
            sure: None,
            own: Own { name: String::new(), link: String::new() },
            own_error: None,
            find: String::new(),
            notes: None,
            set_link: String::new(),
            present: if demo { vec!["MSI Afterburner", "qBittorrent", "VLC"] } else { carry::present().iter().map(|p| p.name).collect() },
            message: None,
            folder: settings.folder.display().to_string(),
            home: settings.home.display().to_string(),
            saved: settings.clone(),
            settings,
            files: mpsc::channel(),
            art: Art::new(ctx),
            shot: std::env::var_os("HLRN_SHOT").map(PathBuf::from),
        }
    }

    fn start(&mut self, keys: Vec<String>) {
        if self.demo || keys.is_empty() {
            return;
        }
        for k in &keys {
            self.ticked.remove(k);
        }
        self.message = None;
        self.page = Page::Work;
        self.engine.work(keys, self.settings.folder.clone());
    }

    fn save_own(&mut self, own: Vec<Own>) {
        if let Some(d) = &self.engine.dir
            && let Err(e) = store::save(d, "own.json", &own)
        {
            self.message = Some((e, RED));
        }
        self.engine.shared.state().set_own(own);
    }

    fn title_bar(&mut self, ui: &mut egui::Ui) {
        let bar = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 34.0));
        if ui.interact(bar, ui.scope_id().with("title"), egui::Sense::drag()).drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        let (checking, working) = {
            let s = self.engine.shared.state();
            (s.checking, s.working)
        };
        ui.horizontal(|ui| {
            ui.add(egui::Image::new(&self.art.logo).fit_to_exact_size(egui::vec2(30.0, 30.0)));
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(8.0);
            ui.label(mono("hlrn_", 21.0, RED));
            ui.label(mono("center", 21.0, TEXT));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if close_button(ui) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if minimize_button(ui) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
                ui.add_space(6.0);
                if ui.selectable_label(self.page == Page::Settings, "Настройки").clicked() {
                    self.page = if self.page == Page::Settings { Page::List(None) } else { Page::Settings };
                }
                ui.add_space(4.0);
                if ui.add_enabled(!checking && !working && !self.demo, egui::Button::new("Проверить обновления")).clicked() {
                    self.engine.shared.state().jobs.clear();
                    self.engine.check();
                }
                if checking {
                    ui.add_space(8.0);
                    ui.spinner();
                }
            });
        });
    }

    fn groups(&mut self, ui: &mut egui::Ui) {
        let shared = self.engine.shared.clone();
        let s = shared.state();
        let mut row = |ui: &mut egui::Ui, page: Page, name: &str, right: String, tint: Color32| {
            let here = self.page == page;
            let r = ui.scope_builder(egui::UiBuilder::new().id_salt(name).sense(egui::Sense::click()), |ui| {
                let hover = ui.response().hovered();
                let (fill, edge) = if here { (BLOOD.gamma_multiply(0.45), RED.gamma_multiply(0.7)) } else { (veil(if hover { 22 } else { 10 }), veil(26)) };
                egui::Frame::new().fill(fill).stroke(egui::Stroke::new(1.0, edge)).corner_radius(2).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(bold(name, 14.5));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(RichText::new(right).size(13.0).color(tint)));
                    });
                });
            });
            if r.response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                (self.page, self.sure) = (page, None);
            }
        };
        for g in [None].into_iter().chain(Group::ALL.map(Some)) {
            let list: Vec<&Item> = in_group(&s.items, g).collect();
            let fresh = list.iter().filter(|i| s.status.get(&i.key).is_some_and(|x| x.update)).count();
            let (right, tint) = if fresh > 0 { (format!("новых: {fresh}"), AMBER) } else { (list.len().to_string(), DIM) };
            row(ui, Page::List(g), g.map_or("Все программы", Group::name), right, tint);
        }
        ui.add_space(6.0);
        let others = engine::others(&s).len();
        row(ui, Page::Here, "На этом компьютере", if others > 0 { others.to_string() } else { String::new() }, DIM);
        if !s.jobs.is_empty() {
            let left = s.jobs.values().filter(|j| j.busy()).count();
            let failed = s.jobs.values().filter(|j| matches!(j, Job::Failed(_))).count();
            let (right, tint) = if left > 0 { (format!("осталось {left}"), AMBER) } else if failed > 0 { (format!("ошибок: {failed}"), RED) } else { ("готово".into(), GREEN) };
            row(ui, Page::Work, "Установка", right, tint);
        }
    }

    /// Lines above the list: a new version of this program, trouble with winget or sites.
    fn notices(&mut self, ui: &mut egui::Ui) {
        let (me, winget, trouble, news, waiting, working) = {
            let s = self.engine.shared.state();
            let waiting: Vec<&str> = s.pending.iter().filter_map(|k| carry::place(&k.key)).map(|p| p.name).collect();
            (s.me.clone(), s.winget, s.trouble.clone(), s.news.clone(), waiting.join(", "), s.working)
        };
        if let Some(v) = me {
            notice(ui, GREEN, |ui| {
                ui.label(format!("Вышла новая версия hlrn_center: {v}"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(main_button("Обновить")).clicked() {
                        let ctx = ui.ctx().clone();
                        self.engine.update_me(move || ctx.send_viewport_cmd(egui::ViewportCommand::Close));
                    }
                });
            });
        }
        if matches!(winget, Winget::Missing | Winget::Fixing) {
            notice(ui, AMBER, |ui| {
                ui.label("В Windows не готов winget, без него большинство программ не поставить.");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if winget == Winget::Fixing {
                        ui.spinner();
                    } else if ui.add(main_button("Подготовить")).clicked() {
                        self.engine.repair_winget();
                    }
                });
            });
        }
        if let Some(t) = trouble {
            notice(ui, AMBER, |ui| _ = ui.add(egui::Label::new(RichText::new(t).size(13.0)).wrap()));
        }
        if !waiting.is_empty() {
            notice(ui, GREEN, |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!working, egui::Button::new("Не надо")).clicked() {
                        self.engine.set_pending(vec![]);
                    }
                    if ui.add_enabled(!working && !self.demo, main_button("Вернуть")).on_hover_text("Прежние настройки сохранятся в отдельной папке").clicked() {
                        self.engine.restore();
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| ui.add(egui::Label::new(format!("Можно вернуть настройки: {waiting}")).wrap()));
                });
            });
        }
        if let Some((t, c)) = self.message.clone().or(news.map(|t| (t, GREEN))) {
            notice(ui, c, |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Понятно").clicked() {
                        self.message = None;
                        self.engine.shared.state().news = None;
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| ui.add(egui::Label::new(t).wrap()));
                });
            });
        }
    }

    /// The field over the list: it narrows the list at once and asks winget on Enter.
    fn search_field(&mut self, ui: &mut egui::Ui) {
        let busy = self.engine.shared.state().search == Search::Busy;
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let typed = !self.find.trim().is_empty();
                let ask = ui.add_enabled(typed && !busy, main_button("Искать в winget")).on_hover_text("Тысячи программ из каталога Windows").clicked();
                let r = ui.add(egui::TextEdit::singleline(&mut self.find).hint_text("Найти программу").char_limit(60).margin(egui::Margin::symmetric(10, 6)).desired_width(ui.available_width()));
                if r.changed() {
                    let mut s = self.engine.shared.state();
                    if s.search != Search::Busy {
                        s.search = Search::None;
                    }
                }
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ask || enter && typed && !busy) && !self.demo {
                    self.engine.search(&self.find);
                }
            });
        });
    }

    /// What winget has found, without what the list has already.
    fn found(&mut self, ui: &mut egui::Ui) {
        let (search, known) = {
            let s = self.engine.shared.state();
            let known: BTreeSet<String> = s.items.iter().filter_map(|i| if let Source::Winget(id) = &i.source { Some(id.to_lowercase()) } else { None }).collect();
            (s.search.clone(), known)
        };
        let dim = |ui: &mut egui::Ui, t: &str| _ = ui.label(RichText::new(t).size(13.0).color(DIM));
        let list = match search {
            Search::None => return,
            Search::Busy => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    dim(ui, "Ищу в winget...");
                });
                return;
            }
            Search::Failed(e) => {
                ui.colored_label(RED, e);
                return;
            }
            Search::Ready(l) => l,
        };
        dim(ui, "Нашлось в winget");
        let list: Vec<Found> = list.into_iter().filter(|f| !known.contains(&f.id.to_lowercase())).collect();
        if list.is_empty() {
            dim(ui, "Ничего нового. Попробуй написать по-английски.");
        }
        for f in list {
            card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Добавить").clicked() {
                        self.add_found(&f);
                    }
                    ui.label(RichText::new(f.version.chars().take(16).collect::<String>()).size(13.0).color(DIM));
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.add(egui::Label::new(bold(f.name.as_str(), 14.5)).truncate());
                        ui.add(egui::Label::new(RichText::new(&f.id).size(12.5).color(DIM)).truncate());
                    });
                }));
            });
        }
    }

    fn add_found(&mut self, f: &Found) {
        let mut own = self.engine.shared.state().own.clone();
        let new = Own { name: f.name.clone(), link: f.id.clone() };
        if let Some(i) = new.item() {
            self.ticked.insert(i.key);
        }
        own.push(new);
        self.save_own(own);
        self.message = Some((format!("{}: добавлено в \"Свои ссылки\" и отмечено", f.name), GREEN));
        if !self.demo {
            self.engine.check();
        }
    }

    /// Installed programs that are not in the list: one click puts them there.
    fn here_page(&mut self, ui: &mut egui::Ui) {
        let (list, checking, winget) = {
            let s = self.engine.shared.state();
            (engine::others(&s), s.checking, s.winget)
        };
        let dim = |ui: &mut egui::Ui, t: &str| _ = ui.add(egui::Label::new(RichText::new(t).size(13.0).color(DIM)).wrap());
        if list.is_empty() {
            dim(ui, if checking && winget == Winget::Unknown { "Смотрю, что установлено..." } else if winget == Winget::Ready { "Всё, что здесь установлено, уже есть в наборе." } else { "Без winget список не получить." });
            return;
        }
        let (known, rest): (Vec<Here>, Vec<Here>) = list.into_iter().partition(|h| h.id.is_some());
        let mut add: Vec<Here> = vec![];
        if !known.is_empty() {
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(format!("Добавить все: {}", known.len())).clicked() {
                        add = known.clone();
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| dim(ui, "Установлено, но в наборе этого нет. После переустановки Windows поставится само."));
                });
            });
        }
        for h in &known {
            if here_row(ui, h, h.id.as_deref().unwrap_or_default(), "В набор") {
                add.push(h.clone());
            }
        }
        if !rest.is_empty() {
            dim(ui, "Этих программ нет в winget. Чтобы они попали в набор, нужна ссылка на файл.");
        }
        for h in &rest {
            if here_row(ui, h, "", "Указать ссылку") {
                self.own.name = h.name.chars().take(60).collect();
                self.page = Page::List(Some(Group::Own));
            }
        }
        if !add.is_empty() {
            let mut own = {
                let mut s = self.engine.shared.state();
                for h in &add {
                    // Known already, so there is no need to ask winget again.
                    s.facts.winget.insert(h.id.clone().unwrap_or_default().to_lowercase(), (h.version.clone(), h.latest.clone()));
                }
                s.own.clone()
            };
            own.extend(add.iter().filter_map(|h| Some(Own { name: h.name.clone(), link: h.id.clone()? })));
            self.save_own(own);
        }
    }

    fn programs(&mut self, ui: &mut egui::Ui) {
        let mut act = None;
        let find = if self.page == Page::Work { String::new() } else { self.find.trim().to_lowercase() };
        if self.page != Page::Work {
            self.search_field(ui);
        }
        {
            let shared = self.engine.shared.clone();
            let s = shared.state();
            let groups: Vec<Option<Group>> = match self.page {
                Page::List(_) if !find.is_empty() => vec![None],
                Page::List(None) => Group::ALL.map(Some).into(),
                Page::List(g) => vec![g],
                _ => vec![None],
            };
            for g in groups {
                let list: Vec<&Item> = in_group(&s.items, g).filter(|i| self.page != Page::Work || s.jobs.contains_key(&i.key)).filter(|i| find.is_empty() || i.name.to_lowercase().contains(&find)).collect();
                if self.page == Page::List(None) && !list.is_empty() && find.is_empty() {
                    ui.label(RichText::new(g.map_or("", Group::name)).size(13.0).color(DIM));
                }
                for i in list {
                    act = self.row(ui, &s, i).or(act);
                }
            }
        }
        if self.page != Page::Work && !find.is_empty() {
            self.found(ui);
        } else if self.page == Page::List(Some(Group::Own)) {
            self.add_own(ui);
        }
        match act {
            None => {}
            Some(Act::Tick(k)) => {
                if !self.ticked.remove(&k) {
                    self.ticked.insert(k);
                }
            }
            Some(Act::Open(p)) => _ = (!self.demo).then(|| win::open(p)),
            Some(Act::Site(u)) => win::open(u),
            Some(Act::Link(i)) => {
                if !self.demo {
                    self.message = Some(match self.engine.link(&i) {
                        Ok(()) => (format!("{} теперь есть в меню Пуск", i.name), GREEN),
                        Err(e) => (e, RED),
                    });
                }
            }
            Some(Act::Hold(k)) => {
                if !self.settings.held.remove(&k) {
                    self.settings.held.insert(k);
                }
                let mut s = self.engine.shared.state();
                s.facts.held = self.settings.held.clone();
                s.judge();
            }
            Some(Act::Notes(k)) => self.notes = if self.notes.as_ref() == Some(&k) { None } else { Some(k) },
            Some(Act::Forget(key)) => {
                let own = self.engine.shared.state().own.iter().filter(|o| o.item().is_none_or(|i| i.key != key)).cloned().collect();
                self.ticked.remove(&key);
                self.save_own(own);
            }
            Some(Act::Remove(i)) => {
                if self.sure.as_deref() != Some(&i.key) {
                    self.sure = Some(i.key.clone());
                } else {
                    self.sure = None;
                    if !self.demo && let Err(e) = self.engine.remove(&i) {
                        self.message = Some((e, RED));
                    }
                }
            }
        }
    }

    fn row(&self, ui: &mut egui::Ui, s: &State, i: &Item) -> Option<Act> {
        let mut act = None;
        let none = Status::default();
        let x = s.status.get(&i.key).unwrap_or(&none);
        let job = s.jobs.get(&i.key);
        let ticked = self.ticked.contains(&i.key);
        let can_tick = !s.working && self.page != Page::Work;
        let r = ui.scope_builder(egui::UiBuilder::new().id_salt(&i.key).sense(egui::Sense::click()), |ui| {
            let hover = ui.response().contains_pointer();
            let (fill, edge) = if ticked { (BLOOD.gamma_multiply(0.30), RED.gamma_multiply(0.6)) } else { (veil(if hover { 18 } else { 10 }), veil(26)) };
            egui::Frame::new().fill(fill).stroke(egui::Stroke::new(1.0, edge)).corner_radius(2).inner_margin(egui::Margin::symmetric(12, 7)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    if self.page != Page::Work {
                        tick(ui, ticked);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (text, tint) = state_text(x, job);
                        let long = matches!(job, Some(Job::Failed(_) | Job::Done(_))) && text.chars().count() > 34;
                        if !long {
                            ui.label(RichText::new(text).size(13.0).color(tint));
                        }
                        let quiet = |t: &str| egui::Button::new(RichText::new(t).size(12.5)).small();
                        if hover && !s.working {
                            if i.group == Group::Own && ui.add(quiet("Убрать")).on_hover_text("Убрать из списка. Скачанное останется").clicked() {
                                act = Some(Act::Forget(i.key.clone()));
                            }
                            if (x.update || x.held) && ui.add(quiet(if x.held { "Обновлять" } else { "Не обновлять" })).on_hover_text("\"Обновить всё\" пропускает такие программы").clicked() {
                                act = Some(Act::Hold(i.key.clone()));
                            }
                            if s.facts.notes.get(&i.key).is_some_and(|n| !n.is_empty()) && ui.add(quiet("Что нового")).clicked() {
                                act = Some(Act::Notes(i.key.clone()));
                            }
                            if x.no_link && ui.add(quiet("В Пуск")).on_hover_text("Добавить ярлык в меню Пуск").clicked() {
                                act = Some(Act::Link(i.clone()));
                            }
                            if x.mine && matches!(i.source, Source::App { .. }) {
                                let sure = self.sure.as_deref() == Some(&i.key);
                                if ui.add(if sure { main_button("Точно удалить?").small() } else { quiet("Удалить") }).clicked() {
                                    act = Some(Act::Remove(i.clone()));
                                }
                            }
                            if let Some(exe) = &x.exe
                                && ui.add(quiet("Открыть")).clicked()
                            {
                                act = Some(Act::Open(exe.clone()));
                            }
                            if (x.exe.is_none() || matches!(job, Some(Job::Failed(_)))) && !i.site.is_empty() && !matches!(i.source, Source::File(_)) && ui.add(quiet("Сайт")).clicked() {
                                act = Some(Act::Site(i.site.clone()));
                            }
                        }
                        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                            ui.add(egui::Label::new(bold(i.name.as_str(), 14.5)).truncate());
                            ui.add(egui::Label::new(RichText::new(match &x.exe {
                                Some(p) if hover && x.found => p.display().to_string(),
                                _ if hover => i.from(),
                                _ => i.note.clone(),
                            }).size(12.5).color(DIM)).truncate());
                            if long && let Some(Job::Failed(t) | Job::Done(t)) = job {
                                ui.add(egui::Label::new(RichText::new(t).size(13.0).color(tint)).wrap());
                            }
                        });
                    });
                });
                if let Some(n) = s.facts.notes.get(&i.key).filter(|n| !n.is_empty() && self.notes.as_deref() == Some(&i.key)) {
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(RichText::new(n).size(13.0)).wrap());
                }
                if let Some(Job::Loading(p)) = job {
                    let (bar, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 4.0), egui::Sense::hover());
                    ui.painter().rect_filled(bar, 1.0, veil(22));
                    ui.painter().rect_filled(egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * p.unwrap_or(0.0).min(1.0), bar.height())), 1.0, RED);
                }
            });
        });
        if can_tick && r.response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && act.is_none() {
            act = Some(Act::Tick(i.key.clone()));
        }
        act
    }

    fn add_own(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.label(bold("Добавить своё", 16.0));
            let wide = ui.available_width();
            ui.add(egui::TextEdit::singleline(&mut self.own.name).hint_text("Название").char_limit(60).desired_width(wide));
            let r = ui.add(egui::TextEdit::singleline(&mut self.own.link).hint_text("Ссылка на файл или архив, репозиторий GitHub или id из winget").char_limit(2000).desired_width(wide));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.add(main_button("Добавить")).clicked() || enter {
                self.own_error = self.try_add().err();
            }
            if let Some(e) = &self.own_error {
                ui.add(egui::Label::new(RichText::new(e).color(RED)).wrap());
            }
            let t = "Архив распакуется в папку из настроек. Установщик с подписью запустится сам, без подписи - только сохранится. Добавляй ссылки, которым доверяешь.";
            ui.add(egui::Label::new(RichText::new(t).size(12.5).color(DIM)).wrap());
        });
    }

    fn try_add(&mut self) -> Result<(), String> {
        let link = self.own.link.trim().to_string();
        let source = parse(&link)?;
        let typed = self.own.name.trim();
        let name = match (typed, &source) {
            ("", Source::Repo(r)) => r.rsplit('/').next().unwrap_or(r).to_string(),
            ("", Source::File(u)) => win::url_name(u),
            ("", _) => link.clone(),
            _ => typed.to_string(),
        };
        let mut own = {
            let s = self.engine.shared.state();
            if let Some(i) = s.items.iter().find(|i| i.source == source) {
                return Err(format!("Это уже есть в списке: {}", i.name));
            }
            s.own.clone()
        };
        own.push(Own { name, link });
        self.save_own(own);
        self.own = Own { name: String::new(), link: String::new() };
        if !self.demo {
            self.engine.check();
        }
        Ok(())
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.label(bold("Мой набор", 16.0));
            let small = |ui: &mut egui::Ui, t: &str| _ = ui.add(egui::Label::new(RichText::new(t).size(13.0).color(DIM)).wrap());
            small(ui, "Сохрани набор в файл и положи его в облако или на флешку. После переустановки Windows открой файл здесь: нужное отметится само, а настройки программ можно будет вернуть.");
            ui.checkbox(&mut self.settings.carry, "Вместе с настройками программ");
            if self.settings.carry {
                let t = if self.present.is_empty() { "Сейчас сохранять нечего.".into() } else { format!("Есть что сохранить: {}. Паролей в файле не будет, но не выкладывай его для всех.", self.present.join(", ")) };
                small(ui, &t);
            }
            ui.horizontal(|ui| {
                for (save, text) in [(true, "Сохранить в файл"), (false, "Открыть файл")] {
                    if ui.button(text).clicked() && !self.demo {
                        let (tx, ctx) = (self.files.0.clone(), ui.ctx().clone());
                        std::thread::spawn(move || {
                            if let Some(p) = win::ask_file(save) {
                                let _ = tx.send((save, p));
                                ctx.request_repaint();
                            }
                        });
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let good = self.set_link.trim().starts_with("https://");
                    if ui.add_enabled(good && !self.demo, egui::Button::new("Загрузить")).clicked() {
                        self.engine.fetch_set(self.set_link.clone());
                    }
                    let w = ui.available_width();
                    ui.add(egui::TextEdit::singleline(&mut self.set_link).hint_text("Или ссылка на набор, например с GitHub").char_limit(2000).desired_width(w));
                });
            });
            small(ui, "По ссылке загружается только список программ, без настроек.");
        });
        card(ui, |ui| {
            ui.label("Папка для портативных программ");
            if let Some(p) = path_field(ui, &mut self.home)
                && p != self.settings.home
            {
                self.settings.home = p.clone();
                self.engine.shared.state().facts.home = p;
                if !self.demo {
                    self.engine.check();
                }
            }
            let t = "Сюда ставятся hlrn_ программы и Stuttometer, и здесь же ищутся уже скачанные. На другом диске они переживут переустановку Windows. Те, что уже стоят, останутся на месте.";
            ui.add(egui::Label::new(RichText::new(t).size(13.0).color(DIM)).wrap());
            ui.add_space(4.0);
            ui.label("Папка для файлов из своих ссылок");
            if let Some(p) = path_field(ui, &mut self.folder) {
                self.settings.folder = p;
            }
        });
        card(ui, |ui| {
            let s = &mut self.settings;
            ui.horizontal(|ui| {
                ui.label("Плотность фона");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(format!("{}%", s.opacity));
                    ui.spacing_mut().slider_width = 180.0;
                    ui.add(egui::Slider::new(&mut s.opacity, 30..=100).show_value(false));
                });
            });
            ui.checkbox(&mut s.texture, "Потёртости на фоне");
        });
        card(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Добавить в меню Пуск").on_hover_text("Скопирует программу в постоянную папку. Скачанный файл потом можно удалить").clicked() && !self.demo {
                    self.message = Some(match engine::settle(&self.settings.home) {
                        Ok(()) => ("Готово, hlrn_center есть в меню Пуск".into(), GREEN),
                        Err(e) => (e, RED),
                    });
                }
                if ui.button("Страница программы на GitHub").clicked() {
                    win::open(env!("CARGO_PKG_REPOSITORY"));
                }
            });
            ui.label(RichText::new(format!("hlrn_center {}", env!("CARGO_PKG_VERSION"))).small().color(DIM));
        });
    }

    /// The file the user has chosen in a dialog.
    fn file_chosen(&mut self, save: bool, file: &std::path::Path) {
        if save {
            let set = {
                let s = self.engine.shared.state();
                let have = |i: &&Item| if self.ticked.is_empty() { s.status.get(&i.key).is_some_and(|x| x.installed.is_some()) || i.group == Group::Own } else { self.ticked.contains(&i.key) };
                let settings = if self.settings.carry && !self.demo { carry::collect() } else { vec![] };
                Set { chosen: s.items.iter().filter(have).map(|i| i.key.clone()).collect(), own: s.own.clone(), held: self.settings.held.clone(), settings, home: Some(self.settings.home.clone()).filter(|h| *h != default_home()) }
            };
            let (dir, name) = (file.parent().unwrap_or(file), file.file_name().unwrap_or_default().to_string_lossy());
            self.message = Some(match store::save(dir, &name, &set) {
                Ok(()) => (format!("Сохранено программ: {}, с настройками: {}", set.chosen.len(), set.settings.len()), GREEN),
                Err(e) => (e, RED),
            });
            return;
        }
        self.take_set(store::read_set(file));
    }

    fn take_set(&mut self, set: Result<Set, String>) {
        let set = match set {
            Ok(s) => s,
            Err(e) => {
                self.message = Some((e, RED));
                return;
            }
        };
        if !set.settings.is_empty() {
            self.engine.set_pending(set.settings);
        }
        // The disk with this folder may be missing on another computer.
        if let Some(h) = set.home.filter(|h| h.ancestors().last().is_some_and(|d| d.exists())) {
            self.home = h.display().to_string();
            self.engine.shared.state().facts.home = h.clone();
            self.settings.home = h;
        }
        self.settings.held.extend(set.held);
        self.engine.shared.state().facts.held = self.settings.held.clone();
        let mut own = self.engine.shared.state().own.clone();
        for o in set.own {
            if own.iter().all(|x| x.link != o.link) {
                own.push(o);
            }
        }
        self.save_own(own);
        {
            let s = self.engine.shared.state();
            let absent = |k: &String| s.status.get(k).is_some_and(|x| x.installed.is_none());
            self.ticked = set.chosen.into_iter().filter(absent).collect();
        }
        self.page = Page::List(None);
        self.message = Some((format!("Отмечено то, чего ещё нет: {}. Проверь список и нажми \"Установить\".", self.ticked.len()), GREEN));
        if !self.demo {
            self.engine.check();
        }
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        let (working, fresh, absent, busy) = {
            let s = self.engine.shared.state();
            let of = |f: &dyn Fn(&Status) -> bool| s.items.iter().filter(|i| s.status.get(&i.key).is_some_and(f)).map(|i| i.key.clone()).collect::<Vec<_>>();
            (s.working, of(&|x| x.update), of(&|x| x.installed.is_none()), s.checking)
        };
        ui.horizontal(|ui| {
            if working {
                ui.spinner();
                let stopping = self.engine.shared.stop.load(Relaxed);
                ui.label(RichText::new(if stopping { "Закончу текущую программу и остановлюсь" } else { "Windows спросит разрешение: смотри мигающий значок на панели задач" }).size(13.0).color(DIM));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!stopping, egui::Button::new("Остановить")).clicked() {
                        self.engine.shared.stop.store(true, Relaxed);
                    }
                });
                return;
            }
            let n = self.ticked.len();
            if n > 0 {
                if ui.button("Снять отметки").clicked() {
                    self.ticked.clear();
                }
            } else if ui.add_enabled(!busy && !absent.is_empty(), egui::Button::new("Отметить всё, чего нет")).clicked() {
                self.ticked = absent.into_iter().collect();
                self.page = Page::List(None);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let text = if n > 0 { format!("Установить: {n}") } else { "Установить".into() };
                if ui.add_enabled(n > 0, main_button(&text)).on_hover_text("Установка значит, что ты принимаешь лицензии этих программ").on_disabled_hover_text("Сначала отметь программы").clicked() {
                    // In the order of the list, not of the clicks.
                    let keys = self.engine.shared.state().items.iter().map(|i| i.key.clone()).filter(|k| self.ticked.contains(k)).collect();
                    self.start(keys);
                }
                if !fresh.is_empty() && ui.button(format!("Обновить всё: {}", fresh.len())).on_hover_text("Открытые программы могут закрыться. Сохрани в них работу").clicked() {
                    self.start(fresh);
                }
            });
        });
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        // Saved once the mouse is released, not on every step of a slider.
        if self.settings != self.saved && !ui.input(|i| i.pointer.any_down()) {
            self.saved = self.settings.clone();
            if let Some(d) = &self.engine.dir
                && let Err(e) = store::save(d, "settings.json", &self.settings)
            {
                self.message = Some((e, RED));
            }
        }
        while let Ok((save, file)) = self.files.1.try_recv() {
            self.file_chosen(save, &file);
        }
        let incoming = self.engine.shared.state().incoming.take();
        if let Some(set) = incoming {
            self.take_set(set);
        }
        if self.page == Page::Work && self.engine.shared.state().jobs.is_empty() {
            self.page = Page::List(None);
        }
        let window = ui.max_rect();
        let p = ui.painter();
        p.rect_filled(window, 0.0, BLACK.gamma_multiply(self.settings.opacity as f32 / 100.0));
        if self.settings.texture {
            let uv = egui::Rect::from_min_size(egui::Pos2::ZERO, window.size() / 512.0);
            p.image(self.art.grunge.id(), window, uv, Color32::WHITE);
        }
        p.rect_stroke(window, 0.0, egui::Stroke::new(1.0, veil(46)), egui::StrokeKind::Inside);
        // Torn red line under the title, thinner towards the end.
        for (from, to, dy, w) in [(0.0, 0.34, 0.0, 2.0), (0.06, 0.52, 1.5, 1.2), (0.30, 0.78, 0.5, 0.7)] {
            let y = window.top() + 51.0 + dy;
            let x = |t: f32| window.left() + 16.0 + (window.width() - 32.0) * t;
            p.line_segment([egui::pos2(x(from), y), egui::pos2(x(to), y - 1.0)], egui::Stroke::new(w, Color32::from_rgb(150, 30, 30)));
        }
        let pad = |left, right, top| egui::Frame::new().inner_margin(egui::Margin { left, right, top, bottom: 10 });
        egui::Panel::top("header").frame(pad(16, 16, 10)).show_separator_line(false).show(ui, |ui| self.title_bar(ui));
        egui::Panel::left("groups").frame(pad(16, 6, 8)).exact_size(LIST).resizable(false).show_separator_line(false).show(ui, |ui| self.groups(ui));
        egui::Panel::bottom("footer").frame(pad(6, 16, 6)).show_separator_line(false).show(ui, |ui| self.footer(ui));
        egui::CentralPanel::default().frame(pad(6, 16, 8)).show(ui, |ui| {
            let id = format!("{:?}", self.page);
            egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(ui, |ui| {
                self.notices(ui);
                match self.page {
                    Page::Settings => self.settings_page(ui),
                    Page::Here => self.here_page(ui),
                    _ => self.programs(ui),
                }
            });
        });
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) && self.page == Page::Settings {
            self.page = Page::List(None);
        }
        if self.engine.shared.state().working {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
    }
}

fn state_text(x: &Status, job: Option<&Job>) -> (String, Color32) {
    match job {
        Some(Job::Waiting) => return ("В очереди".into(), DIM),
        Some(Job::Loading(p)) => return (p.map_or("Скачиваю".into(), |p| format!("Скачиваю {:.0}%", p * 100.0)), AMBER),
        Some(Job::Installing) => return ("Устанавливаю".into(), AMBER),
        Some(Job::Done(t)) => return (t.clone(), GREEN),
        Some(Job::Failed(t)) => return (t.clone(), RED),
        None => {}
    }
    let show = |v: &str| v.trim_start_matches('v').chars().take(16).collect::<String>();
    match (&x.installed, &x.latest) {
        (Some(v), _) if x.held => (format!("{}, не обновляется", show(v)), DIM),
        (Some(old), Some(new)) if x.update => (format!("{}, есть {}", show(old), show(new)), AMBER),
        (Some(v), _) if v.is_empty() || v.eq_ignore_ascii_case("unknown") => ("Установлено".into(), GREEN),
        (Some(v), _) => (format!("Установлено {}", show(v)), GREEN),
        (None, Some(v)) => (format!("Нет · {}", show(v)), DIM),
        (None, None) => ("Нет".into(), DIM),
    }
}

/// A field for a folder. Returns it when the user has finished typing.
fn path_field(ui: &mut egui::Ui, text: &mut String) -> Option<PathBuf> {
    let r = ui.add(egui::TextEdit::singleline(text).desired_width(ui.available_width()));
    let p = PathBuf::from(text.trim());
    if !p.is_absolute() {
        ui.colored_label(RED, r"Нужен полный путь, например D:\Программы");
        return None;
    }
    r.lost_focus().then_some(p)
}

fn here_row(ui: &mut egui::Ui, h: &Here, from: &str, button: &str) -> bool {
    let mut clicked = false;
    card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                clicked = ui.push_id((&h.name, &h.id), |ui| ui.button(button).clicked()).inner;
                if !h.version.eq_ignore_ascii_case("unknown") {
                    ui.label(RichText::new(h.version.chars().take(16).collect::<String>()).size(13.0).color(DIM));
                }
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.add(egui::Label::new(bold(h.name.as_str(), 14.5)).truncate());
                    if !from.is_empty() {
                        ui.add(egui::Label::new(RichText::new(from).size(12.5).color(DIM)).truncate());
                    }
                });
            });
        });
    });
    clicked
}

fn tick(ui: &mut egui::Ui, on: bool) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(22.0, 32.0), egui::Sense::hover());
    let b = egui::Rect::from_center_size(r.center() - egui::vec2(3.0, 0.0), egui::vec2(16.0, 16.0));
    ui.painter().rect(b, 2.0, if on { BLOOD } else { Color32::from_black_alpha(90) }, egui::Stroke::new(1.0, if on { RED } else { veil(70) }), egui::StrokeKind::Inside);
    if on {
        let (c, line) = (b.center(), egui::Stroke::new(1.8, Color32::WHITE));
        ui.painter().line_segment([c + egui::vec2(-4.0, 0.0), c + egui::vec2(-1.0, 3.5)], line);
        ui.painter().line_segment([c + egui::vec2(-1.0, 3.5), c + egui::vec2(4.5, -3.5)], line);
    }
}

fn notice(ui: &mut egui::Ui, tint: Color32, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().fill(tint.gamma_multiply(0.10)).stroke(egui::Stroke::new(1.0, tint.gamma_multiply(0.55))).corner_radius(2).inner_margin(egui::Margin::symmetric(12, 7)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(add);
    });
}

fn main_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(BLOOD)
}

fn minimize_button(ui: &mut egui::Ui) -> bool {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(34.0, 28.0), egui::Sense::click());
    if r.hovered() {
        ui.painter().rect_filled(rect, 2.0, veil(38));
    }
    let c = rect.center();
    ui.painter().line_segment([c - egui::vec2(5.0, 0.0), c + egui::vec2(5.0, 0.0)], egui::Stroke::new(1.3, TEXT));
    r.clicked()
}

impl eframe::App for App {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    /// Drawn only when something changes: an idle window costs nothing.
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.draw(ui);
        // For README pictures: raw RGBA of the window, works with the screen off too.
        if let Some(file) = self.shot.take() {
            let ctx = ui.ctx().clone();
            ui.ctx().request_screenshot(move |i| {
                let _ = std::fs::write(file, i.pixels().iter().flat_map(|p| p.to_array()).collect::<Vec<u8>>());
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                ctx.request_repaint();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2, RawInput, Rect, Shape, vec2};

    fn app(page: Page) -> (App, egui::Context) {
        let ctx = egui::Context::default();
        (App::new(&ctx, true, page), ctx)
    }

    /// Draws one frame of a tall window and returns every text with its place.
    fn frame(app: &mut App, ctx: &egui::Context, events: Vec<Event>) -> Vec<(String, Rect)> {
        fn texts(s: &Shape, v: &mut Vec<(String, Rect)>) {
            match s {
                Shape::Vec(l) => l.iter().for_each(|s| texts(s, v)),
                Shape::Text(t) => v.push((t.galley.text().to_string(), t.galley.rect.translate(t.pos.to_vec2()))),
                _ => {}
            }
        }
        let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(SIZE[0], 2000.0))), events, ..Default::default() };
        let out = ctx.run_ui(input, |ui| app.draw(ui));
        let mut v = vec![];
        out.shapes.iter().for_each(|s| texts(&s.shape, &mut v));
        v
    }

    fn at(app: &mut App, ctx: &egui::Context, text: &str) -> Pos2 {
        frame(app, ctx, vec![]);
        let shown = frame(app, ctx, vec![]);
        shown.iter().find(|(t, _)| t == text).unwrap_or_else(|| panic!("no {text} in {shown:?}")).1.center()
    }

    fn click(app: &mut App, ctx: &egui::Context, text: &str) {
        let pos = at(app, ctx, text);
        let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        for e in [Event::PointerMoved(pos), button(true), button(false)] {
            frame(app, ctx, vec![e]);
        }
    }

    fn has(app: &mut App, ctx: &egui::Context, text: &str) -> bool {
        frame(app, ctx, vec![]);
        frame(app, ctx, vec![]).iter().any(|(t, _)| t.contains(text))
    }

    #[test]
    fn everything_fits_the_window() {
        for page in [Page::List(None), Page::List(Some(Group::Own)), Page::Work, Page::Here, Page::Settings] {
            let (mut a, ctx) = app(page);
            a.message = Some(("Очень длинное сообщение об ошибке, которое никак не влезает в одну строку окна и переносится на вторую".into(), RED));
            a.engine.shared.state().trouble = Some("hlrn_disk: ошибка. ".repeat(12));
            let mut own = a.engine.shared.state().own.clone();
            own.push(Own { name: "Длинное имя ".repeat(12), link: format!("https://a.b/{}.zip", "x".repeat(300)) });
            a.save_own(own);
            let long = Found { name: "Имя ".repeat(80), id: "A.b".repeat(80), version: "1.2.3".repeat(9) };
            {
                let mut s = a.engine.shared.state();
                s.pending = carry::PLACES.iter().map(|p| carry::Kept { key: p.key.into(), files: vec![] }).collect();
                s.search = Search::Ready(vec![long]);
            }
            a.notes = Some("hlrn_autostart".into());
            a.find = if page == Page::List(None) { "h".into() } else { String::new() };
            frame(&mut a, &ctx, vec![]);
            let shown = frame(&mut a, &ctx, vec![]);
            for (n, (t, r)) in shown.iter().enumerate() {
                assert!(r.left() >= 0.0 && r.right() <= SIZE[0] - 10.0, "{page:?} {t} {r:?}");
                for (t2, r2) in &shown[..n] {
                    let x = r.intersect(*r2);
                    assert!(x.width() < 1.0 || x.height() < 4.0, "{page:?}: {t} is over {t2}");
                }
            }
        }
    }

    #[test]
    fn programs_are_ticked() {
        let (mut a, ctx) = app(Page::List(None));
        assert!(has(&mut a, &ctx, "1.2.1, есть 1.3.0") && has(&mut a, &ctx, "Обновить всё: 3"));
        click(&mut a, &ctx, "Discord");
        assert!(a.ticked.contains("Discord.Discord") && has(&mut a, &ctx, "Установить: 1"));
        click(&mut a, &ctx, "Снять отметки");
        assert!(a.ticked.is_empty());
        click(&mut a, &ctx, "Отметить всё, чего нет");
        assert!(a.ticked.contains("Spotify.Spotify") && !a.ticked.contains("Valve.Steam"));
        click(&mut a, &ctx, "Железо");
        assert!(has(&mut a, &ctx, "NZXT CAM") && !has(&mut a, &ctx, "Spotify"));
    }

    #[test]
    fn removal_asks_twice() {
        let (mut a, ctx) = app(Page::List(Some(Group::Hlrn)));
        let pos = at(&mut a, &ctx, "hlrn_bluetooth");
        frame(&mut a, &ctx, vec![Event::PointerMoved(pos)]);
        click(&mut a, &ctx, "Удалить");
        assert_eq!(a.sure.as_deref(), Some("hlrn_bluetooth"));
        assert!(a.ticked.is_empty());
        click(&mut a, &ctx, "Точно удалить?");
        assert!(a.sure.is_none());
    }

    #[test]
    fn own_links() {
        let (mut a, ctx) = app(Page::List(Some(Group::Own)));
        a.own.link = "просто текст".into();
        click(&mut a, &ctx, "Добавить");
        assert!(a.own_error.is_some());
        a.own.link = "7zip.7zip".into();
        click(&mut a, &ctx, "Добавить");
        assert!(has(&mut a, &ctx, "Это уже есть в списке: 7-Zip"));
        a.own.link = "https://a.b/tools.7z".into();
        click(&mut a, &ctx, "Добавить");
        assert!(a.own_error.is_none() && has(&mut a, &ctx, "tools.7z"));
        let pos = at(&mut a, &ctx, "tools.7z");
        frame(&mut a, &ctx, vec![Event::PointerMoved(pos)]);
        click(&mut a, &ctx, "Убрать");
        assert_eq!(a.engine.shared.state().own.len(), 3);
    }

    #[test]
    fn installed_programs_join_the_set() {
        let (mut a, ctx) = app(Page::Here);
        assert!(has(&mut a, &ctx, "Добавить все: 5") && !has(&mut a, &ctx, "Steam"));
        click(&mut a, &ctx, "В набор");
        assert_eq!(a.engine.shared.state().own.last().unwrap().link, "Audacity.Audacity");
        click(&mut a, &ctx, "Добавить все: 4");
        assert!(!has(&mut a, &ctx, "Git") && a.engine.shared.state().own.len() == 8);
        // They are here already, so there is nothing to install, but one of them can be updated.
        assert!(a.ticked.is_empty() && has(&mut a, &ctx, "Обновить всё: 5"));
        click(&mut a, &ctx, "Указать ссылку");
        assert!(a.page == Page::List(Some(Group::Own)) && a.own.name == "Драйвер принтера");
    }

    #[test]
    fn versions_are_held() {
        let (mut a, ctx) = app(Page::List(Some(Group::Work)));
        let pos = at(&mut a, &ctx, "7-Zip");
        frame(&mut a, &ctx, vec![Event::PointerMoved(pos)]);
        click(&mut a, &ctx, "Не обновлять");
        assert!(a.settings.held.contains("7zip.7zip") && has(&mut a, &ctx, "26.04, не обновляется") && has(&mut a, &ctx, "Обновить всё: 2"));
        click(&mut a, &ctx, "Обновлять");
        assert!(a.settings.held.is_empty() && has(&mut a, &ctx, "Обновить всё: 3"));
    }

    #[test]
    fn news_open_and_close() {
        let (mut a, ctx) = app(Page::List(Some(Group::Hlrn)));
        let pos = at(&mut a, &ctx, "hlrn_autostart");
        frame(&mut a, &ctx, vec![Event::PointerMoved(pos)]);
        click(&mut a, &ctx, "Что нового");
        assert!(has(&mut a, &ctx, "кто будил компьютер") && a.ticked.is_empty());
        click(&mut a, &ctx, "Что нового");
        assert!(!has(&mut a, &ctx, "кто будил компьютер"));
    }

    #[test]
    fn programs_are_found() {
        let (mut a, ctx) = app(Page::List(None));
        a.find = "ste".into();
        assert!(has(&mut a, &ctx, "Steam") && !has(&mut a, &ctx, "Discord"));
        let hit = |n: &str, id: &str| Found { name: n.into(), id: id.into(), version: "1.0".into() };
        a.engine.shared.state().search = Search::Ready(vec![hit("Steam", "Valve.Steam"), hit("Steam Link", "Valve.SteamLink"), hit("Steam CMD", "Valve.SteamCMD")]);
        let (one, two) = (at(&mut a, &ctx, "Steam Link"), at(&mut a, &ctx, "Steam CMD"));
        assert!((40.0..90.0).contains(&(two.y - one.y)));
        a.engine.shared.state().search = Search::Ready(vec![hit("Steam", "Valve.Steam"), hit("Steam Link", "Valve.SteamLink")]);
        assert!(!has(&mut a, &ctx, "Valve.Steam\n") && has(&mut a, &ctx, "Valve.SteamLink"));
        click(&mut a, &ctx, "Добавить");
        assert!(a.ticked.contains("own:Valve.SteamLink") && a.engine.shared.state().own.len() == 4);
        assert!(has(&mut a, &ctx, "Ничего нового"));
    }

    #[test]
    fn sets_travel() {
        let file = std::env::temp_dir().join(format!("hlrn-center-set-{}.json", std::process::id()));
        let (mut a, _ctx) = app(Page::Settings);
        a.settings.held.insert("7zip.7zip".into());
        a.file_chosen(true, &file);
        let (mut b, _ctx) = app(Page::Settings);
        {
            let mut s = b.engine.shared.state();
            s.facts.apps.retain(|x| x.name != "Steam");
            s.set_own(vec![]);
        }
        b.file_chosen(false, &file);
        std::fs::remove_file(&file).unwrap();
        assert!(b.settings.held.contains("7zip.7zip") && b.engine.shared.state().facts.held.len() == 1);
        assert!(b.ticked.contains("Valve.Steam") && !b.ticked.contains("7zip.7zip") && !b.ticked.contains("Discord.Discord"));
        assert_eq!((b.engine.shared.state().own.len(), b.ticked.iter().filter(|k| k.starts_with("own:")).count()), (3, 3));
    }
}
