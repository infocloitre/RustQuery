//! Console attachée à une connexion (REQ-14).

use crate::cmd::Cmd;
use crate::prelude::*;
use crate::workspace::open_page;
use gpui_component::input::{MoveDown, MoveUp};
use rustquery_core::console::Console;
use tokio::sync::Mutex as AsyncMutex;

struct Page_ {
    conn: String,
    db: String,
    con: Option<Arc<AsyncMutex<Console>>>,
    stop: Option<CancellationToken>,
    prompt: String,
    out: Vec<(Str, bool)>,
    input: Entity<InputState>,
    past: Vec<String>,
    at: usize,
    busy: bool,
    scroll: gpui::ScrollHandle,
    _sub: Subscription,
}

pub fn open(conn: &str, db: &str, schema: &str, window: &mut Window, cx: &mut App) {
    if core(cx).conn(conn).is_none() {
        return;
    }
    let (c, d, s) = (conn.to_string(), db.to_string(), schema.to_string());
    let p = cx.new(|cx| {
        let input = text("", tr("Instruction, puis Entrée. \\? pour l'aide.", "Statement, then Enter. \\? for help."), window, cx);
        let _sub = cx.subscribe_in(&input, window, |t: &mut Page_, _, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                t.enter(w, cx);
            }
        });
        let mut p = Page_ { conn: c, db: d, con: None, stop: None, prompt: "=> ".into(), out: vec![], input, past: vec![], at: 0, busy: false, scroll: Default::default(), _sub };
        p.start(s, window, cx);
        p
    });
    open_page(p, window, cx);
}

impl Page_ {
    fn start(&mut self, schema: String, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        let id = self.conn.clone();
        window.defer(cx, move |w, cx| {
            with_session(&id, w, cx, move |s, w, cx| {
                this.update(cx, |t, cx| {
                    let db = if t.db.is_empty() { s.default_db() } else { t.db.clone() };
                    let sc = if schema.is_empty() { s.engine().default_schema().to_string() } else { schema };
                    let c = Console::new(s.clone(), &db, &sc);
                    t.db = db;
                    t.prompt = c.prompt();
                    t.out.push((format!("{} · {}", s.engine().label(), s.version).into(), false));
                    t.con = Some(Arc::new(AsyncMutex::new(c)));
                    t.input.update(cx, |i, cx| i.focus(w, cx));
                    cx.notify();
                })
            })
        });
    }
    fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let l = val(&self.input, cx);
        if self.busy {
            return;
        }
        let Some(con) = self.con.clone() else { return };
        self.out.push((format!("{}{l}", self.prompt).into(), true));
        if !l.trim().is_empty() && self.past.last() != Some(&l) {
            self.past.push(l.clone());
        }
        self.at = self.past.len();
        set_val(&self.input, "", window, cx);
        // Une instruction qui détruit demande confirmation, comme dans l'éditeur.
        let cfg = core(cx).conn(&self.conn).cloned().unwrap_or_default();
        let dangers = rustquery_core::safety::classify(&l, cfg.engine).dangers;
        if dangers.is_empty() || cfg.read_only {
            return self.send(con, l, window, cx);
        }
        let this = cx.entity();
        window.defer(cx, move |w, cx| {
            super::guard_dangers(&cfg, &dangers, w, cx, move |w, cx| {
                let (con, l) = (con.clone(), l.clone());
                this.update(cx, |t, cx| t.send(con, l, w, cx))
            })
        });
    }
    fn send(&mut self, con: Arc<AsyncMutex<Console>>, l: String, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        let stop = CancellationToken::new();
        self.stop = Some(stop.clone());
        bg(
            window,
            cx,
            async move {
                let mut c = con.lock().await;
                let cur = c.current.clone();
                let r = {
                    let f = c.line(&l);
                    tokio::pin!(f);
                    tokio::select! {
                        r = &mut f => r,
                        _ = stop.cancelled() => {
                            if let Some(t) = cur.lock().unwrap().take() { t.cancel(); }
                            f.await
                        }
                    }
                };
                (r, c.prompt(), c.db.clone())
            },
            |t: &mut Self, (r, p, db), w, cx| {
                t.busy = false;
                t.prompt = p;
                t.db = db;
                t.out.extend(r.lines().map(|l| (Str::from(l.to_string()), false)));
                let n = t.out.len();
                if n > 5000 {
                    t.out.drain(..n - 5000);
                }
                t.scroll.scroll_to_bottom();
                t.input.update(cx, |i, cx| i.focus(w, cx));
            },
        );
        self.scroll.scroll_to_bottom();
        cx.notify();
    }
    fn past(&mut self, d: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.at = (self.at as isize + d).clamp(0, self.past.len() as isize) as usize;
        let v = self.past.get(self.at).cloned().unwrap_or_default();
        set_val(&self.input, v, window, cx);
        cx.stop_propagation();
    }
}

impl Page for Page_ {
    fn title(&self, _: &App) -> Str {
        "Console".into()
    }
    fn icon(&self) -> I {
        I::SquareTerminal
    }
    fn conn(&self) -> Option<String> {
        Some(self.conn.clone())
    }
    fn place(&self, _: &App) -> (String, String) {
        (self.db.clone(), String::new())
    }
    fn on(&mut self, c: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        match (c, &self.stop) {
            (Cmd::Cancel, Some(s)) => s.cancel(),
            (Cmd::Focus, _) => self.input.update(cx, |i, cx| i.focus(window, cx)),
            _ => {}
        }
    }
    fn closing(&mut self, _: &mut Context<Self>) {
        if let Some(s) = &self.stop {
            s.cancel();
        }
    }
}

impl Render for Page_ {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        v_flex()
            .size_full()
            .font_family(mono)
            .text_sm()
            .child(div().id("out").flex_1().min_h_0().overflow_scroll().track_scroll(&self.scroll).p_2().children(self.out.iter().map(|(l, me)| div().h(px(19.)).whitespace_nowrap().when(*me, |d| d.text_color(cx.theme().primary)).child(if l.is_empty() { " ".into() } else { l.clone() }))))
            .child(
                h_flex()
                    .p_2()
                    .gap_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .capture_action(cx.listener(|t, _: &MoveUp, w, cx| t.past(-1, w, cx)))
                    .capture_action(cx.listener(|t, _: &MoveDown, w, cx| t.past(1, w, cx)))
                    .child(self.prompt.clone())
                    .child(div().flex_1().child(Input::new(&self.input).small()))
                    .when(self.busy, |d| {
                        d.child(Button::new("stop").small().danger().label(tr("Annuler", "Cancel")).on_click(cx.listener(|t, _, _, _| {
                            if let Some(s) = &t.stop {
                                s.cancel();
                            }
                        })))
                    }),
            )
    }
}
