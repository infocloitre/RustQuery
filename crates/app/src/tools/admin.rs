//! Sauvegarde et restauration (OUT-08), surveillance (OUT-11), utilisateurs et droits (STR-06).

use super::place::{place, Moved, Place};
use crate::cmd::Cmd;
use crate::prelude::*;
use crate::workspace::open_page;
use rustquery_core::backup::{self, Method};
use rustquery_core::monitor;
use rustquery_core::users::{self, Change, Grant, Principal};

// ------------------------------------------------ sauvegarde

struct Backup {
    place: Entity<Place>,
    restore: bool,
    method: Method,
    structure_only: bool,
    clean: bool,
    path: Entity<InputState>,
    tools: Entity<InputState>,
    _sub: Subscription,
}

pub fn backup(conn: &str, db: &str, window: &mut Window, cx: &mut App) {
    let pl = place(conn, db, "", window, cx);
    pl.update(cx, |p, _| p.with_schema = false);
    let p = cx.new(|cx| {
        let _sub = cx.subscribe_in(&pl, window, |t: &mut Backup, _, _: &Moved, w, cx| t.name(w, cx));
        let tools = core(cx).store.get::<String>("tools").unwrap_or_default();
        Backup { place: pl, restore: false, method: Method::Native, structure_only: false, clean: false, path: text("", tr("Fichier", "File"), window, cx), tools: text(tools, tr("trouvé automatiquement", "found automatically"), window, cx), _sub }
    });
    open_page(p, window, cx);
}

impl Backup {
    /// Propose un nom de fichier tant que rien n'a été choisi.
    fn name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.place.read(cx);
        let (e, db) = (p.engine(cx), p.db.clone());
        if self.restore || db.is_empty() {
            return;
        }
        let old = val(&self.path, cx);
        let dir = Path::new(&old).parent().filter(|d| !d.as_os_str().is_empty()).map(|d| d.to_path_buf()).unwrap_or(std::env::var_os("USERPROFILE").or(std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default());
        // Le chemin d'un BACKUP DATABASE est lu par le serveur, pas par ce poste.
        let f = format!("{db}-{}.{}", chrono::Local::now().format("%Y-%m-%d"), backup::extension(e, self.method));
        let v = if e == Engine::SqlServer && self.method == Method::Native { f } else { dir.join(f).display().to_string() };
        set_val(&self.path, v, window, cx);
    }

    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.place.read(cx);
        let (id, db, path) = (p.conn.clone(), p.db.clone(), val(&self.path, cx));
        let Some(cfg) = core(cx).conn(&id).cloned() else { return };
        if path.trim().is_empty() || db.is_empty() {
            return warn(tr("Choisissez une base et un fichier", "Choose a database and a file"), window, cx);
        }
        let tools = val(&self.tools, cx);
        core(cx).store.set("tools", &tools).ok();
        let o = backup::Options { method: self.method, tools, structure_only: self.structure_only, clean: self.clean };
        let restore = self.restore;
        let run = move |window: &mut Window, cx: &mut App| {
            let (cfg, db, path, o) = (cfg.clone(), db.clone(), path.clone(), o.clone());
            let (c, d) = (cfg.id.clone(), db.clone());
            let vault = core(cx).vault.clone();
            super::job(if restore { tr("Restauration", "Restore") } else { tr("Sauvegarde", "Backup") }, window, cx, |p, cancel| async move {
                let sec = rustquery_core::entra::secrets(&vault, &cfg).await?;
                let log = |l: &str| {
                    p.text(l.to_string());
                    p.log(l);
                };
                if restore {
                    backup::restore(&cfg, &sec, &db, &path, &o, &log, &cancel).await?;
                    Ok(format!("{path} → {db}"))
                } else {
                    backup::backup(&cfg, &sec, &db, &path, &o, &log, &cancel).await?;
                    let size = std::fs::metadata(&path).map(|m| format!(" · {}", monitor::bytes(m.len() as f64))).unwrap_or_default();
                    Ok(format!("{db} → {path}{size}"))
                }
            }, move |ok, w, cx| {
                if restore && ok {
                    if let Some(s) = core(cx).sessions.get(&c) {
                        s.refresh(&d);
                    }
                    super::refresh(&c, &d, w, cx);
                }
            });
        };
        if !restore {
            return window.defer(cx, run);
        }
        let p = self.place.read(cx);
        let (label, word) = (format!("{} ▸ {}", core(cx).conn(&id).map(|c| c.label()).unwrap_or_default(), p.db), p.db.clone());
        let msg = format!("{label}\n{}", tr("La restauration écrit dans cette base et peut remplacer son contenu.", "Restoring writes into this database and may replace its content."));
        window.defer(cx, move |w, cx| confirm_typed(tr("Restaurer", "Restore"), msg, word, w, cx, run));
    }
}

impl Page for Backup {
    fn title(&self, _: &App) -> Str {
        tr("Sauvegarde", "Backup").into()
    }
    fn icon(&self) -> I {
        I::Archive
    }
}

impl Render for Backup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let e = self.place.read(cx).engine(cx);
        let native = match e {
            Engine::SqlServer => "BACKUP DATABASE",
            e => backup::tool_name(e, self.restore),
        };
        let tab = |r: bool, l: &'static str| Button::new(l).small().label(l).selected(self.restore == r).on_click(cx.listener(move |t, _, w, cx| {
            t.restore = r;
            t.name(w, cx);
            cx.notify();
        }));
        let this = cx.entity();
        let (a, b): (Str, Str) = (native.into(), tr("Script RustQuery (sans outil externe)", "RustQuery script (no external tool)").into());
        let found = (e != Engine::SqlServer && self.method == Method::Native).then(|| backup::find_tool(native, &val(&self.tools, cx)));
        let ro = core(cx).conn(&self.place.read(cx).conn).is_some_and(|c| c.read_only);
        div().id("bk").size_full().overflow_y_scroll().p_4().child(
            v_flex()
                .gap_3()
                .max_w(px(760.))
                .child(h_flex().gap_2().child(tab(false, tr("Sauvegarder", "Back up"))).child(tab(true, tr("Restaurer", "Restore"))))
                .child(field(tr("Base", "Database"), self.place.clone()))
                .child(field(tr("Méthode", "Method"), choice("m", if self.method == Method::Native { a.clone() } else { b.clone() }, vec![(a, Method::Native), (b, Method::Script)], move |m, w, cx| {
                    this.update(cx, |t, cx| {
                        t.method = m;
                        t.name(w, cx);
                        cx.notify();
                    })
                })))
                .when(e != Engine::SqlServer && self.method == Method::Native, |d| d.child(field(tr("Dossier des outils", "Tools folder"), path_field("td", &self.tools, false, true))))
                .when_some(found, |d, f| match f {
                    Some(p) => d.child(note(format!("{} : {}", tr("Outil trouvé", "Tool found"), p.display()), cx)),
                    None => d.child(banner(format!("{native} {}", tr("est introuvable. Indiquez son dossier, ou choisissez le script RustQuery.", "was not found. Give its folder, or choose the RustQuery script.")), true, cx)),
                })
                .child(field(tr("Fichier", "File"), path_field("f", &self.path, !self.restore, false)))
                .when(e == Engine::SqlServer && self.method == Method::Native, |d| d.child(note(tr("Le fichier .bak est lu et écrit par le serveur : le chemin est celui du serveur.", "The .bak file is read and written by the server: the path is the server's."), cx)))
                .when(!self.restore, |d| d.child(Checkbox::new("so").label(tr("Structure seulement, sans les données", "Structure only, without data")).checked(self.structure_only).on_click(cx.listener(|t, v: &bool, _, cx| {
                    t.structure_only = *v;
                    cx.notify();
                }))))
                .when(self.restore, |d| d.child(Checkbox::new("cl").label(tr("Supprimer d'abord les objets existants", "Drop existing objects first")).checked(self.clean).on_click(cx.listener(|t, v: &bool, _, cx| {
                    t.clean = *v;
                    cx.notify();
                }))))
                .when(self.restore && ro, |d| d.child(banner(tr("Connexion en lecture seule : la restauration est bloquée.", "Read-only connection: restoring is blocked."), true, cx)))
                .child(h_flex().child(Button::new("go").primary().small().label(if self.restore { tr("Restaurer…", "Restore…") } else { tr("Sauvegarder", "Back up") }).disabled(self.restore && ro).on_click(cx.listener(|t, _, w, cx| t.go(w, cx))))),
        )
    }
}

// ------------------------------------------------ surveillance

struct Monitor {
    conn: String,
    data: monitor::Overview,
    rates: HashMap<String, f64>,
    sizes: Vec<(String, u64, u64)>,
    error: Option<Error>,
    last: Option<std::time::Instant>,
    paused: bool,
    alive: bool,
    slow: bool,
}

pub fn monitor(conn: &str, window: &mut Window, cx: &mut App) {
    let c = conn.to_string();
    let p = cx.new(|cx| {
        let mut m = Monitor { conn: c, data: Default::default(), rates: HashMap::new(), sizes: vec![], error: None, last: None, paused: false, alive: true, slow: false };
        m.load(window, cx);
        poll(window, cx, 2000, |t: &mut Monitor, w, cx| {
            if !t.paused && !t.slow && t.error.is_none() {
                t.load(w, cx);
            }
            t.alive
        });
        m
    });
    open_page(p, window, cx);
}

impl Monitor {
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.slow = true;
        let first = self.last.is_none();
        let this = cx.entity();
        let id = self.conn.clone();
        window.defer(cx, move |w, cx| {
            with_session(&id, w, cx, move |s, w, cx| {
                this.update(cx, |_, cx| {
                    let s2 = s.clone();
                    bg(w, cx, async move { monitor::overview(&s).await }, |t: &mut Self, r, _, _| {
                        t.slow = false;
                        match r {
                            Ok(d) => {
                                let now = std::time::Instant::now();
                                if let Some(l) = t.last {
                                    let dt = now.duration_since(l).as_secs_f64().max(0.1);
                                    for m in &d.metrics {
                                        let old = t.data.metrics.iter().find(|x| x.label == m.label).and_then(|x| x.counter);
                                        if let (Some(a), Some(b)) = (old, m.counter) {
                                            t.rates.insert(m.label.clone(), (b - a).max(0.) / dt);
                                        }
                                    }
                                }
                                t.last = Some(now);
                                t.data = d;
                                t.error = None;
                            }
                            Err(e) => t.error = Some(e),
                        }
                    });
                    if first {
                        bg(w, cx, async move { monitor::sizes(&s2, &s2.default_db()).await }, |t: &mut Self, r, _, _| t.sizes = r.unwrap_or_default());
                    }
                })
            })
        });
    }
}

impl Page for Monitor {
    fn title(&self, _: &App) -> Str {
        tr("Surveillance", "Monitoring").into()
    }
    fn icon(&self) -> I {
        I::Activity
    }
    fn conn(&self) -> Option<String> {
        Some(self.conn.clone())
    }
    fn key(&self) -> String {
        format!("monitor:{}", self.conn)
    }
    fn on(&mut self, c: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(c, Cmd::Refresh) {
            self.error = None;
            self.load(window, cx);
        }
    }
    fn closing(&mut self, _: &mut Context<Self>) {
        self.alive = false;
    }
}

impl Render for Monitor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let max = self.sizes.iter().map(|s| s.1).max().unwrap_or(1).max(1);
        let ro = core(cx).conn(&self.conn).is_some_and(|c| c.read_only);
        div().id("mon").size_full().overflow_y_scroll().p_4().child(
            v_flex()
                .gap_3()
                .child(h_flex().gap_2().child(Button::new("p").small().icon(Icon::new(if self.paused { I::Play } else { I::Pause })).label(if self.paused { tr("Reprendre", "Resume") } else { tr("Suspendre", "Pause") }).on_click(cx.listener(|t, _, _, cx| {
                    t.paused = !t.paused;
                    cx.notify();
                }))).child(note(tr("Mise à jour toutes les deux secondes", "Updated every two seconds"), cx)))
                .when_some(self.error.as_ref(), |d, e| d.child(banner(e.full(), true, cx)))
                .child(h_flex().items_stretch().gap_2().flex_wrap().children(self.data.metrics.iter().map(|m| {
                    v_flex().p_3().min_w(px(170.)).rounded(cx.theme().radius).border_1().border_color(cx.theme().border).child(div().text_xs().text_color(cx.theme().muted_foreground).child(m.label.clone())).child(div().text_lg().font_semibold().child(m.value.clone())).when_some(self.rates.get(&m.label), |d, r| d.child(note(format!("{r:.1}/s"), cx)))
                })))
                .child(section(format!("Sessions ({})", self.data.sessions.len()), cx))
                .child(v_flex().children(self.data.sessions.iter().enumerate().map(|(i, s)| {
                    let id = s.id.clone();
                    h_flex()
                        .h(px(30.))
                        .gap_3()
                        .text_sm()
                        .border_b_1()
                        .border_color(cx.theme().border.opacity(0.5))
                        .child(div().w(px(80.)).child(s.id.clone()))
                        .child(div().w(px(120.)).truncate().child(s.user.clone()))
                        .child(div().w(px(120.)).truncate().child(s.database.clone()))
                        .child(div().w(px(130.)).truncate().child(s.client.clone()))
                        .child(div().w(px(150.)).truncate().when(!s.wait.is_empty(), |d| d.text_color(cx.theme().warning)).child({
                            let b = if s.blocked_by.is_empty() || s.blocked_by == "0" { String::new() } else { format!("{} {}", tr("bloquée par", "blocked by"), s.blocked_by) };
                            [s.state.clone(), s.wait.clone(), b].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ")
                        }))
                        .child(div().w(px(80.)).text_right().child(s.seconds.map(|n| monitor::duration(n as f64)).unwrap_or_default()))
                        .child(div().flex_1().min_w_0().truncate().font_family(cx.theme().mono_font_family.clone()).child(s.query.split_whitespace().collect::<Vec<_>>().join(" ")))
                        .child(Button::new(("kill", i)).xsmall().danger().outline().label(tr("Arrêter", "Kill")).disabled(ro).on_click(cx.listener(move |t, _, w, cx| {
                            let (c, id) = (t.conn.clone(), id.clone());
                            confirm(tr("Arrêter la session", "Kill session"), format!("Session {id}\n{}", tr("Sa transaction en cours sera annulée.", "Its current transaction will be rolled back.")), tr("Arrêter", "Kill"), true, w, cx, move |w, cx| {
                                let id = id.clone();
                                with_session(&c, w, cx, move |s, w, cx| {
                                    bg_app(w, cx, async move { monitor::kill(&s, &id).await }, |r, w, cx| match r {
                                        Ok(()) => toast(tr("Session arrêtée", "Session killed"), w, cx),
                                        Err(e) => show_error("Session", &e, w, cx),
                                    });
                                });
                            }, |_, _| {});
                        })))
                })))
                .when(!self.sizes.is_empty(), |d| {
                    d.child(section(tr("Tables les plus volumineuses", "Largest tables"), cx)).children(self.sizes.iter().take(20).map(|(n, b, r)| {
                        h_flex().h(px(24.)).gap_3().text_sm().child(div().w(px(260.)).truncate().child(n.clone())).child(div().w(px(300.)).child(div().h(px(8.)).rounded_sm().bg(cx.theme().info).w(relative(*b as f32 / max as f32)))).child(div().w(px(90.)).text_right().child(monitor::bytes(*b as f64))).child(note(format!("≈ {} {}", count(*r), tr("lignes", "rows")), cx))
                    }))
                }),
        )
    }
}

// ------------------------------------------------ utilisateurs

struct Users {
    place: Entity<Place>,
    list: Vec<Principal>,
    roles: Vec<String>,
    at: Option<usize>,
    grants: Vec<Grant>,
    error: Option<Error>,
    filter: Entity<InputState>,
    _subs: Vec<Subscription>,
}

pub fn users(conn: &str, db: &str, window: &mut Window, cx: &mut App) {
    let pl = place(conn, db, "", window, cx);
    pl.update(cx, |p, _| p.with_schema = false);
    let p = cx.new(|cx| {
        let filter = text("", tr("Filtrer…", "Filter…"), window, cx);
        let _subs = vec![cx.subscribe_in(&pl, window, |t: &mut Users, _, _: &Moved, w, cx| t.load(w, cx)), cx.subscribe(&filter, |_, _, _: &InputEvent, cx| cx.notify())];
        Users { place: pl, list: vec![], roles: vec![], at: None, grants: vec![], error: None, filter, _subs }
    });
    open_page(p, window, cx);
}

impl Users {
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.place.read(cx);
        let (Some(s), db) = (p.session(cx), p.db.clone()) else { return };
        self.error = None;
        bg(window, cx, async move { Ok::<_, Error>((users::principals(&s, &db).await?, users::roles(&s, &db).await.unwrap_or_default())) }, |t: &mut Self, r, w, cx| match r {
            Ok((l, r)) => {
                let keep = t.at.and_then(|i| t.list.get(i)).map(|p| (p.name.clone(), p.host.clone()));
                t.list = l;
                t.roles = r;
                t.at = keep.and_then(|k| t.list.iter().position(|p| (p.name.clone(), p.host.clone()) == k));
                t.show(w, cx);
            }
            Err(e) => t.error = Some(e),
        });
    }
    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grants.clear();
        let p = self.place.read(cx);
        let (Some(s), db, Some(who)) = (p.session(cx), p.db.clone(), self.at.and_then(|i| self.list.get(i)).cloned()) else { return };
        bg(window, cx, async move { users::grants(&s, &db, &who).await }, |t: &mut Self, r, _, _| match r {
            Ok(g) => t.grants = g,
            Err(e) => t.error = Some(e),
        });
        cx.notify();
    }
    /// Aperçu (mot de passe caché), puis exécution.
    fn change(&mut self, c: Change, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.place.read(cx);
        let (e, db, Some(s)) = (p.engine(cx), p.db.clone(), p.session(cx)) else { return };
        if s.cfg.read_only {
            return warn(tr("Connexion en lecture seule", "Read-only connection"), window, cx);
        }
        let sql = users::sql(e, &c, true).join(";\n");
        let this = cx.entity();
        window.defer(cx, move |w, cx| {
            super::preview_sql(tr("Utilisateurs et droits", "Users and rights"), e, sql, tr("Exécuter", "Run"), w, cx, move |w, cx| {
                let (s, db, c, this) = (s.clone(), db.clone(), c.clone(), this.clone());
                bg_app(w, cx, async move { users::apply(&s, &db, &[c]).await }, move |r, w, cx| match r {
                    Ok(()) => {
                        toast(tr("Terminé", "Done"), w, cx);
                        this.update(cx, |t, cx| t.load(w, cx));
                    }
                    Err(e) => show_error(tr("Droits", "Rights"), &e, w, cx),
                });
            })
        });
    }

    fn create(&mut self, role: bool, window: &mut Window, cx: &mut Context<Self>) {
        let e = self.place.read(cx).engine(cx);
        let db = self.place.read(cx).db.clone();
        let name = text("", tr("nom", "name"), window, cx);
        let host = text(if e == Engine::Mongo { db } else { "%".into() }, "", window, cx);
        let pass = secret("", window, cx);
        let this = cx.entity();
        window.open_dialog(cx, move |d, _, _| {
            let (n, h, p, this) = (name.clone(), host.clone(), pass.clone(), this.clone());
            d.title(if role { tr("Nouveau rôle", "New role") } else { tr("Nouvel utilisateur", "New user") }).w(px(480.)).child(
                v_flex()
                    .gap_2()
                    .child(field(tr("Nom", "Name"), Input::new(&name).small()))
                    .when(matches!(e, Engine::MySql | Engine::Mongo) && !role, |d| d.child(field(if e == Engine::MySql { tr("Depuis l'hôte", "From host") } else { tr("Base d'authentification", "Authentication database") }, Input::new(&host).small())))
                    .when(!role, |d| d.child(field(tr("Mot de passe", "Password"), Input::new(&pass).small().mask_toggle())))
                    .child(h_flex().justify_end().gap_2().pt_2().child(Button::new("no").small().label(tr("Annuler", "Cancel")).on_click(|_, w, cx| w.close_dialog(cx))).child(Button::new("ok").small().primary().label(tr("Créer…", "Create…")).on_click(move |_, w, cx| {
                        let who = Principal { name: val(&n, cx).trim().into(), host: if matches!(e, Engine::MySql | Engine::Mongo) { val(&h, cx) } else { String::new() }, role, login: !role, ..Default::default() };
                        if who.name.is_empty() {
                            return;
                        }
                        let c = Change::Create { who, password: val(&p, cx) };
                        w.close_dialog(cx);
                        this.update(cx, |t, cx| t.change(c, w, cx));
                    }))),
            )
        });
    }

    fn grant(&mut self, who: Principal, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.place.read(cx);
        let e = p.engine(cx);
        let on = text(match e {
            Engine::MySql => format!("`{}`.*", p.db),
            Engine::Mongo => p.db.clone(),
            Engine::Postgres => format!("ALL TABLES IN SCHEMA {}", e.default_schema()),
            Engine::SqlServer => format!("SCHEMA::{}", e.default_schema()),
        }, "", window, cx);
        let picked: Entity<HashSet<&'static str>> = cx.new(|_| HashSet::new());
        let this = cx.entity();
        window.open_dialog(cx, move |d, _, cx| {
            let (on2, picked2, who, this) = (on.clone(), picked.clone(), who.clone(), this.clone());
            let hint = match e {
                Engine::MySql => "`base`.*, `base`.`table`, *.*",
                Engine::Mongo => tr("nom de la base", "database name"),
                Engine::Postgres => "schema.table, ALL TABLES IN SCHEMA x",
                Engine::SqlServer => "schema.table, SCHEMA::x",
            };
            d.title(tr("Donner des droits", "Grant rights")).w(px(560.)).child(
                v_flex()
                    .gap_2()
                    .child(field(tr("Sur", "On"), Input::new(&on).small()))
                    .child(note(hint, cx))
                    .child(h_flex().gap_3().flex_wrap().children(users::privileges(e).iter().map(|p| {
                        let set = picked.clone();
                        let v = *p;
                        Checkbox::new(v).label(v).checked(picked.read(cx).contains(v)).on_click(move |on: &bool, w, cx| {
                            let on = *on;
                            set.update(cx, |s, _| if on { s.insert(v) } else { s.remove(v) });
                            w.refresh();
                        })
                    })))
                    .child(h_flex().justify_end().gap_2().pt_2().child(Button::new("no").small().label(tr("Annuler", "Cancel")).on_click(|_, w, cx| w.close_dialog(cx))).child(Button::new("ok").small().primary().label(tr("Donner…", "Grant…")).on_click(move |_, w, cx| {
                        let pr: Vec<String> = users::privileges(e).iter().filter(|p| picked2.read(cx).contains(*p)).map(|p| p.to_string()).collect();
                        if pr.is_empty() {
                            return warn(tr("Cochez au moins un droit", "Tick at least one right"), w, cx);
                        }
                        let c = Change::Grant { who: who.clone(), privileges: pr, on: val(&on2, cx) };
                        w.close_dialog(cx);
                        this.update(cx, |t, cx| t.change(c, w, cx));
                    }))),
            )
        });
    }
}

impl Page for Users {
    fn title(&self, _: &App) -> Str {
        tr("Utilisateurs", "Users").into()
    }
    fn icon(&self) -> I {
        I::Users
    }
    fn on(&mut self, c: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(c, Cmd::Refresh) {
            self.load(window, cx);
        }
    }
}

impl Render for Users {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let q = val(&self.filter, cx).to_lowercase();
        let who = self.at.and_then(|i| self.list.get(i)).cloned();
        let left = v_flex().size_full().child(div().p_2().child(Input::new(&self.filter).small())).child(div().id("l").flex_1().min_h_0().overflow_y_scroll().children(self.list.iter().enumerate().filter(|(_, p)| p.name.to_lowercase().contains(&q)).map(|(i, p)| {
            h_flex()
                .id(i)
                .h(px(30.))
                .px_3()
                .gap_2()
                .text_sm()
                .when(self.at == Some(i), |d| d.bg(cx.theme().list_active))
                .hover(|d| d.bg(cx.theme().list_hover))
                .child(Icon::new(if p.role { I::Users } else { I::User }).small())
                .child(div().flex_1().truncate().child(if p.host.is_empty() { p.name.clone() } else { format!("{}@{}", p.name, p.host) }))
                .when(p.admin, |d| d.child(note("admin", cx)))
                .on_click(cx.listener(move |t, _, w, cx| {
                    t.at = Some(i);
                    t.show(w, cx);
                }))
        })));
        let right = match who {
            None => div().p_4().child(note(tr("Choisissez un utilisateur ou un rôle.", "Choose a user or a role."), cx)).into_any_element(),
            Some(p) => {
                let (a, b, c, d) = (p.clone(), p.clone(), p.clone(), p.clone());
                let free: Vec<(Str, String)> = self.roles.iter().filter(|r| !p.member_of.contains(r) && **r != p.name).map(|r| (Str::from(r.clone()), r.clone())).collect();
                let this = cx.entity();
                div().id("r").size_full().overflow_y_scroll().p_4().child(
                    v_flex()
                        .gap_3()
                        .child(h_flex().gap_2().child(div().text_lg().font_semibold().flex_1().child(p.name.clone())).when(!p.role, |h| h.child(Button::new("pw").small().label(tr("Mot de passe…", "Password…")).on_click(cx.listener(move |_, _, w, cx| {
                            let (who, this) = (a.clone(), cx.entity());
                            let i = secret("", w, cx);
                            w.open_dialog(cx, move |d, _, _| {
                                let (i2, who, this) = (i.clone(), who.clone(), this.clone());
                                d.title(tr("Nouveau mot de passe", "New password")).w(px(420.)).child(v_flex().gap_3().child(Input::new(&i).mask_toggle()).child(h_flex().justify_end().child(Button::new("ok").small().primary().label(tr("Changer…", "Change…")).on_click(move |_, w, cx| {
                                    let c = Change::Password { who: who.clone(), password: val(&i2, cx) };
                                    w.close_dialog(cx);
                                    this.update(cx, |t, cx| t.change(c, w, cx));
                                }))))
                            });
                        })))).child(Button::new("drop").small().danger().outline().label(tr("Supprimer…", "Drop…")).on_click(cx.listener(move |t, _, w, cx| t.change(Change::Drop(b.clone()), w, cx)))))
                        .child(section(tr("Rôles", "Roles"), cx))
                        .child(h_flex().gap_2().flex_wrap().children(p.member_of.iter().enumerate().map(|(i, r)| {
                            let (who, role) = (c.clone(), r.clone());
                            h_flex().gap_1().px_2().rounded_full().bg(cx.theme().muted).text_sm().child(r.clone()).child(Button::new(("rr", i)).xsmall().ghost().icon(Icon::new(I::X)).on_click(cx.listener(move |t, _, w, cx| t.change(Change::RemoveRole { who: who.clone(), role: role.clone() }, w, cx))))
                        })).when(!free.is_empty(), |h| h.child(choice("addr", tr("Ajouter un rôle", "Add a role"), free, move |r, w, cx| {
                            let c = Change::AddRole { who: d.clone(), role: r };
                            this.update(cx, |t, cx| t.change(c, w, cx));
                        }))))
                        .child(h_flex().gap_3().child(section(tr("Droits", "Rights"), cx)).when(self.place.read(cx).engine(cx).is_sql(), |d| d.child({
                            let who = p.clone();
                            Button::new("gr").small().ghost().label(tr("+ Donner des droits", "+ Grant rights")).on_click(cx.listener(move |t, _, w, cx| t.grant(who.clone(), w, cx)))
                        })))
                        .children(self.grants.iter().enumerate().map(|(i, g)| {
                            let c = Change::Revoke { who: p.clone(), privileges: g.privileges.clone(), on: g.object.clone() };
                            h_flex().min_h(px(28.)).gap_3().text_sm().border_b_1().border_color(cx.theme().border.opacity(0.5)).child(div().w(px(260.)).truncate().child(g.object.clone())).child(div().flex_1().min_w_0().whitespace_normal().child(g.privileges.join(", "))).child(Button::new(("rv", i)).xsmall().ghost().label(tr("Retirer…", "Revoke…")).on_click(cx.listener(move |t, _, w, cx| t.change(c.clone(), w, cx))))
                        }))
                        .when(self.grants.is_empty(), |d| d.child(note(tr("Aucun droit direct.", "No direct right."), cx))),
                )
                .into_any_element()
            }
        };
        v_flex()
            .size_full()
            .child(bar(cx).child(self.place.clone()).child(div().flex_1()).child(Button::new("nu").small().primary().label(tr("+ Utilisateur", "+ User")).on_click(cx.listener(|t, _, w, cx| t.create(false, w, cx)))).child(Button::new("nr").small().label(tr("+ Rôle", "+ Role")).on_click(cx.listener(|t, _, w, cx| t.create(true, w, cx)))))
            .when_some(self.error.as_ref(), |d, e| d.child(banner(e.full(), true, cx)))
            .child(div().flex_1().min_h_0().child(h_resizable("us").child(resizable_panel().size(px(280.)).child(left)).child(resizable_panel().child(right))))
    }
}
