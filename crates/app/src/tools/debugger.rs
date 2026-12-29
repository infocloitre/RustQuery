//! Débogueur PL/pgSQL pas à pas (OUT-12).

use crate::prelude::*;
use crate::workspace::open_page;
use rustquery_core::debugger::{self, Debugger, Ready, State, Step, Stop};

struct Debug {
    conn: String,
    db: String,
    o: DbObject,
    oid: i64,
    args: Vec<(String, String, Entity<InputState>)>,
    source: String,
    breaks: HashSet<i64>,
    dbg: Option<Debugger>,
    /// Arrêt de la fonction pendant que le débogueur est occupé.
    halt: Option<CancellationToken>,
    state: Option<State>,
    /// Oid de la fonction affichée, qui change avec la pile.
    shown: i64,
    frame: i64,
    result: Option<(Vec<Column>, Vec<Row>)>,
    messages: Arc<std::sync::Mutex<Vec<String>>>,
    busy: bool,
    error: Option<Error>,
    problem: Option<(String, bool)>,
}

pub fn open(conn: &str, db: &str, o: DbObject, window: &mut Window, cx: &mut App) {
    let (c, d) = (conn.to_string(), db.to_string());
    with_session(conn, window, cx, move |s, window, cx| {
        let p = cx.new(|cx| {
            let mut p = Debug { conn: c, db: d, o, oid: 0, args: vec![], source: String::new(), breaks: HashSet::new(), dbg: None, halt: None, state: None, shown: 0, frame: 0, result: None, messages: Default::default(), busy: false, error: None, problem: None };
            p.load(s, window, cx);
            p
        });
        open_page(p, window, cx);
    });
}

impl Debug {
    fn session(&self, cx: &App) -> Option<Arc<Session>> {
        core(cx).sessions.get(&self.conn).cloned()
    }
    fn load(&mut self, s: Arc<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let (db, o) = (self.db.clone(), self.o.clone());
        self.error = None;
        self.problem = None;
        bg(
            window,
            cx,
            async move {
                let r = debugger::ready(&s, &db).await?;
                let f = debugger::function(&s, &db, &o).await?;
                let src = s.rows(&db, format!("SELECT prosrc FROM pg_proc WHERE oid = {}", f.0)).await?.1.first().map(|r| r[0].str()).unwrap_or_default();
                Ok::<_, Error>((r, f, src))
            },
            |t: &mut Self, r, w, cx| match r {
                Ok((ready, (oid, args), src)) => {
                    t.oid = oid;
                    t.shown = oid;
                    t.source = src;
                    t.args = args.into_iter().map(|(n, ty)| (n, ty, text("", "NULL", w, cx))).collect();
                    t.problem = match ready {
                        Ready::Yes => None,
                        Ready::Extension => Some((tr("L'extension pldbgapi doit être activée dans cette base.", "The pldbgapi extension must be enabled in this database.").into(), true)),
                        Ready::Server(s) => Some((s, false)),
                    };
                }
                Err(e) => t.error = Some(e),
            },
        );
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.session(cx) else { return };
        let (db, o) = (self.db.clone(), self.o.clone());
        let args: Vec<Option<String>> = self.args.iter().map(|a| Some(val(&a.2, cx)).filter(|v| !v.is_empty())).collect();
        let br: Vec<i64> = self.breaks.iter().copied().collect();
        self.busy = true;
        self.error = None;
        self.result = None;
        self.state = None;
        bg(window, cx, async move { Debugger::start(&s, &db, &o, &args, &br).await }, |t: &mut Self, r, _, _| {
            t.busy = false;
            match r {
                Ok((d, stop)) => {
                    t.messages = d.messages.clone();
                    t.halt = Some(d.cancel.clone());
                    t.dbg = Some(d);
                    t.stopped(stop);
                }
                Err(e) => t.error = Some(e),
            }
        });
        cx.notify();
    }
    fn stopped(&mut self, s: Stop) {
        match s {
            Stop::At(s) => {
                self.shown = s.stack.first().map(|f| f.oid).unwrap_or(self.oid);
                self.frame = 0;
                self.state = Some(s);
            }
            Stop::Finished(c, r) => {
                self.state = None;
                self.dbg = None;
                self.halt = None;
                self.shown = self.oid;
                self.result = Some((c, r));
            }
        }
    }
    /// Le débogueur part dans la tâche et revient avec sa réponse.
    fn with<F: Future<Output = (Debugger, Result<Option<Stop>>)> + Send + 'static>(&mut self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(Debugger) -> F) {
        let Some(d) = self.dbg.take() else { return };
        self.busy = true;
        self.error = None;
        bg(window, cx, f(d), |t: &mut Self, (d, r), _, _| {
            t.busy = false;
            t.dbg = Some(d);
            match r {
                Ok(Some(s)) => t.stopped(s),
                Ok(None) => {}
                Err(e) => {
                    // Une erreur dans la fonction termine le débogage.
                    t.error = Some(e).filter(|e| e.kind != ErrKind::Cancelled);
                    t.state = None;
                    t.dbg = None;
                    t.halt = None;
                    t.shown = t.oid;
                }
            }
        });
        cx.notify();
    }
    fn step(&mut self, how: Step, window: &mut Window, cx: &mut Context<Self>) {
        self.with(window, cx, |mut d| async move {
            let r = d.step(how).await.map(Some);
            (d, r)
        });
    }
    fn view_frame(&mut self, level: i64, oid: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut d) = self.dbg.take() else { return };
        self.busy = true;
        bg(window, cx, async move {
            let r = d.state(level).await;
            (d, r)
        }, move |t: &mut Self, (d, r), _, _| {
            t.busy = false;
            t.dbg = Some(d);
            match r {
                Ok(s) => {
                    t.state = Some(s);
                    t.shown = oid;
                    t.frame = level;
                }
                Err(e) => t.error = Some(e),
            }
        });
    }
    fn toggle(&mut self, line: i64, window: &mut Window, cx: &mut Context<Self>) {
        let mine = self.shown == self.oid;
        if self.busy {
            return;
        }
        let on = match &self.state {
            Some(s) => !s.breakpoints.contains(&line),
            None => !self.breaks.contains(&line),
        };
        if mine {
            if on { self.breaks.insert(line); } else { self.breaks.remove(&line); }
        }
        if let Some(s) = &mut self.state {
            if on { s.breakpoints.push(line) } else { s.breakpoints.retain(|l| *l != line) }
            let oid = self.shown;
            self.with(window, cx, move |mut d| async move {
                let r = d.toggle(oid, line, on).await.map(|_| None);
                (d, r)
            });
        }
        cx.notify();
    }
    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(h) = self.halt.take() {
            h.cancel();
        }
        if let Some(d) = self.dbg.take() {
            runtime().spawn(d.abort());
        }
        self.state = None;
        self.shown = self.oid;
        cx.notify();
    }
    fn set(&mut self, v: debugger::Variable, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        window.defer(cx, move |w, cx| {
            let label = format!("{} ({})", v.name, v.type_name);
            ask_text(tr("Changer une variable", "Change a variable"), &label, v.value.clone(), w, cx, move |s, w, cx| {
                let v = v.clone();
                this.update(cx, |t, cx| {
                    let f = t.frame;
                    t.with(w, cx, move |mut d| async move {
                        let r = match d.set(&v, &s).await {
                            Ok(()) => d.state(f).await.map(|s| Some(Stop::At(s))),
                            Err(e) => Err(e),
                        };
                        (d, r)
                    })
                })
            })
        });
    }
}

impl Page for Debug {
    fn title(&self, _: &App) -> Str {
        format!("{} · {}", tr("Débogage", "Debug"), self.o.name).into()
    }
    fn icon(&self) -> I {
        I::Bug
    }
    fn conn(&self) -> Option<String> {
        Some(self.conn.clone())
    }
    fn place(&self, _: &App) -> (String, String) {
        (self.db.clone(), self.o.schema.clone())
    }
    fn closing(&mut self, cx: &mut Context<Self>) {
        self.stop(cx);
    }
}

impl Render for Debug {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.state.is_some();
        let src = self.state.as_ref().map(|s| s.source.clone()).unwrap_or(self.source.clone());
        let line = self.state.as_ref().and_then(|s| s.stack.iter().find(|f| f.level == self.frame)).map(|f| f.line);
        let marks: Vec<i64> = self.state.as_ref().map(|s| s.breakpoints.clone()).unwrap_or(self.breaks.iter().copied().collect());
        let mono = cx.theme().mono_font_family.clone();
        let step = |id: &'static str, i: I, l: &'static str, s: Step| tool(id, i, l).disabled(!on || self.busy).on_click(cx.listener(move |t, _, w, cx| t.step(s, w, cx)));
        let code = div().id("src").size_full().overflow_scroll().font_family(mono.clone()).text_sm().children(src.lines().enumerate().map(|(i, l)| {
            let n = i as i64 + 1;
            h_flex()
                .id(i)
                .h(px(20.))
                .when(line == Some(n), |d| d.bg(cx.theme().warning.opacity(0.25)))
                .child(div().w(px(20.)).h_full().flex().items_center().justify_center().when(marks.contains(&n), |d| d.child(div().size(px(10.)).rounded_full().bg(cx.theme().danger))))
                .child(div().w(px(40.)).pr_2().text_right().text_color(cx.theme().muted_foreground).child(n.to_string()))
                .child(div().whitespace_nowrap().child(l.replace('\t', "    ")))
                .on_click(cx.listener(move |t, _, w, cx| t.toggle(n, w, cx)))
        }));
        let side = v_flex()
            .id("side")
            .size_full()
            .overflow_y_scroll()
            .p_3()
            .gap_2()
            .border_l_1()
            .border_color(cx.theme().border)
            .text_sm()
            .when(!on, |d| {
                d.child(section("Arguments", cx)).children(self.args.iter().map(|(n, t, i)| v_flex().gap_0p5().child(note(format!("{n} · {t}"), cx)).child(Input::new(i).small()))).child(note(tr("Laissez vide pour NULL. Les écritures de la fonction sont gardées si elle va au bout.", "Leave empty for NULL. The function's writes are kept if it completes."), cx))
            })
            .when_some(self.state.as_ref(), |d, s| {
                d.child(section("Variables", cx))
                    .children(s.variables.iter().enumerate().map(|(i, v)| {
                        let v2 = v.clone();
                        h_flex().id(("v", i)).gap_2().hover(|d| d.bg(cx.theme().list_hover)).child(div().w(px(120.)).truncate().font_semibold().child(v.name.clone())).child(div().flex_1().truncate().font_family(mono.clone()).child(v.value.clone())).child(note(v.type_name.clone(), cx)).on_click(cx.listener(move |t, e: &ClickEvent, w, cx| if e.click_count() > 1 { t.set(v2.clone(), w, cx) }))
                    }))
                    .child(note(tr("Double-cliquez pour changer une valeur.", "Double-click to change a value."), cx))
                    .child(section(tr("Pile d'appels", "Call stack"), cx))
                    .children(s.stack.iter().map(|f| {
                        let (l, o) = (f.level, f.oid);
                        h_flex().id(("f", l as usize)).gap_2().when(l == self.frame, |d| d.bg(cx.theme().list_active)).child(div().flex_1().truncate().child(format!("{}({})", f.function, f.args))).child(note(format!("{} {}", tr("ligne", "line"), f.line), cx)).on_click(cx.listener(move |t, _, w, cx| t.view_frame(l, o, w, cx)))
                    }))
            })
            .when_some(self.result.as_ref(), |d, (c, r)| d.child(section(tr("Résultat", "Result"), cx)).child(div().id("res").overflow_x_scroll().font_family(mono.clone()).text_xs().children(rustquery_core::console::table(c, &r[..r.len().min(100)], 40).lines().map(|l| div().whitespace_nowrap().child(l.to_string())))))
            .child(section("Messages", cx))
            .children(self.messages.lock().unwrap().iter().map(|m| div().whitespace_normal().child(m.clone())));
        v_flex()
            .size_full()
            .child(
                bar(cx)
                    .child(Button::new("go").small().primary().icon(Icon::new(I::Play)).label(tr("Démarrer", "Start")).disabled(self.dbg.is_some() || self.busy || self.problem.is_some() || self.oid == 0).on_click(cx.listener(|t, _, w, cx| t.start(w, cx))))
                    .child(step("co", I::StepForward, tr("Continuer", "Continue"), Step::Continue))
                    .child(step("ov", I::RedoDot, tr("Pas suivant", "Step over"), Step::Over))
                    .child(step("in", I::ArrowDownToDot, tr("Entrer dans l'appel", "Step into"), Step::Into))
                    .child(Button::new("st").small().danger().outline().label(tr("Arrêter", "Stop")).disabled(self.halt.is_none()).on_click(cx.listener(|t, _, _, cx| t.stop(cx))))
                    .when(self.busy, |d| d.child(Spinner::new().small()))
                    .child(note(tr("Cliquez sur une ligne pour poser un point d'arrêt.", "Click a line to set a breakpoint."), cx)),
            )
            .when_some(self.problem.clone(), |d, (p, ext)| {
                d.child(h_flex().child(div().flex_1().child(banner(p, true, cx))).when(ext, |d| {
                    d.child(Button::new("ext").small().primary().label(tr("Activer l'extension…", "Enable extension…")).on_click(cx.listener(|t, _, w, cx| {
                        let (c, d, this) = (t.conn.clone(), t.db.clone(), cx.entity());
                        w.defer(cx, move |w, cx| super::apply_script("pldbgapi", &c, &d, vec!["CREATE EXTENSION pldbgapi".into()], w, cx, move |w, cx| {
                            this.update(cx, |t, cx| if let Some(s) = t.session(cx) { t.load(s, w, cx) })
                        }));
                    })))
                }))
            })
            .when_some(self.error.as_ref(), |d, e| d.child(banner(e.full(), true, cx)))
            .child(div().flex_1().min_h_0().child(h_resizable("dbg").child(resizable_panel().child(code)).child(resizable_panel().size(px(340.)).child(side))))
    }
}
