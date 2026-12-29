//! Tâches planifiées et leur journal (OUT-09).

use super::place::{place, Place};
use crate::cmd::Cmd;
use crate::prelude::*;
use crate::query::Code;
use crate::workspace::open_page;
use rustquery_core::scheduler::{self, Action, Task as Job};
use rustquery_core::store::Run;

struct Tasks {
    list: Vec<Job>,
    runs: Vec<Run>,
    at: Option<usize>,
    open_run: Option<i64>,
    alive: bool,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let p = cx.new(|cx| {
        let mut t = Tasks { list: vec![], runs: vec![], at: None, open_run: None, alive: true };
        t.load(cx);
        poll(window, cx, 5000, |t: &mut Tasks, _, cx| {
            t.load(cx);
            t.alive
        });
        t
    });
    open_page(p, window, cx);
}

impl Tasks {
    fn load(&mut self, cx: &mut Context<Self>) {
        let st = &core(cx).store;
        self.list = st.tasks().unwrap_or_default();
        self.at = self.at.filter(|i| *i < self.list.len());
        let id = self.at.map(|i| self.list[i].id.clone());
        self.runs = st.runs(id.as_deref()).unwrap_or_default();
        cx.notify();
    }
}

impl Page for Tasks {
    fn title(&self, _: &App) -> Str {
        tr("Tâches", "Tasks").into()
    }
    fn icon(&self) -> I {
        I::CalendarClock
    }
    fn key(&self) -> String {
        "tasks".into()
    }
    fn on(&mut self, c: Cmd, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(c, Cmd::Refresh) {
            self.load(cx)
        }
    }
    fn closing(&mut self, _: &mut Context<Self>) {
        self.alive = false;
    }
}

fn kind(a: &Action) -> &'static str {
    match a {
        Action::Query { .. } => tr("Requête", "Query"),
        Action::Export { .. } => "Export",
        Action::Backup { .. } => tr("Sauvegarde", "Backup"),
        Action::Sync { .. } => tr("Synchronisation", "Synchronization"),
    }
}
fn when(s: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(s).map(|d| d.with_timezone(&chrono::Local).format("%d/%m/%Y %H:%M:%S").to_string()).unwrap_or(s.into())
}

impl Render for Tasks {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let auto = core(cx).set.scheduler;
        let cur = self.at.map(|i| self.list[i].clone());
        let (c1, c2, c3) = (cur.clone(), cur.clone(), cur.clone());
        v_flex()
            .size_full()
            .child(
                bar(cx)
                    .child(Button::new("new").small().primary().label(tr("+ Tâche", "+ Task")).on_click(cx.listener(|_, _, w, cx| edit(Job::default(), cx.entity(), w, cx))))
                    .child(Button::new("ed").small().label(tr("Modifier…", "Edit…")).disabled(cur.is_none()).on_click(cx.listener(move |_, _, w, cx| if let Some(t) = &c1 { edit(t.clone(), cx.entity(), w, cx) })))
                    .child(Button::new("run").small().label(tr("Lancer maintenant", "Run now")).disabled(cur.is_none()).on_click(cx.listener(move |_, _, w, cx| {
                        let Some(t) = c2.clone() else { return };
                        let (st, v, this) = (core(cx).store.clone(), core(cx).vault.clone(), cx.entity());
                        super::job(&t.name.clone(), w, cx, |_, c| async move {
                            let r = scheduler::run_task(&st, &v, &t, &c).await?;
                            if r.ok { Ok(r.log) } else { Err(Error::new(ErrKind::Other, r.log)) }
                        }, move |_, _, cx| this.update(cx, |t, cx| t.load(cx)));
                    })))
                    .child(Button::new("rm").small().ghost().label(tr("Supprimer…", "Delete…")).disabled(cur.is_none()).on_click(cx.listener(move |_, _, w, cx| {
                        let (Some(t), this) = (c3.clone(), cx.entity()) else { return };
                        confirm(tr("Supprimer la tâche", "Delete task"), t.name.clone(), tr("Supprimer", "Delete"), true, w, cx, move |_, cx| {
                            core(cx).store.delete_task(&t.id).ok();
                            this.update(cx, |t, cx| t.load(cx));
                        }, |_, _| {});
                    }))),
            )
            .child(div().p_2().child(note(if auto { tr("Les tâches tournent quand RustQuery est ouvert. Pour les lancer aussi fenêtre fermée, activez le planificateur dans les réglages.", "Tasks run while RustQuery is open. To run them with the window closed, enable the scheduler in settings.") } else { tr("Le planificateur est coupé dans les réglages : rien ne part tout seul.", "The scheduler is off in settings: nothing runs by itself.") }, cx)))
            .child(div().id("l").h(px(260.)).flex_shrink_0().overflow_y_scroll().children(self.list.iter().enumerate().map(|(i, t)| {
                let next = scheduler::next(&t.cron, chrono::Local::now()).filter(|_| t.enabled).map(|d| d.format("%d/%m/%Y %H:%M").to_string()).unwrap_or("—".into());
                h_flex()
                    .id(i)
                    .h(px(32.))
                    .px_3()
                    .gap_3()
                    .text_sm()
                    .when(self.at == Some(i), |d| d.bg(cx.theme().list_active))
                    .hover(|d| d.bg(cx.theme().list_hover))
                    .child(Switch::new(("on", i)).small().checked(t.enabled).on_click(cx.listener(move |x, v: &bool, _, cx| {
                        x.list[i].enabled = *v;
                        core(cx).store.save_task(&x.list[i]).ok();
                        x.load(cx);
                    })))
                    .child(div().w(px(240.)).truncate().font_semibold().child(t.name.clone()))
                    .child(div().w(px(120.)).child(kind(&t.action)))
                    .child(div().w(px(200.)).truncate().child(core(cx).conn(&t.conn_id).map(|c| c.label()).unwrap_or("?".into())))
                    .child(div().w(px(120.)).font_family(cx.theme().mono_font_family.clone()).child(t.cron.clone()))
                    .child(note(format!("{} {next}", tr("prochaine :", "next:")), cx))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.at = Some(i);
                        t.load(cx);
                    }))
            })))
            .child(div().px_3().py_1().border_t_1().border_color(cx.theme().border).font_semibold().text_sm().child(tr("Journal", "Log")))
            .child(div().id("r").flex_1().min_h_0().overflow_y_scroll().children(self.runs.iter().map(|r| {
                let id = r.id;
                let name = self.list.iter().find(|t| t.id == r.task_id).map(|t| t.name.clone()).unwrap_or_default();
                v_flex()
                    .id(("run", id as usize))
                    .px_3()
                    .py_1()
                    .text_sm()
                    .hover(|d| d.bg(cx.theme().list_hover))
                    .child(h_flex().gap_3().child(Icon::new(if r.ok { I::CircleCheck } else { I::CircleX }).small().text_color(if r.ok { cx.theme().success } else { cx.theme().danger })).child(div().w(px(150.)).child(when(&r.at))).child(div().w(px(240.)).truncate().child(name)).child(div().w(px(80.)).child(ms(r.ms.max(0) as u128))).child(div().flex_1().min_w_0().truncate().child(r.log.lines().last().unwrap_or("").to_string())))
                    .when(self.open_run == Some(id), |d| d.child(div().mt_1().p_2().rounded(cx.theme().radius).bg(cx.theme().muted).font_family(cx.theme().mono_font_family.clone()).text_xs().whitespace_normal().child(r.log.clone())))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.open_run = if t.open_run == Some(id) { None } else { Some(id) };
                        cx.notify();
                    }))
            })))
    }
}

struct Form {
    t: Job,
    kind: usize,
    name: Entity<InputState>,
    cron: Entity<InputState>,
    email: Entity<InputState>,
    place: Entity<Place>,
    target: Entity<Place>,
    sql: Entity<Code>,
    path: Entity<InputState>,
    keep: Entity<InputState>,
    table: Entity<InputState>,
    script: bool,
    delete: bool,
    owner: Entity<Tasks>,
}

fn edit(t: Job, owner: Entity<Tasks>, window: &mut Window, cx: &mut App) {
    let conn = if t.conn_id.is_empty() { core(cx).conns.first().map(|c| c.id.clone()).unwrap_or_default() } else { t.conn_id.clone() };
    if conn.is_empty() {
        return warn(tr("Créez d'abord une connexion", "Create a connection first"), window, cx);
    }
    let db: String;
    let (mut sc, mut sql, mut path, mut keep, mut script, mut table, mut del) = (String::new(), String::new(), String::new(), 7, false, String::new(), false);
    let mut tg = (conn.clone(), String::new(), String::new());
    let kind = match &t.action {
        Action::Query { db: d, sql: s } => {
            sql = s.clone();
            db = d.clone();
            0
        }
        Action::Export { db: d, sql: s, path: p } => {
            (sql, path) = (s.clone(), p.clone());
            db = d.clone();
            1
        }
        Action::Backup { db: d, path: p, script: s, keep: k } => {
            (path, script, keep) = (p.clone(), *s, *k);
            db = d.clone();
            2
        }
        Action::Sync { db: d, schema, table: tb, target_conn, target_db, target_schema, delete } => {
            (sc, table, del) = (schema.clone(), tb.clone(), *delete);
            db = d.clone();
            tg = (target_conn.clone(), target_db.clone(), target_schema.clone());
            3
        }
    };
    let engine = core(cx).conn(&conn).map(|c| c.engine).unwrap_or_default();
    let pl = place(&conn, &db, &sc, window, cx);
    let target = place(&tg.0, &tg.1, &tg.2, window, cx);
    let f = cx.new(|cx| Form {
        kind,
        name: text(t.name.clone(), tr("Sauvegarde de nuit", "Nightly backup"), window, cx),
        cron: text(t.cron.clone(), "0 6 * * *", window, cx),
        email: text(t.email.clone(), tr("aucun", "none"), window, cx),
        place: pl,
        target,
        sql: cx.new(|cx| Code::new(engine, &conn, &sql, window, cx)),
        path: text(path, "D:\\sauvegardes\\ventes-{date}.dump", window, cx),
        keep: text(keep.to_string(), "", window, cx),
        table: text(table, "table", window, cx),
        script,
        delete: del,
        owner,
        t,
    });
    window.open_dialog(cx, move |d, _, _| d.title(tr("Tâche planifiée", "Scheduled task")).w(px(720.)).overlay_closable(false).child(f.clone()));
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let kinds = [tr("Requête", "Query"), "Export", tr("Sauvegarde", "Backup"), tr("Synchronisation d'une table", "Table synchronization")];
        let this = cx.entity();
        let cron = self.cron.clone();
        let quick = vec![(Str::from(tr("Toutes les heures", "Every hour")), "0 * * * *"), (tr("Chaque jour à 6 h", "Every day at 6:00").into(), "0 6 * * *"), (tr("Du lundi au vendredi à 7 h", "Monday to Friday at 7:00").into(), "0 7 * * 1-5"), (tr("Chaque dimanche à 2 h", "Every Sunday at 2:00").into(), "0 2 * * 0"), (tr("Le premier du mois à 3 h", "First of the month at 3:00").into(), "0 3 1 * *")];
        let c = val(&self.cron, cx);
        let next = match scheduler::schedule(&c) {
            Ok(_) => scheduler::next(&c, chrono::Local::now()).map(|d| format!("{} {}", tr("prochaine :", "next:"), d.format("%d/%m/%Y %H:%M"))).unwrap_or_default(),
            Err(e) => e.message,
        };
        let k = self.kind;
        v_flex()
            .gap_2()
            .child(field(tr("Nom", "Name"), Input::new(&self.name).small()))
            .child(field("Action", choice("k", kinds[k], kinds.iter().enumerate().map(|(i, l)| (Str::from(*l), i)).collect(), move |i, _, cx| {
                this.update(cx, |t, cx| {
                    t.kind = i;
                    cx.notify();
                })
            })))
            .child(field(if k == 3 { "Source" } else { tr("Sur", "On") }, self.place.clone()))
            .when(k == 3, |d| {
                d.child(field("Table", Input::new(&self.table).small())).child(field(tr("Vers", "To"), self.target.clone())).child(Checkbox::new("del").label(tr("Supprimer de la destination les lignes absentes de la source", "Delete target rows missing from the source")).checked(self.delete).on_click(cx.listener(|t, v: &bool, _, cx| {
                    t.delete = *v;
                    cx.notify();
                })))
            })
            .when(k < 2, |d| d.child(div().h(px(150.)).border_1().border_color(cx.theme().border).child(self.sql.clone())))
            .when(k == 1 || k == 2, |d| d.child(field(tr("Fichier", "File"), path_field("p", &self.path, true, false))).child(note(tr("{date} et {heure} sont remplacés. L'extension choisit le format d'export.", "{date} and {time} are replaced. The extension picks the export format."), cx)))
            .when(k == 2, |d| {
                d.child(field(tr("Sauvegardes gardées", "Backups kept"), div().w(px(80.)).child(Input::new(&self.keep).small()))).child(Checkbox::new("sc").label(tr("Script RustQuery, sans outil externe", "RustQuery script, no external tool")).checked(self.script).on_click(cx.listener(|t, v: &bool, _, cx| {
                    t.script = *v;
                    cx.notify();
                })))
            })
            .child(field(tr("Quand", "When"), h_flex().gap_2().child(div().w(px(140.)).child(Input::new(&self.cron).small())).child(choice("q", tr("Exemples", "Examples"), quick, move |v: &'static str, w, cx| set_val(&cron, v, w, cx))).child(note(next, cx))))
            .child(field(tr("Courriel en cas d'échec", "E-mail on failure"), Input::new(&self.email).small()))
            .child(h_flex().justify_end().gap_2().pt_2().child(Button::new("no").small().label(tr("Annuler", "Cancel")).on_click(|_, w, cx| w.close_dialog(cx))).child(Button::new("ok").small().primary().label(tr("Enregistrer", "Save")).on_click(cx.listener(|t, _, w, cx| t.save(w, cx)))))
    }
}

impl Form {
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.place.read(cx);
        let (db, sql, path) = (p.db.clone(), self.sql.read(cx).text(cx), val(&self.path, cx));
        let mut t = self.t.clone();
        t.name = val(&self.name, cx).trim().into();
        t.cron = val(&self.cron, cx).trim().into();
        t.email = val(&self.email, cx).trim().into();
        t.conn_id = p.conn.clone();
        t.action = match self.kind {
            0 => Action::Query { db, sql: sql.clone() },
            1 => Action::Export { db, sql: sql.clone(), path: path.clone() },
            2 => Action::Backup { db, path: path.clone(), script: self.script, keep: val(&self.keep, cx).trim().parse().unwrap_or(0) },
            _ => {
                let g = self.target.read(cx);
                Action::Sync { db, schema: p.schema.clone(), table: val(&self.table, cx).trim().into(), target_conn: g.conn.clone(), target_db: g.db.clone(), target_schema: g.schema.clone(), delete: self.delete }
            }
        };
        let missing = t.name.is_empty() || (self.kind < 2 && sql.trim().is_empty()) || (matches!(self.kind, 1 | 2) && path.trim().is_empty()) || matches!(&t.action, Action::Sync { table, .. } if table.is_empty());
        if missing {
            return warn(tr("Remplissez tous les champs", "Fill in every field"), window, cx);
        }
        if let Err(e) = scheduler::schedule(&t.cron) {
            return warn(e.message, window, cx);
        }
        core(cx).store.save_task(&t).ok();
        window.close_dialog(cx);
        self.owner.update(cx, |o, cx| o.load(cx));
    }
}
