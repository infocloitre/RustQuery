//! Onglet d'une table ou d'une collection (DON-01 à DON-11).

use crate::cmd::Cmd;
use crate::docs::{DocEvent, Docs, How};
use crate::grid::{view_cell, Grid, GridEvent};
use crate::prelude::*;
use crate::workspace::open_page;
use rustquery_core::driver::{Conn, Event};
use rustquery_core::filter;
use rustquery_core::grid::{self as g, Stmt, Val, View};
use rustquery_core::result::ResultSet;
use rustquery_core::store::SavedQuery;
use tokio::sync::Mutex as AsyncMutex;

type Shared = Arc<AsyncMutex<Option<Box<dyn Conn>>>>;

pub struct DataPage {
    conn: String,
    pub t: TableRef,
    kind: ObjectKind,
    session: Option<Arc<Session>>,
    line: Shared,
    def: Option<TableDef>,
    grid: Option<Entity<Grid>>,
    docs: Option<Entity<Docs>>,
    /// Condition libre : elle montre aussi les filtres de colonne.
    condition: Entity<InputState>,
    /// Dernière condition reportée dans les filtres de colonne, ou écrite depuis eux.
    synced: String,
    /// Part de la condition qu'aucun filtre de colonne ne porte.
    rest: String,
    /// Distingue un onglet ouvert déjà filtré de l'onglet ordinaire de la même table.
    tag: String,
    /// Filtres posés à l'ouverture (navigation par clé étrangère).
    first: Vec<(String, String)>,
    sort: Option<(String, bool)>,
    offset: u64,
    limit: u64,
    total: Option<u64>,
    pub rows: usize,
    took: u128,
    loading: Option<CancellationToken>,
    error: Option<Error>,
    /// Filtres de la dernière lecture.
    last: String,
    form: bool,
    fields: Vec<(usize, Entity<InputState>)>,
    form_row: Option<usize>,
    _form_subs: Vec<Subscription>,
    _subs: Vec<Subscription>,
}

pub fn open(conn: &str, t: TableRef, kind: ObjectKind, first: Vec<(String, String)>, window: &mut Window, cx: &mut App) -> Option<Entity<DataPage>> {
    core(cx).conn(conn)?;
    let c = conn.to_string();
    let p = cx.new(|cx| DataPage::new(c, t, kind, first, window, cx));
    open_page(p.clone(), window, cx);
    Some(p)
}

impl DataPage {
    pub fn new(conn: String, t: TableRef, kind: ObjectKind, first: Vec<(String, String)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mongo = core(cx).conn(&conn).is_some_and(|c| c.engine == Engine::Mongo);
        let condition = text("", if mongo { tr("Filtre libre : { ville: \"Lyon\" }", "Free filter: { city: \"Lyon\" }") } else { tr("Condition libre : total > 100 AND ville = 'Lyon'", "Free condition: total > 100 AND city = 'Lyon'") }, window, cx);
        let _subs = vec![cx.subscribe_in(&condition, window, |t, _, e: &InputEvent, w, cx| {
            match e {
                InputEvent::PressEnter { .. } => {
                    t.import(w, cx);
                    t.reset(w, cx);
                }
                // Comme un filtre de colonne : quitter le champ applique ce qui a changé.
                InputEvent::Change if t.grid.is_some() && t.def.is_some() && !t.synced.is_empty() && val(&t.condition, cx).is_empty() => {
                    t.import(w, cx);
                    t.reset(w, cx);
                }
                InputEvent::Blur if t.grid.is_some() && t.def.is_some() && val(&t.condition, cx) != t.synced => {
                    t.import(w, cx);
                    if t.stamp(cx) != t.last {
                        t.reset(w, cx);
                    }
                }
                _ => {}
            }
        })];
        let limit = core(cx).set.page_size;
        let tag = if first.is_empty() { String::new() } else { format!("{first:?}") };
        let mut p = DataPage { synced: String::new(), rest: String::new(), tag, conn, t, kind, session: None, line: Default::default(), def: None, grid: None, docs: None, condition, first, sort: None, offset: 0, limit, total: None, rows: 0, took: 0, loading: None, error: None, last: String::new(), form: false, fields: vec![], form_row: None, _form_subs: vec![], _subs };
        p.load(true, window, cx);
        p
    }

    pub fn restore(s: &Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kind = serde_json::from_value(s.json["kind"].clone()).unwrap_or(ObjectKind::Table);
        let mut p = Self::new(s.conn.clone(), TableRef::new(&s.db, &s.schema, &s.name), kind, vec![], window, cx);
        // Pas de connexion ouverte d'office au démarrage : l'onglet attend « Actualiser ».
        if let Some(c) = &p.loading {
            c.cancel();
        }
        p.loading = None;
        if let Some(c) = s.json["condition"].as_str().filter(|c| !c.is_empty()) {
            set_val(&p.condition, c.to_string(), window, cx);
            p.tag = crate::query::uuid();
        }
        p
    }

    // ------------------------------------------------ condition libre et filtres de colonne

    /// Filtres et condition en vigueur, pour savoir si une lecture est utile.
    fn stamp(&self, cx: &App) -> String {
        let v = self.view(cx);
        format!("{:?}{}", v.filters, v.condition)
    }

    /// L'onglet ne montre plus ce qui l'a ouvert : un nouveau lien vers la même valeur aura le sien.
    fn changed(&mut self) {
        if !self.tag.is_empty() {
            self.tag = crate::query::uuid();
        }
    }

    /// Reporte la condition libre dans les filtres de colonne.
    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(g), Some(def)) = (&self.grid, &self.def) else { return };
        let cond = val(&self.condition, cx);
        if cond == self.synced {
            return;
        }
        let inputs: Vec<_> = g.read(cx).data(cx).filters.iter().map(|(n, i)| (n.clone(), i.clone())).collect();
        let names: Vec<String> = inputs.iter().map(|x| x.0.clone()).collect();
        let s = filter::split(self.engine(cx), def, &names, &cond);
        for (n, i) in inputs {
            let kind = def.column(&n).map(|c| c.kind).unwrap_or_default();
            let new = s.filters.iter().find(|x| x.0 == n).map(|x| x.1.clone()).unwrap_or_default();
            // Une saisie de même sens garde l'écriture de l'utilisateur.
            if g::parse_filter(&n, &val(&i, cx), kind) != g::parse_filter(&n, &new, kind) {
                set_val(&i, new, window, cx);
            }
        }
        self.rest = s.rest;
        self.synced = cond;
        self.changed();
    }

    /// Montre les filtres de colonne dans la condition libre.
    fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(def) = &self.def else { return };
        self.synced = filter::join(self.engine(cx), def, &self.view(cx).filters, &self.rest);
        set_val(&self.condition, self.synced.clone(), window, cx);
    }

    /// Enregistre la table filtrée et triée comme une requête.
    fn save_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sql = filter::query(self.engine(cx), &self.view(cx), &val(&self.condition, cx));
        let (conn, t) = (self.conn.clone(), self.t.clone());
        ask_text(tr("Enregistrer le filtre comme requête", "Save filter as query"), tr("Nom de la requête", "Query name"), format!("{} · {}", t.name, short(&val(&self.condition, cx), 40)), window, cx, move |name, w, cx| {
            let q = SavedQuery { id: crate::query::uuid(), conn_id: conn.clone(), db: t.db.clone(), schema: t.schema.clone(), name, sql: sql.clone() };
            if let Err(e) = core(cx).store.save_query(&q) {
                return show_error(tr("Enregistrement", "Save"), &e, w, cx);
            }
            crate::query::touch(cx);
            toast(tr("Requête enregistrée, à retrouver dans l'arbre sous « Requêtes enregistrées »", "Query saved, find it in the tree under \"Saved queries\""), w, cx);
        });
    }

    pub fn ready(&self) -> bool {
        self.loading.is_none() && self.def.is_some()
    }

    fn engine(&self, cx: &App) -> Engine {
        core(cx).conn(&self.conn).map(|c| c.engine).unwrap_or_default()
    }

    fn pending(&self, cx: &App) -> usize {
        self.grid.as_ref().map_or(0, |g| g.read(cx).data(cx).pending())
    }

    /// Demande avant de perdre des modifications en attente.
    fn guard(&mut self, window: &mut Window, cx: &mut Context<Self>, f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static) {
        let n = self.pending(cx);
        if n == 0 {
            return f(self, window, cx);
        }
        let this = cx.entity();
        confirm(tr("Modifications en attente", "Pending changes"), format!("{n} {}", tr("modification(s) non appliquée(s) seront perdues.", "unapplied change(s) will be lost.")), tr("Continuer", "Continue"), true, window, cx, move |w, cx| this.update(cx, |t, cx| f(t, w, cx)), |_, _| {});
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.guard(window, cx, |t, w, cx| {
            t.offset = 0;
            t.load(true, w, cx);
        });
    }

    fn view(&self, cx: &App) -> View {
        let texts = match &self.grid {
            Some(g) => g.read(cx).filter_texts(cx),
            None => self.first.clone(),
        };
        let kind = |c: &str| self.def.as_ref().and_then(|d| d.column(c)).map(|c| c.kind).unwrap_or_default();
        // Les filtres de colonne partent en paramètres ; seul le reste est lu tel quel.
        let condition = if self.grid.is_some() && self.def.is_some() { self.rest.clone() } else { val(&self.condition, cx) };
        View { table: self.t.clone(), filters: texts.iter().filter_map(|(c, s)| g::parse_filter(c, s, kind(c))).collect(), condition, sort: self.sort.clone().into_iter().collect(), limit: self.limit, offset: self.offset }
    }

    /// Lit une page ; `count` recompte aussi les lignes.
    fn load(&mut self, count: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(c) = self.loading.take() {
            c.cancel();
        }
        let stop = CancellationToken::new();
        self.loading = Some(stop.clone());
        self.error = None;
        if count {
            self.total = None;
        }
        let this = cx.entity().downgrade();
        let id = self.conn.clone();
        window.defer(cx, move |window, cx| {
            let (t2, s2, i2) = (this.clone(), stop.clone(), id.clone());
            with_session(&id, window, cx, move |s, window, cx| {
                let _ = this.update(cx, |t, cx| {
                    if !stop.is_cancelled() {
                        t.read(s, count, stop, window, cx);
                    }
                });
            });
            // Connexion refusée ou abandonnée : l'onglet sort de l'attente.
            window
                .spawn(cx, async move |cx| loop {
                    cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                    let go = cx.update(|_, cx| {
                        let c = core(cx);
                        if c.opening.contains_key(&i2) {
                            return !s2.is_cancelled();
                        }
                        if !c.sessions.contains_key(&i2) {
                            let _ = t2.update(cx, |t, cx| {
                                if !s2.is_cancelled() {
                                    t.loading = None;
                                    cx.notify();
                                }
                            });
                        }
                        false
                    });
                    if !matches!(go, Ok(true)) {
                        break;
                    }
                })
                .detach();
        });
        cx.notify();
    }

    fn read(&mut self, s: Arc<Session>, count: bool, stop: CancellationToken, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.as_ref().is_none_or(|o| !Arc::ptr_eq(o, &s)) {
            self.line = Default::default();
            self.def = None;
        }
        self.session = Some(s.clone());
        if self.t.db.is_empty() {
            self.t.db = s.default_db();
        }
        // Noté dès le départ : après un refus du serveur, revenir au filtre d'avant doit relire.
        self.last = self.stamp(cx);
        let line = self.line.clone();
        let (def, view, t, first) = (self.def.clone(), self.view(cx), self.t.clone(), self.first.clone());
        let st = stop.clone();
        let e = s.engine();
        let begun = std::time::Instant::now();
        bg(
            window,
            cx,
            async move {
                let work = async {
                    let mut view = view;
                    let def = match def {
                        Some(d) => d,
                        None => {
                            let d = s.table(&t).await?;
                            // Les types des colonnes changent la lecture des filtres de départ.
                            if !first.is_empty() {
                                view.filters = first.iter().filter_map(|(c, x)| g::parse_filter(c, x, d.column(c).map(|c| c.kind).unwrap_or_default())).collect();
                            }
                            d
                        }
                    };
                    let q = g::select(e, &def, &view)?;
                    let mut l = line.lock().await;
                    if l.is_none() {
                        *l = Some(s.connect(&t.db).await?);
                    }
                    let mut set: Option<Arc<ResultSet>> = None;
                    let r = l
                        .as_mut()
                        .unwrap()
                        .run(
                            &q,
                            &mut |ev| {
                                match ev {
                                    Event::Columns(c) => set = Some(Arc::new(ResultSet::new(q.sql.clone(), c))),
                                    Event::Rows(r) => {
                                        if let Some(s) = &set {
                                            s.push(&r)?;
                                        }
                                    }
                                    _ => {}
                                }
                                Ok(())
                            },
                            &stop,
                        )
                        .await;
                    if let Err(e) = r {
                        if e.kind == ErrKind::Network {
                            *l = None;
                        }
                        return Err(e);
                    }
                    let set = set.unwrap_or_else(|| Arc::new(ResultSet::new("", def.columns.iter().map(|c| Column::new(&c.name, &c.type_name, c.kind)).collect())));
                    set.finish(None);
                    Ok((def, set, view))
                };
                tokio::select! { r = work => r, _ = async { stop.cancelled().await; tokio::time::sleep(std::time::Duration::from_secs(3)).await } => Err(Error::cancelled()) }
            },
            move |t: &mut Self, r, window, cx| {
                if st.is_cancelled() {
                    return;
                }
                t.loading = None;
                match r {
                    Ok((def, set, view)) => {
                        t.took = begun.elapsed().as_millis();
                        t.rows = set.len();
                        t.def = Some(def);
                        let opening = t.grid.is_none();
                        t.show(set, window, cx);
                        if opening {
                            // Filtre de départ ou condition d'un onglet rouvert : les deux champs disent la même chose.
                            let tag = t.tag.clone();
                            if t.view(cx).filters.is_empty() { t.import(window, cx) } else { t.export(window, cx) }
                            (t.last, t.tag) = (t.stamp(cx), tag);
                        }
                        // Une page incomplète donne le total sans rien demander.
                        if (t.rows as u64) < t.limit && (t.rows > 0 || t.offset == 0) {
                            t.total = Some(t.offset + t.rows as u64);
                        } else if count {
                            t.count(view, window, cx);
                        }
                    }
                    Err(e) => t.error = Some(e),
                }
            },
        );
    }

    fn count(&mut self, v: View, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(s), Some(d)) = (self.session.clone(), self.def.clone()) else { return };
        let db = self.t.db.clone();
        bg(
            window,
            cx,
            async move {
                let q = g::count(s.engine(), &d, &v)?;
                // Un compte long ne doit pas occuper la connexion du catalogue.
                let mut c = s.connect(&db).await?;
                Ok::<_, Error>(g::count_value(&c.rows(q).await?))
            },
            |t: &mut Self, r, _, _| t.total = r.ok(),
        );
    }

    fn show(&mut self, set: Arc<ResultSet>, window: &mut Window, cx: &mut Context<Self>) {
        let e = self.engine(cx);
        if let Some(d) = &self.docs {
            d.update(cx, |d, cx| d.load(&set, window, cx));
        }
        if let Some(g) = &self.grid {
            g.update(cx, |g, cx| g.set_result(set, window, cx));
        } else {
            let def = self.def.clone().unwrap_or_default();
            let ro = core(cx).conn(&self.conn).is_some_and(|c| c.read_only);
            let reason = if ro { Some(tr("Connexion en lecture seule : la grille ne peut pas être modifiée.", "Read-only connection: the grid cannot be edited.").to_string()) } else { g::read_only_reason(&def) };
            let name = if e == Engine::Mongo { self.t.name.clone() } else { e.table(&self.t.schema, &self.t.name) };
            if e == Engine::Mongo {
                let editable = reason.is_none();
                let d = cx.new(|cx| Docs::new(window, cx));
                d.update(cx, |d, cx| {
                    d.editable = editable;
                    d.load(&set, window, cx)
                });
                self._subs.push(cx.observe(&d, |_, _, cx| cx.notify()));
                self._subs.push(cx.subscribe_in(&d, window, |t, _, e: &DocEvent, w, cx| {
                    let DocEvent::Save(id, s) = e;
                    match g::replace_document(&t.t, id, s) {
                        Ok(s) => t.preview(vec![s], w, cx),
                        Err(e) => show_error("Document", &e, w, cx),
                    }
                }));
                self.docs = Some(d);
            }
            let g = cx.new(|cx| {
                let mut g = Grid::new(e, set, window, cx);
                g.for_table(&def, reason, name, window, cx);
                g
            });
            for (c, s) in std::mem::take(&mut self.first) {
                if let Some(i) = g.read(cx).data(cx).filters.get(&c).cloned() {
                    set_val(&i, s, window, cx);
                }
            }
            self._subs.push(cx.subscribe_in(&g, window, Self::on_grid));
            self.grid = Some(g);
        }
        if self.form {
            self.form_row = None;
            self.build_form(window, cx);
        }
    }

    fn on_grid(&mut self, grid: &Entity<Grid>, e: &GridEvent, window: &mut Window, cx: &mut Context<Self>) {
        match e {
            GridEvent::Sort(s) => {
                self.sort = s.clone();
                self.guard(window, cx, |t, w, cx| t.load(false, w, cx));
            }
            GridEvent::Filter => {
                // Quitter un champ sans l'avoir changé ne relit rien.
                if self.stamp(cx) != self.last {
                    self.export(window, cx);
                    self.changed();
                    self.reset(window, cx);
                }
            }
            GridEvent::View { row, col } => {
                let (g, r, c) = (grid.clone(), *row, *col);
                window.defer(cx, move |w, cx| view_cell(&g, r, c, w, cx));
            }
            GridEvent::Edited => {
                if self.form {
                    self.refresh_form(window, cx);
                }
                cx.notify();
            }
            GridEvent::Selected => {
                if self.form {
                    self.build_form(window, cx);
                }
                cx.notify();
            }
            GridEvent::PickForeign { row, col } => self.pick_foreign(*row, *col, window, cx),
            GridEvent::FollowForeign { row, col } => self.follow(*row, *col, window, cx),
            GridEvent::Linked { row } => self.linked(*row, window, cx),
            GridEvent::Profile { col } => self.profile(*col, window, cx),
        }
    }

    fn foreign(&self, col: usize, cx: &App) -> Option<(ForeignKey, String)> {
        let name = self.grid.as_ref()?.read(cx).data(cx).columns.get(col)?.name.clone();
        let f = self.def.as_ref()?.foreign_keys.iter().find(|f| f.columns.contains(&name))?.clone();
        Some((f, name))
    }

    /// Table désignée par une clé étrangère. MySQL y met le nom d'une autre base, s'il y a lieu.
    fn target(&self, f: &ForeignKey, cx: &App) -> TableRef {
        if self.engine(cx) == Engine::MySql && !f.ref_schema.is_empty() {
            return TableRef::new(&f.ref_schema, "", &f.ref_table);
        }
        TableRef::new(&self.t.db, &f.ref_schema, &f.ref_table)
    }

    /// Montre les lignes des autres tables qui désignent celle-ci.
    fn linked(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(s), Some(g)) = (self.session.clone(), &self.grid) else { return };
        let d = g.read(cx).data(cx);
        let values = d.columns.iter().enumerate().filter_map(|(i, c)| match d.shown_value(row, i) {
            Some(Val::Set(v)) if !v.is_null() => Some((c.name.clone(), v.str())),
            _ => None,
        }).collect();
        let (c, t) = (self.conn.clone(), self.t.clone());
        window.defer(cx, move |w, cx| crate::links::open(&c, s, t, values, w, cx));
    }

    fn follow(&mut self, row: usize, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((f, _)) = self.foreign(col, cx) else { return warn(tr("Cette colonne n'a pas de clé étrangère", "This column has no foreign key"), window, cx) };
        let d = self.grid.as_ref().unwrap().read(cx).data(cx);
        let mut first = vec![];
        for (a, b) in f.columns.iter().zip(&f.ref_columns) {
            let v = d.columns.iter().position(|c| &c.name == a).and_then(|i| d.shown_value(row, i));
            match v {
                Some(Val::Set(v)) if !v.is_null() => first.push((b.clone(), format!("={}", v.str()))),
                _ => return warn(tr("Cette ligne n'est liée à aucune autre", "This row is not linked to another one"), window, cx),
            }
        }
        let (c, t) = (self.conn.clone(), self.target(&f, cx));
        window.defer(cx, move |w, cx| drop(open(&c, t, ObjectKind::Table, first, w, cx)));
    }

    fn pick_foreign(&mut self, row: usize, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((f, name)), Some(s), Some(g)) = (self.foreign(col, cx), self.session.clone(), self.grid.clone()) else { return warn(tr("Cette colonne n'a pas de clé étrangère", "This column has no foreign key"), window, cx) };
        let k = f.columns.iter().position(|c| *c == name).unwrap_or(0);
        let t = self.target(&f, cx);
        let v = cx.new(|cx| Picker::new(s, t, f.ref_columns[k].clone(), g, row, col, window, cx));
        let title: Str = format!("{} → {}", name, f.ref_table).into();
        dialog(window, cx, move |d, _, _| d.title(title.clone()).w(px(560.)).child(v.clone()));
    }

    /// Profil d'une colonne (DON-11).
    fn profile(&mut self, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(s), Some(g)) = (self.session.clone(), &self.grid) else { return };
        let Some(c) = g.read(cx).data(cx).col_def(col).cloned() else { return };
        let (t, title) = (self.t.clone(), Str::from(format!("{} · {}", c.name, c.type_name)));
        let state: Entity<Option<Result<rustquery_core::profile::Profile>>> = cx.new(|_| None);
        let st = state.clone();
        dialog(window, cx, move |d, _, cx| {
            let body = match st.read(cx) {
                None => h_flex().p_4().gap_2().child(Spinner::new()).child(tr("Calcul…", "Computing…")).into_any_element(),
                Some(Err(e)) => banner(e.full(), true, cx).into_any_element(),
                Some(Ok(p)) => {
                    let pct = |n: u64| if p.rows == 0 { String::new() } else { format!("{:.1} %", n as f64 * 100. / p.rows as f64) };
                    let line = |l: &str, v: String, x: String| h_flex().gap_3().child(div().w(px(170.)).text_color(cx.theme().muted_foreground).child(l.to_string())).child(div().flex_1().truncate().child(v)).child(div().text_color(cx.theme().muted_foreground).child(x));
                    let max = p.top.first().map(|t| t.1).unwrap_or(1).max(1);
                    v_flex()
                        .gap_1()
                        .text_sm()
                        .child(line(tr("Lignes", "Rows"), count(p.rows), String::new()))
                        .child(line("NULL", count(p.nulls), pct(p.nulls)))
                        .child(line(tr("Vides", "Empty"), count(p.empty), pct(p.empty)))
                        .child(line(tr("Valeurs distinctes", "Distinct values"), count(p.distinct), pct(p.distinct)))
                        .children(p.min.clone().map(|v| line("Minimum", v, String::new())))
                        .children(p.max.clone().map(|v| line("Maximum", v, String::new())))
                        .children(p.avg.clone().map(|v| line(tr("Moyenne", "Average"), v, String::new())))
                        .child(section(tr("Valeurs les plus fréquentes", "Most frequent values"), cx))
                        .child(div().id("top").max_h(px(320.)).overflow_y_scroll().children(p.top.iter().map(|(v, n)| {
                            h_flex()
                                .h(px(24.))
                                .gap_3()
                                .child(div().w(px(200.)).truncate().child(v.clone().unwrap_or("NULL".into())))
                                .child(div().flex_1().h(px(8.)).child(div().h_full().rounded_sm().bg(cx.theme().info).w(relative(*n as f32 / max as f32))))
                                .child(div().w(px(80.)).text_right().child(count(*n)))
                        })))
                        .into_any_element()
                }
            };
            d.title(title.clone()).w(px(600.)).child(body)
        });
        bg(window, cx, async move { rustquery_core::profile::column(&s, &t, &c).await }, move |_: &mut Self, r, window, cx| {
            state.update(cx, |s, _| *s = Some(r));
            window.refresh();
        });
    }

    // ------------------------------------------------ écriture

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(g), Some(def)) = (self.grid.clone(), self.def.clone()) else { return };
        g.update(cx, |g, cx| g.commit_input(cx));
        let g = g.read(cx);
        let ch = g.changes(cx);
        if ch.is_empty() {
            return;
        }
        match g::statements(self.engine(cx), &def, &self.t, &g.data(cx).columns, &ch) {
            Ok(v) => self.preview(v, window, cx),
            Err(e) => show_error(tr("Modifications", "Changes"), &e, window, cx),
        }
    }

    /// Montre le SQL avant de l'exécuter (DON-02).
    fn preview(&mut self, v: Vec<Stmt>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        let sql = v.iter().map(|s| s.preview.clone()).collect::<Vec<_>>().join("\n");
        let v = Arc::new(v);
        crate::tools::preview_sql(tr("Appliquer les modifications", "Apply changes"), self.engine(cx), sql, tr("Appliquer", "Apply"), window, cx, move |w, cx| {
            let v = v.clone();
            this.update(cx, |t, cx| t.write(v, w, cx))
        });
    }

    fn write(&mut self, v: Arc<Vec<Stmt>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else { return };
        let db = self.t.db.clone();
        bg(window, cx, async move { g::apply(&s, &db, &v).await }, |t: &mut Self, r, window, cx| match r {
            Ok(n) => {
                toast(format!("{n} {}", tr("ligne(s) écrite(s)", "row(s) written")), window, cx);
                if let Some(g) = &t.grid {
                    g.update(cx, |g, cx| g.discard(cx));
                }
                t.load(true, window, cx);
            }
            Err(e) => show_error(tr("Rien n'a été écrit", "Nothing was written"), &e, window, cx),
        });
    }

    // ------------------------------------------------ fiche (DON-07)

    fn build_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(g) = self.grid.clone() else { return };
        let row = g.read(cx).current(cx).map(|c| c.0).unwrap_or(0);
        if self.form_row == Some(row) && !self.fields.is_empty() {
            return;
        }
        self.form_row = Some(row);
        let n = g.read(cx).data(cx).columns.len();
        if self.fields.len() != n {
            self.fields.clear();
            self._form_subs.clear();
            for c in 0..n {
                let i = text("", "", window, cx);
                self._form_subs.push(cx.subscribe_in(&i, window, move |t, i, e: &InputEvent, _, cx| {
                    if matches!(e, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                        t.form_input(c, val(i, cx), cx);
                    }
                }));
                self.fields.push((c, i));
            }
        }
        self.refresh_form(window, cx);
    }

    fn refresh_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(g), Some(row)) = (self.grid.clone(), self.form_row) else { return };
        for (c, i) in &self.fields {
            let (s, p) = match g.read(cx).data(cx).shown_value(row, *c) {
                Some(Val::Set(Cell::Null)) => (String::new(), "NULL"),
                Some(Val::Set(v)) => {
                    let s = v.str();
                    let p = if s.is_empty() { tr("vide", "empty") } else { "" };
                    (s, p)
                }
                Some(Val::Default) => (String::new(), tr("par défaut", "default")),
                None => (String::new(), ""),
            };
            i.update(cx, |i, cx| {
                i.set_placeholder(p, window, cx);
                if i.value() != s {
                    i.set_value(s, window, cx);
                }
            });
        }
    }

    fn form_input(&mut self, col: usize, s: String, cx: &mut Context<Self>) {
        let (Some(g), Some(row)) = (self.grid.clone(), self.form_row) else { return };
        let e = self.engine(cx);
        g.update(cx, |g, cx| {
            let d = g.data(cx);
            let old = match d.shown_value(row, col) {
                Some(Val::Set(v)) => v.str(),
                _ => String::new(),
            };
            if old == s || !d.editable() {
                return;
            }
            let Some(c) = d.col_def(col).filter(|c| c.generated.is_none()) else { return };
            let v = g::parse_input(e, c, &s);
            g.put(row, col, Val::Set(v), cx);
        });
    }

    fn render_form(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let g = self.grid.clone();
        let row = self.form_row.unwrap_or(0);
        let cols = g.as_ref().map(|g| g.read(cx).data(cx).columns.clone()).unwrap_or_default();
        let ro = g.as_ref().is_none_or(|g| !g.read(cx).data(cx).editable());
        let max = g.as_ref().map(|g| g.read(cx).data(cx).count()).unwrap_or(0);
        let step = |d: isize| {
            cx.listener(move |t: &mut Self, _: &ClickEvent, _, cx| {
                if let Some(g) = &t.grid {
                    let r = (row as isize + d).clamp(0, max.saturating_sub(1) as isize) as usize;
                    g.update(cx, |g, cx| {
                        let c = g.current(cx).map(|c| c.1).unwrap_or(0);
                        g.go(r, c, cx)
                    });
                }
            })
        };
        v_flex().size_full().border_l_1().border_color(cx.theme().border).child(bar(cx).child(div().font_semibold().child(format!("{} {}", tr("Ligne", "Row"), self.offset + row as u64 + 1))).child(div().flex_1()).child(icon_btn("up", I::ChevronUp, tr("Ligne précédente", "Previous row")).on_click(step(-1))).child(icon_btn("down", I::ChevronDown, tr("Ligne suivante", "Next row")).on_click(step(1)))).child(
            div().id("form").flex_1().min_h_0().overflow_y_scroll().p_3().child(v_flex().gap_2().children(self.fields.iter().filter_map(|(c, i)| {
                let col = cols.get(*c)?;
                let (g, c) = (g.clone()?, *c);
                Some(v_flex().gap_0p5().child(h_flex().gap_2().text_xs().child(div().font_semibold().child(col.name.clone())).child(div().text_color(cx.theme().muted_foreground).child(col.type_name.clone()))).child(h_flex().gap_1().child(div().flex_1().child(Input::new(i).small().disabled(ro))).child(icon_btn(("view", c), I::Expand, tr("Voir le contenu", "View content")).on_click(move |_, w, cx| view_cell(&g, row, c, w, cx)))))
            }))),
        )
    }

    fn toolbar(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let g = self.grid.clone();
        let edit = g.as_ref().is_some_and(|g| g.read(cx).data(cx).editable());
        let n = self.pending(cx);
        let this = cx.entity();
        let busy = self.loading.is_some();
        let (c, t, k) = (self.conn.clone(), self.t.clone(), self.kind);
        bar(cx)
            .child(icon_btn("refresh", I::RefreshCw, format!("{} · {}", tr("Actualiser", "Refresh"), crate::cmd::pretty(&crate::cmd::key_of("refresh", cx)))).on_click(cx.listener(|t, _, w, cx| t.on(Cmd::Refresh, w, cx))))
            .when(busy, |d| d.child(Button::new("cancel").small().danger().label(tr("Annuler", "Cancel")).on_click(cx.listener(|t, _, _, cx| t.stop(cx)))))
            .when(edit, |d| {
                d.child(tool("add", I::Plus, tr("Ligne", "Row")).on_click(cx.listener(|t, _, _, cx| {
                    if let Some(g) = &t.grid {
                        g.update(cx, |g, cx| g.add_row(None, cx));
                    }
                })))
                .child(icon_btn("dup", I::Copy, tr("Dupliquer la ligne", "Duplicate row")).on_click(cx.listener(|t, _, _, cx| {
                    if let Some(g) = &t.grid {
                        g.update(cx, |g, cx| if let Some((r, _)) = g.current(cx) { g.add_row(Some(r), cx) });
                    }
                })))
                .child(icon_btn("del", I::Trash, tr("Supprimer la ligne", "Delete row")).on_click(cx.listener(|t, _, _, cx| {
                    if let Some(g) = &t.grid {
                        g.update(cx, |g, cx| {
                            if let Some((r, _)) = g.current(cx) {
                                g.update(cx, |d| d.toggle_delete(r..r + 1));
                                cx.emit(GridEvent::Edited);
                            }
                        });
                    }
                })))
            })
            .when(n > 0, |d| d.child(Button::new("apply").small().primary().label(format!("{} ({n})", tr("Appliquer", "Apply"))).on_click(cx.listener(|t, _, w, cx| t.apply(w, cx)))).child(Button::new("undo").small().label(tr("Abandonner", "Discard")).on_click(cx.listener(|t, _, _, cx| {
                if let Some(g) = &t.grid {
                    g.update(cx, |g, cx| g.discard(cx));
                }
            }))))
            .child(div().flex_1().min_w(px(180.)).child(Input::new(&self.condition).small().cleanable(true)))
            .child(icon_btn("saveq", I::BookmarkPlus, tr("Enregistrer ce filtre comme requête", "Save this filter as a query")).disabled(val(&self.condition, cx).trim().is_empty()).on_click(cx.listener(|t, _, w, cx| t.save_query(w, cx))))
            .when_some(self.docs.as_ref(), |d, x| d.child(Docs::switch(x, cx)))
            .child(icon_btn("find", I::Search, tr("Rechercher et remplacer", "Find and replace")).on_click(cx.listener(|t, _, w, cx| t.on(Cmd::Find, w, cx))))
            .when_some(g, |d, g| d.child(icon_btn("cols", I::Columns3Cog, tr("Colonnes", "Columns")).dropdown_menu(move |m, _, cx| Grid::columns_menu(&g, m, cx))))
            .child(icon_btn("form", I::PanelRight, tr("Vue fiche", "Form view")).selected(self.form).on_click(cx.listener(|t, _, w, cx| {
                t.form = !t.form;
                if t.form {
                    t.form_row = None;
                    t.build_form(w, cx);
                }
                cx.notify();
            })))
            .child(icon_btn("struct", I::TableProperties, "Structure").on_click(move |_, w, cx| crate::structure::open(&c, &t, k, w, cx)))
            .child(tool("export", I::Download, tr("Exporter", "Export")).dropdown_caret(true).dropdown_menu(move |m, _, _| {
                rustquery_core::export::Format::ALL.into_iter().fold(m, |m, f| {
                    let t = this.clone();
                    m.item(PopupMenuItem::new(f.label()).on_click(move |_, w, cx| {
                        t.update(cx, |t, cx| {
                            let v = View { limit: 0, offset: 0, ..t.view(cx) };
                            crate::tools::export_table(&t.conn, t.t.clone(), t.def.clone(), Some(v), f, w, cx);
                        })
                    }))
                })
            }))
    }

    fn pager(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let (o, l) = (self.offset, self.limit);
        let last = self.total.is_some_and(|t| o + l >= t);
        let go = |f: fn(&mut Self)| {
            cx.listener(move |t: &mut Self, _: &ClickEvent, w, cx| {
                t.guard(w, cx, move |t, w, cx| {
                    f(t);
                    t.load(false, w, cx);
                })
            })
        };
        let this = cx.entity();
        let range = if self.rows == 0 { "0".to_string() } else { format!("{} – {}", count(o + 1), count(o + self.rows as u64)) };
        h_flex()
            .px_2()
            .py_1()
            .gap_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(icon_btn("first", I::ChevronsLeft, tr("Première page", "First page")).disabled(o == 0).on_click(go(|t| t.offset = 0)))
            .child(icon_btn("prev", I::ChevronLeft, tr("Page précédente", "Previous page")).disabled(o == 0).on_click(go(|t| t.offset = t.offset.saturating_sub(t.limit))))
            .child(div().px_2().child(format!("{range} {} {}", tr("sur", "of"), self.total.map(count).unwrap_or("…".into()))))
            .child(icon_btn("next", I::ChevronRight, tr("Page suivante", "Next page")).disabled(last || (self.rows as u64) < l).on_click(go(|t| t.offset += t.limit)))
            .child(icon_btn("last", I::ChevronsRight, tr("Dernière page", "Last page")).disabled(last || self.total.is_none()).on_click(go(|t| {
                if let Some(n) = t.total {
                    t.offset = n.saturating_sub(1) / t.limit * t.limit;
                }
            })))
            .child(choice("size", format!("{l} {}", tr("par page", "per page")), [100u64, 500, 1000, 5000].map(|n| (format!("{n} {}", tr("par page", "per page")).into(), n)).to_vec(), move |n, w, cx| {
                this.update(cx, |t, cx| {
                    t.guard(w, cx, move |t, w, cx| {
                        t.limit = n;
                        t.offset = 0;
                        t.load(false, w, cx);
                    })
                })
            }))
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = self.loading.take() {
            c.cancel();
        }
        cx.notify();
    }
}

/// Début d'un texte sur une ligne.
fn short(s: &str, n: usize) -> String {
    let mut c = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((i, _)) = c.char_indices().nth(n) {
        c.truncate(i);
        c.push('…');
    }
    c
}

impl Page for DataPage {
    fn title(&self, cx: &App) -> Str {
        let c = val(&self.condition, cx);
        if !self.tag.is_empty() && !c.is_empty() {
            return format!("{} · {}", self.t.name, short(&c, 28)).into();
        }
        self.t.name.clone().into()
    }
    fn icon(&self) -> I {
        crate::tree::kind_icon(self.kind)
    }
    fn conn(&self) -> Option<String> {
        Some(self.conn.clone())
    }
    fn place(&self, _: &App) -> (String, String) {
        (self.t.db.clone(), self.t.schema.clone())
    }
    fn dirty(&self, cx: &App) -> bool {
        self.pending(cx) > 0
    }
    fn saved(&self, cx: &App) -> Option<Saved> {
        Some(Saved { kind: "data".into(), conn: self.conn.clone(), db: self.t.db.clone(), schema: self.t.schema.clone(), name: self.t.name.clone(), json: serde_json::json!({ "kind": self.kind, "condition": val(&self.condition, cx) }), ..Default::default() })
    }
    fn key(&self) -> String {
        // Une table ouverte filtrée garde son propre onglet.
        format!("data:{}:{}:{}:{}:{}", self.conn, self.t.db, self.t.schema, self.t.name, self.tag)
    }
    fn status(&self, _: &App) -> Vec<Str> {
        let mut v: Vec<Str> = vec![];
        if self.loading.is_some() {
            v.push(tr("Lecture…", "Reading…").into());
        }
        if self.grid.is_some() {
            v.push(format!("{} {}", count(self.total.unwrap_or(self.rows as u64)), tr("lignes", "rows")).into());
            v.push(ms(self.took).into());
        }
        v
    }
    fn on(&mut self, c: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        match c {
            Cmd::Refresh | Cmd::RunAll => self.guard(window, cx, |t, w, cx| {
                t.def = None;
                if let Some(s) = &t.session {
                    s.refresh(&t.t.db);
                }
                t.load(true, w, cx);
            }),
            Cmd::Cancel => self.stop(cx),
            Cmd::Apply | Cmd::Save => self.apply(window, cx),
            Cmd::Find => {
                if let Some(d) = &self.docs {
                    d.update(cx, |d, _| d.how = How::Grid);
                }
                if let Some(g) = &self.grid {
                    g.update(cx, |g, cx| g.open_find(window, cx));
                }
            }
            Cmd::Focus => {
                if let Some(g) = &self.grid {
                    let h = g.focus_handle(cx);
                    h.focus(window, cx);
                } else if self.loading.is_none() && self.error.is_none() && core(cx).sessions.contains_key(&self.conn) {
                    self.load(true, window, cx);
                }
            }
            _ => {}
        }
    }
    fn closing(&mut self, cx: &mut Context<Self>) {
        self.stop(cx);
    }
}

impl Render for DataPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reason = self.grid.as_ref().and_then(|g| g.read(cx).data(cx).editing.as_ref()?.reason.clone());
        let doc = self.docs.clone().filter(|d| d.read(cx).how != How::Grid);
        let grid: AnyElement = match (&self.grid, doc) {
            (_, Some(d)) => d.into_any_element(),
            (Some(g), _) => g.clone().into_any_element(),
            _ if self.loading.is_some() => v_flex().size_full().items_center().justify_center().child(Spinner::new()).into_any_element(),
            _ => v_flex().size_full().items_center().justify_center().gap_3().child(note(tr("Les données ne sont pas encore lues.", "The data has not been read yet."), cx)).child(Button::new("read").primary().small().label(tr("Lire les données", "Read data")).on_click(cx.listener(|t, _, w, cx| t.load(true, w, cx)))).into_any_element(),
        };
        let body = if self.form && self.grid.is_some() { h_resizable("data").child(resizable_panel().child(grid)).child(resizable_panel().size(px(360.)).child(self.render_form(cx))).into_any_element() } else { grid };
        v_flex()
            .size_full()
            .child(self.toolbar(cx))
            .when_some(self.error.as_ref(), |d, e| d.child(banner(format!("{}\n{}", e.explain(), e.message), true, cx)))
            .when_some(reason, |d, r| d.child(banner(r, false, cx)))
            .child(div().flex_1().min_h_0().child(body))
            .child(self.pager(cx))
    }
}

// ------------------------------------------------ choix d'une valeur liée (DON-09)

struct Picker {
    s: Arc<Session>,
    t: TableRef,
    column: String,
    grid: Entity<Grid>,
    at: (usize, usize),
    search: Entity<InputState>,
    rows: Vec<Row>,
    error: Option<String>,
    n: usize,
    _sub: Subscription,
}

impl Picker {
    #[allow(clippy::too_many_arguments)]
    fn new(s: Arc<Session>, t: TableRef, column: String, grid: Entity<Grid>, row: usize, col: usize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = text("", tr("Chercher…", "Search…"), window, cx);
        search.update(cx, |i, cx| i.focus(window, cx));
        let _sub = cx.subscribe_in(&search, window, |t: &mut Self, _, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::Change) {
                t.load(w, cx);
            }
        });
        let mut p = Picker { s, t, column, grid, at: (row, col), search, rows: vec![], error: None, n: 0, _sub };
        p.load(window, cx);
        p
    }
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.n += 1;
        let n = self.n;
        let (s, t, c, q) = (self.s.clone(), self.t.clone(), self.column.clone(), val(&self.search, cx));
        bg(
            window,
            cx,
            async move {
                let d = s.table(&t).await?;
                s.rows(&t.db, g::foreign_values(s.engine(), &d, &t, &c, &q)).await
            },
            move |p: &mut Self, r, _, _| {
                // Une réponse plus ancienne n'écrase pas la dernière recherche.
                if p.n == n {
                    match r {
                        Ok((_, r)) => p.rows = r,
                        Err(e) => p.error = Some(e.full()),
                    }
                }
            },
        );
    }
}

impl Render for Picker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex().gap_2().child(Input::new(&self.search).small()).when_some(self.error.clone(), |d, e| d.child(banner(e, true, cx))).child(div().id("rows").h(px(380.)).overflow_y_scroll().children(self.rows.iter().enumerate().map(|(i, r)| {
            let v = r[0].clone();
            h_flex().id(i).h(px(28.)).px_2().gap_3().rounded(cx.theme().radius).hover(|d| d.bg(cx.theme().list_hover)).child(div().w(px(140.)).truncate().font_semibold().child(r[0].str())).child(div().flex_1().truncate().child(r.get(1).map(|c| c.str()).unwrap_or_default())).on_click(cx.listener(move |t, _, w, cx| {
                let (r, c) = t.at;
                t.grid.update(cx, |g, cx| g.put(r, c, Val::Set(v.clone()), cx));
                w.close_dialog(cx);
            }))
        })))
    }
}
