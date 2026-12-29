//! Transfert de tables (OUT-05), comparaison de structures (OUT-06) et de données (OUT-07).

use super::place::{place, Moved, Place};
use crate::prelude::*;
use crate::query::Code;
use crate::workspace::open_page;
use rustquery_core::sync::{self, DataDiff, Diff, State};
use rustquery_core::transfer;
use std::sync::Mutex;

fn two(conn: &str, db: &str, schema: &str, window: &mut Window, cx: &mut App) -> (Entity<Place>, Entity<Place>) {
    (place(conn, db, schema, window, cx), place(conn, db, schema, window, cx))
}

fn sides(a: &Entity<Place>, b: &Entity<Place>) -> gpui::Div {
    v_flex().gap_2().child(field("Source", a.clone())).child(field(tr("Destination", "Target"), b.clone()))
}

// ------------------------------------------------ transfert

struct Transfer {
    a: Entity<Place>,
    b: Entity<Place>,
    tables: Arc<Vec<TableDef>>,
    on: HashSet<String>,
    o: transfer::Options,
    error: Option<Error>,
    result: Option<transfer::Outcome>,
    _sub: Subscription,
}

pub fn transfer(conn: &str, db: &str, schema: &str, window: &mut Window, cx: &mut App) {
    let (a, b) = two(conn, db, schema, window, cx);
    let p = cx.new(|cx| {
        let _sub = cx.subscribe_in(&a, window, |t: &mut Transfer, _, _: &Moved, w, cx| t.load(w, cx));
        Transfer { a, b, tables: Default::default(), on: HashSet::new(), o: Default::default(), error: None, result: None, _sub }
    });
    open_page(p, window, cx);
}

impl Transfer {
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.a.read(cx);
        let (Some(s), db, sc) = (p.session(cx), p.db.clone(), p.schema.clone()) else { return };
        bg(window, cx, async move { s.tables(&db, &sc).await }, |t: &mut Self, r, _, _| {
            t.on.clear();
            match r {
                Ok(v) => t.tables = Arc::new(v.iter().filter(|t| !t.view).cloned().collect()),
                Err(e) => t.error = Some(e),
            }
        });
    }
    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (a, b) = (self.a.read(cx), self.b.read(cx));
        let (Some(s), Some(d)) = (a.session(cx), b.session(cx)) else { return };
        let (sdb, ddb, dsc) = (a.db.clone(), b.db.clone(), b.schema.clone());
        if a.conn == b.conn && sdb == ddb && a.schema == dsc {
            return warn(tr("La source et la destination sont identiques", "Source and target are the same"), window, cx);
        }
        let v: Vec<TableDef> = self.tables.iter().filter(|t| self.on.contains(&t.name)).cloned().collect();
        let o = self.o.clone();
        let cfg = core(cx).conn(&b.conn).cloned().unwrap_or_default();
        let this = cx.entity();
        let out: Arc<Mutex<Option<transfer::Outcome>>> = Default::default();
        let risky = o.drop || o.empty;
        let names = v.iter().map(|t| t.name.clone()).collect::<Vec<_>>().join(", ");
        let label = cfg.label();
        let go = move |w: &mut Window, cx: &mut App| {
            let (s, d, sdb, ddb, dsc, v, o, out, out2, this) = (s.clone(), d.clone(), sdb.clone(), ddb.clone(), dsc.clone(), v.clone(), o.clone(), out.clone(), out.clone(), this.clone());
            let (id, db2) = (cfg.id.clone(), ddb.clone());
            super::job(tr("Transfert", "Transfer"), w, cx, |p, cancel| async move {
                let r = transfer::run(&s, &sdb, &d, &ddb, &dsc, &v, &o, &|x| {
                    p.part(x.done as u64, x.total as u64);
                    p.text(format!("{} ({}/{}) · {} {}", x.table, x.done + 1, x.total, count(x.rows), tr("lignes", "rows")));
                }, &cancel).await?;
                for (t, r) in &r.tables {
                    p.log(format!("{t} : {} {}, {} {}", count(r.written), tr("lignes copiées", "rows copied"), count(r.failed), tr("refusées", "rejected")));
                }
                r.notes.iter().for_each(|n| p.log(n.clone()));
                d.refresh(&ddb);
                let m = format!("{} table(s), {} {}", r.tables.len(), count(r.tables.iter().map(|t| t.1.written).sum()), tr("lignes", "rows"));
                *out.lock().unwrap() = Some(r);
                Ok(m)
            }, move |_, w, cx| {
                this.update(cx, |t, cx| {
                    t.result = out2.lock().unwrap().take();
                    cx.notify();
                });
                super::refresh(&id, &db2, w, cx);
            });
        };
        if risky {
            let msg = format!("{label}\n{} : {names}", tr("Le contenu actuel de ces tables sera supprimé", "The current content of these tables will be deleted"));
            window.defer(cx, move |w, cx| confirm_typed(tr("Transfert", "Transfer"), msg, label, w, cx, go));
        } else {
            window.defer(cx, go);
        }
    }
}

impl Page for Transfer {
    fn title(&self, _: &App) -> Str {
        tr("Transfert", "Transfer").into()
    }
    fn icon(&self) -> I {
        I::ArrowRightLeft
    }
}

impl Render for Transfer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let opt = |id: &'static str, l: &'static str, on: bool, f: fn(&mut transfer::Options, bool)| {
            Checkbox::new(id).label(l).checked(on).on_click(cx.listener(move |t, v: &bool, _, cx| {
                f(&mut t.o, *v);
                cx.notify();
            }))
        };
        let all = self.tables.len();
        v_flex()
            .size_full()
            .p_4()
            .gap_3()
            .child(sides(&self.a, &self.b))
            .child(h_flex().gap_4().flex_wrap().child(opt("c", tr("Créer les tables absentes", "Create missing tables"), self.o.create, |o, v| o.create = v)).child(opt("d", tr("Remplacer les tables existantes", "Replace existing tables"), self.o.drop, |o, v| o.drop = v)).child(opt("e", tr("Vider avant de copier", "Empty before copying"), self.o.empty, |o, v| o.empty = v)).child(opt("x", tr("Copier les données", "Copy data"), self.o.data, |o, v| o.data = v)))
            .when_some(self.error.as_ref(), |d, e| d.child(banner(e.full(), true, cx)))
            .child(h_flex().gap_3().child(Checkbox::new("all").label(format!("{} ({}/{all})", tr("Toutes les tables", "All tables"), self.on.len())).checked(all > 0 && self.on.len() == all).on_click(cx.listener(|t, v: &bool, _, cx| {
                t.on = if *v { t.tables.iter().map(|t| t.name.clone()).collect() } else { HashSet::new() };
                cx.notify();
            }))).child(div().flex_1()).child(Button::new("go").small().primary().label(tr("Transférer", "Transfer")).disabled(self.on.is_empty()).on_click(cx.listener(|t, _, w, cx| t.go(w, cx)))))
            .child(div().id("tb").flex_1().min_h_0().overflow_y_scroll().border_1().border_color(cx.theme().border).rounded(cx.theme().radius).p_2().children(self.tables.iter().enumerate().map(|(i, t)| {
                let n = t.name.clone();
                let done = self.result.as_ref().and_then(|r| r.tables.iter().find(|x| x.0 == t.name)).map(|x| format!("{} {}{}", count(x.1.written), tr("lignes", "rows"), if x.1.failed > 0 { format!(", {} {}", x.1.failed, tr("refusées", "rejected")) } else { String::new() })).unwrap_or_default();
                h_flex().h(px(26.)).gap_3().child(Checkbox::new(("t", i)).label(t.name.clone()).checked(self.on.contains(&t.name)).on_click(cx.listener(move |t, v: &bool, _, cx| {
                    if *v { t.on.insert(n.clone()); } else { t.on.remove(&n); }
                    cx.notify();
                }))).child(note(format!("{} {}", t.columns.len(), tr("colonnes", "columns")), cx)).child(note(done, cx))
            })))
            .when_some(self.result.as_ref().filter(|r| !r.notes.is_empty()), |d, r| d.child(div().id("no").max_h(px(140.)).overflow_y_scroll().child(banner(r.notes.join("\n"), false, cx))))
    }
}

// ------------------------------------------------ structures

struct Structures {
    a: Entity<Place>,
    b: Entity<Place>,
    diffs: Option<Vec<Diff>>,
    on: HashSet<usize>,
    at: usize,
    left: Entity<Code>,
    right: Entity<Code>,
    busy: bool,
    error: Option<Error>,
}

pub fn structures(conn: &str, db: &str, schema: &str, window: &mut Window, cx: &mut App) {
    let (a, b) = two(conn, db, schema, window, cx);
    let p = cx.new(|cx| Structures { a, b, diffs: None, on: HashSet::new(), at: 0, left: cx.new(|cx| Code::new(Engine::Postgres, "", "", window, cx).locked()), right: cx.new(|cx| Code::new(Engine::Postgres, "", "", window, cx).locked()), busy: false, error: None });
    open_page(p, window, cx);
}

fn mark(s: State, cx: &App) -> (Hsla, &'static str) {
    match s {
        State::Added => (cx.theme().success, tr("à créer", "to create")),
        State::Removed => (cx.theme().danger, tr("à supprimer", "to drop")),
        State::Changed => (cx.theme().warning, tr("à modifier", "to change")),
    }
}

impl Structures {
    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (a, b) = (self.a.read(cx), self.b.read(cx));
        let (Some(s), Some(d)) = (a.session(cx), b.session(cx)) else { return };
        let (x, y) = ((a.db.clone(), a.schema.clone()), (b.db.clone(), b.schema.clone()));
        self.busy = true;
        self.error = None;
        bg(
            window,
            cx,
            async move {
                let (p, q) = tokio::try_join!(sync::snapshot(&s, &x.0, &x.1), sync::snapshot(&d, &y.0, &y.1))?;
                Ok::<_, Error>(sync::compare(&p, &q))
            },
            |t: &mut Self, r, w, cx| {
                t.busy = false;
                match r {
                    Ok(v) => {
                        // Rien n'est supprimé sans une case cochée exprès.
                        t.on = v.iter().enumerate().filter(|d| d.1.state != State::Removed).map(|d| d.0).collect();
                        t.diffs = Some(v);
                        t.show(0, w, cx);
                    }
                    Err(e) => t.error = Some(e),
                }
            },
        );
        cx.notify();
    }
    fn show(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.at = i;
        let (a, b) = self.diffs.as_ref().and_then(|d| d.get(i)).map(|d| (d.source.clone(), d.target.clone())).unwrap_or_default();
        self.left.update(cx, |c, cx| c.set_text(&a, window, cx));
        self.right.update(cx, |c, cx| c.set_text(&b, window, cx));
        cx.notify();
    }
    fn script(&self, cx: &App) -> Vec<String> {
        let e = self.b.read(cx).engine(cx);
        let v = self.diffs.as_deref().unwrap_or_default();
        sync::script(e, &v.iter().enumerate().filter(|(i, _)| self.on.contains(i)).map(|x| x.1).collect::<Vec<_>>())
    }
}

impl Page for Structures {
    fn title(&self, _: &App) -> Str {
        tr("Comparaison", "Comparison").into()
    }
    fn icon(&self) -> I {
        I::GitCompare
    }
}

impl Render for Structures {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self.diffs.as_ref().map(|v| {
            div().id("df").size_full().overflow_y_scroll().children(v.iter().enumerate().map(|(i, d)| {
                let (c, l) = mark(d.state, cx);
                h_flex()
                    .id(i)
                    .h(px(30.))
                    .px_2()
                    .gap_2()
                    .text_sm()
                    .when(i == self.at, |d| d.bg(cx.theme().list_active))
                    .child(Checkbox::new(("on", i)).checked(self.on.contains(&i)).on_click(cx.listener(move |t, v: &bool, _, cx| {
                        if *v { t.on.insert(i); } else { t.on.remove(&i); }
                        cx.notify();
                    })))
                    .child(Icon::new(crate::tree::kind_icon(d.kind)).small())
                    .child(div().flex_1().truncate().child(d.name.clone()))
                    .child(div().text_xs().text_color(c).child(l))
                    .on_click(cx.listener(move |t, _, w, cx| t.show(i, w, cx)))
            }))
        });
        let same = self.diffs.as_ref().is_some_and(|d| d.is_empty());
        let head = |s: &'static str| div().px_3().py_1().text_sm().font_semibold().border_b_1().border_color(cx.theme().border).child(s);
        v_flex()
            .size_full()
            .child(
                v_flex().p_3().gap_2().border_b_1().border_color(cx.theme().border).child(sides(&self.a, &self.b)).child(
                    h_flex()
                        .gap_2()
                        .child(Button::new("cmp").small().primary().label(tr("Comparer", "Compare")).disabled(self.busy).on_click(cx.listener(|t, _, w, cx| t.go(w, cx))))
                        .when(self.busy, |d| d.child(Spinner::new().small()))
                        .child(div().flex_1())
                        .when(!self.on.is_empty() && self.diffs.is_some(), |d| {
                            d.child(Button::new("ed").small().label(tr("Script vers l'éditeur", "Script to editor")).on_click(cx.listener(|t, _, w, cx| {
                                let b = t.b.read(cx);
                                let (c, d, s, sql) = (b.conn.clone(), b.db.clone(), b.schema.clone(), sync::text(b.engine(cx), &t.script(cx)));
                                w.defer(cx, move |w, cx| drop(crate::query::open(&c, &d, &s, &sql, false, w, cx)));
                            })))
                            .child(Button::new("ap").small().primary().label(tr("Appliquer à la destination…", "Apply to target…")).on_click(cx.listener(|t, _, w, cx| {
                                let b = t.b.read(cx);
                                let (c, d, s) = (b.conn.clone(), b.db.clone(), t.script(cx));
                                let this = cx.entity();
                                w.defer(cx, move |w, cx| super::apply_script(tr("Aligner la destination", "Align target"), &c, &d, s, w, cx, move |w, cx| this.update(cx, |t, cx| t.go(w, cx))));
                            })))
                        }),
                ),
            )
            .when_some(self.error.as_ref(), |d, e| d.child(banner(e.full(), true, cx)))
            .when(same, |d| d.child(banner(tr("Les deux structures sont identiques.", "Both structures are identical."), false, cx)))
            .when_some(list.filter(|_| !same), |d, l| {
                d.child(div().flex_1().min_h_0().child(h_resizable("cp").child(resizable_panel().size(px(320.)).child(l)).child(resizable_panel().child(v_flex().size_full().child(head("Source")).child(div().flex_1().child(self.left.clone())))).child(resizable_panel().child(v_flex().size_full().child(head(tr("Destination", "Target"))).child(div().flex_1().child(self.right.clone()))))))
            })
    }
}

// ------------------------------------------------ données

struct Data {
    a: Entity<Place>,
    b: Entity<Place>,
    ta: Entity<InputState>,
    tb: Entity<InputState>,
    diff: Option<Arc<DataDiff>>,
    def: Option<TableDef>,
    on: HashSet<usize>,
    busy: Option<CancellationToken>,
    read: Arc<std::sync::atomic::AtomicU64>,
    error: Option<Error>,
}

pub fn data(conn: &str, db: &str, schema: &str, table: &str, window: &mut Window, cx: &mut App) {
    let (a, b) = two(conn, db, schema, window, cx);
    let t = table.to_string();
    let p = cx.new(|cx| Data { a, b, ta: text(t.clone(), "table", window, cx), tb: text(t, tr("même nom", "same name"), window, cx), diff: None, def: None, on: HashSet::new(), busy: None, read: Default::default(), error: None });
    open_page(p, window, cx);
}

impl Data {
    fn refs(&self, cx: &App) -> Option<(Arc<Session>, TableRef, Arc<Session>, TableRef)> {
        let (a, b) = (self.a.read(cx), self.b.read(cx));
        let (n, m) = (val(&self.ta, cx).trim().to_string(), val(&self.tb, cx).trim().to_string());
        let m = if m.is_empty() { n.clone() } else { m };
        (!n.is_empty()).then_some(())?;
        Some((a.session(cx)?, a.table(&n), b.session(cx)?, b.table(&m)))
    }
    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((s, x, d, y)) = self.refs(cx) else { return warn(tr("Indiquez la table", "Enter the table"), window, cx) };
        let stop = CancellationToken::new();
        self.busy = Some(stop.clone());
        self.error = None;
        self.diff = None;
        self.read.store(0, std::sync::atomic::Ordering::Relaxed);
        let n = self.read.clone();
        bg(
            window,
            cx,
            async move {
                let def = d.table(&y).await?;
                let r = sync::compare_data(&s, &x, &d, &y, 10_000, &|k| n.store(k, std::sync::atomic::Ordering::Relaxed), &stop).await?;
                Ok::<_, Error>((def, r))
            },
            |t: &mut Self, r, _, _| {
                t.busy = None;
                match r {
                    Ok((def, r)) => {
                        t.on = r.rows.iter().enumerate().filter(|d| d.1.state != State::Removed).map(|d| d.0).collect();
                        t.def = Some(def);
                        t.diff = Some(Arc::new(r));
                    }
                    Err(e) => t.error = Some(e).filter(|e| e.kind != ErrKind::Cancelled),
                }
            },
        );
        poll(window, cx, 200, |t: &mut Self, _, _| t.busy.is_some());
        cx.notify();
    }
    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((_, _, d, y)), Some(diff), Some(def)) = (self.refs(cx), self.diff.clone(), self.def.clone()) else { return };
        let mut v: Vec<usize> = self.on.iter().copied().collect();
        v.sort();
        let chosen: Vec<_> = v.iter().map(|i| &diff.rows[*i]).collect();
        let e = d.engine();
        let st = match sync::data_statements(e, &def, &y, &diff, &chosen) {
            Ok(s) => Arc::new(s),
            Err(e) => return show_error(tr("Différences", "Differences"), &e, window, cx),
        };
        let sql = st.iter().take(500).map(|s| s.preview.clone()).collect::<Vec<_>>().join("\n");
        let this = cx.entity();
        window.defer(cx, move |w, cx| {
            super::preview_sql(tr("Appliquer les différences choisies", "Apply chosen differences"), e, sql, tr("Appliquer", "Apply"), w, cx, move |w, cx| {
                let (d, db, st, this) = (d.clone(), y.db.clone(), st.clone(), this.clone());
                bg_app(w, cx, async move { rustquery_core::grid::apply(&d, &db, &st).await }, move |r, w, cx| match r {
                    Ok(n) => {
                        toast(format!("{n} {}", tr("ligne(s) écrite(s)", "row(s) written")), w, cx);
                        this.update(cx, |t, cx| t.go(w, cx));
                    }
                    Err(e) => show_error(tr("Rien n'a été écrit", "Nothing was written"), &e, w, cx),
                });
            })
        });
    }
}

impl Page for Data {
    fn title(&self, _: &App) -> Str {
        tr("Comparaison de données", "Data comparison").into()
    }
    fn icon(&self) -> I {
        I::GitCompare
    }
    fn closing(&mut self, _: &mut Context<Self>) {
        if let Some(b) = &self.busy {
            b.cancel();
        }
    }
}

impl Render for Data {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let side = |l: &'static str, p: &Entity<Place>, t: &Entity<InputState>| field(l, h_flex().gap_2().child(p.clone()).child(div().w(px(200.)).child(Input::new(t).small())));
        let table = self.diff.clone().map(|d| {
            let on = self.on.clone();
            let this = cx.entity();
            let w = px(150.);
            let head = h_flex().h(px(28.)).flex_shrink_0().text_sm().font_semibold().bg(cx.theme().muted).child(div().w(px(130.)).flex_shrink_0()).children(d.columns.iter().map(|c| div().w(w).flex_shrink_0().px_2().truncate().child(c.name.clone())));
            let d2 = d.clone();
            let body = gpui::uniform_list("rows", d.rows.len(), move |r, _, cx| {
                r.map(|i| {
                    let x = &d2.rows[i];
                    let (color, label) = mark(x.state, cx);
                    let this = this.clone();
                    let cell = |k: usize| {
                        let (s, t) = (x.source.as_ref().and_then(|r| r.get(k)), x.target.as_ref().and_then(|r| r.get(k)));
                        let show = |c: Option<&Cell>| c.map(|c| if c.is_null() { "NULL".into() } else { c.str() }).unwrap_or_default();
                        if x.columns.contains(&k) { format!("{} → {}", show(t), show(s)) } else { show(s.or(t)) }
                    };
                    h_flex().h(px(26.)).text_sm().border_b_1().border_color(cx.theme().border.opacity(0.4)).child(h_flex().w(px(130.)).flex_shrink_0().px_2().gap_2().child(Checkbox::new(("on", i)).checked(on.contains(&i)).on_click(move |v: &bool, _, cx| {
                        let v = *v;
                        this.update(cx, |t, cx| {
                            if v { t.on.insert(i); } else { t.on.remove(&i); }
                            cx.notify();
                        })
                    })).child(div().text_xs().text_color(color).child(label))).children((0..d2.columns.len()).map(|k| div().w(w).flex_shrink_0().px_2().truncate().when(x.columns.contains(&k), |d| d.bg(cx.theme().warning.opacity(0.15))).child(cell(k))))
                })
                .collect()
            })
            .flex_1();
            v_flex().size_full().min_w(px(130. + 150. * d.columns.len() as f32)).child(head).child(body)
        });
        let sum = self.diff.as_ref().map(|d| {
            let n = |s: State| d.rows.iter().filter(|r| r.state == s).count();
            format!("{} {} · {} {} · {} {} · {} {}{}", count(d.same), tr("identiques", "identical"), n(State::Added), tr("à ajouter", "to add"), n(State::Changed), tr("à modifier", "to change"), n(State::Removed), tr("à supprimer", "to delete"), if d.truncated { tr(" · liste coupée à 10 000", " · list cut at 10,000") } else { "" })
        });
        v_flex()
            .size_full()
            .child(
                v_flex().p_3().gap_2().border_b_1().border_color(cx.theme().border).child(side("Source", &self.a, &self.ta)).child(side(tr("Destination", "Target"), &self.b, &self.tb)).child(
                    h_flex()
                        .gap_2()
                        .child(Button::new("go").small().primary().label(tr("Comparer", "Compare")).disabled(self.busy.is_some()).on_click(cx.listener(|t, _, w, cx| t.go(w, cx))))
                        .when_some(self.busy.clone(), |d, b| d.child(Button::new("st").small().danger().label(tr("Annuler", "Cancel")).on_click(move |_, _, _| b.cancel())).child(note(format!("{} {}", count(self.read.load(std::sync::atomic::Ordering::Relaxed)), tr("lignes lues", "rows read")), cx)))
                        .when_some(sum, |d, s| d.child(note(s, cx)))
                        .child(div().flex_1())
                        .when(!self.on.is_empty() && self.diff.is_some(), |d| d.child(Button::new("ap").small().primary().label(format!("{} ({})…", tr("Appliquer", "Apply"), self.on.len())).on_click(cx.listener(|t, _, w, cx| t.apply(w, cx))))),
                ),
            )
            .when_some(self.error.as_ref(), |d, e| d.child(banner(e.full(), true, cx)))
            .when_some(table, |d, t| d.child(div().id("sc").flex_1().min_h_0().overflow_x_scroll().child(t)))
    }
}
