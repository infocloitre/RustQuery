//! Recherche d'un texte dans toute une base (ARB-05).

use super::place::{place, Place};
use crate::cmd::Cmd;
use crate::prelude::*;
use crate::workspace::open_page;
use rustquery_core::search::{self, Hit, HitKind};
use std::sync::Mutex;

type Found = Arc<Mutex<(Vec<Hit>, usize, usize)>>;

struct Search {
    place: Entity<Place>,
    input: Entity<InputState>,
    structure: bool,
    data: bool,
    found: Found,
    hits: Vec<Hit>,
    prog: (usize, usize),
    stop: Option<CancellationToken>,
    error: Option<Error>,
    done: bool,
    _sub: Subscription,
}

pub fn open(conn: &str, db: &str, window: &mut Window, cx: &mut App) {
    let pl = place(conn, db, "", window, cx);
    pl.update(cx, |p, _| p.with_schema = false);
    let p = cx.new(|cx| {
        let input = text("", tr("Texte à chercher", "Text to search"), window, cx);
        let _sub = cx.subscribe_in(&input, window, |t: &mut Search, _, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                t.run(w, cx);
            }
        });
        Search { place: pl, input, structure: true, data: false, found: Default::default(), hits: vec![], prog: (0, 0), stop: None, error: None, done: false, _sub }
    });
    open_page(p, window, cx);
}

impl Search {
    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop();
        let q = val(&self.input, cx);
        let p = self.place.read(cx);
        let (Some(s), db) = (p.session(cx), p.db.clone()) else { return };
        if q.trim().is_empty() {
            return;
        }
        let stop = CancellationToken::new();
        self.stop = Some(stop.clone());
        self.found = Default::default();
        self.hits.clear();
        self.error = None;
        self.done = false;
        let (f1, f2) = (self.found.clone(), self.found.clone());
        let o = search::Options { structure: self.structure, data: self.data, per_table: 20, schemas: vec![] };
        let mine = self.found.clone();
        bg(
            window,
            cx,
            async move {
                search::run(&s, &db, &q, &o, &move |h| f1.lock().unwrap().0.push(h), &move |a, b| {
                    let mut g = f2.lock().unwrap();
                    (g.1, g.2) = (a, b);
                }, &stop)
                .await
            },
            {
                let mine = mine.clone();
                move |t: &mut Self, r, _, _| {
                    if Arc::ptr_eq(&t.found, &mine) {
                        t.pull();
                        t.stop = None;
                        t.done = true;
                        t.error = r.err().filter(|e| e.kind != ErrKind::Cancelled);
                    }
                }
            },
        );
        poll(window, cx, 100, move |t: &mut Self, _, _| {
            t.pull();
            t.stop.is_some() && Arc::ptr_eq(&t.found, &mine)
        });
        cx.notify();
    }
    fn pull(&mut self) {
        let mut g = self.found.lock().unwrap();
        self.hits.append(&mut g.0);
        self.prog = (g.1, g.2);
    }
    fn stop(&mut self) {
        if let Some(s) = self.stop.take() {
            s.cancel();
        }
    }
}

impl Page for Search {
    fn title(&self, _: &App) -> Str {
        tr("Recherche", "Search").into()
    }
    fn icon(&self) -> I {
        I::Search
    }
    fn on(&mut self, c: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        match c {
            Cmd::RunAll | Cmd::Refresh => self.run(window, cx),
            Cmd::Cancel => self.stop(),
            Cmd::Focus => self.input.update(cx, |i, cx| i.focus(window, cx)),
            _ => {}
        }
    }
    fn closing(&mut self, _: &mut Context<Self>) {
        self.stop();
    }
}

impl Render for Search {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (conn, db) = {
            let p = self.place.read(cx);
            (p.conn.clone(), p.db.clone())
        };
        let busy = self.stop.is_some();
        v_flex()
            .size_full()
            .child(
                bar(cx)
                    .child(self.place.clone())
                    .child(div().w(px(280.)).child(Input::new(&self.input).small()))
                    .child(Checkbox::new("st").small().label("Structure").checked(self.structure).on_click(cx.listener(|t, v: &bool, _, cx| {
                        t.structure = *v;
                        cx.notify();
                    })))
                    .child(Checkbox::new("da").small().label(tr("Données", "Data")).checked(self.data).on_click(cx.listener(|t, v: &bool, _, cx| {
                        t.data = *v;
                        cx.notify();
                    })))
                    .child(Button::new("go").small().primary().label(tr("Chercher", "Search")).disabled(busy).on_click(cx.listener(|t, _, w, cx| t.run(w, cx))))
                    .when(busy, |d| d.child(Button::new("stop").small().danger().label(tr("Annuler", "Cancel")).on_click(cx.listener(|t, _, _, cx| {
                        t.stop();
                        cx.notify();
                    }))).child(note(format!("{}/{}", self.prog.0, self.prog.1), cx)))
                    .when(self.done || !self.hits.is_empty(), |d| d.child(note(format!("{} {}", self.hits.len(), tr("trouvaille(s)", "hit(s)")), cx))),
            )
            .when_some(self.error.as_ref(), |d, e| d.child(banner(e.full(), true, cx)))
            .child(div().id("hits").flex_1().min_h_0().overflow_y_scroll().children(self.hits.iter().take(2000).enumerate().map(|(i, h)| {
                let kind = match h.kind {
                    HitKind::Name => tr("nom", "name"),
                    HitKind::Column => tr("colonne", "column"),
                    HitKind::Code => "code",
                    HitKind::Data => tr("donnée", "data"),
                };
                let (c, d, h2, q) = (conn.clone(), db.clone(), h.clone(), val(&self.input, cx));
                h_flex()
                    .id(i)
                    .h(px(28.))
                    .px_3()
                    .gap_3()
                    .text_sm()
                    .hover(|d| d.bg(cx.theme().list_hover))
                    .child(Icon::new(crate::tree::kind_icon(h.object.kind)).small())
                    .child(div().w(px(240.)).truncate().font_semibold().child(if h.object.schema.is_empty() { h.object.name.clone() } else { format!("{}.{}", h.object.schema, h.object.name) }))
                    .child(div().w(px(70.)).text_color(cx.theme().muted_foreground).child(kind))
                    .child(div().w(px(160.)).truncate().child(h.column.clone()))
                    .child(div().flex_1().min_w_0().truncate().text_color(cx.theme().muted_foreground).child(h.snippet.clone()))
                    .on_click(move |_, w, cx| match h2.kind {
                        // Une donnée trouvée ouvre la table déjà filtrée.
                        HitKind::Data => drop(crate::data::open(&c, TableRef::new(&d, &h2.object.schema, &h2.object.name), h2.object.kind, vec![(h2.column.clone(), q.clone())], w, cx)),
                        HitKind::Column => super::open_definition(&c, &d, &h2.object, w, cx),
                        _ => super::open_object(&c, &d, &h2.object, w, cx),
                    })
            })))
    }
}
