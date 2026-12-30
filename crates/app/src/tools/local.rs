//! Historique, extraits, fichiers de connexions et projet Git.

use crate::prelude::*;
use crate::query::{uuid, Code};
use crate::workspace::open_page;
use rustquery_core::config;
use rustquery_core::store::{HistoryItem, Snippet};

// ------------------------------------------------ historique (REQ-06)

struct History {
    search: Entity<InputState>,
    rows: Arc<Vec<HistoryItem>>,
    at: Option<usize>,
    n: usize,
    _sub: Subscription,
}

pub fn history(window: &mut Window, cx: &mut App) {
    let p = cx.new(|cx| {
        let search = text("", tr("Chercher dans les requêtes…", "Search queries…"), window, cx);
        let _sub = cx.subscribe_in(&search, window, |t: &mut History, _, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::Change) {
                t.load(w, cx);
            }
        });
        let mut h = History { search, rows: Default::default(), at: None, n: 0, _sub };
        h.load(window, cx);
        h
    });
    open_page(p, window, cx);
}

impl History {
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.n += 1;
        let (n, s, q) = (self.n, core(cx).store.clone(), val(&self.search, cx));
        bg(window, cx, async move { tokio::task::spawn_blocking(move || s.history(&q, None, 1000).unwrap_or_default()).await.unwrap_or_default() }, move |t: &mut Self, r, _, _| {
            if t.n == n {
                t.rows = Arc::new(r);
                t.at = None;
            }
        });
    }
}

impl Page for History {
    fn title(&self, _: &App) -> Str {
        tr("Historique", "History").into()
    }
    fn icon(&self) -> I {
        I::FileClock
    }
    fn key(&self) -> String {
        "history".into()
    }
    fn on(&mut self, c: crate::cmd::Cmd, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(c, crate::cmd::Cmd::Refresh) {
            self.load(window, cx)
        }
    }
}

impl Render for History {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.clone();
        let at = self.at;
        let this = cx.entity();
        let list = gpui::uniform_list("h", rows.len(), move |r, _, cx| {
            r.map(|i| {
                let h = &rows[i];
                let this = this.clone();
                let when = chrono::DateTime::parse_from_rfc3339(&h.at).map(|d| d.with_timezone(&chrono::Local).format("%d/%m/%Y %H:%M:%S").to_string()).unwrap_or(h.at.clone());
                h_flex()
                    .id(i)
                    .h(px(28.))
                    .px_3()
                    .gap_3()
                    .text_sm()
                    .when(at == Some(i), |d| d.bg(cx.theme().list_active))
                    .hover(|d| d.bg(cx.theme().list_hover))
                    .child(div().w(px(140.)).flex_shrink_0().text_color(cx.theme().muted_foreground).child(when))
                    .child(div().w(px(200.)).flex_shrink_0().truncate().child(format!("{} ▸ {}", h.conn_name, h.db)))
                    .child(div().w(px(70.)).flex_shrink_0().text_right().child(ms(h.ms.max(0) as u128)))
                    .child(div().w(px(90.)).flex_shrink_0().text_right().text_color(if h.error.is_some() { cx.theme().danger } else { cx.theme().foreground }).child(if h.error.is_some() { tr("erreur", "error").into() } else { count(h.rows.max(0) as u64) }))
                    .child(div().flex_1().min_w_0().truncate().font_family(cx.theme().mono_font_family.clone()).child(h.sql.split_whitespace().take(60).collect::<Vec<_>>().join(" ")))
                    .on_click(move |e, w, cx| {
                        this.update(cx, |t, cx| {
                            t.at = Some(i);
                            if e.click_count() > 1 {
                                t.open(w, cx);
                            }
                            cx.notify();
                        })
                    })
            })
            .collect()
        })
        .size_full();
        let cur = self.at.and_then(|i| self.rows.get(i)).cloned();
        v_flex()
            .size_full()
            .child(
                bar(cx)
                    .child(div().w(px(360.)).child(Input::new(&self.search).small().cleanable(true)))
                    .child(note(format!("{} {}", self.rows.len(), if self.rows.len() < 2 { tr("requête", "query") } else { tr("requêtes", "queries") }), cx))
                    .child(div().flex_1())
                    .child(Button::new("open").small().primary().label(tr("Ouvrir dans un onglet", "Open in a tab")).disabled(cur.is_none()).on_click(cx.listener(|t, _, w, cx| t.open(w, cx))))
                    .child(Button::new("copy").small().label(tr("Copier", "Copy")).disabled(cur.is_none()).on_click(cx.listener(|t, _, _, cx| {
                        if let Some(h) = t.at.and_then(|i| t.rows.get(i)) {
                            copy_text(h.sql.clone(), cx);
                        }
                    })))
                    .child(Button::new("clear").small().ghost().label(tr("Tout effacer…", "Clear all…")).on_click(cx.listener(|_, _, w, cx| {
                        let this = cx.entity();
                        confirm(tr("Effacer l'historique", "Clear history"), tr("Toutes les requêtes passées seront oubliées.", "All past queries will be forgotten.").into(), tr("Effacer", "Clear"), true, w, cx, move |w, cx| {
                            core(cx).store.clear_history().ok();
                            this.update(cx, |t, cx| t.load(w, cx));
                        }, |_, _| {});
                    }))),
            )
            .child(div().flex_1().min_h_0().child(list))
            .when_some(cur, |d, h| {
                d.child(div().id("sql").h(px(200.)).overflow_y_scroll().p_3().border_t_1().border_color(cx.theme().border).text_sm().child(v_flex().gap_2().when_some(h.error.clone(), |d, e| d.child(banner(e, true, cx))).child(div().font_family(cx.theme().mono_font_family.clone()).whitespace_normal().child(h.sql.clone()))))
            })
    }
}

impl History {
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(h) = self.at.and_then(|i| self.rows.get(i)).cloned() else { return };
        window.defer(cx, move |w, cx| {
            if crate::query::open(&h.conn_id, &h.db, "", &h.sql, false, w, cx).is_none() {
                warn(tr("Cette connexion n'existe plus", "This connection no longer exists"), w, cx);
            }
        });
    }
}

// ------------------------------------------------ extraits (REQ-10)

struct Snippets {
    list: Vec<Snippet>,
    at: usize,
    name: Entity<InputState>,
    body: Entity<Code>,
}

pub fn snippets(window: &mut Window, cx: &mut App) {
    let p = cx.new(|cx| {
        let list = core(cx).store.snippets(None).unwrap_or_default();
        let mut s = Snippets { list, at: 0, name: text("", tr("Nom", "Name"), window, cx), body: cx.new(|cx| Code::new(Engine::Postgres, "", "", window, cx)) };
        s.show(window, cx);
        s
    });
    open_page(p, window, cx);
}

impl Snippets {
    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = self.list.get(self.at).cloned().unwrap_or_default();
        set_val(&self.name, s.name, window, cx);
        self.body.update(cx, |b, cx| b.set_text(&s.body, window, cx));
        cx.notify();
    }
    fn store(&mut self, cx: &mut Context<Self>) {
        let (n, b) = (val(&self.name, cx), self.body.read(cx).text(cx));
        if let Some(s) = self.list.get_mut(self.at) {
            s.name = n;
            s.body = b;
            core(cx).store.save_snippet(s).ok();
        }
        cx.notify();
    }
}

impl Page for Snippets {
    fn title(&self, _: &App) -> Str {
        tr("Extraits", "Snippets").into()
    }
    fn icon(&self) -> I {
        I::TextQuote
    }
    fn key(&self) -> String {
        "snippets".into()
    }
    fn on(&mut self, c: crate::cmd::Cmd, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(c, crate::cmd::Cmd::Save) {
            self.store(cx);
        }
    }
}

impl Render for Snippets {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut engines: Vec<(Str, String)> = vec![(tr("Tous les moteurs", "All engines").into(), String::new())];
        engines.extend(Engine::ALL.iter().map(|e| (Str::from(e.label()), serde_json::to_value(e).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default())));
        let cur = self.list.get(self.at).cloned();
        let shown = cur.as_ref().and_then(|c| engines.iter().find(|e| e.1 == c.engine)).map(|e| e.0.clone()).unwrap_or_default();
        let this = cx.entity();
        let left = v_flex().size_full().child(bar(cx).child(Button::new("+").small().ghost().label(tr("+ Extrait", "+ Snippet")).on_click(cx.listener(|t, _, w, cx| {
            t.list.push(Snippet { id: uuid(), name: tr("Nouvel extrait", "New snippet").into(), ..Default::default() });
            t.at = t.list.len() - 1;
            t.show(w, cx);
        })))).child(div().id("l").flex_1().overflow_y_scroll().children(self.list.iter().enumerate().map(|(i, s)| {
            h_flex().id(i).h(px(30.)).px_3().text_sm().when(i == self.at, |d| d.bg(cx.theme().list_active)).child(div().flex_1().truncate().child(s.name.clone())).child(note(s.engine.clone(), cx)).on_click(cx.listener(move |t, _, w, cx| {
                t.at = i;
                t.show(w, cx);
            }))
        })));
        let right = v_flex()
            .size_full()
            .border_l_1()
            .border_color(cx.theme().border)
            .when(cur.is_some(), |d| {
                d.child(
                    bar(cx)
                        .child(div().w(px(260.)).child(Input::new(&self.name).small()))
                        .child(choice("eng", shown, engines, move |e, _, cx| {
                            this.update(cx, |t, cx| {
                                let i = t.at;
                                t.list[i].engine = e;
                                t.store(cx);
                            })
                        }))
                        .child(div().flex_1())
                        .child(Button::new("save").small().primary().label(tr("Enregistrer", "Save")).on_click(cx.listener(|t, _, w, cx| {
                            t.store(cx);
                            toast(tr("Extrait enregistré", "Snippet saved"), w, cx);
                        })))
                        .child(Button::new("del").small().ghost().icon(Icon::new(I::Trash)).on_click(cx.listener(|t, _, w, cx| {
                            let s = t.list.remove(t.at);
                            core(cx).store.delete_snippet(&s.id).ok();
                            t.at = t.at.saturating_sub(1);
                            t.show(w, cx);
                        }))),
                )
                .child(div().px_3().py_1().child(note(tr("Dans l'éditeur, tapez le nom de l'extrait pour l'insérer par la complétion.", "In the editor, type the snippet name to insert it from completion."), cx)))
                .child(div().flex_1().min_h_0().child(self.body.clone()))
            })
            .when(cur.is_none(), |d| d.child(div().p_4().child(note(tr("Aucun extrait. Créez-en un pour vos requêtes courantes.", "No snippet yet. Create one for your usual queries."), cx))));
        h_resizable("sn").child(resizable_panel().size(px(260.)).child(left)).child(resizable_panel().child(right))
    }
}

// ------------------------------------------------ connexions (CNX-07, CNX-08)

pub fn connections_file(window: &mut Window, cx: &mut App) {
    dialog(window, cx, |d, _, cx| {
        d.title(tr("Connexions", "Connections")).w(px(520.)).child(
            v_flex()
                .gap_3()
                .child(note(tr("Le fichier d'export ne contient aucun mot de passe.", "The export file never contains a password."), cx))
                .child(Button::new("exp").small().label(tr("Exporter vers un fichier…", "Export to a file…")).on_click(|_, w, cx| {
                    w.close_dialog(cx);
                    pick_save("connexions-rustquery.json", w, cx, |p, w, cx| match config::export_connections(&core(cx).conns).and_then(|s| Ok(std::fs::write(&p, s)?)) {
                        Ok(()) => toast(p.display().to_string(), w, cx),
                        Err(e) => show_error(tr("Export", "Export"), &e, w, cx),
                    });
                }))
                .child(Button::new("imp").small().label(tr("Importer un fichier RustQuery ou Navicat (.ncx)…", "Import a RustQuery or Navicat file (.ncx)…")).on_click(|_, w, cx| {
                    w.close_dialog(cx);
                    pick_file(w, cx, false, |p, w, cx| {
                        let r = std::fs::read_to_string(&p).map_err(Error::from).and_then(|s| if s.trim_start().starts_with('<') { config::import_navicat(&s) } else { config::import_connections(&s).map(|v| (v, vec![])) });
                        match r {
                            Ok((v, notes)) => {
                                let n = v.len();
                                for c in &v {
                                    core(cx).store.save_connection(c).ok();
                                }
                                crate::query::touch(cx);
                                toast(format!("{n} {}\n{}", tr("connexion(s) importée(s), mots de passe à saisir", "connection(s) imported, passwords to be entered"), notes.join("\n")), w, cx);
                            }
                            Err(e) => show_error("Import", &e, w, cx),
                        }
                    });
                })),
        )
    });
}

// ------------------------------------------------ projet Git

pub fn project(window: &mut Window, cx: &mut App) {
    let dir = core(cx).store.get::<String>("project").unwrap_or_default();
    let input = text(dir, tr("Dossier du projet", "Project folder"), window, cx);
    dialog(window, cx, move |d, _, cx| {
        let (a, b) = (input.clone(), input.clone());
        let go = |save: bool, i: Entity<InputState>| {
            move |_: &ClickEvent, w: &mut Window, cx: &mut App| {
                let dir = val(&i, cx);
                if dir.trim().is_empty() {
                    return warn(tr("Choisissez un dossier", "Choose a folder"), w, cx);
                }
                let st = core(cx).store.clone();
                st.set("project", &dir).ok();
                let r = if save { rustquery_core::project::save(&st, Path::new(&dir)) } else { rustquery_core::project::load(&st, Path::new(&dir)) };
                w.close_dialog(cx);
                match r {
                    Ok(n) => {
                        crate::query::touch(cx);
                        toast(format!("{n} {}", if save { tr("fichiers écrits", "files written") } else { tr("éléments lus", "items read") }), w, cx)
                    }
                    Err(e) => show_error(tr("Projet", "Project"), &e, w, cx),
                }
            }
        };
        d.title(tr("Projet à suivre dans Git", "Project to track in Git")).w(px(560.)).child(
            v_flex()
                .gap_3()
                .child(note(tr("Requêtes, extraits, modèles et connexions (sans mot de passe) deviennent des fichiers texte, un par élément, à partager avec Git.", "Queries, snippets, models and connections (without passwords) become text files, one per item, to share through Git."), cx))
                .child(path_field("dir", &input, false, true))
                .child(h_flex().justify_end().gap_2().child(Button::new("load").small().label(tr("Lire le dossier", "Read the folder")).on_click(go(false, a))).child(Button::new("save").small().primary().label(tr("Écrire dans le dossier", "Write to the folder")).on_click(go(true, b)))),
        )
    });
}div().whitespace_nowrap()Historique, extraits, fichiers de connexions et projet Git.

use crate::prelude::*;
use crate::query::{uuid, Code};
use crate::workspace::open_page;
use rustquery_core::config;
use rustquery_core::store::{HistoryItem, Snippet};

// ------------------------------------------------ historique (REQ-06)

struct History {
    search: Entity<InputState>,
    rows: Arc<Vec<HistoryItem>>,
    at: Option<usize>,
    n: usize,
    _sub: Subscription,
}

pub fn history(window: &mut Window, cx: &mut App) {
    let p = cx.new(|cx| {
        let search = text("", tr("Chercher dans les requêtes…", "Search queries…"), window, cx);
        let _sub = cx.subscribe_in(&search, window, |t: &mut History, _, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::Change) {
                t.load(w, cx);
            }
        });
        let mut h = History { search, rows: Default::default(), at: None, n: 0, _sub };
        h.load(window, cx);
        h
    });
    open_page(p, window, cx);
}

impl History {
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.n += 1;
        let (n, s, q) = (self.n, core(cx).store.clone(), val(&self.search, cx));
        bg(window, cx, async move { tokio::task::spawn_blocking(move || s.history(&q, None, 1000).unwrap_or_default()).await.unwrap_or_default() }, move |t: &mut Self, r, _, _| {
            if t.n == n {
                t.rows = Arc::new(r);
                t.at = None;
            }
        });
    }
}

impl Page for History {
    fn title(&self, _: &App) -> Str {
        tr("Historique", "History").into()
    }
    fn icon(&self) -> I {
        I::FileClock
    }
    fn key(&self) -> String {
        "history".into()
    }
    fn on(&mut self, c: crate::cmd::Cmd, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(c, crate::cmd::Cmd::Refresh) {
            self.load(window, cx)
        }
    }
}

impl Render for History {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.clone();
        let at = self.at;
        let this = cx.entity();
        let list = gpui::uniform_list("h", rows.len(), move |r, _, cx| {
            r.map(|i| {
                let h = &rows[i];
                let this = this.clone();
                let when = chrono::DateTime::parse_from_rfc3339(&h.at).map(|d| d.with_timezone(&chrono::Local).format("%d/%m/%Y %H:%M:%S").to_string()).unwrap_or(h.at.clone());
                h_flex()
                    .id(i)
                    .h(px(28.))
                    .px_3()
                    .gap_3()
                    .text_sm()
                    .when(at == Some(i), |d| d.bg(cx.theme().list_active))
                    .hover(|d| d.bg(cx.theme().list_hover))
                    .child(div().w(px(140.)).flex_shrink_0().text_color(cx.theme().muted_foreground).child(when))
                    .child(div().w(px(200.)).flex_shrink_0().truncate().child(format!("{} ▸ {}", h.conn_name, h.db)))
                    .child(div().w(px(70.)).flex_shrink_0().text_right().child(ms(h.ms.max(0) as u128)))
                    .child(div().w(px(90.)).flex_shrink_0().text_right().text_color(if h.error.is_some() { cx.theme().danger } else { cx.theme().foreground }).child(if h.error.is_some() { tr("erreur", "error").into() } else { count(h.rows.max(0) as u64) }))
                    .child(div().flex_1().min_w_0().truncate().font_family(cx.theme().mono_font_family.clone()).child(h.sql.split_whitespace().take(60).collect::<Vec<_>>().join(" ")))
                    .on_click(move |e, w, cx| {
                        this.update(cx, |t, cx| {
                            t.at = Some(i);
                            if e.click_count() > 1 {
                                t.open(w, cx);
                            }
                            cx.notify();
                        })
                    })
            })
            .collect()
        })
        .size_full();
        let cur = self.at.and_then(|i| self.rows.get(i)).cloned();
        v_flex()
            .size_full()
            .child(
                bar(cx)
                    .child(div().w(px(360.)).child(Input::new(&self.search).small().cleanable(true)))
                    .child(note(format!("{} {}", self.rows.len(), if self.rows.len() < 2 { tr("requête", "query") } else { tr("requêtes", "queries") }), cx))
                    .child(div().flex_1())
                    .child(Button::new("open").small().primary().label(tr("Ouvrir dans un onglet", "Open in a tab")).disabled(cur.is_none()).on_click(cx.listener(|t, _, w, cx| t.open(w, cx))))
                    .child(Button::new("copy").small().label(tr("Copier", "Copy")).disabled(cur.is_none()).on_click(cx.listener(|t, _, _, cx| {
                        if let Some(h) = t.at.and_then(|i| t.rows.get(i)) {
                            copy_text(h.sql.clone(), cx);
                        }
                    })))
                    .child(Button::new("clear").small().ghost().label(tr("Tout effacer…", "Clear all…")).on_click(cx.listener(|_, _, w, cx| {
                        let this = cx.entity();
                        confirm(tr("Effacer l'historique", "Clear history"), tr("Toutes les requêtes passées seront oubliées.", "All past queries will be forgotten.").into(), tr("Effacer", "Clear"), true, w, cx, move |w, cx| {
                            core(cx).store.clear_history().ok();
                            this.update(cx, |t, cx| t.load(w, cx));
                        }, |_, _| {});
                    }))),
            )
            .child(div().flex_1().min_h_0().child(list))
            .when_some(cur, |d, h| {
                d.child(div().id("sql").h(px(200.)).overflow_y_scroll().p_3().border_t_1().border_color(cx.theme().border).text_sm().child(v_flex().gap_2().when_some(h.error.clone(), |d, e| d.child(banner(e, true, cx))).child(div().font_family(cx.theme().mono_font_family.clone()).whitespace_normal().child(h.sql.clone()))))
            })
    }
}

impl History {
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(h) = self.at.and_then(|i| self.rows.get(i)).cloned() else { return };
        window.defer(cx, move |w, cx| {
            if crate::query::open(&h.conn_id, &h.db, "", &h.sql, false, w, cx).is_none() {
                warn(tr("Cette connexion n'existe plus", "This connection no longer exists"), w, cx);
            }
        });
    }
}

// ------------------------------------------------ extraits (REQ-10)

struct Snippets {
    list: Vec<Snippet>,
    at: usize,
    name: Entity<InputState>,
    body: Entity<Code>,
}

pub fn snippets(window: &mut Window, cx: &mut App) {
    let p = cx.new(|cx| {
        let list = core(cx).store.snippets(None).unwrap_or_default();
        let mut s = Snippets { list, at: 0, name: text("", tr("Nom", "Name"), window, cx), body: cx.new(|cx| Code::new(Engine::Postgres, "", "", window, cx)) };
        s.show(window, cx);
        s
    });
    open_page(p, window, cx);
}

impl Snippets {
    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = self.list.get(self.at).cloned().unwrap_or_default();
        set_val(&self.name, s.name, window, cx);
        self.body.update(cx, |b, cx| b.set_text(&s.body, window, cx));
        cx.notify();
    }
    fn store(&mut self, cx: &mut Context<Self>) {
        let (n, b) = (val(&self.name, cx), self.body.read(cx).text(cx));
        if let Some(s) = self.list.get_mut(self.at) {
            s.name = n;
            s.body = b;
            core(cx).store.save_snippet(s).ok();
        }
        cx.notify();
    }
}

impl Page for Snippets {
    fn title(&self, _: &App) -> Str {
        tr("Extraits", "Snippets").into()
    }
    fn icon(&self) -> I {
        I::TextQuote
    }
    fn key(&self) -> String {
        "snippets".into()
    }
    fn on(&mut self, c: crate::cmd::Cmd, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(c, crate::cmd::Cmd::Save) {
            self.store(cx);
        }
    }
}

impl Render for Snippets {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut engines: Vec<(Str, String)> = vec![(tr("Tous les moteurs", "All engines").into(), String::new())];
        engines.extend(Engine::ALL.iter().map(|e| (Str::from(e.label()), serde_json::to_value(e).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default())));
        let cur = self.list.get(self.at).cloned();
        let shown = cur.as_ref().and_then(|c| engines.iter().find(|e| e.1 == c.engine)).map(|e| e.0.clone()).unwrap_or_default();
        let this = cx.entity();
        let left = v_flex().size_full().child(bar(cx).child(Button::new("+").small().ghost().label(tr("+ Extrait", "+ Snippet")).on_click(cx.listener(|t, _, w, cx| {
            t.list.push(Snippet { id: uuid(), name: tr("Nouvel extrait", "New snippet").into(), ..Default::default() });
            t.at = t.list.len() - 1;
            t.show(w, cx);
        })))).child(div().id("l").flex_1().overflow_y_scroll().children(self.list.iter().enumerate().map(|(i, s)| {
            h_flex().id(i).h(px(30.)).px_3().text_sm().when(i == self.at, |d| d.bg(cx.theme().list_active)).child(div().flex_1().truncate().child(s.name.clone())).child(note(s.engine.clone(), cx)).on_click(cx.listener(move |t, _, w, cx| {
                t.at = i;
                t.show(w, cx);
            }))
        })));
        let right = v_flex()
            .size_full()
            .border_l_1()
            .border_color(cx.theme().border)
            .when(cur.is_some(), |d| {
                d.child(
                    bar(cx)
                        .child(div().w(px(260.)).child(Input::new(&self.name).small()))
                        .child(choice("eng", shown, engines, move |e, _, cx| {
                            this.update(cx, |t, cx| {
                                let i = t.at;
                                t.list[i].engine = e;
                                t.store(cx);
                            })
                        }))
                        .child(div().flex_1())
                        .child(Button::new("save").small().primary().label(tr("Enregistrer", "Save")).on_click(cx.listener(|t, _, w, cx| {
                            t.store(cx);
                            toast(tr("Extrait enregistré", "Snippet saved"), w, cx);
                        })))
                        .child(Button::new("del").small().ghost().icon(Icon::new(I::Trash)).on_click(cx.listener(|t, _, w, cx| {
                            let s = t.list.remove(t.at);
                            core(cx).store.delete_snippet(&s.id).ok();
                            t.at = t.at.saturating_sub(1);
                            t.show(w, cx);
                        }))),
                )
                .child(div().px_3().py_1().child(note(tr("Dans l'éditeur, tapez le nom de l'extrait pour l'insérer par la complétion.", "In the editor, type the snippet name to insert it from completion."), cx)))
                .child(div().flex_1().min_h_0().child(self.body.clone()))
            })
            .when(cur.is_none(), |d| d.child(div().p_4().child(note(tr("Aucun extrait. Créez-en un pour vos requêtes courantes.", "No snippet yet. Create one for your usual queries."), cx))));
        h_resizable("sn").child(resizable_panel().size(px(260.)).child(left)).child(resizable_panel().child(right))
    }
}

// ------------------------------------------------ connexions (CNX-07, CNX-08)

pub fn connections_file(window: &mut Window, cx: &mut App) {
    dialog(window, cx, |d, _, cx| {
        d.title(tr("Connexions", "Connections")).w(px(520.)).child(
            v_flex()
                .gap_3()
                .child(note(tr("Le fichier d'export ne contient aucun mot de passe.", "The export file never contains a password."), cx))
                .child(Button::new("exp").small().label(tr("Exporter vers un fichier…", "Export to a file…")).on_click(|_, w, cx| {
                    w.close_dialog(cx);
                    pick_save("connexions-rustquery.json", w, cx, |p, w, cx| match config::export_connections(&core(cx).conns).and_then(|s| Ok(std::fs::write(&p, s)?)) {
                        Ok(()) => toast(p.display().to_string(), w, cx),
                        Err(e) => show_error(tr("Export", "Export"), &e, w, cx),
                    });
                }))
                .child(Button::new("imp").small().label(tr("Importer un fichier RustQuery ou Navicat (.ncx)…", "Import a RustQuery or Navicat file (.ncx)…")).on_click(|_, w, cx| {
                    w.close_dialog(cx);
                    pick_file(w, cx, false, |p, w, cx| {
                        let r = std::fs::read_to_string(&p).map_err(Error::from).and_then(|s| if s.trim_start().starts_with('<') { config::import_navicat(&s) } else { config::import_connections(&s).map(|v| (v, vec![])) });
                        match r {
                            Ok((v, notes)) => {
                                let n = v.len();
                                for c in &v {
                                    core(cx).store.save_connection(c).ok();
                                }
                                crate::query::touch(cx);
                                toast(format!("{n} {}\n{}", tr("connexion(s) importée(s), mots de passe à saisir", "connection(s) imported, passwords to be entered"), notes.join("\n")), w, cx);
                            }
                            Err(e) => show_error("Import", &e, w, cx),
                        }
                    });
                })),
        )
    });
}

// ------------------------------------------------ projet Git

pub fn project(window: &mut Window, cx: &mut App) {
    let dir = core(cx).store.get::<String>("project").unwrap_or_default();
    let input = text(dir, tr("Dossier du projet", "Project folder"), window, cx);
    dialog(window, cx, move |d, _, cx| {
        let (a, b) = (input.clone(), input.clone());
        let go = |save: bool, i: Entity<InputState>| {
            move |_: &ClickEvent, w: &mut Window, cx: &mut App| {
                let dir = val(&i, cx);
                if dir.trim().is_empty() {
                    return warn(tr("Choisissez un dossier", "Choose a folder"), w, cx);
                }
                let st = core(cx).store.clone();
                st.set("project", &dir).ok();
                let r = if save { rustquery_core::project::save(&st, Path::new(&dir)) } else { rustquery_core::project::load(&st, Path::new(&dir)) };
                w.close_dialog(cx);
                match r {
                    Ok(n) => {
                        crate::query::touch(cx);
                        toast(format!("{n} {}", if save { tr("fichiers écrits", "files written") } else { tr("éléments lus", "items read") }), w, cx)
                    }
                    Err(e) => show_error(tr("Projet", "Project"), &e, w, cx),
                }
            }
        };
        d.title(tr("Projet à suivre dans Git", "Project to track in Git")).w(px(560.)).child(
            v_flex()
                .gap_3()
                .child(note(tr("Requêtes, extraits, modèles et connexions (sans mot de passe) deviennent des fichiers texte, un par élément, à partager avec Git.", "Queries, snippets, models and connections (without passwords) become text files, one per item, to share through Git."), cx))
                .child(path_field("dir", &input, false, true))
                .child(h_flex().justify_end().gap_2().child(Button::new("load").small().label(tr("Lire le dossier", "Read the folder")).on_click(go(false, a))).child(Button::new("save").small().primary().label(tr("Écrire dans le dossier", "Write to the folder")).on_click(go(true, b)))),
        )
    });
}::store::{HistoryItem, Snippet};

// ------------------------------------------------ historique (REQ-06)

struct History {
    search: Entity<InputState>,
    rows: Arc<Vec<HistoryItem>>,
    at: Option<usize>,
    n: usize,
    _sub: Subscription,
}

pub fn history(window: &mut Window, cx: &mut App) {
    let p = cx.new(|cx| {
        let search = text("", tr("Chercher dans les requêtes…", "Search queries…"), window, cx);
        let _sub = cx.subscribe_in(&search, window, |t: &mut History, _, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::Change) {
                t.load(w, cx);
            }
        });
        let mut h = History { search, rows: Default::default(), at: None, n: 0, _sub };
        h.load(window, cx);
        h
    });
    open_page(p, window, cx);
}

impl History {
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.n += 1;
        let (n, s, q) = (self.n, core(cx).store.clone(), val(&self.search, cx));
        bg(window, cx, async move { tokio::task::spawn_blocking(move || s.history(&q, None, 1000).unwrap_or_default()).await.unwrap_or_default() }, move |t: &mut Self, r, _, _| {
            if t.n == n {
                t.rows = Arc::new(r);
                t.at = None;
            }
        });
    }
}

impl Page for History {
    fn title(&self, _: &App) -> Str {
        tr("Historique", "History").into()
    }
    fn icon(&self) -> I {
        I::FileClock
    }
    fn key(&self) -> String {
        "history".into()
    }
    fn on(&mut self, c: crate::cmd::Cmd, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(c, crate::cmd::Cmd::Refresh) {
            self.load(window, cx)
        }
    }
}

impl Render for History {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.clone();
        let at = self.at;
        let this = cx.entity();
        let list = gpui::uniform_list("h", rows.len(), move |r, _, cx| {
            r.map(|i| {
                let h = &rows[i];
                let this = this.clone();
                let when = chrono::DateTime::parse_from_rfc3339(&h.at).map(|d| d.with_timezone(&chrono::Local).format("%d/%m/%Y %H:%M:%S").to_string()).unwrap_or(h.at.clone());
                h_flex()
                    .id(i)
                    .h(px(28.))
                    .px_3()
                    .gap_3()
                    .text_sm()
                    .when(at == Some(i), |d| d.bg(cx.theme().list_active))
                    .hover(|d| d.bg(cx.theme().list_hover))
                    .child(div().w(px(140.)).flex_shrink_0().text_color(cx.theme().muted_foreground).child(when))
                    .child(div().w(px(200.)).flex_shrink_0().truncate().child(format!("{} ▸ {}", h.conn_name, h.db)))
                    .child(div().w(px(70.)).flex_shrink_0().text_right().child(ms(h.ms.max(0) as u128)))
                    .child(div().w(px(90.)).flex_shrink_0().text_right().text_color(if h.error.is_some() { cx.theme().danger } else { cx.theme().foreground }).child(if h.error.is_some() { tr("erreur", "error").into() } else { count(h.rows.max(0) as u64) }))
                    .child(div().flex_1().min_w_0().truncate().font_family(cx.theme().mono_font_family.clone()).child(h.sql.split_whitespace().take(60).collect::<Vec<_>>().join(" ")))
                    .on_click(move |e, w, cx| {
                        this.update(cx, |t, cx| {
                            t.at = Some(i);
                            if e.click_count() > 1 {
                                t.open(w, cx);
                            }
                            cx.notify();
                        })
                    })
            })
            .collect()
        })
        .size_full();
        let cur = self.at.and_then(|i| self.rows.get(i)).cloned();
        v_flex()
            .size_full()
            .child(
                bar(cx)
                    .child(div().w(px(360.)).child(Input::new(&self.search).small().cleanable(true)))
                    .child(note(format!("{} {}", self.rows.len(), if self.rows.len() < 2 { tr("requête", "query") } else { tr("requêtes", "queries") }), cx))
                    .child(div().flex_1())
                    .child(Button::new("open").small().primary().label(tr("Ouvrir dans un onglet", "Open in a tab")).disabled(cur.is_none()).on_click(cx.listener(|t, _, w, cx| t.open(w, cx))))
                    .child(Button::new("copy").small().label(tr("Copier", "Copy")).disabled(cur.is_none()).on_click(cx.listener(|t, _, _, cx| {
                        if let Some(h) = t.at.and_then(|i| t.rows.get(i)) {
                            copy_text(h.sql.clone(), cx);
                        }
                    })))
                    .child(Button::new("clear").small().ghost().label(tr("Tout effacer…", "Clear all…")).on_click(cx.listener(|_, _, w, cx| {
                        let this = cx.entity();
                        confirm(tr("Effacer l'historique", "Clear history"), tr("Toutes les requêtes passées seront oubliées.", "All past queries will be forgotten.").into(), tr("Effacer", "Clear"), true, w, cx, move |w, cx| {
                            core(cx).store.clear_history().ok();
                            this.update(cx, |t, cx| t.load(w, cx));
                        }, |_, _| {});
                    }))),
            )
            .child(div().flex_1().min_h_0().child(list))
            .when_some(cur, |d, h| {
                d.child(div().id("sql").h(px(200.)).overflow_y_scroll().p_3().border_t_1().border_color(cx.theme().border).text_sm().child(v_flex().gap_2().when_some(h.error.clone(), |d, e| d.child(banner(e, true, cx))).child(div().font_family(cx.theme().mono_font_family.clone()).whitespace_normal().child(h.sql.clone()))))
            })
    }
}

impl History {
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(h) = self.at.and_then(|i| self.rows.get(i)).cloned() else { return };
        window.defer(cx, move |w, cx| {
            if crate::query::open(&h.conn_id, &h.db, "", &h.sql, false, w, cx).is_none() {
                warn(tr("Cette connexion n'existe plus", "This connection no longer exists"), w, cx);
            }
        });
    }
}

// ------------------------------------------------ extraits (REQ-10)

struct Snippets {
    list: Vec<Snippet>,
    at: usize,
    name: Entity<InputState>,
    body: Entity<Code>,
}

pub fn snippets(window: &mut Window, cx: &mut App) {
    let p = cx.new(|cx| {
        let list = core(cx).store.snippets(None).unwrap_or_default();
        let mut s = Snippets { list, at: 0, name: text("", tr("Nom", "Name"), window, cx), body: cx.new(|cx| Code::new(Engine::Postgres, "", "", window, cx)) };
        s.show(window, cx);
        s
    });
    open_page(p, window, cx);
}

impl Snippets {
    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = self.list.get(self.at).cloned().unwrap_or_default();
        set_val(&self.name, s.name, window, cx);
        self.body.update(cx, |b, cx| b.set_text(&s.body, window, cx));
        cx.notify();
    }
    fn store(&mut self, cx: &mut Context<Self>) {
        let (n, b) = (val(&self.name, cx), self.body.read(cx).text(cx));
        if let Some(s) = self.list.get_mut(self.at) {
            s.name = n;
            s.body = b;
            core(cx).store.save_snippet(s).ok();
        }
        cx.notify();
    }
}

impl Page for Snippets {
    fn title(&self, _: &App) -> Str {
        tr("Extraits", "Snippets").into()
    }
    fn icon(&self) -> I {
        I::TextQuote
    }
    fn key(&self) -> String {
        "snippets".into()
    }
    fn on(&mut self, c: crate::cmd::Cmd, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(c, crate::cmd::Cmd::Save) {
            self.store(cx);
        }
    }
}

impl Render for Snippets {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut engines: Vec<(Str, String)> = vec![(tr("Tous les moteurs", "All engines").into(), String::new())];
        engines.extend(Engine::ALL.iter().map(|e| (Str::from(e.label()), serde_json::to_value(e).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default())));
        let cur = self.list.get(self.at).cloned();
        let shown = cur.as_ref().and_then(|c| engines.iter().find(|e| e.1 == c.engine)).map(|e| e.0.clone()).unwrap_or_default();
        let this = cx.entity();
        let left = v_flex().size_full().child(bar(cx).child(Button::new("+").small().ghost().label(tr("+ Extrait", "+ Snippet")).on_click(cx.listener(|t, _, w, cx| {
            t.list.push(Snippet { id: uuid(), name: tr("Nouvel extrait", "New snippet").into(), ..Default::default() });
            t.at = t.list.len() - 1;
            t.show(w, cx);
        })))).child(div().id("l").flex_1().overflow_y_scroll().children(self.list.iter().enumerate().map(|(i, s)| {
            h_flex().id(i).h(px(30.)).px_3().text_sm().when(i == self.at, |d| d.bg(cx.theme().list_active)).child(div().flex_1().truncate().child(s.name.clone())).child(note(s.engine.clone(), cx)).on_click(cx.listener(move |t, _, w, cx| {
                t.at = i;
                t.show(w, cx);
            }))
        })));
        let right = v_flex()
            .size_full()
            .border_l_1()
            .border_color(cx.theme().border)
            .when(cur.is_some(), |d| {
                d.child(
                    bar(cx)
                        .child(div().w(px(260.)).child(Input::new(&self.name).small()))
                        .child(choice("eng", shown, engines, move |e, _, cx| {
                            this.update(cx, |t, cx| {
                                let i = t.at;
                                t.list[i].engine = e;
                                t.store(cx);
                            })
                        }))
                        .child(div().flex_1())
                        .child(Button::new("save").small().primary().label(tr("Enregistrer", "Save")).on_click(cx.listener(|t, _, w, cx| {
                            t.store(cx);
                            toast(tr("Extrait enregistré", "Snippet saved"), w, cx);
                        })))
                        .child(Button::new("del").small().ghost().icon(Icon::new(I::Trash)).on_click(cx.listener(|t, _, w, cx| {
                            let s = t.list.remove(t.at);
                            core(cx).store.delete_snippet(&s.id).ok();
                            t.at = t.at.saturating_sub(1);
                            t.show(w, cx);
                        }))),
                )
                .child(div().px_3().py_1().child(note(tr("Dans l'éditeur, tapez le nom de l'extrait pour l'insérer par la complétion.", "In the editor, type the snippet name to insert it from completion."), cx)))
                .child(div().flex_1().min_h_0().child(self.body.clone()))
            })
            .when(cur.is_none(), |d| d.child(div().p_4().child(note(tr("Aucun extrait. Créez-en un pour vos requêtes courantes.", "No snippet yet. Create one for your usual queries."), cx))));
        h_resizable("sn").child(resizable_panel().size(px(260.)).child(left)).child(resizable_panel().child(right))
    }
}

// ------------------------------------------------ connexions (CNX-07, CNX-08)

pub fn connections_file(window: &mut Window, cx: &mut App) {
    dialog(window, cx, |d, _, cx| {
        d.title(tr("Connexions", "Connections")).w(px(520.)).child(
            v_flex()
                .gap_3()
                .child(note(tr("Le fichier d'export ne contient aucun mot de passe.", "The export file never contains a password."), cx))
                .child(Button::new("exp").small().label(tr("Exporter vers un fichier…", "Export to a file…")).on_click(|_, w, cx| {
                    w.close_dialog(cx);
                    pick_save("connexions-rustquery.json", w, cx, |p, w, cx| match config::export_connections(&core(cx).conns).and_then(|s| Ok(std::fs::write(&p, s)?)) {
                        Ok(()) => toast(p.display().to_string(), w, cx),
                        Err(e) => show_error(tr("Export", "Export"), &e, w, cx),
                    });
                }))
                .child(Button::new("imp").small().label(tr("Importer un fichier RustQuery ou Navicat (.ncx)…", "Import a RustQuery or Navicat file (.ncx)…")).on_click(|_, w, cx| {
                    w.close_dialog(cx);
                    pick_file(w, cx, false, |p, w, cx| {
                        let r = std::fs::read_to_string(&p).map_err(Error::from).and_then(|s| if s.trim_start().starts_with('<') { config::import_navicat(&s) } else { config::import_connections(&s).map(|v| (v, vec![])) });
                        match r {
                            Ok((v, notes)) => {
                                let n = v.len();
                                for c in &v {
                                    core(cx).store.save_connection(c).ok();
                                }
                                crate::query::touch(cx);
                                toast(format!("{n} {}\n{}", tr("connexion(s) importée(s), mots de passe à saisir", "connection(s) imported, passwords to be entered"), notes.join("\n")), w, cx);
                            }
                            Err(e) => show_error("Import", &e, w, cx),
                        }
                    });
                })),
        )
    });
}

// ------------------------------------------------ projet Git

pub fn project(window: &mut Window, cx: &mut App) {
    let dir = core(cx).store.get::<String>("project").unwrap_or_default();
    let input = text(dir, tr("Dossier du projet", "Project folder"), window, cx);
    dialog(window, cx, move |d, _, cx| {
        let (a, b) = (input.clone(), input.clone());
        let go = |save: bool, i: Entity<InputState>| {
            move |_: &ClickEvent, w: &mut Window, cx: &mut App| {
                let dir = val(&i, cx);
                if dir.trim().is_empty() {
                    return warn(tr("Choisissez un dossier", "Choose a folder"), w, cx);
                }
                let st = core(cx).store.clone();
                st.set("project", &dir).ok();
                let r = if save { rustquery_core::project::save(&st, Path::new(&dir)) } else { rustquery_core::project::load(&st, Path::new(&dir)) };
                w.close_dialog(cx);
                match r {
                    Ok(n) => {
                        crate::query::touch(cx);
                        toast(format!("{n} {}", if save { tr("fichiers écrits", "files written") } else { tr("éléments lus", "items read") }), w, cx)
                    }
                    Err(e) => show_error(tr("Projet", "Project"), &e, w, cx),
                }
            }
        };
        d.title(tr("Projet à suivre dans Git", "Project to track in Git")).w(px(560.)).child(
            v_flex()
                .gap_3()
                .child(note(tr("Requêtes, extraits, modèles et connexions (sans mot de passe) deviennent des fichiers texte, un par élément, à partager avec Git.", "Queries, snippets, models and connections (without passwords) become text files, one per item, to share through Git."), cx))
                .child(path_field("dir", &input, false, true))
                .child(h_flex().justify_end().gap_2().child(Button::new("load").small().label(tr("Lire le dossier", "Read the folder")).on_click(go(false, a))).child(Button::new("save").small().primary().label(tr("Écrire dans le dossier", "Write to the folder")).on_click(go(true, b)))),
        )
    });
}div().whitespace_nowrap()Historique, extraits, fichiers de connexions et projet Git.

use crate::prelude::*;
use crate::query::{uuid, Code};
use crate::workspace::open_page;
use rustquery_core::config;
use rustquery_core::store::{HistoryItem, Snippet};

// ------------------------------------------------ historique (REQ-06)

struct History {
    search: Entity<InputState>,
    rows: Arc<Vec<HistoryItem>>,
    at: Option<usize>,
    n: usize,
    _sub: Subscription,
}

pub fn history(window: &mut Window, cx: &mut App) {
    let p = cx.new(|cx| {
        let search = text("", tr("Chercher dans les requêtes…", "Search queries…"), window, cx);
        let _sub = cx.subscribe_in(&search, window, |t: &mut History, _, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::Change) {
                t.load(w, cx);
            }
        });
        let mut h = History { search, rows: Default::default(), at: None, n: 0, _sub };
        h.load(window, cx);
        h
    });
    open_page(p, window, cx);
}

impl History {
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.n += 1;
        let (n, s, q) = (self.n, core(cx).store.clone(), val(&self.search, cx));
        bg(window, cx, async move { tokio::task::spawn_blocking(move || s.history(&q, None, 1000).unwrap_or_default()).await.unwrap_or_default() }, move |t: &mut Self, r, _, _| {
            if t.n == n {
                t.rows = Arc::new(r);
                t.at = None;
            }
        });
    }
}

impl Page for History {
    fn title(&self, _: &App) -> Str {
        tr("Historique", "History").into()
    }
    fn icon(&self) -> I {
        I::FileClock
    }
    fn key(&self) -> String {
        "history".into()
    }
    fn on(&mut self, c: crate::cmd::Cmd, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(c, crate::cmd::Cmd::Refresh) {
            self.load(window, cx)
        }
    }
}

impl Render for History {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.clone();
        let at = self.at;
        let this = cx.entity();
        let list = gpui::uniform_list("h", rows.len(), move |r, _, cx| {
            r.map(|i| {
                let h = &rows[i];
                let this = this.clone();
                let when = chrono::DateTime::parse_from_rfc3339(&h.at).map(|d| d.with_timezone(&chrono::Local).format("%d/%m/%Y %H:%M:%S").to_string()).unwrap_or(h.at.clone());
                h_flex()
                    .id(i)
                    .h(px(28.))
                    .px_3()
                    .gap_3()
                    .text_sm()
                    .when(at == Some(i), |d| d.bg(cx.theme().list_active))
                    .hover(|d| d.bg(cx.theme().list_hover))
                    .child(div().w(px(140.)).flex_shrink_0().text_color(cx.theme().muted_foreground).child(when))
                    .child(div().w(px(200.)).flex_shrink_0().truncate().child(format!("{} ▸ {}", h.conn_name, h.db)))
                    .child(div().w(px(70.)).flex_shrink_0().text_right().child(ms(h.ms.max(0) as u128)))
                    .child(div().w(px(90.)).flex_shrink_0().text_right().text_color(if h.error.is_some() { cx.theme().danger } else { cx.theme().foreground }).child(if h.error.is_some() { tr("erreur", "error").into() } else { count(h.rows.max(0) as u64) }))
                    .child(div().flex_1().min_w_0().truncate().font_family(cx.theme().mono_font_family.clone()).child(h.sql.split_whitespace().take(60).collect::<Vec<_>>().join(" ")))
                    .on_click(move |e, w, cx| {
                        this.update(cx, |t, cx| {
                            t.at = Some(i);
                            if e.click_count() > 1 {
                                t.open(w, cx);
                            }
                            cx.notify();
                        })
                    })
            })
            .collect()
        })
        .size_full();
        let cur = self.at.and_then(|i| self.rows.get(i)).cloned();
        v_flex()
            .size_full()
            .child(
                bar(cx)
                    .child(div().w(px(360.)).child(Input::new(&self.search).small().cleanable(true)))
                    .child(note(format!("{} {}", self.rows.len(), if self.rows.len() < 2 { tr("requête", "query") } else { tr("requêtes", "queries") }), cx))
                    .child(div().flex_1())
                    .child(Button::new("open").small().primary().label(tr("Ouvrir dans un onglet", "Open in a tab")).disabled(cur.is_none()).on_click(cx.listener(|t, _, w, cx| t.open(w, cx))))
                    .child(Button::new("copy").small().label(tr("Copier", "Copy")).disabled(cur.is_none()).on_click(cx.listener(|t, _, _, cx| {
                        if let Some(h) = t.at.and_then(|i| t.rows.get(i)) {
                            copy_text(h.sql.clone(), cx);
                        }
                    })))
                    .child(Button::new("clear").small().ghost().label(tr("Tout effacer…", "Clear all…")).on_click(cx.listener(|_, _, w, cx| {
                        let this = cx.entity();
                        confirm(tr("Effacer l'historique", "Clear history"), tr("Toutes les requêtes passées seront oubliées.", "All past queries will be forgotten.").into(), tr("Effacer", "Clear"), true, w, cx, move |w, cx| {
                            core(cx).store.clear_history().ok();
                            this.update(cx, |t, cx| t.load(w, cx));
                        }, |_, _| {});
                    }))),
            )
            .child(div().flex_1().min_h_0().child(list))
            .when_some(cur, |d, h| {
                d.child(div().id("sql").h(px(200.)).overflow_y_scroll().p_3().border_t_1().border_color(cx.theme().border).text_sm().child(v_flex().gap_2().when_some(h.error.clone(), |d, e| d.child(banner(e, true, cx))).child(div().font_family(cx.theme().mono_font_family.clone()).whitespace_normal().child(h.sql.clone()))))
            })
    }
}

impl History {
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(h) = self.at.and_then(|i| self.rows.get(i)).cloned() else { return };
        window.defer(cx, move |w, cx| {
            if crate::query::open(&h.conn_id, &h.db, "", &h.sql, false, w, cx).is_none() {
                warn(tr("Cette connexion n'existe plus", "This connection no longer exists"), w, cx);
            }
        });
    }
}

// ------------------------------------------------ extraits (REQ-10)

struct Snippets {
    list: Vec<Snippet>,
    at: usize,
    name: Entity<InputState>,
    body: Entity<Code>,
}

pub fn snippets(window: &mut Window, cx: &mut App) {
    let p = cx.new(|cx| {
        let list = core(cx).store.snippets(None).unwrap_or_default();
        let mut s = Snippets { list, at: 0, name: text("", tr("Nom", "Name"), window, cx), body: cx.new(|cx| Code::new(Engine::Postgres, "", "", window, cx)) };
        s.show(window, cx);
        s
    });
    open_page(p, window, cx);
}

impl Snippets {
    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = self.list.get(self.at).cloned().unwrap_or_default();
        set_val(&self.name, s.name, window, cx);
        self.body.update(cx, |b, cx| b.set_text(&s.body, window, cx));
        cx.notify();
    }
    fn store(&mut self, cx: &mut Context<Self>) {
        let (n, b) = (val(&self.name, cx), self.body.read(cx).text(cx));
        if let Some(s) = self.list.get_mut(self.at) {
            s.name = n;
            s.body = b;
            core(cx).store.save_snippet(s).ok();
        }
        cx.notify();
    }
}

impl Page for Snippets {
    fn title(&self, _: &App) -> Str {
        tr("Extraits", "Snippets").into()
    }
    fn icon(&self) -> I {
        I::TextQuote
    }
    fn key(&self) -> String {
        "snippets".into()
    }
    fn on(&mut self, c: crate::cmd::Cmd, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(c, crate::cmd::Cmd::Save) {
            self.store(cx);
        }
    }
}

impl Render for Snippets {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut engines: Vec<(Str, String)> = vec![(tr("Tous les moteurs", "All engines").into(), String::new())];
        engines.extend(Engine::ALL.iter().map(|e| (Str::from(e.label()), serde_json::to_value(e).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default())));
        let cur = self.list.get(self.at).cloned();
        let shown = cur.as_ref().and_then(|c| engines.iter().find(|e| e.1 == c.engine)).map(|e| e.0.clone()).unwrap_or_default();
        let this = cx.entity();
        let left = v_flex().size_full().child(bar(cx).child(Button::new("+").small().ghost().label(tr("+ Extrait", "+ Snippet")).on_click(cx.listener(|t, _, w, cx| {
            t.list.push(Snippet { id: uuid(), name: tr("Nouvel extrait", "New snippet").into(), ..Default::default() });
            t.at = t.list.len() - 1;
            t.show(w, cx);
        })))).child(div().id("l").flex_1().overflow_y_scroll().children(self.list.iter().enumerate().map(|(i, s)| {
            h_flex().id(i).h(px(30.)).px_3().text_sm().when(i == self.at, |d| d.bg(cx.theme().list_active)).child(div().flex_1().truncate().child(s.name.clone())).child(note(s.engine.clone(), cx)).on_click(cx.listener(move |t, _, w, cx| {
                t.at = i;
                t.show(w, cx);
            }))
        })));
        let right = v_flex()
            .size_full()
            .border_l_1()
            .border_color(cx.theme().border)
            .when(cur.is_some(), |d| {
                d.child(
                    bar(cx)
                        .child(div().w(px(260.)).child(Input::new(&self.name).small()))
                        .child(choice("eng", shown, engines, move |e, _, cx| {
                            this.update(cx, |t, cx| {
                                let i = t.at;
                                t.list[i].engine = e;
                                t.store(cx);
                            })
                        }))
                        .child(div().flex_1())
                        .child(Button::new("save").small().primary().label(tr("Enregistrer", "Save")).on_click(cx.listener(|t, _, w, cx| {
                            t.store(cx);
                            toast(tr("Extrait enregistré", "Snippet saved"), w, cx);
                        })))
                        .child(Button::new("del").small().ghost().icon(Icon::new(I::Trash)).on_click(cx.listener(|t, _, w, cx| {
                            let s = t.list.remove(t.at);
                            core(cx).store.delete_snippet(&s.id).ok();
                            t.at = t.at.saturating_sub(1);
                            t.show(w, cx);
                        }))),
                )
                .child(div().px_3().py_1().child(note(tr("Dans l'éditeur, tapez le nom de l'extrait pour l'insérer par la complétion.", "In the editor, type the snippet name to insert it from completion."), cx)))
                .child(div().flex_1().min_h_0().child(self.body.clone()))
            })
            .when(cur.is_none(), |d| d.child(div().p_4().child(note(tr("Aucun extrait. Créez-en un pour vos requêtes courantes.", "No snippet yet. Create one for your usual queries."), cx))));
        h_resizable("sn").child(resizable_panel().size(px(260.)).child(left)).child(resizable_panel().child(right))
    }
}

// ------------------------------------------------ connexions (CNX-07, CNX-08)

pub fn connections_file(window: &mut Window, cx: &mut App) {
    dialog(window, cx, |d, _, cx| {
        d.title(tr("Connexions", "Connections")).w(px(520.)).child(
            v_flex()
                .gap_3()
                .child(note(tr("Le fichier d'export ne contient aucun mot de passe.", "The export file never contains a password."), cx))
                .child(Button::new("exp").small().label(tr("Exporter vers un fichier…", "Export to a file…")).on_click(|_, w, cx| {
                    w.close_dialog(cx);
                    pick_save("connexions-rustquery.json", w, cx, |p, w, cx| match config::export_connections(&core(cx).conns).and_then(|s| Ok(std::fs::write(&p, s)?)) {
                        Ok(()) => toast(p.display().to_string(), w, cx),
                        Err(e) => show_error(tr("Export", "Export"), &e, w, cx),
                    });
                }))
                .child(Button::new("imp").small().label(tr("Importer un fichier RustQuery ou Navicat (.ncx)…", "Import a RustQuery or Navicat file (.ncx)…")).on_click(|_, w, cx| {
                    w.close_dialog(cx);
                    pick_file(w, cx, false, |p, w, cx| {
                        let r = std::fs::read_to_string(&p).map_err(Error::from).and_then(|s| if s.trim_start().starts_with('<') { config::import_navicat(&s) } else { config::import_connections(&s).map(|v| (v, vec![])) });
                        match r {
                            Ok((v, notes)) => {
                                let n = v.len();
                                for c in &v {
                                    core(cx).store.save_connection(c).ok();
                                }
                                crate::query::touch(cx);
                                toast(format!("{n} {}\n{}", tr("connexion(s) importée(s), mots de passe à saisir", "connection(s) imported, passwords to be entered"), notes.join("\n")), w, cx);
                            }
                            Err(e) => show_error("Import", &e, w, cx),
                        }
                    });
                })),
        )
    });
}

// ------------------------------------------------ projet Git

pub fn project(window: &mut Window, cx: &mut App) {
    let dir = core(cx).store.get::<String>("project").unwrap_or_default();
    let input = text(dir, tr("Dossier du projet", "Project folder"), window, cx);
    dialog(window, cx, move |d, _, cx| {
        let (a, b) = (input.clone(), input.clone());
        let go = |save: bool, i: Entity<InputState>| {
            move |_: &ClickEvent, w: &mut Window, cx: &mut App| {
                let dir = val(&i, cx);
                if dir.trim().is_empty() {
                    return warn(tr("Choisissez un dossier", "Choose a folder"), w, cx);
                }
                let st = core(cx).store.clone();
                st.set("project", &dir).ok();
                let r = if save { rustquery_core::project::save(&st, Path::new(&dir)) } else { rustquery_core::project::load(&st, Path::new(&dir)) };
                w.close_dialog(cx);
                match r {
                    Ok(n) => {
                        crate::query::touch(cx);
                        toast(format!("{n} {}", if save { tr("fichiers écrits", "files written") } else { tr("éléments lus", "items read") }), w, cx)
                    }
                    Err(e) => show_error(tr("Projet", "Project"), &e, w, cx),
                }
            }
        };
        d.title(tr("Projet à suivre dans Git", "Project to track in Git")).w(px(560.)).child(
            v_flex()
                .gap_3()
                .child(note(tr("Requêtes, extraits, modèles et connexions (sans mot de passe) deviennent des fichiers texte, un par élément, à partager avec Git.", "Queries, snippets, models and connections (without passwords) become text files, one per item, to share through Git."), cx))
                .child(path_field("dir", &input, false, true))
                .child(h_flex().justify_end().gap_2().child(Button::new("load").small().label(tr("Lire le dossier", "Read the folder")).on_click(go(false, a))).child(Button::new("save").small().primary().label(tr("Écrire dans le dossier", "Write to the folder")).on_click(go(true, b)))),
        )
    });
}
