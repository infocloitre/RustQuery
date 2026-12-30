//! Fenêtre principale : arbre à gauche, onglets, barre d'état.

use crate::cmd::{Cmd, Do};
use crate::prelude::*;
use crate::tree::Tree;
use gpui_component::tab::{Tab as TabItem, TabBar};
use gpui_component::TitleBar;
use rustquery_core::config::Env;

/// Ce qu'un onglet garde pour être rouvert (ONG-02).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Saved {
    pub kind: String,
    pub conn: String,
    pub db: String,
    pub schema: String,
    pub name: String,
    pub text: String,
    pub json: serde_json::Value,
    pub pane: usize,
    pub pinned: bool,
    pub active: bool,
}

/// Contenu d'un onglet.
pub trait Page: Render + Sized + 'static {
    fn title(&self, cx: &App) -> Str;
    fn icon(&self) -> I;
    fn conn(&self) -> Option<String> {
        None
    }
    /// Base et schéma de travail.
    fn place(&self, _cx: &App) -> (String, String) {
        Default::default()
    }
    fn dirty(&self, _cx: &App) -> bool {
        false
    }
    fn saved(&self, _cx: &App) -> Option<Saved> {
        None
    }
    /// Textes de la barre d'état.
    fn status(&self, _cx: &App) -> Vec<Str> {
        vec![]
    }
    fn on(&mut self, _cmd: Cmd, _window: &mut Window, _cx: &mut Context<Self>) {}
    /// Deux onglets de même clé n'en font qu'un.
    fn key(&self) -> String {
        String::new()
    }
    /// Travail à arrêter avant la fermeture.
    fn closing(&mut self, _cx: &mut Context<Self>) {}
}

pub trait AnyPage {
    fn title(&self, cx: &App) -> Str;
    fn icon(&self, cx: &App) -> I;
    fn conn(&self, cx: &App) -> Option<String>;
    fn place(&self, cx: &App) -> (String, String);
    fn dirty(&self, cx: &App) -> bool;
    fn saved(&self, cx: &App) -> Option<Saved>;
    fn status(&self, cx: &App) -> Vec<Str>;
    fn on(&self, cmd: Cmd, window: &mut Window, cx: &mut App);
    fn key(&self, cx: &App) -> String;
    fn closing(&self, cx: &mut App);
    fn view(&self) -> gpui::AnyView;
}

impl<T: Page> AnyPage for Entity<T> {
    fn title(&self, cx: &App) -> Str {
        self.read(cx).title(cx)
    }
    fn icon(&self, cx: &App) -> I {
        self.read(cx).icon()
    }
    fn conn(&self, cx: &App) -> Option<String> {
        self.read(cx).conn()
    }
    fn place(&self, cx: &App) -> (String, String) {
        self.read(cx).place(cx)
    }
    fn dirty(&self, cx: &App) -> bool {
        self.read(cx).dirty(cx)
    }
    fn saved(&self, cx: &App) -> Option<Saved> {
        self.read(cx).saved(cx)
    }
    fn status(&self, cx: &App) -> Vec<Str> {
        self.read(cx).status(cx)
    }
    fn on(&self, cmd: Cmd, window: &mut Window, cx: &mut App) {
        // Différé : la commande peut venir de l'onglet lui-même.
        let e = self.clone();
        window.defer(cx, move |window, cx| e.update(cx, |p, cx| p.on(cmd, window, cx)));
    }
    fn key(&self, cx: &App) -> String {
        self.read(cx).key()
    }
    fn closing(&self, cx: &mut App) {
        self.update(cx, |p, cx| p.closing(cx));
    }
    fn view(&self) -> gpui::AnyView {
        self.clone().into()
    }
}

pub struct Tab {
    pub id: u64,
    pub page: std::rc::Rc<dyn AnyPage>,
    pub pinned: bool,
}

#[derive(Default)]
struct Pane {
    tabs: Vec<Tab>,
    active: usize,
    scroll: gpui::ScrollHandle,
}

pub struct Workspace {
    pub tree: Entity<Tree>,
    panes: Vec<Pane>,
    pane: usize,
    focus_mode: bool,
    next: u64,
    closed: Vec<Saved>,
    last_saved: String,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

/// La fenêtre principale. Ne pas l'appeler pendant sa propre mise à jour : passer par `defer`.
pub fn ws(cx: &App) -> Entity<Workspace> {
    core(cx).ws.clone().expect("fenêtre")
}

/// Ouvre un onglet, ou montre celui qui a la même clé.
pub fn open_page<T: Page>(page: Entity<T>, window: &mut Window, cx: &mut App) {
    window.defer(cx, move |window, cx| ws(cx).update(cx, |w, cx| w.add(std::rc::Rc::new(page), window, cx)));
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tree = cx.new(|cx| Tree::new(window, cx));
        let _subs = vec![
            cx.observe_global::<Core>(|_, cx| cx.notify()),
            cx.observe(&tree, |_, _, cx| cx.notify()),
            // Le champ actif a disparu (formulaire fermé) : sans cela, les raccourcis ne répondraient plus.
            cx.on_focus_lost(window, |w, window, cx| w.focus.focus(window, cx)),
        ];
        // Les onglets sont gardés chaque seconde s'ils ont changé : une coupure ne perd presque rien.
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
            if this.update_in(cx, |w, _, cx| w.persist(false, cx)).is_err() {
                break;
            }
        })
        .detach();
        Workspace { tree, panes: vec![Pane::default()], pane: 0, focus_mode: false, next: 0, closed: vec![], last_saved: String::new(), focus: cx.focus_handle(), _subs }
    }

    pub fn persist(&mut self, now: bool, cx: &mut Context<Self>) {
        let mut v = vec![];
        for (p, pane) in self.panes.iter().enumerate() {
            for (i, t) in pane.tabs.iter().enumerate() {
                if let Some(s) = t.page.saved(cx) {
                    v.push(Saved { pane: p, pinned: t.pinned, active: i == pane.active, ..s });
                }
            }
        }
        let s = serde_json::to_string(&v).unwrap_or_default();
        if s != self.last_saved {
            self.last_saved = s;
            let st = core(cx).store.clone();
            if now {
                st.set("tabs", &v).ok();
            } else {
                runtime().spawn_blocking(move || st.set("tabs", &v).ok());
            }
        }
    }

    pub fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let v: Vec<Saved> = core(cx).store.get("tabs").unwrap_or_default();
        let mut active = [0, 0];
        for s in v {
            if s.pane == 1 && self.panes.len() < 2 {
                self.panes.push(Pane::default());
            }
            let p = s.pane.min(self.panes.len() - 1);
            if let Some(page) = crate::tools::reopen(&s, window, cx) {
                self.next += 1;
                self.panes[p].tabs.push(Tab { id: self.next, page, pinned: s.pinned });
                if s.active {
                    active[p] = self.panes[p].tabs.len() - 1;
                }
            }
        }
        for (i, p) in self.panes.iter_mut().enumerate() {
            p.active = active[i];
        }
        self.panes.retain(|p| !p.tabs.is_empty());
        if self.panes.is_empty() {
            self.panes.push(Pane::default());
        }
        self.focus_page(window, cx);
        cx.notify();
    }

    fn add(&mut self, page: std::rc::Rc<dyn AnyPage>, window: &mut Window, cx: &mut Context<Self>) {
        let k = page.key(cx);
        if !k.is_empty() {
            for (i, p) in self.panes.iter_mut().enumerate() {
                if let Some(t) = p.tabs.iter().position(|t| t.page.key(cx) == k) {
                    p.active = t;
                    self.pane = i;
                    self.focus_page(window, cx);
                    return cx.notify();
                }
            }
        }
        self.next += 1;
        let p = &mut self.panes[self.pane];
        p.tabs.push(Tab { id: self.next, page, pinned: false });
        p.active = p.tabs.len() - 1;
        self.focus_page(window, cx);
        cx.notify();
    }

    pub fn active(&self) -> Option<&Tab> {
        let p = &self.panes[self.pane];
        p.tabs.get(p.active)
    }

    /// Connexion, base et schéma visés par les commandes : l'onglet actif, sinon l'arbre.
    pub fn target(&self, cx: &App) -> Option<(String, String, String)> {
        if let Some((c, t)) = self.active().and_then(|t| Some((t.page.conn(cx)?, t))) {
            let (d, s) = t.page.place(cx);
            return Some((c, d, s));
        }
        self.tree.read(cx).target()
    }

    pub fn send(&mut self, c: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        match self.active() {
            Some(t) => t.page.on(c, window, cx),
            None if c == Cmd::Refresh => self.tree.update(cx, |t, cx| t.refresh_selected(window, cx)),
            None => {}
        }
    }

    fn focus_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // La fenêtre prend toujours le focus : un onglet sans champ de saisie garde ainsi les raccourcis.
        self.focus.focus(window, cx);
        let p = &self.panes[self.pane];
        p.scroll.scroll_to_item(p.active);
        if let Some(t) = self.active() {
            t.page.on(Cmd::Focus, window, cx);
        }
    }

    pub fn cycle(&mut self, d: isize, window: &mut Window, cx: &mut Context<Self>) {
        let p = &mut self.panes[self.pane];
        if !p.tabs.is_empty() {
            p.active = (p.active as isize + d).rem_euclid(p.tabs.len() as isize) as usize;
            self.focus_page(window, cx);
            cx.notify();
        }
    }

    pub fn toggle_focus(&mut self, cx: &mut Context<Self>) {
        self.focus_mode = !self.focus_mode;
        cx.notify();
    }

    /// Met l'onglet actif dans l'autre moitié, ou referme la moitié.
    pub fn split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panes.len() == 1 {
            if self.panes[0].tabs.len() < 2 {
                return warn(tr("Ouvrez deux onglets pour les voir côte à côte", "Open two tabs to see them side by side"), window, cx);
            }
            let i = self.panes[0].active;
            let t = self.panes[0].tabs.remove(i);
            self.panes[0].active = i.saturating_sub(1).min(self.panes[0].tabs.len() - 1);
            self.panes.push(Pane { tabs: vec![t], ..Default::default() });
            self.pane = 1;
        } else {
            let p = self.panes.pop().unwrap();
            let n = self.panes[0].tabs.len();
            self.panes[0].tabs.extend(p.tabs);
            if self.pane == 1 {
                self.panes[0].active = n + p.active;
            }
            self.pane = 0;
        }
        cx.notify();
    }

    pub fn close_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.active().map(|t| t.id) {
            self.close(vec![id], window, cx);
        }
    }

    /// Ferme des onglets ; demande confirmation s'ils ont des changements non enregistrés.
    pub fn close(&mut self, ids: Vec<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let dirty: Vec<Str> = self.panes.iter().flat_map(|p| &p.tabs).filter(|t| ids.contains(&t.id) && t.page.dirty(cx)).map(|t| t.page.title(cx)).collect();
        if dirty.is_empty() {
            return self.close_now(&ids, window, cx);
        }
        let this = cx.entity();
        confirm(tr("Modifications non enregistrées", "Unsaved changes"), format!("{}\n{}", tr("Fermer sans enregistrer ?", "Close without saving?"), dirty.join("\n")), tr("Fermer", "Close"), true, window, cx, move |w, cx| this.update(cx, |t, cx| t.close_now(&ids, w, cx)), |_, _| {});
    }

    fn close_now(&mut self, ids: &[u64], window: &mut Window, cx: &mut Context<Self>) {
        for p in &mut self.panes {
            let current = p.tabs.get(p.active).map(|t| t.id);
            for t in p.tabs.iter().filter(|t| ids.contains(&t.id)) {
                if let Some(s) = t.page.saved(cx) {
                    self.closed.push(s);
                }
                t.page.closing(cx);
            }
            p.tabs.retain(|t| !ids.contains(&t.id));
            p.active = p.tabs.iter().position(|t| Some(t.id) == current).unwrap_or(p.active.min(p.tabs.len().saturating_sub(1)));
        }
        if self.panes.len() > 1 {
            self.panes.retain(|p| !p.tabs.is_empty());
            if self.panes.is_empty() {
                self.panes.push(Pane::default());
            }
        }
        self.pane = self.pane.min(self.panes.len() - 1);
        self.focus_page(window, cx);
        cx.notify();
    }

    pub fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.closed.pop().and_then(|s| crate::tools::reopen(&s, window, cx)) {
            self.add(p, window, cx);
        }
    }

    fn tab_menu(this: &Entity<Self>, pane: usize, ix: usize, menu: PopupMenu, cx: &App) -> PopupMenu {
        let w = this.read(cx);
        let Some(t) = w.panes.get(pane).and_then(|p| p.tabs.get(ix)) else { return menu };
        let (id, pinned) = (t.id, t.pinned);
        let all: Vec<u64> = w.panes[pane].tabs.iter().filter(|t| !t.pinned).map(|t| t.id).collect();
        let others: Vec<u64> = all.iter().copied().filter(|i| *i != id).collect();
        let right: Vec<u64> = w.panes[pane].tabs.iter().skip(ix + 1).filter(|t| !t.pinned).map(|t| t.id).collect();
        let act = |f: Box<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>| {
            let this = this.clone();
            move |w: &mut Window, cx: &mut App| this.update(cx, |t, cx| f(t, w, cx))
        };
        menu.item(item(I::X, tr("Fermer", "Close"), act(Box::new(move |t, w, cx| t.close(vec![id], w, cx)))))
            .item(item(I::CopyX, tr("Fermer les autres", "Close others"), act(Box::new(move |t, w, cx| t.close(others.clone(), w, cx)))))
            .item(item(I::ArrowRightToLine, tr("Fermer ceux de droite", "Close to the right"), act(Box::new(move |t, w, cx| t.close(right.clone(), w, cx)))))
            .separator()
            .item(item(
                if pinned { I::PinOff } else { I::Pin },
                if pinned { tr("Détacher", "Unpin") } else { tr("Épingler", "Pin") },
                act(Box::new(move |t, _, cx| {
                    let p = &mut t.panes[pane];
                    if let Some(i) = p.tabs.iter().position(|t| t.id == id) {
                        let mut tab = p.tabs.remove(i);
                        tab.pinned = !tab.pinned;
                        // Les onglets épinglés restent à gauche.
                        let at = p.tabs.iter().filter(|t| t.pinned).count();
                        p.tabs.insert(at, tab);
                        p.active = at;
                    }
                    cx.notify();
                })),
            ))
            .item(item(I::Columns2, tr("Côte à côte", "Side by side"), act(Box::new(move |t, w, cx| {
                t.pane = pane.min(t.panes.len() - 1);
                t.panes[t.pane].active = ix;
                t.split(w, cx);
            }))))
    }

    fn render_pane(&mut self, n: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity();
        let pane = &self.panes[n];
        let tabs: Vec<TabItem> = pane
            .tabs
            .iter()
            .map(|t| {
                let color = t.page.conn(cx).and_then(|c| core(cx).conn(&c).map(|c| conn_color(c, cx)));
                let (id, this) = (t.id, this.clone());
                let dirty = t.page.dirty(cx);
                TabItem::new()
                    .prefix(h_flex().pl_2().gap_1p5().child(div().w(px(3.)).h(px(14.)).rounded_sm().when_some(color, |d, c| d.bg(c))).child(Icon::new(if t.pinned { I::Pin } else { t.page.icon(cx) }).xsmall()))
                    .label(t.page.title(cx))
                    .suffix(
                        h_flex().pr_1().gap_1().when(dirty, |d| d.child(div().size(px(7.)).rounded_full().bg(cx.theme().primary))).when(!t.pinned, |d| {
                            d.child(Button::new(("close", id)).ghost().xsmall().icon(Icon::new(I::X)).accessibility_label(tr("Fermer", "Close")).on_click(move |_, w, cx| {
                                cx.stop_propagation();
                                this.update(cx, |t, cx| t.close(vec![id], w, cx))
                            }))
                        }),
                    )
            })
            .collect();
        let view = pane.tabs.get(pane.active).map(|t| t.page.view());
        let focused = self.panes.len() > 1 && self.pane == n;
        let (t1, t2, t3) = (this.clone(), this.clone(), this.clone());
        v_flex()
            .size_full()
            .min_w_0()
            .on_mouse_down(gpui::MouseButton::Left, {
                let this = this.clone();
                move |_, _, cx| {
                    this.update(cx, |t, cx| {
                        if t.pane != n {
                            t.pane = n;
                            cx.notify();
                        }
                    })
                }
            })
            .child(
                div().w_full().when(focused, |d| d.border_t_2().border_color(cx.theme().primary)).child(
                    TabBar::new(("tabs", n))
                        .track_scroll(&pane.scroll)
                        .menu(pane.tabs.len() > 6)
                        .children(tabs)
                        .selected_index(pane.active)
                        .on_click(move |i, window, cx| {
                            t1.update(cx, |t, cx| {
                                t.pane = n;
                                t.panes[n].active = *i;
                                t.focus_page(window, cx);
                                cx.notify();
                            })
                        })
                        .on_reorder(move |a, b, _, cx| {
                            t2.update(cx, |t, cx| {
                                let p = &mut t.panes[n];
                                let x = p.tabs.remove(a);
                                let b = b.min(p.tabs.len());
                                p.tabs.insert(b, x);
                                p.active = b;
                                cx.notify();
                            })
                        })
                        .context_menu(move |ix, menu, _, cx| Self::tab_menu(&t3, n, ix, menu, cx)),
                ),
            )
            .child(div().flex_1().min_h_0().w_full().overflow_hidden().map(|d| match view {
                Some(v) => d.child(v),
                None => d.child(self.welcome(cx)),
            }))
    }

    fn welcome(&self, cx: &App) -> impl IntoElement + use<> {
        let empty = core(cx).conns.is_empty();
        v_flex().size_full().items_center().justify_center().gap_4().child(div().text_xl().font_semibold().child("RustQuery")).child(note(
            if empty { tr("Créez une première connexion pour commencer.", "Create a first connection to begin.") } else { tr("Double-cliquez sur une connexion, ou lancez la recherche globale.", "Double-click a connection, or open the global search.") },
            cx,
        ))
        .child(
            h_flex()
                .gap_2()
                .child(Button::new("w1").primary().icon(Icon::new(I::Plus)).label(tr("Connexion", "Connection")).on_click(|_, w, cx| crate::cmd::run("new_connection", w, cx)))
                .child(Button::new("w2").outline().icon(Icon::new(I::Search)).label(format!("{} {}", tr("Recherche globale", "Global search"), crate::cmd::pretty(&crate::cmd::key_of("palette", cx)))).on_click(|_, w, cx| crate::cmd::run("palette", w, cx))),
        )
    }

    fn top(&self, cx: &App) -> impl IntoElement + use<> {
        let tools = |ids: &'static [&'static str]| {
            move |m: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                ids.iter().fold(m, |m, id| {
                    if id.is_empty() {
                        return m.separator();
                    }
                    let c = crate::cmd::COMMANDS.iter().find(|c| c.id == *id).unwrap();
                    m.item(PopupMenuItem::new(c.label()).on_click(move |_, w, cx| crate::cmd::run(id, w, cx)))
                })
            }
        };
        h_flex()
            .gap_1()
            .items_center()
            .child(div().font_semibold().pr_3().child("RustQuery"))
            .child(
                // Sous Windows, la barre de titre sert à déplacer la fenêtre et avale le relâchement du
                // bouton de la souris : sans `occlude`, un clic simple n'atteint pas ces boutons.
                h_flex()
                    .gap_1()
                    .occlude()
                    .child(tool("t-conn", I::Plus, tr("Connexion", "Connection")).on_click(|_, w, cx| crate::cmd::run("new_connection", w, cx)))
                    .child(tool("t-query", I::Plus, tr("Requête", "Query")).on_click(|_, w, cx| crate::cmd::run("new_query", w, cx)))
                    .child(Button::new("t-search").small().outline().icon(Icon::new(I::Search)).label(format!("{}   {}", tr("Recherche globale", "Global search"), crate::cmd::pretty(&crate::cmd::key_of("palette", cx)))).on_click(|_, w, cx| crate::cmd::run("palette", w, cx)))
                    .child(tool("t-data", I::Table, tr("Données", "Data")).dropdown_caret(true).dropdown_menu(tools(&["search_db", "", "import", "run_file", "transfer", "", "compare", "compare_data", "", "backup", "tasks", "", "datagen", "mask"])))
                    .child(tool("t-tools", I::Wrench, tr("Outils", "Tools")).dropdown_caret(true).dropdown_menu(tools(&["console", "history", "snippets", "ai", "", "models", "dictionary", "", "monitor", "users", "", "connections_file", "project", "", "theme", "settings"]))),
            )
    }

    fn status(&self, cx: &App) -> impl IntoElement + use<> {
        let t = self.active();
        let conn = t.and_then(|t| t.page.conn(cx)).and_then(|c| core(cx).conn(&c).cloned());
        let mut left = vec![];
        if let Some(c) = &conn {
            let env = match c.env {
                Env::Production => "Production",
                Env::Test => "Test",
                Env::Dev => tr("Développement", "Development"),
                Env::None => "",
            };
            let mode = if c.read_only { tr("lecture seule", "read-only") } else { tr("lecture et écriture", "read and write") };
            left.push(h_flex().gap_1p5().child(div().size(px(8.)).rounded_full().bg(conn_color(c, cx))).child(if env.is_empty() { format!("{} : {mode}", c.label()) } else { format!("{env} : {mode}") }).into_any_element());
        }
        let opening = !core(cx).opening.is_empty();
        h_flex()
            .h(px(26.))
            .flex_shrink_0()
            .w_full()
            .px_3()
            .gap_4()
            .text_xs()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().status_bar)
            .children(left)
            .when(opening, |d| d.child(h_flex().gap_1().child(Spinner::new().xsmall()).child(tr("Connexion…", "Connecting…"))))
            .child(div().flex_1())
            .children(t.map(|t| t.page.status(cx)).unwrap_or_default().into_iter().map(|s| div().child(s)))
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panes: Vec<AnyElement> = (0..self.panes.len()).map(|i| self.render_pane(i, cx).into_any_element()).collect();
        let center = if panes.len() == 1 { panes.into_iter().next().unwrap() } else { h_resizable("panes").children(panes.into_iter().map(|p| resizable_panel().child(p))).into_any_element() };
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .key_context("Workspace")
            .on_action(|a: &Do, window, cx| {
                let id = a.0;
                window.defer(cx, move |window, cx| crate::cmd::run(id, window, cx));
            })
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_size(px(13.))
            .child(TitleBar::new().child(self.top(cx)))
            .child(div().flex_1().min_h_0().w_full().child(if self.focus_mode {
                center
            } else {
                // L'arborescence n'est redessinée que si elle change, pas à chaque image de défilement.
                h_resizable("main").child(resizable_panel().size(px(270.)).size_range(px(160.)..px(600.)).child(gpui::AnyView::from(self.tree.clone()).cached(gpui::StyleRefinement::default().size_full()))).child(resizable_panel().child(center)).into_any_element()
            }))
            .child(self.status(cx))
    }
}
