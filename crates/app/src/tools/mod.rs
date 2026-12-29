//! Actions communes : ouverture des objets, tâches longues, exports, menus de l'arbre.

pub mod admin;
pub mod ai;
pub mod compare;
pub mod console;
pub mod debugger;
pub mod gen;
pub mod import;
pub mod local;
pub mod model;
pub mod place;
pub mod search;
pub mod tasks;

use crate::prelude::*;
use crate::query::{Code, QueryPage};
use crate::tree::Node;
use rustquery_core::design;
use rustquery_core::export::{self, Format};
use rustquery_core::grid::View;
use rustquery_core::store::Favorite;
use std::sync::Mutex;

/// Commandes sans onglet propre.
pub fn run(id: &str, window: &mut Window, cx: &mut App) {
    let target = ws(cx).read(cx).target(cx);
    let (c, d, s) = target.clone().or_else(|| core(cx).conns.first().map(|c| (c.id.clone(), String::new(), String::new()))).unwrap_or_default();
    // Tout ce qui parle à un serveur a besoin d'au moins une connexion.
    if core(cx).conns.is_empty() && !matches!(id, "history" | "snippets" | "models" | "connections_file" | "project" | "tasks") {
        return warn(tr("Créez d'abord une connexion", "Create a connection first"), window, cx);
    }
    // La table choisie dans l'arbre, si elle est au même endroit que l'onglet actif.
    let tree = ws(cx).read(cx).tree.read(cx);
    let table = if tree.target() == Some((c.clone(), d.clone(), s.clone())) { tree.table() } else { String::new() };
    match id {
        "new_query" => drop(crate::query::open(&c, &d, &s, "", false, window, cx)),
        "history" => local::history(window, cx),
        "snippets" => local::snippets(window, cx),
        "connections_file" => local::connections_file(window, cx),
        "project" => local::project(window, cx),
        "search_db" => search::open(&c, &d, window, cx),
        "console" => console::open(&c, &d, &s, window, cx),
        "import" => import::open(&c, &d, &s, &table, window, cx),
        "run_file" => import::run_file(&c, &d, window, cx),
        "transfer" => compare::transfer(&c, &d, &s, window, cx),
        "compare" => compare::structures(&c, &d, &s, window, cx),
        "compare_data" => compare::data(&c, &d, &s, &table, window, cx),
        "backup" => admin::backup(&c, &d, window, cx),
        "monitor" => admin::monitor(&c, window, cx),
        "users" => admin::users(&c, &d, window, cx),
        "tasks" => tasks::open(window, cx),
        "datagen" => gen::open(&c, &d, &s, &table, false, window, cx),
        "mask" => gen::open(&c, &d, &s, &table, true, window, cx),
        "models" => model::list(window, cx),
        "dictionary" => model::dictionary(&c, &d, &s, window, cx),
        "ai" => ai::open(&c, &d, &s, window, cx),
        _ => {}
    }
}

/// Recrée un onglet gardé à la fermeture.
pub fn reopen(s: &Saved, window: &mut Window, cx: &mut App) -> Option<std::rc::Rc<dyn crate::workspace::AnyPage>> {
    core(cx).conn(&s.conn)?;
    Some(match s.kind.as_str() {
        "query" => {
            let mut ok = true;
            let e = cx.new(|cx| {
                QueryPage::restore(s, window, cx).unwrap_or_else(|| {
                    ok = false;
                    QueryPage::new(&Connection::default(), "", "", "", window, cx)
                })
            });
            if !ok {
                return None;
            }
            std::rc::Rc::new(e)
        }
        "data" => std::rc::Rc::new(cx.new(|cx| crate::data::DataPage::restore(s, window, cx))),
        "builder" => std::rc::Rc::new(cx.new(|cx| crate::builder::BuilderPage::restore(s, window, cx))),
        "pipeline" => std::rc::Rc::new(cx.new(|cx| crate::pipeline::PipelinePage::restore(s, window, cx))),
        _ => return None,
    })
}

/// Ouvre une connexion et la déplie dans l'arbre.
pub fn connect(id: &str, window: &mut Window, cx: &mut App) {
    let id = id.to_string();
    let t = ws(cx).read(cx).tree.clone();
    t.update(cx, |t, cx| t.expand(&id, window, cx));
}

pub fn open_object(conn: &str, db: &str, o: &DbObject, window: &mut Window, cx: &mut App) {
    if o.kind.has_rows() {
        crate::data::open(conn, TableRef::new(db, &o.schema, &o.name), o.kind, vec![], window, cx);
    } else {
        crate::structure::code(conn, db, o.clone(), window, cx);
    }
}

pub fn open_definition(conn: &str, db: &str, o: &DbObject, window: &mut Window, cx: &mut App) {
    if matches!(o.kind, ObjectKind::Table | ObjectKind::Collection) {
        crate::structure::open(conn, &TableRef::new(db, &o.schema, &o.name), o.kind, window, cx);
    } else {
        crate::structure::code(conn, db, o.clone(), window, cx);
    }
}

// ------------------------------------------------ tâches longues

#[derive(Default)]
pub struct JobState {
    pub text: String,
    /// Part faite, de 0 à 1, quand elle est connue.
    pub part: Option<f32>,
    pub log: Vec<String>,
}

/// Avancement écrit par la tâche et lu par l'écran.
#[derive(Clone, Default)]
pub struct Prog(pub Arc<Mutex<JobState>>);

impl Prog {
    pub fn text(&self, t: impl Into<String>) {
        self.0.lock().unwrap().text = t.into();
    }
    pub fn part(&self, a: u64, b: u64) {
        self.0.lock().unwrap().part = (b > 0).then(|| (a as f64 / b as f64).clamp(0., 1.) as f32);
    }
    pub fn log(&self, l: impl Into<String>) {
        let mut s = self.0.lock().unwrap();
        s.log.push(l.into());
        if s.log.len() > 2000 {
            s.log.drain(..500);
        }
    }
    pub fn rows(&self, n: u64) {
        self.text(format!("{} {}", count(n), tr("lignes", "rows")));
    }
}

struct Job {
    p: Prog,
    cancel: CancellationToken,
    result: Option<std::result::Result<String, Error>>,
    started: std::time::Instant,
    took: u128,
}

impl Render for Job {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.p.0.lock().unwrap();
        let done = self.result.is_some();
        let t = if done { self.took } else { self.started.elapsed().as_millis() };
        v_flex()
            .gap_3()
            .child(h_flex().gap_2().when(!done, |d| d.child(Spinner::new().small())).child(div().flex_1().truncate().child(s.text.clone())).child(note(ms(t), cx)))
            .when(!done, |d| d.child(div().h(px(6.)).w_full().rounded_full().bg(cx.theme().muted).when_some(s.part, |d, p| d.child(div().h_full().rounded_full().bg(cx.theme().primary).w(relative(p))))))
            .when(!s.log.is_empty(), |d| {
                d.child(div().id("log").max_h(px(240.)).overflow_y_scroll().p_2().rounded(cx.theme().radius).bg(cx.theme().muted).text_xs().font_family(cx.theme().mono_font_family.clone()).children(s.log.iter().rev().take(300).rev().map(|l| div().whitespace_normal().child(l.clone()))))
            })
            .when_some(self.result.as_ref(), |d, r| match r {
                Ok(m) => d.child(div().id("ok").max_h(px(260.)).overflow_y_scroll().child(banner(m.clone(), false, cx))),
                Err(e) => d.child(div().id("ko").max_h(px(260.)).overflow_y_scroll().child(banner(e.full(), true, cx))),
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .when(!done, |d| {
                        let c = self.cancel.clone();
                        d.child(Button::new("bg").small().ghost().label(tr("Continuer en arrière-plan", "Continue in background")).on_click(|_, w, cx| w.close_dialog(cx))).child(Button::new("stop").small().danger().label(tr("Annuler", "Cancel")).on_click(move |_, _, _| c.cancel()))
                    })
                    .when(done, |d| d.child(Button::new("ok").small().primary().label(tr("Fermer", "Close")).on_click(|_, w, cx| w.close_dialog(cx)))),
            )
    }
}

/// Lance une tâche longue avec avancement et annulation. `then` reçoit le succès.
pub fn job<F: Future<Output = Result<String>> + Send + 'static>(title: &str, window: &mut Window, cx: &mut App, work: impl FnOnce(Prog, CancellationToken) -> F, then: impl FnOnce(bool, &mut Window, &mut App) + 'static) {
    let p = Prog::default();
    let cancel = CancellationToken::new();
    let fut = work(p.clone(), cancel.clone());
    let j = cx.new(|_| Job { p, cancel: cancel.clone(), result: None, started: std::time::Instant::now(), took: 0 });
    let title: Str = title.to_string().into();
    let (j2, t2) = (j.clone(), title.clone());
    window.open_dialog(cx, move |d, _, _| d.title(t2.clone()).w(px(620.)).overlay_closable(false).child(j2.clone()));
    let h = runtime().spawn(async move {
        tokio::pin!(fut);
        tokio::select! {
            r = &mut fut => r,
            // La tâche a trois secondes pour s'arrêter proprement.
            _ = async { cancel.cancelled().await; tokio::time::sleep(std::time::Duration::from_secs(3)).await } => Err(Error::cancelled()),
        }
    });
    window
        .spawn(cx, async move |cx| {
            tokio::pin!(h);
            loop {
                let tick = cx.background_executor().timer(std::time::Duration::from_millis(100));
                match futures::future::select(h.as_mut(), Box::pin(tick)).await {
                    futures::future::Either::Left((r, _)) => {
                        let _ = cx.update(|w, cx| {
                            let r = r.unwrap_or_else(|e| Err(Error::new(ErrKind::Other, e.to_string())));
                            let ok = r.is_ok();
                            let hidden = !w.has_active_dialog(cx);
                            if hidden {
                                match &r {
                                    Ok(m) => toast(format!("{title} : {m}"), w, cx),
                                    Err(e) => show_error(&title, e, w, cx),
                                }
                            }
                            j.update(cx, |j, cx| {
                                j.took = j.started.elapsed().as_millis();
                                j.result = Some(r);
                                cx.notify();
                            });
                            then(ok, w, cx);
                        });
                        break;
                    }
                    _ => {
                        if cx.update(|_, cx| j.update(cx, |_, cx| cx.notify())).is_err() {
                            break;
                        }
                    }
                }
            }
        })
        .detach();
}

/// Aperçu d'un script avant son exécution.
#[allow(clippy::too_many_arguments)]
pub fn preview_sql(title: &str, e: Engine, sql: String, ok: &str, window: &mut Window, cx: &mut App, yes: impl Fn(&mut Window, &mut App) + 'static) {
    let code = cx.new(|cx| Code::new(e, "", &sql, window, cx).locked());
    let (title, ok): (Str, Str) = (title.to_string().into(), ok.to_string().into());
    let yes = std::rc::Rc::new(yes);
    window.open_dialog(cx, move |d, w, cx| {
        let (yes, sql) = (yes.clone(), sql.clone());
        d.title(title.clone()).w((w.viewport_size().width * 0.8).min(px(900.))).overlay_closable(false).child(v_flex().gap_3().child(div().h(px(360.)).border_1().border_color(cx.theme().border).child(code.clone())).child(
            h_flex()
                .gap_2()
                .child(Button::new("copy").small().ghost().label(tr("Copier", "Copy")).on_click(move |_, _, cx| copy_text(sql.clone(), cx)))
                .child(div().flex_1())
                .child(Button::new("no").small().label(tr("Annuler", "Cancel")).on_click(|_, w, cx| w.close_dialog(cx)))
                .child(Button::new("yes").small().primary().label(ok.clone()).on_click(move |_, w, cx| {
                    w.close_dialog(cx);
                    yes(w, cx);
                })),
        ))
    });
}

/// Exécute un script de structure après aperçu, puis relit l'arbre.
pub fn apply_script(title: &str, conn: &str, db: &str, stmts: Vec<String>, window: &mut Window, cx: &mut App, then: impl Fn(&mut Window, &mut App) + 'static) {
    let Some(cfg) = core(cx).conn(conn).cloned() else { return };
    if stmts.is_empty() {
        return warn(tr("Rien à changer", "Nothing to change"), window, cx);
    }
    let sql = rustquery_core::sync::text(cfg.engine, &stmts);
    let (conn, db, title2) = (conn.to_string(), db.to_string(), title.to_string());
    let then = std::rc::Rc::new(then);
    preview_sql(title, cfg.engine, sql, tr("Exécuter", "Run"), window, cx, move |window, cx| {
        let (stmts, db, then, c2, title) = (stmts.clone(), db.clone(), then.clone(), conn.clone(), title2.clone());
        // Un script qui supprime demande la même confirmation que l'éditeur (SEC-02).
        let dangers: Vec<_> = stmts.iter().flat_map(|s| rustquery_core::safety::classify(s, cfg.engine).dangers).collect();
        let go = move |window: &mut Window, cx: &mut App| {
            let (stmts, db, then, c, title) = (stmts.clone(), db.clone(), then.clone(), c2.clone(), title.clone());
            with_session(&c2, window, cx, move |s, window, cx| {
                let d = db.clone();
                bg_app(window, cx, async move { s.apply(&d, &stmts).await }, move |r, window, cx| match r {
                    Ok(()) => {
                        toast(tr("Terminé", "Done"), window, cx);
                        refresh(&c, &db, window, cx);
                        then(window, cx);
                    }
                    Err(e) => show_error(&title, &e, window, cx),
                });
            });
        };
        if dangers.is_empty() {
            return go(window, cx);
        }
        guard_dangers(&cfg, &dangers, window, cx, go);
    });
}

/// Confirmation d'une action destructrice ; en production, le nom est à retaper.
pub fn guard_dangers(cfg: &Connection, dangers: &[rustquery_core::safety::Danger], window: &mut Window, cx: &mut App, go: impl Fn(&mut Window, &mut App) + 'static) {
    let text = dangers.iter().map(|d| d.message()).collect::<Vec<_>>().join("\n");
    let title = tr("Confirmer l'exécution", "Confirm execution");
    if cfg.env == rustquery_core::config::Env::Production {
        let mut w: Vec<&str> = dangers.iter().map(|d| d.object.as_str()).filter(|o| !o.is_empty()).collect();
        w.dedup();
        let word = if w.is_empty() { cfg.label() } else { w.join(", ") };
        confirm_typed(title, format!("{} : {}\n\n{text}", tr("Vous êtes en production", "You are in production"), cfg.label()), word, window, cx, go);
    } else {
        confirm(title, text, tr("Exécuter", "Run"), true, window, cx, go, |_, _| {});
    }
}

pub fn refresh(conn: &str, db: &str, window: &mut Window, cx: &mut App) {
    let (c, d) = (conn.to_string(), db.to_string());
    window.defer(cx, move |w, cx| {
        let t = ws(cx).read(cx).tree.clone();
        t.update(cx, |t, cx| t.refresh_db(&c, &d, w, cx));
    });
}

// ------------------------------------------------ exports

fn options(f: Format, e: Engine, table: &str) -> export::Options {
    // Excel lit mieux les accents d'un CSV avec sa marque d'encodage.
    export::Options { format: f, engine: e, table: table.into(), bom: f == Format::Csv && cfg!(windows), delimiter: if f == Format::Csv && !english() { ';' } else { ',' }, ..Default::default() }
}

pub fn export_result(set: Arc<rustquery_core::result::ResultSet>, e: Engine, f: Format, window: &mut Window, cx: &mut App) {
    pick_save(&format!("resultat.{}", f.ext()), window, cx, move |path, window, cx| {
        let o = options(f, e, "export");
        job(tr("Export", "Export"), window, cx, |p, c| async move {
            let p2 = path.clone();
            let n = tokio::task::spawn_blocking(move || export::result(&set, &p2, &o, &|n| p.rows(n), &c)).await.map_err(|e| Error::invalid(e.to_string()))??;
            Ok(format!("{} {} → {}", count(n), tr("lignes", "rows"), path.display()))
        }, |_, _, _| {});
    });
}

/// Exporte une table, avec les filtres et le tri affichés.
pub fn export_table(conn: &str, t: TableRef, def: Option<TableDef>, view: Option<View>, f: Format, window: &mut Window, cx: &mut App) {
    let conn = conn.to_string();
    pick_save(&format!("{}.{}", t.name, f.ext()), window, cx, move |path, window, cx| {
        with_session(&conn, window, cx, move |s, window, cx| {
            job(tr("Export", "Export"), window, cx, |p, c| async move {
                let e = s.engine();
                let def = match def {
                    Some(d) => d,
                    None => s.table(&t).await?,
                };
                let name = if e == Engine::Mongo { t.name.clone() } else { e.table(&t.schema, &t.name) };
                let mut o = options(f, e, &name);
                if f == Format::Sql && e.is_sql() && !def.view {
                    o.ddl = design::create_table(e, &def).into_iter().map(|s| format!("{s};")).collect::<Vec<_>>().join("\n");
                }
                let v = view.unwrap_or(View { table: t.clone(), ..Default::default() });
                let mut k = s.connect(&t.db).await?;
                let n = export::query(&mut *k, e, &rustquery_core::grid::select(e, &def, &v)?, &path, &o, &|n| p.rows(n), &c).await?;
                Ok(format!("{} {} → {}", count(n), tr("lignes", "rows"), path.display()))
            }, |_, _, _| {});
        });
    });
}

// ------------------------------------------------ extraits

/// Choisit un extrait à insérer (REQ-10).
pub fn pick_snippet(e: Engine, code: WeakEntity<Code>, window: &mut Window, cx: &mut App) {
    let v = Arc::new(core(cx).store.snippets(Some(e)).unwrap_or_default());
    if v.is_empty() {
        return local::snippets(window, cx);
    }
    window.open_dialog(cx, move |d, _, cx| {
        let code = code.clone();
        d.title(tr("Insérer un extrait", "Insert snippet")).w(px(560.)).child(div().id("sn").max_h(px(420.)).overflow_y_scroll().children(v.iter().enumerate().map(|(i, s)| {
            let (code, body) = (code.clone(), s.body.clone());
            v_flex().id(i).p_2().rounded(cx.theme().radius).hover(|d| d.bg(cx.theme().list_hover)).child(div().font_semibold().child(s.name.clone())).child(div().text_xs().truncate().text_color(cx.theme().muted_foreground).child(s.body.lines().next().unwrap_or("").to_string())).on_click(move |_, w, cx| {
                w.close_dialog(cx);
                let _ = code.update(cx, |c, cx| c.insert(&body, w, cx));
            })
        })))
    });
}

// ------------------------------------------------ menus de l'arbre (ARB-03, STR-04)

fn copy_ddl(conn: &str, db: &str, o: &DbObject, window: &mut Window, cx: &mut App) {
    let (d, o) = (db.to_string(), o.clone());
    with_session(conn, window, cx, move |s, window, cx| {
        bg_app(window, cx, async move { s.ddl(&d, &o).await }, |r, window, cx| match r {
            Ok(s) => {
                copy_text(s, cx);
                toast(tr("DDL copié", "DDL copied"), window, cx);
            }
            Err(e) => show_error("DDL", &e, window, cx),
        });
    });
}

fn rename(conn: &str, db: &str, e: Engine, o: &DbObject, window: &mut Window, cx: &mut App) {
    let (c, d, o2) = (conn.to_string(), db.to_string(), o.clone());
    ask_text(tr("Renommer", "Rename"), tr("Nouveau nom", "New name"), o.name.clone(), window, cx, move |n, w, cx| {
        let sql = design::rename(e, o2.kind, &o2.schema, &o2.name, &n, &o2.detail);
        apply_script(tr("Renommer", "Rename"), &c, &d, vec![sql], w, cx, |_, _| {});
    });
}

fn duplicate(conn: &str, db: &str, o: &DbObject, data: bool, window: &mut Window, cx: &mut App) {
    let (c, d, o2) = (conn.to_string(), db.to_string(), o.clone());
    ask_text(tr("Dupliquer la table", "Duplicate table"), tr("Nom de la copie", "Copy name"), format!("{}_{}", o.name, tr("copie", "copy")), window, cx, move |n, w, cx| {
        let (c, d, o) = (c.clone(), d.clone(), o2.clone());
        let c2 = c.clone();
        with_session(&c, w, cx, move |s, w, cx| {
            let e = s.engine();
            let t = TableRef::new(&d, &o.schema, &o.name);
            bg_app(w, cx, async move { s.table(&t).await }, move |r, w, cx| match r {
                Ok(def) => apply_script(tr("Dupliquer la table", "Duplicate table"), &c2, &d, design::duplicate(e, &def, &n, data), w, cx, |_, _| {}),
                Err(e) => show_error(tr("Dupliquer la table", "Duplicate table"), &e, w, cx),
            });
        });
    });
}

pub fn new_favorite(conn: &str, db: &str, o: &DbObject, group: String, cx: &mut App) {
    core(cx).store.add_favorite(&Favorite { conn_id: conn.into(), db: db.into(), object: o.clone(), group }).ok();
    crate::query::touch(cx);
}

fn object_menu(c: &str, d: &str, o: &DbObject, m: PopupMenu, cx: &App) -> PopupMenu {
    let Some(cfg) = core(cx).conn(c).cloned() else { return m };
    let e = cfg.engine;
    let ro = cfg.read_only;
    let with = |f: fn(&str, &str, &DbObject, &mut Window, &mut App)| {
        let (c, d, o) = (c.to_string(), d.to_string(), o.clone());
        move |w: &mut Window, cx: &mut App| f(&c, &d, &o, w, cx)
    };
    let rows = o.kind.has_rows();
    let table = matches!(o.kind, ObjectKind::Table | ObjectKind::Collection);
    let caps = core(cx).sessions.get(c).map(|s| s.driver.caps());
    let mut m = m.item(item(I::ExternalLink, tr("Ouvrir", "Open"), with(open_object)));
    if rows {
        m = m.item(item(I::FileCode, tr("Nouvelle requête", "New query"), with(|c, d, o, w, cx| {
            let e = core(cx).conn(c).map(|c| c.engine).unwrap_or_default();
            let sql = if e == Engine::Mongo { format!("db.getCollection(\"{}\").find({{}})", o.name) } else { format!("SELECT * FROM {}", e.table(&o.schema, &o.name)) };
            crate::query::open(c, d, &o.schema, &sql, false, w, cx);
        })));
        m = m.item(item(I::WandSparkles, tr("Assistant", "Assistant"), with(|c, d, o, w, cx| crate::builder::open_on(c, d, &o.schema, &o.name, w, cx))));
    }
    if table {
        m = m.item(item(I::TableProperties, "Structure", with(|c, d, o, w, cx| crate::structure::open(c, &TableRef::new(d, &o.schema, &o.name), o.kind, w, cx))));
    }
    if o.kind.is_code() {
        m = m.item(item(I::FileCode, tr("Modifier le code", "Edit code"), with(|c, d, o, w, cx| crate::structure::code(c, d, o.clone(), w, cx))));
    }
    if caps.as_ref().is_some_and(|c| c.debugger) && matches!(o.kind, ObjectKind::Function | ObjectKind::Procedure) {
        m = m.item(item(I::Bug, tr("Déboguer pas à pas", "Debug step by step"), with(|c, d, o, w, cx| debugger::open(c, d, o.clone(), w, cx))));
    }
    m = m.separator().item(item(I::Copy, tr("Copier le nom", "Copy name"), with(|_, _, o, _, cx| copy_text(o.name.clone(), cx)))).item(item(I::Copy, tr("Copier le DDL", "Copy DDL"), with(copy_ddl)));
    if rows {
        for f in [Format::Csv, Format::Json, Format::Sql, Format::Excel] {
            let (c, d, o) = (c.to_string(), d.to_string(), o.clone());
            m = m.item(item(I::Download, format!("{} {}", tr("Exporter en", "Export as"), f.label()), move |w, cx| export_table(&c, TableRef::new(&d, &o.schema, &o.name), None, None, f, w, cx)));
        }
    }
    if table && !ro {
        m = m
            .item(item(I::Upload, tr("Importer dans cette table…", "Import into this table…"), with(|c, d, o, w, cx| import::open(c, d, &o.schema, &o.name, w, cx))))
            .item(item(I::Dices, tr("Générer des données de test…", "Generate test data…"), with(|c, d, o, w, cx| gen::open(c, d, &o.schema, &o.name, false, w, cx))))
            .item(item(I::VenetianMask, tr("Masquer des données…", "Mask data…"), with(|c, d, o, w, cx| gen::open(c, d, &o.schema, &o.name, true, w, cx))));
    }
    let fav = core(cx).store.favorites(c).unwrap_or_default().into_iter().find(|f| f.db == d && f.object.name == o.name && f.object.schema == o.schema && f.object.kind == o.kind);
    m = m.separator();
    m = match fav {
        Some(f) => m.item(item(I::StarOff, tr("Retirer des favoris", "Remove from favourites"), move |_, cx| {
            core(cx).store.remove_favorite(&f).ok();
            crate::query::touch(cx);
        })),
        None => m.item(item(I::Star, tr("Ajouter aux favoris", "Add to favourites"), with(|c, d, o, _, cx| new_favorite(c, d, o, String::new(), cx)))).item(item(I::FolderPlus, tr("Ranger dans un groupe…", "Put in a group…"), with(|c, d, o, w, cx| {
            let (c, d, o) = (c.to_string(), d.to_string(), o.clone());
            ask_text(tr("Groupe virtuel", "Virtual group"), tr("Nom du groupe", "Group name"), String::new(), w, cx, move |g, _, cx| new_favorite(&c, &d, &o, g, cx));
        }))),
    };
    if !ro {
        m = m.separator();
        if design::can_rename(e, o.kind) {
            let (c, d, o) = (c.to_string(), d.to_string(), o.clone());
            m = m.item(item(I::Pencil, tr("Renommer…", "Rename…"), move |w, cx| rename(&c, &d, e, &o, w, cx)));
        }
        if table {
            m = m.item(item(I::CopyPlus, tr("Dupliquer la structure…", "Duplicate structure…"), with(|c, d, o, w, cx| duplicate(c, d, o, false, w, cx)))).item(item(I::CopyPlus, tr("Dupliquer avec les données…", "Duplicate with data…"), with(|c, d, o, w, cx| duplicate(c, d, o, true, w, cx)))).item(
                item(I::Eraser, tr("Vider…", "Empty…"), with(|c, d, o, w, cx| {
                    let e = core(cx).conn(c).map(|c| c.engine).unwrap_or_default();
                    apply_script(tr("Vider la table", "Empty table"), c, d, vec![design::empty_table(e, &o.schema, &o.name)], w, cx, |_, _| {})
                })),
            );
        }
        m = m.item(item(I::Trash, tr("Supprimer…", "Drop…"), with(|c, d, o, w, cx| {
            let e = core(cx).conn(c).map(|c| c.engine).unwrap_or_default();
            apply_script(tr("Supprimer", "Drop"), c, d, vec![design::drop_object(e, o)], w, cx, |_, _| {})
        })));
    }
    m
}

fn place_menu(c: &str, d: &str, s: &str, m: PopupMenu, cx: &App) -> PopupMenu {
    let Some(cfg) = core(cx).conn(c).cloned() else { return m };
    let with = |f: fn(&str, &str, &str, &mut Window, &mut App)| {
        let (c, d, s) = (c.to_string(), d.to_string(), s.to_string());
        move |w: &mut Window, cx: &mut App| f(&c, &d, &s, w, cx)
    };
    let caps = core(cx).sessions.get(c).map(|s| s.driver.caps());
    let mut m = m
        .item(item(I::FileCode, tr("Nouvelle requête", "New query"), with(|c, d, s, w, cx| drop(crate::query::open(c, d, s, "", false, w, cx)))))
        .item(item(I::WandSparkles, "Assistant", with(|c, d, s, w, cx| crate::builder::open(c, d, s, "", None, w, cx))))
        .item(item(I::SquareTerminal, "Console", with(console::open)))
        .item(item(I::Search, tr("Rechercher dans la base…", "Search in database…"), with(|c, d, _, w, cx| search::open(c, d, w, cx))));
    if let Some(k) = caps.filter(|_| !cfg.read_only) {
        for kind in k.creatable {
            let (c, d, s, kind) = (c.to_string(), d.to_string(), s.to_string(), *kind);
            let one = match kind {
                ObjectKind::Table => tr("Nouvelle table…", "New table…").to_string(),
                ObjectKind::Collection => tr("Nouvelle collection…", "New collection…").into(),
                ObjectKind::View => tr("Nouvelle vue…", "New view…").into(),
                ObjectKind::MatView => tr("Nouvelle vue matérialisée…", "New materialized view…").into(),
                ObjectKind::Function => tr("Nouvelle fonction…", "New function…").into(),
                ObjectKind::Procedure => tr("Nouvelle procédure…", "New procedure…").into(),
                ObjectKind::Trigger => tr("Nouveau déclencheur…", "New trigger…").into(),
                ObjectKind::Sequence => tr("Nouvelle séquence…", "New sequence…").into(),
                ObjectKind::Event => tr("Nouvel événement…", "New event…").into(),
                ObjectKind::Synonym => tr("Nouveau synonyme…", "New synonym…").into(),
                k => format!("{} : {}…", tr("Créer", "Create"), k.plural()),
            };
            m = m.item(item(I::Plus, one, move |w, cx| crate::structure::create(&c, &d, &s, kind, w, cx)));
        }
    }
    m = m.separator();
    if cfg.engine.is_sql() {
        m = m.item(item(I::Workflow, tr("Diagramme des tables", "Table diagram"), with(|c, d, s, w, cx| model::from_db(c, d, s, w, cx))));
    }
    m = m.item(item(I::BookOpen, tr("Dictionnaire de données", "Data dictionary"), with(model::dictionary)));
    if !cfg.read_only {
        m = m.item(item(I::Upload, tr("Importer…", "Import…"), with(|c, d, s, w, cx| import::open(c, d, s, "", w, cx)))).item(item(I::FilePlay, tr("Exécuter un fichier…", "Run a file…"), with(|c, d, _, w, cx| import::run_file(c, d, w, cx))));
    }
    m.item(item(I::ArrowRightLeft, tr("Transférer des tables…", "Transfer tables…"), with(compare::transfer)))
        .item(item(I::GitCompare, tr("Comparer avec une autre base…", "Compare with another database…"), with(compare::structures)))
        .item(item(I::Archive, tr("Sauvegarder ou restaurer…", "Back up or restore…"), with(|c, d, _, w, cx| admin::backup(c, d, w, cx))))
}

pub fn node_menu(n: &Node, key: &str, m: PopupMenu, cx: &App) -> PopupMenu {
    let key = key.to_string();
    let refresh_item = item(I::RefreshCw, tr("Actualiser", "Refresh"), |w, cx| {
        let t = ws(cx).read(cx).tree.clone();
        t.update(cx, |t, cx| t.refresh_selected(w, cx));
    });
    match n {
        Node::Conn(id) => {
            let Some(cfg) = core(cx).conn(id).cloned() else { return m };
            let on = core(cx).sessions.contains_key(id);
            let (i, i1, i2, i3, i4, i5) = (id.clone(), id.clone(), id.clone(), id.clone(), id.clone(), id.clone());
            let (c1, c2, label) = (cfg.clone(), cfg.clone(), cfg.label());
            let m = if on {
                m.item(item(I::Unplug, tr("Se déconnecter", "Disconnect"), move |w, cx| {
                    crate::state::disconnect(&i, cx);
                    let t = ws(cx).read(cx).tree.clone();
                    t.update(cx, |t, cx| t.closed(&i, w, cx));
                }))
            } else {
                m.item(item(I::PlugZap, tr("Se connecter", "Connect"), move |w, cx| connect(&i, w, cx)))
            };
            let m = m.item(item(I::FileCode, tr("Nouvelle requête", "New query"), move |w, cx| drop(crate::query::open(&i1, "", "", "", false, w, cx)))).item(item(I::SquareTerminal, "Console", move |w, cx| console::open(&i2, "", "", w, cx))).separator();
            let m = m.item(item(I::Activity, tr("Surveiller le serveur", "Monitor server"), move |w, cx| admin::monitor(&i3, w, cx))).item(item(I::Users, tr("Utilisateurs et droits", "Users and rights"), move |w, cx| admin::users(&i4, "", w, cx))).separator();
            m.item(item(I::Pencil, tr("Modifier…", "Edit…"), move |w, cx| crate::conn::edit(Some(c1.clone()), w, cx)))
                .item(item(I::CopyPlus, tr("Dupliquer…", "Duplicate…"), move |w, cx| {
                    // Les secrets suivent la copie sans passer par l'écran.
                    let n = c2.duplicate();
                    let v = core(cx).vault.clone();
                    for k in ["password", "ssh"] {
                        if let Some(s) = v.get(&format!("{}/{k}", c2.id)) {
                            v.set(&format!("{}/{k}", n.id), &s, n.save_password).ok();
                        }
                    }
                    crate::conn::edit(Some(n), w, cx)
                }))
                .item(refresh_item)
                .item(item(I::Trash, tr("Supprimer…", "Delete…"), move |w, cx| {
                    let id = i5.clone();
                    confirm(tr("Supprimer la connexion", "Delete connection"), format!("{label}\n{}", tr("Le serveur n'est pas touché. L'accès enregistré, ses favoris et ses requêtes sont oubliés.", "The server is not touched. The saved access, its favourites and queries are forgotten.")), tr("Supprimer", "Delete"), true, w, cx, move |_, cx| {
                        crate::state::disconnect(&id, cx);
                        core(cx).store.delete_connection(&id).ok();
                        for k in ["password", "ssh", "entra"] {
                            core(cx).vault.delete(&format!("{id}/{k}"));
                        }
                        crate::query::touch(cx);
                    }, |_, _| {});
                }))
        }
        Node::Db { conn, db } => place_menu(conn, db, "", m, cx).separator().item(refresh_item),
        Node::Schema { conn, db, schema } | Node::Kind { conn, db, schema, .. } => place_menu(conn, db, schema, m, cx).separator().item(refresh_item),
        Node::Object { conn, db, object } => {
            let m = object_menu(conn, db, object, m, cx);
            let _ = key;
            m.separator().item(refresh_item)
        }
        Node::Query(q) => {
            let (a, b, c) = (q.clone(), q.clone(), q.clone());
            m.item(item(I::ExternalLink, tr("Ouvrir", "Open"), move |w, cx| crate::query::open_saved(a.clone(), w, cx)))
                .item(item(I::Pencil, tr("Renommer…", "Rename…"), move |w, cx| {
                    let q = b.clone();
                    ask_text(tr("Renommer", "Rename"), "", q.name.clone(), w, cx, move |n, _, cx| {
                        core(cx).store.save_query(&rustquery_core::store::SavedQuery { name: n, ..q.clone() }).ok();
                        crate::query::touch(cx);
                    })
                }))
                .item(item(I::Trash, tr("Supprimer…", "Delete…"), move |w, cx| {
                    let id = c.id.clone();
                    confirm(tr("Supprimer la requête", "Delete query"), c.name.clone(), tr("Supprimer", "Delete"), true, w, cx, move |_, cx| {
                        core(cx).store.delete_query(&id).ok();
                        crate::query::touch(cx);
                    }, |_, _| {});
                }))
        }
        Node::Group(g) => {
            let g = g.clone();
            m.item(item(I::Plus, tr("Nouvelle connexion dans ce groupe…", "New connection in this group…"), move |w, cx| crate::conn::edit(Some(Connection { group: g.clone(), ..Default::default() }), w, cx)))
        }
        _ => m,
    }
}
