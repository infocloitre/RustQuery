//! Liste filtrable au clavier et recherche globale Ctrl+P (ARB-02).

use crate::prelude::*;
use gpui_component::input::{Enter, MoveDown, MoveUp};
use rustquery_core::search::{fold, fuzzy};
use std::rc::Rc;

type Run = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
pub struct Entry {
    pub icon: I,
    pub label: Str,
    pub detail: Str,
    pub run: Run,
    /// Libellé sans accent ni majuscule, pour la recherche.
    folded: String,
}

impl Entry {
    pub fn new(icon: I, label: impl Into<Str>, detail: impl Into<Str>, run: impl Fn(&mut Window, &mut App) + 'static) -> Entry {
        let label: Str = label.into();
        Entry { icon, folded: fold(&label), label, detail: detail.into(), run: Rc::new(run) }
    }
}

pub struct List {
    all: Vec<Entry>,
    shown: Vec<usize>,
    input: Entity<InputState>,
    at: usize,
    scroll: gpui::ScrollHandle,
    _sub: Subscription,
}

const MAX: usize = 100;

impl List {
    pub fn new(all: Vec<Entry>, hint: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = text("", hint, window, cx);
        let _sub = cx.subscribe(&input, |t: &mut Self, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                t.filter(cx);
            }
        });
        let shown = (0..all.len().min(MAX)).collect();
        List { all, shown, input, at: 0, scroll: Default::default(), _sub }
    }
    fn filter(&mut self, cx: &mut Context<Self>) {
        let q = fold(val(&self.input, cx).trim());
        self.at = 0;
        if q.is_empty() {
            self.shown = (0..self.all.len().min(MAX)).collect();
        } else {
            let mut v: Vec<(i32, usize)> = self.all.iter().enumerate().filter_map(|(i, e)| fuzzy(&q, &e.folded).map(|s| (-s, i))).collect();
            v.sort();
            self.shown = v.into_iter().take(MAX).map(|x| x.1).collect();
        }
        self.scroll.scroll_to_item(0);
        cx.notify();
    }
    fn step(&mut self, d: isize, cx: &mut Context<Self>) {
        let n = self.shown.len();
        if n > 0 {
            self.at = (self.at as isize + d).rem_euclid(n as isize) as usize;
            self.scroll.scroll_to_item(self.at);
        }
        cx.stop_propagation();
        cx.notify();
    }
    fn pick(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(e) = self.shown.get(i).and_then(|i| self.all.get(*i)) {
            let run = e.run.clone();
            window.close_dialog(cx);
            window.defer(cx, move |w, cx| run(w, cx));
        }
    }
}

impl Render for List {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_2()
            .capture_action(cx.listener(|t, _: &MoveUp, _, cx| t.step(-1, cx)))
            .capture_action(cx.listener(|t, _: &MoveDown, _, cx| t.step(1, cx)))
            .capture_action(cx.listener(|t, _: &Enter, w, cx| {
                cx.stop_propagation();
                t.pick(t.at, w, cx)
            }))
            .child(Input::new(&self.input).prefix(Icon::new(I::Search).small()))
            .when(self.shown.is_empty(), |d| d.child(note(tr("Aucun résultat", "No result"), cx)))
            .child(div().id("list").max_h(px(420.)).overflow_y_scroll().track_scroll(&self.scroll).children(self.shown.iter().enumerate().map(|(i, k)| {
                let e = &self.all[*k];
                h_flex()
                    .id(i)
                    .h(px(30.))
                    .px_2()
                    .gap_2()
                    .rounded(cx.theme().radius)
                    .when(i == self.at, |d| d.bg(cx.theme().list_active))
                    .hover(|d| d.bg(cx.theme().list_hover))
                    .child(Icon::new(e.icon.clone()).small().text_color(cx.theme().muted_foreground))
                    .child(div().flex_1().truncate().child(e.label.clone()))
                    .child(div().text_xs().max_w(px(280.)).truncate().text_color(cx.theme().muted_foreground).child(e.detail.clone()))
                    .on_click(cx.listener(move |t, _, w, cx| t.pick(i, w, cx)))
            })))
    }
}

pub fn list(title: &str, hint: &str, all: Vec<Entry>, window: &mut Window, cx: &mut App) {
    let l = cx.new(|cx| List::new(all, hint, window, cx));
    let title: Str = title.to_string().into();
    let once = std::cell::Cell::new(true);
    dialog(window, cx, move |d, window, cx| {
        if once.replace(false) {
            let i = l.read(cx).input.clone();
            i.update(cx, |i, cx| i.focus(window, cx));
        }
        d.map(|d| if title.is_empty() { d.close_button(false) } else { d.title(title.clone()) }).w(px(640.)).margin_top(px(90.)).child(l.clone())
    });
}

pub fn open(window: &mut Window, cx: &mut App) {
    let mut v = vec![];
    let c = core(cx);
    // Les objets déjà lus, sans aucun appel réseau : la liste s'affiche tout de suite.
    for (id, s) in &c.sessions {
        let name = c.conn(id).map(|c| c.label()).unwrap_or_default();
        for (db, o) in s.cached_everything() {
            let (id, d, o2) = (id.clone(), db.clone(), o.clone());
            let place = [name.as_str(), &db, &o.schema].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ▸ ");
            v.push(Entry::new(crate::tree::kind_icon(o.kind), o.name.clone(), place, move |w, cx| crate::tools::open_object(&id, &d, &o2, w, cx)));
        }
    }
    for q in c.store.queries(None).unwrap_or_default() {
        let n = c.conn(&q.conn_id).map(|c| c.label()).unwrap_or_default();
        v.push(Entry::new(I::FileCode, q.name.clone(), format!("{} · {n}", tr("requête", "query")), move |w, cx| crate::query::open_saved(q.clone(), w, cx)));
    }
    for k in &c.conns {
        let id = k.id.clone();
        v.push(Entry::new(I::Database, k.label(), k.engine.label(), move |w, cx| crate::tools::connect(&id, w, cx)));
    }
    for k in crate::cmd::COMMANDS.iter().filter(|k| k.id != "palette") {
        v.push(Entry::new(I::Command, k.label(), crate::cmd::pretty(&crate::cmd::key_of(k.id, cx)), move |w, cx| crate::cmd::run(k.id, w, cx)));
    }
    list("", tr("Table, vue, fonction, requête, connexion ou commande…", "Table, view, function, query, connection or command…"), v, window, cx);
}
