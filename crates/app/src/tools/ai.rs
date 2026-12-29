//! Assistance par IA, coupée par défaut (AST-11, SEC-05).

use super::place::{place, Place};
use crate::prelude::*;
use crate::query::Code;
use crate::workspace::open_page;
use gpui_component::input::{Textarea, TextareaState};
use rustquery_core::ai::{self, Config, Provider, Task as Ask};
use rustquery_core::complete::Catalog;

struct Ai {
    place: Entity<Place>,
    kind: usize,
    text: Entity<TextareaState>,
    sql: Entity<Code>,
    err: String,
    to: Engine,
    answer: Option<(String, Option<Entity<Code>>)>,
    target: Option<Entity<Code>>,
    busy: Option<CancellationToken>,
    error: Option<Error>,
    /// Texte exact qui part vers le service.
    sent: Option<String>,
}

pub fn open(conn: &str, db: &str, schema: &str, window: &mut Window, cx: &mut App) {
    make(0, conn, db, schema, None, "", "", window, cx);
}

/// Depuis l'éditeur : `generate`, `explain`, `fix` ou `convert`.
pub fn ask(kind: &str, conn: &str, code: Entity<Code>, sql: String, err: String, window: &mut Window, cx: &mut App) {
    let k = ["generate", "explain", "fix", "convert"].iter().position(|k| *k == kind).unwrap_or(0);
    let (d, s) = ws(cx).read(cx).target(cx).filter(|t| t.0 == conn).map(|t| (t.1, t.2)).unwrap_or_default();
    make(k, conn, &d, &s, Some(code), &sql, &err, window, cx);
}

#[allow(clippy::too_many_arguments)]
fn make(kind: usize, conn: &str, db: &str, schema: &str, target: Option<Entity<Code>>, sql: &str, err: &str, window: &mut Window, cx: &mut App) {
    if config(cx).provider == Provider::Off {
        return confirm(tr("Assistant par IA", "AI assistant"), tr("L'IA est coupée. Vous pouvez l'activer dans les réglages, avec un modèle local Ollama ou un service distant. Seule la structure de la base est envoyée, jamais ses données sans votre accord.", "AI is off. You can enable it in settings, with a local Ollama model or a remote service. Only the database structure is sent, never its data without your consent.").into(), tr("Ouvrir les réglages", "Open settings"), false, window, cx, |w, cx| crate::settings::open(w, cx), |_, _| {});
    }
    let e = core(cx).conn(conn).map(|c| c.engine).unwrap_or_default();
    let pl = place(conn, db, schema, window, cx);
    let to = Engine::ALL.into_iter().find(|x| *x != e).unwrap();
    let p = cx.new(|cx| Ai {
        place: pl,
        kind,
        text: cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 6).placeholder(tr("Les dix clients qui ont le plus commandé cette année", "The ten customers who ordered the most this year"))),
        sql: cx.new(|cx| Code::new(e, conn, sql, window, cx)),
        err: err.into(),
        to,
        answer: None,
        target,
        busy: None,
        error: None,
        sent: None,
    });
    open_page(p, window, cx);
}

pub fn config(cx: &App) -> Config {
    core(cx).store.get("ai").unwrap_or_default()
}

impl Ai {
    fn task(&self, cx: &App) -> Ask {
        let sql = self.sql.read(cx).text(cx);
        match self.kind {
            0 => Ask::Generate(self.text.read(cx).value().to_string()),
            1 => Ask::Explain(sql),
            2 => Ask::Fix(sql, self.err.clone()),
            _ => Ask::Convert(sql, self.to),
        }
    }
    fn go(&mut self, only_show: bool, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.place.read(cx);
        let (Some(s), db, sc) = (p.session(cx), p.db.clone(), p.schema.clone()) else { return };
        let (cfg, task, key) = (config(cx), self.task(cx), core(cx).vault.get("ai").unwrap_or_default());
        let stop = CancellationToken::new();
        self.busy = Some(stop.clone());
        self.error = None;
        self.sent = None;
        let e = if self.kind == 3 { self.to } else { s.engine() };
        let conn = p.conn.clone();
        bg(
            window,
            cx,
            async move {
                let cat = Catalog::load(&s, &db, &sc).await?;
                let pr = ai::prompt(&cfg, &cat, &task);
                if only_show {
                    return Ok((Some(format!("{}\n\n{}", pr.system, pr.user)), None));
                }
                Ok::<_, Error>((None, Some(ai::ask(&cfg, &key, &pr, &stop).await?)))
            },
            move |t: &mut Self, r, w, cx| {
                t.busy = None;
                match r {
                    Ok((sent, a)) => {
                        t.sent = sent;
                        if let Some(a) = a {
                            let c = a.sql.map(|s| cx.new(|cx| Code::new(e, &conn, &s, w, cx)));
                            t.answer = Some((a.text, c));
                        }
                    }
                    Err(e) => t.error = Some(e).filter(|e| e.kind != ErrKind::Cancelled),
                }
            },
        );
        cx.notify();
    }
}

impl Page for Ai {
    fn title(&self, _: &App) -> Str {
        tr("Assistant IA", "AI assistant").into()
    }
    fn icon(&self) -> I {
        I::Sparkles
    }
    fn on(&mut self, c: crate::cmd::Cmd, window: &mut Window, cx: &mut Context<Self>) {
        if c == crate::cmd::Cmd::Focus && self.kind == 0 {
            self.text.update(cx, |t, cx| t.focus(window, cx));
        }
    }
    fn closing(&mut self, _: &mut Context<Self>) {
        if let Some(b) = &self.busy {
            b.cancel();
        }
    }
}

impl Render for Ai {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cfg = config(cx);
        let tabs = [tr("Écrire", "Write"), tr("Expliquer", "Explain"), tr("Corriger", "Fix"), tr("Convertir", "Convert")];
        let this = cx.entity();
        let from = self.place.read(cx).engine(cx);
        let who = if cfg.local() { tr("Modèle local : rien ne quitte ce poste.", "Local model: nothing leaves this computer.").to_string() } else { format!("{} {}. {}", tr("Service distant :", "Remote service:"), cfg.url, if cfg.allow_values { tr("Structure et valeurs des requêtes envoyées.", "Structure and query values are sent.") } else { tr("Seule la structure est envoyée, les valeurs sont masquées.", "Only the structure is sent, values are masked.") }) };
        let k = self.kind;
        div().id("ai").size_full().overflow_y_scroll().p_4().child(
            v_flex()
                .gap_3()
                .max_w(px(900.))
                .child(h_flex().gap_1().children(tabs.into_iter().enumerate().map(|(i, l)| Button::new(l).small().ghost().label(l).selected(k == i).on_click(cx.listener(move |t, _, _, cx| {
                    t.kind = i;
                    cx.notify();
                })))))
                .child(self.place.clone())
                .when(k == 0, |d| d.child(Textarea::new(&self.text)))
                .when(k > 0, |d| d.child(div().h(px(170.)).border_1().border_color(cx.theme().border).child(self.sql.clone())))
                .when(k == 2, |d| d.child(banner(if self.err.is_empty() { tr("Aucune erreur récente dans l'onglet de requête.", "No recent error in the query tab.").to_string() } else { self.err.clone() }, true, cx)))
                .when(k == 3, |d| d.child(field(tr("Vers", "To"), crate::conn::engine_choice("to", self.to, move |e, _, cx| {
                    this.update(cx, |t, cx| {
                        t.to = e;
                        cx.notify();
                    })
                }))).when(from == self.to, |d| d.child(note(tr("Choisissez un autre moteur que celui de départ.", "Choose an engine other than the source."), cx))))
                .child(
                    h_flex()
                        .gap_2()
                        .child(Button::new("go").small().primary().label(tr("Demander", "Ask")).disabled(self.busy.is_some()).on_click(cx.listener(|t, _, w, cx| t.go(false, w, cx))))
                        .when_some(self.busy.clone(), |d, b| d.child(Spinner::new().small()).child(Button::new("st").small().danger().label(tr("Annuler", "Cancel")).on_click(move |_, _, _| b.cancel())))
                        .child(Button::new("sh").small().ghost().label(tr("Voir ce qui est envoyé", "See what is sent")).on_click(cx.listener(|t, _, w, cx| t.go(true, w, cx))))
                        .child(note(who, cx)),
                )
                .when_some(self.sent.clone(), |d, s| d.child(div().id("sent").max_h(px(300.)).overflow_y_scroll().p_2().rounded(cx.theme().radius).bg(cx.theme().muted).text_xs().whitespace_normal().font_family(cx.theme().mono_font_family.clone()).child(s)))
                .when_some(self.error.as_ref(), |d, e| d.child(banner(e.full(), true, cx)))
                .when_some(self.answer.as_ref(), |d, (t, c)| {
                    d.when_some(c.clone(), |d, c| {
                        let target = self.target.clone().filter(|_| k != 3);
                        let c2 = c.clone();
                        d.child(section(tr("Requête proposée, à relire avant de l'exécuter", "Suggested query, review before running"), cx)).child(div().h(px(200.)).border_1().border_color(cx.theme().border).child(c)).child(h_flex().child(Button::new("use").small().primary().label(if target.is_some() { tr("Insérer dans l'éditeur", "Insert in editor") } else { tr("Ouvrir dans un onglet", "Open in a tab") }).on_click(cx.listener(move |t, _, w, cx| {
                            let s = c2.read(cx).text(cx);
                            let (e, p) = (c2.read(cx).engine, t.place.read(cx));
                            // Une conversion s'ouvre sur une connexion du moteur visé.
                            let id = if p.engine(cx) == e { p.conn.clone() } else { core(cx).conns.iter().find(|c| c.engine == e).map(|c| c.id.clone()).unwrap_or(p.conn.clone()) };
                            let (d, sc) = if id == p.conn { (p.db.clone(), p.schema.clone()) } else { Default::default() };
                            let target = target.clone();
                            w.defer(cx, move |w, cx| match target {
                                Some(t) => {
                                    t.update(cx, |t, cx| t.insert(&s, w, cx));
                                    toast(tr("Requête insérée dans l'éditeur", "Query inserted in the editor"), w, cx);
                                }
                                None => drop(crate::query::open(&id, &d, &sc, &s, false, w, cx)),
                            });
                        }))))
                    })
                    // Une réponse réduite à la requête est déjà affichée au-dessus.
                    .when(c.is_none() || !t.trim().starts_with("```") || t.matches("```").count() != 2 || !t.trim().ends_with("```"), |d| {
                        d.child(section(tr("Réponse", "Answer"), cx)).child(gpui_component::text::TextView::markdown("answer", t.clone()))
                    })
                }),
        )
    }
}
