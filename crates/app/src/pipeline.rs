//! Éditeur de pipeline d'agrégation MongoDB, avec un aperçu après chaque étape (AST-10).

use crate::builder::Peek;
use crate::cmd::Cmd;
use crate::prelude::*;
use crate::query::QueryPage;
use crate::workspace::open_page;
use gpui_component::input::{Textarea, TextareaState};
use rustquery_core::pipeline::{Pipeline, Stage, STAGES};

pub struct PipelinePage {
    conn: String,
    db: String,
    p: Pipeline,
    editors: Vec<(Entity<TextareaState>, Subscription)>,
    /// Étape dont l'aperçu est affiché ; 0 : la collection.
    at: usize,
    peek: Entity<Peek>,
    names: Vec<String>,
    problem: Option<Str>,
    target: Option<WeakEntity<QueryPage>>,
    tick: usize,
}

pub fn open(conn: &str, db: &str, collection: &str, src: &str, target: Option<WeakEntity<QueryPage>>, window: &mut Window, cx: &mut App) {
    let p = if src.is_empty() {
        Pipeline { collection: collection.into(), stages: vec![Stage::new("$match")] }
    } else {
        match Pipeline::parse(src) {
            Ok(p) => p,
            Err(e) => return show_error("Pipeline", &e, window, cx),
        }
    };
    let (c, d) = (conn.to_string(), db.to_string());
    let e = cx.new(|cx| {
        let mut e = PipelinePage::new(c, d, p, window, cx);
        e.target = target;
        e.load(window, cx);
        e
    });
    open_page(e, window, cx);
}

impl PipelinePage {
    fn new(conn: String, db: String, p: Pipeline, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let peek = cx.new(|_| Peek::new(&conn));
        let mut s = PipelinePage { conn, db, at: p.stages.len(), p, editors: vec![], peek, names: vec![], problem: None, target: None, tick: 0 };
        s.rebuild(window, cx);
        s
    }
    pub fn restore(s: &Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let p = serde_json::from_value(s.json.clone()).unwrap_or_default();
        Self::new(s.conn.clone(), s.db.clone(), p, window, cx)
    }
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        let id = self.conn.clone();
        window.defer(cx, move |w, cx| {
            with_session(&id, w, cx, move |s, w, cx| {
                this.update(cx, |t, cx| {
                    if t.db.is_empty() {
                        t.db = s.default_db();
                    }
                    let db = t.db.clone();
                    bg(w, cx, async move { s.objects(&db, "", ObjectKind::Collection).await }, |t: &mut Self, r, w, cx| {
                        t.names = r.map(|v| v.iter().map(|o| o.name.clone()).collect()).unwrap_or_default();
                        if t.p.collection.is_empty() {
                            t.p.collection = t.names.first().cloned().unwrap_or_default();
                        }
                        t.preview(w, cx);
                    });
                })
            })
        });
    }
    /// Refait les champs quand la liste des étapes change.
    fn rebuild(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editors.clear();
        for (i, s) in self.p.stages.iter().enumerate() {
            let body = s.body.clone();
            let e = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 12).default_value(body));
            let sub = cx.subscribe_in(&e, window, move |t: &mut Self, e, ev: &InputEvent, w, cx| {
                if matches!(ev, InputEvent::Change) {
                    t.p.stages[i].body = e.read(cx).value().to_string();
                    t.at = i + 1;
                    t.later(w, cx);
                }
            });
            self.editors.push((e, sub));
        }
        self.at = self.at.min(self.p.stages.len());
        cx.notify();
    }
    /// Aperçu un instant après la dernière frappe.
    fn later(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tick += 1;
        let n = self.tick;
        cx.spawn_in(window, async move |t, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(400)).await;
            let _ = t.update_in(cx, |t, w, cx| {
                if t.tick == n {
                    t.preview(w, cx)
                }
            });
        })
        .detach();
        cx.notify();
    }
    fn preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.problem = None;
        match self.p.preview(self.at, 20) {
            Ok(q) => {
                let db = self.db.clone();
                self.peek.update(cx, |p, cx| p.run(&db, "", q, HashMap::new(), window, cx));
            }
            Err(e) => self.problem = Some(e.message.into()),
        }
        cx.notify();
    }
    fn change(&mut self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut Self)) {
        f(self);
        self.rebuild(window, cx);
        self.preview(window, cx);
    }
    fn send(&mut self, run: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (s, c, d) = (self.p.text(), self.conn.clone(), self.db.clone());
        let target = self.target.clone().and_then(|t| t.upgrade()).filter(|_| !run);
        window.defer(cx, move |w, cx| match target {
            Some(p) => {
                p.update(cx, |p, cx| p.code.update(cx, |k, cx| k.insert(&s, w, cx)));
                open_page(p, w, cx);
            }
            None => drop(crate::query::open(&c, &d, "", &s, run, w, cx)),
        });
    }
}

impl Page for PipelinePage {
    fn title(&self, _: &App) -> Str {
        format!("Pipeline · {}", self.p.collection).into()
    }
    fn icon(&self) -> I {
        I::Workflow
    }
    fn conn(&self) -> Option<String> {
        Some(self.conn.clone())
    }
    fn place(&self, _: &App) -> (String, String) {
        (self.db.clone(), String::new())
    }
    fn saved(&self, _: &App) -> Option<Saved> {
        Some(Saved { kind: "pipeline".into(), conn: self.conn.clone(), db: self.db.clone(), json: serde_json::to_value(&self.p).unwrap_or_default(), ..Default::default() })
    }
    fn on(&mut self, c: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        match c {
            Cmd::RunAll | Cmd::RunCurrent => self.send(true, window, cx),
            Cmd::Refresh => self.load(window, cx),
            Cmd::Cancel => self.peek.update(cx, |p, _| p.cancel()),
            _ => {}
        }
    }
    fn closing(&mut self, cx: &mut Context<Self>) {
        self.peek.update(cx, |p, _| p.cancel());
    }
}

impl Render for PipelinePage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let t2 = this.clone();
        let names = self.names.iter().map(|n| (Str::from(n.clone()), n.clone())).collect();
        let n = self.p.stages.len();
        let stages: Vec<_> = self
            .p
            .stages
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let help = STAGES.iter().find(|x| x.0 == s.op).map(|x| tr(x.2, x.3)).unwrap_or("");
                let ops = STAGES.iter().map(|x| (Str::from(format!("{} — {}", x.0, tr(x.2, x.3))), x.0)).collect();
                let this = this.clone();
                let on = self.at == i + 1;
                v_flex()
                    .p_2()
                    .gap_1()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(if on { cx.theme().primary } else { cx.theme().border })
                    .when(!s.enabled, |d| d.opacity(0.5))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(div().text_sm().font_semibold().child(format!("{}.", i + 1)))
                            .child(choice(("op", i), s.op.clone(), ops, move |op: &'static str, w, cx| {
                                this.update(cx, |t, cx| t.change(w, cx, |t| {
                                    // Un corps déjà adapté est gardé quand il reste valable.
                                    let on = t.p.stages[i].enabled;
                                    t.p.stages[i] = Stage { enabled: on, ..Stage::new(op) };
                                    t.at = i + 1;
                                }))
                            }))
                            .child(div().flex_1().min_w_0().truncate().child(note(help, cx)))
                            .child(Switch::new(("on", i)).small().checked(s.enabled).on_click(cx.listener(move |t, v: &bool, w, cx| t.change(w, cx, |t| t.p.stages[i].enabled = *v))))
                            .child(Button::new(("up", i)).xsmall().ghost().icon(Icon::new(I::ArrowUp)).disabled(i == 0).on_click(cx.listener(move |t, _, w, cx| t.change(w, cx, |t| t.p.stages.swap(i, i - 1)))))
                            .child(Button::new(("dn", i)).xsmall().ghost().icon(Icon::new(I::ArrowDown)).disabled(i + 1 == n).on_click(cx.listener(move |t, _, w, cx| t.change(w, cx, |t| t.p.stages.swap(i, i + 1)))))
                            .child(Button::new(("rm", i)).xsmall().ghost().icon(Icon::new(I::X)).on_click(cx.listener(move |t, _, w, cx| t.change(w, cx, |t| drop(t.p.stages.remove(i)))))),
                    )
                    .child(div().font_family(cx.theme().mono_font_family.clone()).child(Textarea::new(&self.editors[i].0)))
                    .child(h_flex().child(Button::new(("see", i)).xsmall().when(on, |b| b.primary()).when(!on, |b| b.ghost()).label(tr("Aperçu après cette étape", "Preview after this stage")).on_click(cx.listener(move |t, _, w, cx| {
                        t.at = i + 1;
                        t.preview(w, cx);
                    }))))
            })
            .collect();
        let left = v_flex().size_full().child(
            bar(cx)
                .child(div().text_sm().child("Collection"))
                .child(choice("coll", self.p.collection.clone(), names, move |n: String, w, cx| t2.update(cx, |t, cx| t.change(w, cx, |t| t.p.collection = n))))
                .child(div().flex_1())
                .child(Button::new("send").small().outline().label(tr("Vers l'éditeur", "To the editor")).on_click(cx.listener(|t, _, w, cx| t.send(false, w, cx))))
                .child(Button::new("run").small().primary().icon(Icon::new(I::Play)).label(tr("Exécuter", "Run")).on_click(cx.listener(|t, _, w, cx| t.send(true, w, cx)))),
        )
        .child(div().id("st").flex_1().min_h_0().overflow_y_scroll().p_3().child(v_flex().gap_2().child(h_flex().child(Button::new("zero").xsmall().when(self.at == 0, |b| b.primary()).when(self.at != 0, |b| b.ghost()).label(tr("Aperçu de la collection", "Preview the collection")).on_click(cx.listener(|t, _, w, cx| {
            t.at = 0;
            t.preview(w, cx);
        })))).children(stages).child(h_flex().child(Button::new("add").small().ghost().label(tr("+ Étape", "+ Stage")).on_click(cx.listener(|t, _, w, cx| t.change(w, cx, |t| {
            t.p.stages.push(Stage::new("$match"));
            t.at = t.p.stages.len();
        })))))));
        let head = if self.at == 0 { tr("Documents de la collection", "Documents of the collection").to_string() } else { format!("{} {}", tr("Après l'étape", "After stage"), self.at) };
        let right = v_flex().size_full().border_l_1().border_color(cx.theme().border).child(div().px_3().py_2().font_semibold().text_sm().child(format!("{head} · 20 documents max"))).when_some(self.problem.clone(), |d, p| d.child(banner(p, true, cx))).child(div().flex_1().min_h_0().child(self.peek.clone()));
        h_resizable("pipe").child(resizable_panel().child(left)).child(resizable_panel().child(right))
    }
}
