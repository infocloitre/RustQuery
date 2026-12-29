//! Import d'un fichier dans une table (OUT-03) et exécution d'un fichier SQL (OUT-04).

use super::place::{place, Moved, Place};
use crate::palette::Entry;
use crate::prelude::*;
use crate::workspace::open_page;
use rustquery_core::export::Format;
use rustquery_core::import::{self, Report};
use rustquery_core::{design, script};
use std::sync::Mutex;

struct ImportPage {
    place: Entity<Place>,
    path: Entity<InputState>,
    o: import::Options,
    delim: Entity<InputState>,
    null: Entity<InputState>,
    sheets: Vec<String>,
    cols: Vec<Column>,
    sample: Vec<Row>,
    /// Table de destination ; vide avec `create` : nouvelle table.
    table: String,
    def: Option<TableDef>,
    create: bool,
    new_name: Entity<InputState>,
    map: Vec<Option<usize>>,
    error: Option<Error>,
    report: Option<Report>,
    names: Arc<Vec<TableDef>>,
    _subs: Vec<Subscription>,
}

pub fn open(conn: &str, db: &str, schema: &str, table: &str, window: &mut Window, cx: &mut App) {
    let pl = place(conn, db, schema, window, cx);
    let t = table.to_string();
    let p = cx.new(|cx| {
        let path = text("", tr("Fichier CSV, JSON, Excel, XML ou Parquet", "CSV, JSON, Excel, XML or Parquet file"), window, cx);
        let (delim, null) = (text("", "auto", window, cx), text("", tr("vide", "empty"), window, cx));
        let _subs = vec![
            cx.subscribe_in(&pl, window, |t: &mut ImportPage, _, _: &Moved, w, cx| t.tables(w, cx)),
            cx.subscribe_in(&path, window, |t, _, e: &InputEvent, w, cx| if matches!(e, InputEvent::Change) { t.sheets.clear(); t.o = Default::default(); t.read(w, cx) }),
            cx.subscribe_in(&delim, window, |t, i, e: &InputEvent, w, cx| if matches!(e, InputEvent::Change) {
                let s = val(i, cx);
                t.o.delimiter = if s == "\\t" { Some('\t') } else { s.chars().next() };
                t.read(w, cx)
            }),
            cx.subscribe_in(&null, window, |t, i, e: &InputEvent, w, cx| if matches!(e, InputEvent::Change) { t.o.null = val(i, cx); t.read(w, cx) }),
        ];
        ImportPage { place: pl, path, o: Default::default(), delim, null, sheets: vec![], cols: vec![], sample: vec![], create: t.is_empty(), table: t, def: None, new_name: text("", tr("nouvelle_table", "new_table"), window, cx), map: vec![], error: None, report: None, names: Default::default(), _subs }
    });
    open_page(p, window, cx);
}

impl ImportPage {
    fn tables(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.place.read(cx);
        let (Some(s), db, sc) = (p.session(cx), p.db.clone(), p.schema.clone()) else { return };
        bg(window, cx, async move { s.tables(&db, &sc).await }, |t: &mut Self, r, _, _| match r {
            Ok(v) => {
                t.names = v;
                let n = t.table.clone();
                t.pick(&n);
            }
            Err(e) => t.error = Some(e),
        });
    }
    fn pick(&mut self, n: &str) {
        self.def = self.names.iter().find(|d| d.name == n).cloned();
        self.table = n.into();
        self.remap();
    }
    fn remap(&mut self) {
        if let Some(d) = &self.def {
            self.map = import::auto_map(d, &self.cols);
        }
    }
    /// Lit les premières lignes en tâche de fond.
    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = PathBuf::from(val(&self.path, cx));
        if !path.is_file() {
            return;
        }
        let o = self.o.clone();
        let stem = path.file_stem().map(|s| s.to_string_lossy().chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect::<String>()).unwrap_or_default();
        if val(&self.new_name, cx).is_empty() {
            set_val(&self.new_name, stem, window, cx);
        }
        bg(
            window,
            cx,
            async move {
                tokio::task::spawn_blocking(move || {
                    let sheets = if Format::from_path(&path) == Some(Format::Excel) { import::sheets(&path)? } else { vec![] };
                    let mut r = import::open(&path, &o)?;
                    let sample = r.by_ref().take(50).collect::<Result<Vec<Row>>>()?;
                    Ok::<_, Error>((sheets, r.columns, sample))
                })
                .await
                .unwrap_or_else(|e| Err(Error::invalid(e.to_string())))
            },
            |t: &mut Self, r, _, _| match r {
                Ok((s, c, v)) => {
                    t.error = None;
                    t.sheets = s;
                    t.cols = c;
                    t.sample = v;
                    t.remap();
                }
                Err(e) => t.error = Some(e),
            },
        );
    }

    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.place.read(cx);
        let (Some(s), db, schema) = (p.session(cx), p.db.clone(), p.schema.clone()) else { return };
        let e = s.engine();
        let (path, o, create) = (PathBuf::from(val(&self.path, cx)), self.o.clone(), self.create);
        let name = if create { val(&self.new_name, cx).trim().to_string() } else { self.table.clone() };
        if name.is_empty() || self.cols.is_empty() {
            return warn(tr("Choisissez un fichier et une table", "Choose a file and a table"), window, cx);
        }
        let def = if create { import::guess_table(e, &schema, &name, &self.cols, &self.sample) } else { self.def.clone().unwrap_or_default() };
        let map = if create { (0..self.cols.len()).map(Some).collect() } else { self.map.clone() };
        let t = TableRef::new(&db, &schema, &name);
        let out: Arc<Mutex<Option<Report>>> = Default::default();
        let (out2, this, conn) = (out.clone(), cx.entity(), p.conn.clone());
        window.defer(cx, move |window, cx| {
            super::job(tr("Import", "Import"), window, cx, |p, cancel| async move {
                if create && e.is_sql() {
                    s.apply(&t.db, &design::create_table(e, &def)).await?;
                }
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                p.text(format!("{} · {}", path.display(), rustquery_core::monitor::bytes(size as f64)));
                let header = o.header;
                let r = tokio::task::spawn_blocking(move || import::open(&path, &o)).await.map_err(|e| Error::invalid(e.to_string()))??;
                let rep = import::run(&s, &t, &def, r, &map, header, &|r| p.text(format!("{} {} · {} {}", count(r.written), tr("lignes écrites", "rows written"), count(r.failed), tr("refusées", "rejected"))), &cancel).await?;
                let m = format!("{} {} → {}\n{} {}", count(rep.written), tr("lignes écrites", "rows written"), t.name, count(rep.failed), tr("lignes refusées", "rows rejected"));
                *out.lock().unwrap() = Some(rep);
                Ok(m)
            }, move |ok, w, cx| {
                this.update(cx, |t, cx| {
                    t.report = out2.lock().unwrap().take();
                    cx.notify();
                });
                if ok && create {
                    if let Some(s) = core(cx).sessions.get(&conn) {
                        s.refresh(&db);
                    }
                    super::refresh(&conn, &db, w, cx);
                }
            });
        });
    }
}

impl Page for ImportPage {
    fn title(&self, _: &App) -> Str {
        "Import".into()
    }
    fn icon(&self) -> I {
        I::Upload
    }
}

impl Render for ImportPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let e = self.place.read(cx).engine(cx);
        let fmt = Format::from_path(Path::new(&val(&self.path, cx)));
        let ro = core(cx).conn(&self.place.read(cx).conn).is_some_and(|c| c.read_only);
        let names = self.names.clone();
        let t2 = this.clone();
        let pick_table = Button::new("tb").small().outline().dropdown_caret(true).label(if self.table.is_empty() { tr("Choisir…", "Choose…").to_string() } else { self.table.clone() }).disabled(self.create).on_click(move |_, w, cx| {
            let all = names
                .iter()
                .filter(|t| !t.view)
                .map(|t| {
                    let (this, n) = (t2.clone(), t.name.clone());
                    Entry::new(I::Table, n.clone(), "", move |_, cx| {
                        this.update(cx, |t, cx| {
                            t.pick(&n);
                            cx.notify();
                        })
                    })
                })
                .collect();
            crate::palette::list(tr("Table de destination", "Target table"), "", all, w, cx);
        });
        let sheets: Vec<(Str, String)> = self.sheets.iter().map(|s| (Str::from(s.clone()), s.clone())).collect();
        let t3 = this.clone();
        let encs = ["", "utf-8", "windows-1252", "utf-16le", "iso-8859-15"].map(|e| (Str::from(if e.is_empty() { "auto" } else { e }), e.to_string())).to_vec();
        let t4 = this.clone();
        let file_cols: Vec<(Str, Option<usize>)> = std::iter::once((Str::from(tr("(ignorer)", "(skip)")), None)).chain(self.cols.iter().enumerate().map(|(i, c)| (Str::from(c.name.clone()), Some(i)))).collect();
        let mapping: Vec<_> = self
            .def
            .iter()
            .filter(|_| !self.create)
            .flat_map(|d| d.columns.iter().enumerate())
            .map(|(i, c)| {
                let now = self.map.get(i).copied().flatten().and_then(|k| self.cols.get(k)).map(|c| c.name.clone()).unwrap_or(tr("(ignorer)", "(skip)").into());
                let t = this.clone();
                h_flex().h(px(30.)).gap_3().text_sm().child(div().w(px(200.)).truncate().font_semibold().child(c.name.clone())).child(div().w(px(150.)).truncate().text_color(cx.theme().muted_foreground).child(c.type_name.clone())).child("←").child(choice(("m", i), now, file_cols.clone(), move |v, _, cx| {
                    t.update(cx, |t, cx| {
                        if let Some(m) = t.map.get_mut(i) {
                            *m = v;
                        }
                        cx.notify();
                    })
                }))
            })
            .collect();
        div().id("imp").size_full().overflow_y_scroll().p_4().child(
            v_flex()
                .gap_3()
                .child(field(tr("Fichier", "File"), path_field("f", &self.path, false, false)))
                .when(fmt == Some(Format::Csv), |d| {
                    d.child(field(tr("Séparateur, NULL, encodage", "Delimiter, NULL, encoding"), h_flex().gap_2().child(div().w(px(70.)).child(Input::new(&self.delim).small())).child(div().w(px(100.)).child(Input::new(&self.null).small())).child(choice("enc", if self.o.encoding.is_empty() { "auto".into() } else { self.o.encoding.clone() }, encs, move |v, w, cx| {
                        t4.update(cx, |t, cx| {
                            t.o.encoding = v;
                            t.read(w, cx);
                        })
                    }))))
                })
                .when(sheets.len() > 1, |d| d.child(field(tr("Feuille", "Sheet"), choice("sh", if self.o.sheet.is_empty() { self.sheets[0].clone() } else { self.o.sheet.clone() }, sheets, move |v, w, cx| {
                    t3.update(cx, |t, cx| {
                        t.o.sheet = v;
                        t.read(w, cx);
                    })
                }))))
                .when(matches!(fmt, Some(Format::Csv | Format::Excel)), |d| d.child(Checkbox::new("h").label(tr("La première ligne contient les noms de colonnes", "The first row holds column names")).checked(self.o.header).on_click(cx.listener(|t, v: &bool, w, cx| {
                    t.o.header = *v;
                    t.read(w, cx);
                }))))
                .child(field(tr("Vers", "Into"), self.place.clone()))
                .child(field("Table", h_flex().gap_3().child(pick_table).child(Checkbox::new("new").label(if e == Engine::Mongo { tr("Nouvelle collection", "New collection") } else { tr("Nouvelle table", "New table") }).checked(self.create).on_click(cx.listener(|t, v: &bool, _, cx| {
                    t.create = *v;
                    cx.notify();
                }))).when(self.create, |d| d.child(div().w(px(220.)).child(Input::new(&self.new_name).small())))))
                .when_some(self.error.as_ref(), |d, e| d.child(banner(e.full(), true, cx)))
                .when(!mapping.is_empty() && !self.cols.is_empty(), |d| d.child(section(tr("Correspondance des colonnes", "Column mapping"), cx)).children(mapping))
                .when(!self.sample.is_empty(), |d| {
                    d.child(section(tr("Aperçu", "Preview"), cx)).child(
                        div().id("pv").overflow_x_scroll().border_1().border_color(cx.theme().border).rounded(cx.theme().radius).child(v_flex().text_sm().child(h_flex().bg(cx.theme().muted).children(self.cols.iter().map(|c| div().w(px(150.)).flex_shrink_0().px_2().py_1().truncate().font_semibold().child(c.name.clone())))).children(self.sample.iter().take(10).map(|r| h_flex().border_t_1().border_color(cx.theme().border.opacity(0.5)).children(r.iter().map(|c| div().w(px(150.)).flex_shrink_0().px_2().py_0p5().truncate().when(c.is_null(), |d| d.text_color(cx.theme().muted_foreground)).child(if c.is_null() { "NULL".into() } else { c.str() })))))),
                    )
                })
                .when(ro, |d| d.child(banner(tr("Connexion en lecture seule : l'import est bloqué.", "Read-only connection: import is blocked."), true, cx)))
                .child(h_flex().child(Button::new("go").primary().small().label(tr("Importer", "Import")).disabled(ro || self.cols.is_empty() || (!self.create && self.def.is_none())).on_click(cx.listener(|t, _, w, cx| t.go(w, cx)))))
                .when_some(self.report.as_ref().filter(|r| r.failed > 0), |d, r| {
                    let rep = r.clone();
                    d.child(h_flex().gap_3().child(section(format!("{} {}", count(r.failed), tr("lignes refusées", "rejected rows")), cx)).child(Button::new("rep").small().label(tr("Enregistrer le rapport…", "Save report…")).on_click(move |_, w, cx| {
                        let rep = rep.clone();
                        pick_save("rapport-import.csv", w, cx, move |p, w, cx| match rep.save(&p) {
                            Ok(()) => toast(p.display().to_string(), w, cx),
                            Err(e) => show_error("Rapport", &e, w, cx),
                        });
                    })))
                    .children(r.errors.iter().take(100).map(|e| h_flex().gap_3().text_sm().child(div().w(px(90.)).flex_shrink_0().child(format!("{} {}", tr("Ligne", "Row"), e.line))).child(div().w(px(420.)).flex_shrink_0().truncate().text_color(cx.theme().danger).child(e.message.clone())).child(div().flex_1().truncate().child(e.values.join(" ; ")))))
                }),
        )
    }
}

/// Exécute un fichier SQL sans le charger en mémoire.
pub fn run_file(conn: &str, db: &str, window: &mut Window, cx: &mut App) {
    let pl = place(conn, db, "", window, cx);
    pl.update(cx, |p, _| p.with_schema = false);
    let path = text("", tr("Fichier .sql ou .js", ".sql or .js file"), window, cx);
    let opts = cx.new(|_| script::Options::default());
    window.open_dialog(cx, move |d, _, cx| {
        let (p2, pl2, o2, a, b) = (path.clone(), pl.clone(), opts.clone(), opts.clone(), opts.clone());
        let o = opts.read(cx).clone();
        d.title(tr("Exécuter un fichier", "Run a file")).w(px(640.)).child(
            v_flex()
                .gap_3()
                .child(field(tr("Sur", "On"), pl.clone()))
                .child(field(tr("Fichier", "File"), path_field("f", &path, false, false)))
                .child(Checkbox::new("tx").label(tr("Tout dans une seule transaction", "Everything in one transaction")).checked(o.transaction).on_click(move |v: &bool, w, cx| {
                    let v = *v;
                    a.update(cx, |o, _| o.transaction = v);
                    w.refresh();
                }))
                .child(Checkbox::new("st").label(tr("S'arrêter à la première erreur", "Stop at the first error")).checked(o.stop_on_error).on_click(move |v: &bool, w, cx| {
                    let v = *v;
                    b.update(cx, |o, _| o.stop_on_error = v);
                    w.refresh();
                }))
                .child(h_flex().justify_end().child(Button::new("go").small().primary().label(tr("Exécuter", "Run")).on_click(move |_, w, cx| {
                    let (path, o) = (PathBuf::from(val(&p2, cx)), o2.read(cx).clone());
                    let p = pl2.read(cx);
                    let (Some(s), db, id) = (p.session(cx), p.db.clone(), p.conn.clone()) else { return };
                    if !path.is_file() {
                        return warn(tr("Fichier introuvable", "File not found"), w, cx);
                    }
                    let cfg = core(cx).conn(&id).cloned().unwrap_or_default();
                    w.close_dialog(cx);
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let go = move |w: &mut Window, cx: &mut App| {
                        let (s, db, path, o) = (s.clone(), db.clone(), path.clone(), o.clone());
                        let (id, d2) = (id.clone(), db.clone());
                        super::job(tr("Exécution du fichier", "Running file"), w, cx, |p, cancel| async move {
                            let r = script::run(&s, &db, &path, &o, &|r| {
                                p.part(r.bytes, r.size);
                                p.text(format!("{} {}", count(r.done), tr("instructions", "statements")));
                            }, &cancel).await?;
                            for (l, m, s) in &r.errors {
                                p.log(format!("{} {l} : {m} — {s}", tr("ligne", "line")));
                            }
                            s.refresh(&db);
                            Ok(format!("{} {}, {} {}, {} {}", count(r.done), tr("instructions", "statements"), count(r.affected), tr("lignes touchées", "rows affected"), r.errors.len(), tr("erreur(s)", "error(s)")))
                        }, move |_, w, cx| super::refresh(&id, &d2, w, cx));
                    };
                    // Le contenu d'un fichier n'est pas relu : en production, il faut retaper le nom de la connexion.
                    if cfg.env == rustquery_core::config::Env::Production {
                        confirm_typed(tr("Exécuter un fichier", "Run a file"), format!("{} : {}\n{name}", tr("Vous êtes en production", "You are in production"), cfg.label()), cfg.label(), w, cx, go);
                    } else {
                        go(w, cx);
                    }
                }))),
        )
    });
}
