//! Arbre des connexions et de leurs objets (ARB-01 à ARB-04).

use crate::colors;
use crate::prelude::*;
use rustquery_core::search::fold;
use gpui::{uniform_list, UniformListScrollHandle};
use rustquery_core::config::Env;
use rustquery_core::store::{Favorite, SavedQuery};

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Group(String),
    Conn(String),
    Db { conn: String, db: String },
    Schema { conn: String, db: String, schema: String },
    Kind { conn: String, db: String, schema: String, kind: ObjectKind },
    Object { conn: String, db: String, object: DbObject },
    Queries { conn: String },
    Query(SavedQuery),
    Favorites { conn: String, group: String },
    Info,
}

impl Node {
    pub fn conn(&self) -> Option<&str> {
        match self {
            Node::Conn(c) => Some(c),
            Node::Db { conn, .. } | Node::Schema { conn, .. } | Node::Kind { conn, .. } | Node::Object { conn, .. } | Node::Queries { conn } | Node::Favorites { conn, .. } => Some(conn),
            Node::Query(q) => Some(&q.conn_id),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct Line {
    key: String,
    node: Node,
    depth: usize,
    label: Str,
    note: Str,
    icon: I,
    color: Option<Hsla>,
    /// `None` : pas d'enfants.
    open: Option<bool>,
}

pub struct Tree {
    lines: std::rc::Rc<Vec<Line>>,
    open: HashSet<String>,
    loading: HashSet<String>,
    errors: HashMap<String, String>,
    dbs: HashMap<String, Vec<String>>,
    favorites: HashMap<String, Vec<Favorite>>,
    queries: Vec<SavedQuery>,
    pub filter: Entity<InputState>,
    selected: String,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

pub fn kind_icon(k: ObjectKind) -> I {
    use ObjectKind as K;
    match k {
        K::Table | K::Collection => I::Table,
        K::View => I::Eye,
        K::MatView => I::Layers,
        K::Function => I::SquareFunction,
        K::Procedure => I::Cog,
        K::Trigger => I::Zap,
        K::Sequence => I::ListOrdered,
        K::Extension => I::Puzzle,
        K::Event => I::CalendarClock,
        K::Synonym => I::Link,
        K::LinkedServer => I::Server,
        K::Bucket => I::Archive,
    }
}

/// Objets rangés sous la base plutôt que sous un schéma.
fn db_level(k: ObjectKind) -> bool {
    matches!(k, ObjectKind::Extension | ObjectKind::LinkedServer)
}

impl Tree {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = text("", tr("Filtrer les objets…", "Filter objects…"), window, cx);
        let _subs = vec![
            cx.subscribe(&filter, |t: &mut Self, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    t.rebuild(cx);
                }
            }),
            cx.observe_global::<Core>(|t, cx| t.reload(cx)),
        ];
        let mut t = Tree { lines: Default::default(), open: core(cx).store.get("tree_open").unwrap_or_default(), loading: HashSet::new(), errors: HashMap::new(), dbs: HashMap::new(), favorites: HashMap::new(), queries: vec![], filter, selected: String::new(), scroll: UniformListScrollHandle::new(), focus: cx.focus_handle(), _subs };
        // Au démarrage, aucune connexion n'est ouverte d'office : seuls les groupes restent dépliés.
        t.open.retain(|k| k.starts_with("g:"));
        t.reload(cx);
        t
    }

    /// Relit les données locales (connexions, favoris, requêtes enregistrées).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let c = core(cx);
        self.queries = c.store.queries(None).unwrap_or_default();
        self.favorites = c.conns.iter().map(|k| (k.id.clone(), c.store.favorites(&k.id).unwrap_or_default())).collect();
        self.rebuild(cx);
    }

    fn line(&self) -> Option<&Line> {
        self.lines.iter().find(|l| l.key == self.selected)
    }

    pub fn databases(&self, conn: &str) -> Vec<String> {
        self.dbs.get(conn).cloned().unwrap_or_default()
    }

    /// Table sélectionnée, pour préremplir les outils.
    pub fn table(&self) -> String {
        match self.line().map(|l| &l.node) {
            Some(Node::Object { object, .. }) if matches!(object.kind, ObjectKind::Table | ObjectKind::Collection) => object.name.clone(),
            _ => String::new(),
        }
    }

    pub fn target(&self) -> Option<(String, String, String)> {
        let n = &self.line()?.node;
        let c = n.conn()?.to_string();
        Some(match n {
            Node::Db { db, .. } => (c, db.clone(), String::new()),
            Node::Schema { db, schema, .. } | Node::Kind { db, schema, .. } => (c, db.clone(), schema.clone()),
            Node::Object { db, object, .. } => (c, db.clone(), object.schema.clone()),
            _ => (c, String::new(), String::new()),
        })
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn rebuild(&mut self, cx: &mut Context<Self>) {
        let f = fold(val(&self.filter, cx).trim());
        let mut out = vec![];
        let c = core(cx);
        let mut groups: Vec<&str> = c.conns.iter().map(|c| c.group.as_str()).filter(|g| !g.is_empty()).collect();
        groups.sort();
        groups.dedup();
        for g in groups {
            let key = format!("g:{g}");
            let open = !self.open.contains(&format!("{key}:fermé")) || !f.is_empty();
            let at = out.len();
            out.push(Line { key, node: Node::Group(g.into()), depth: 0, label: g.to_string().into(), note: "".into(), icon: I::Folder, color: None, open: Some(open) });
            for k in c.conns.iter().filter(|c| c.group == g) {
                if open {
                    self.push_conn(k, 1, &f, c, cx, &mut out);
                }
            }
            if !f.is_empty() && out.len() == at + 1 {
                out.pop();
            }
        }
        for k in c.conns.iter().filter(|c| c.group.is_empty()) {
            self.push_conn(k, 0, &f, c, cx, &mut out);
        }
        self.lines = std::rc::Rc::new(out);
        cx.notify();
    }

    fn push_conn(&self, k: &Connection, depth: usize, f: &str, c: &Core, cx: &App, out: &mut Vec<Line>) {
        let start = out.len();
        let key = format!("c:{}", k.id);
        let s = c.sessions.get(&k.id);
        let searching = !f.is_empty();
        let own = searching && fold(&k.label()).contains(f);
        let open = self.open.contains(&key) || searching;
        let info = |key: &str, d: usize, out: &mut Vec<Line>| {
            if self.loading.contains(key) {
                out.push(Line { key: format!("{key}:…"), node: Node::Info, depth: d, label: tr("Chargement…", "Loading…").into(), note: "".into(), icon: I::Loader, color: None, open: None });
            }
            if let Some(e) = self.errors.get(key) {
                out.push(Line { key: format!("{key}:!"), node: Node::Info, depth: d, label: e.clone().into(), note: "".into(), icon: I::TriangleAlert, color: Some(cx.theme().danger), open: None });
            }
        };
        // Une couleur choisie reste visible, atténuée tant que la connexion est fermée.
        let plain = k.color.is_empty() && k.env == Env::None;
        let tint = match (s.is_some(), plain) {
            (true, true) => colors::online(cx),
            (false, true) => cx.theme().muted_foreground,
            (true, false) => conn_color(k, cx),
            (false, false) => conn_color(k, cx).opacity(0.55),
        };
        out.push(Line { key: key.clone(), node: Node::Conn(k.id.clone()), depth, label: k.label().into(), note: if k.read_only { "🔒".into() } else { "".into() }, icon: if s.is_some() { I::PlugZap } else { I::Plug }, color: Some(tint), open: Some(open && (s.is_some() || self.loading.contains(&key) || self.errors.contains_key(&key))) });
        let hit = |s: &str| f.is_empty() || fold(s).contains(f);
        if open {
            let d = depth + 1;
            info(&key, d, out);
            let fav = self.favorites.get(&k.id).map(|v| v.as_slice()).unwrap_or(&[]);
            let mut groups: Vec<&str> = fav.iter().map(|f| f.group.as_str()).collect();
            groups.sort();
            groups.dedup();
            for g in groups {
                let key = format!("{key}/f:{g}");
                let list: Vec<&Favorite> = fav.iter().filter(|x| x.group == g && hit(&x.object.name)).collect();
                if list.is_empty() {
                    continue;
                }
                let open = self.open.contains(&key) || searching;
                out.push(Line { key: key.clone(), node: Node::Favorites { conn: k.id.clone(), group: g.into() }, depth: d, label: if g.is_empty() { tr("Favoris", "Favourites").into() } else { g.to_string().into() }, note: list.len().to_string().into(), icon: if g.is_empty() { I::Star } else { I::FolderHeart }, color: Some(colors::favorite(cx)), open: Some(open) });
                if open {
                    for x in list {
                        out.push(Line { key: format!("{key}/{}/{}.{}", x.db, x.object.schema, x.object.name), node: Node::Object { conn: k.id.clone(), db: x.db.clone(), object: x.object.clone() }, depth: d + 1, label: x.object.name.clone().into(), note: x.db.clone().into(), icon: kind_icon(x.object.kind), color: Some(colors::object(x.object.kind, cx)), open: None });
                    }
                }
            }
            if let Some(s) = s {
                for db in self.dbs.get(&k.id).into_iter().flatten() {
                    self.push_db(k, s, db, d, f, info, cx, out);
                }
            }
            let mine: Vec<&SavedQuery> = self.queries.iter().filter(|q| q.conn_id == k.id && hit(&q.name)).collect();
            if !mine.is_empty() {
                let key = format!("{key}/q");
                let open = self.open.contains(&key) || searching;
                out.push(Line { key, node: Node::Queries { conn: k.id.clone() }, depth: d, label: tr("Requêtes enregistrées", "Saved queries").into(), note: mine.len().to_string().into(), icon: I::FolderCode, color: Some(colors::query(cx)), open: Some(open) });
                if open {
                    for q in mine {
                        out.push(Line { key: format!("q:{}", q.id), node: Node::Query(q.clone()), depth: d + 1, label: q.name.clone().into(), note: q.db.clone().into(), icon: I::FileCode, color: Some(colors::query(cx)), open: None });
                    }
                }
            }
        }
        if searching && !own && out.len() == start + 1 {
            out.pop();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_db(&self, k: &Connection, s: &Arc<Session>, db: &str, d: usize, f: &str, info: impl Fn(&str, usize, &mut Vec<Line>), cx: &App, out: &mut Vec<Line>) {
        let e = k.engine;
        let searching = !f.is_empty();
        let key = format!("d:{}:{db}", k.id);
        let start = out.len();
        let open = self.open.contains(&key) || searching;
        // Couleur vive dès que le contenu a été lu, gris sinon.
        let live = |on: bool| Some(if on { colors::opened(cx) } else { cx.theme().muted_foreground });
        let read = s.cached_schemas(db).is_some() || [ObjectKind::Table, ObjectKind::Collection].iter().any(|k| s.cached_objects(db, "", *k).is_some());
        out.push(Line { key: key.clone(), node: Node::Db { conn: k.id.clone(), db: db.into() }, depth: d, label: db.to_string().into(), note: "".into(), icon: I::Database, color: live(read), open: Some(open) });
        if open {
            info(&key, d + 1, out);
            let kinds = s.driver.caps().kinds;
            let push_kinds = |schema: &str, depth: usize, all: bool, out: &mut Vec<Line>| {
                for kind in kinds.iter().filter(|k| all || db_level(**k) == schema.is_empty()) {
                    let Some(list) = s.cached_objects(db, schema, *kind) else { continue };
                    let hits: Vec<&DbObject> = list.iter().filter(|o| f.is_empty() || fold(&o.name).contains(f)).collect();
                    let main = matches!(kind, ObjectKind::Table | ObjectKind::Collection);
                    if hits.is_empty() && (searching || !main) {
                        continue;
                    }
                    let key = format!("k:{}:{db}:{schema}:{kind:?}", k.id);
                    let open = self.open.contains(&key) || searching;
                    out.push(Line { key: key.clone(), node: Node::Kind { conn: k.id.clone(), db: db.into(), schema: schema.into(), kind: *kind }, depth, label: kind.plural().into(), note: hits.len().to_string().into(), icon: kind_icon(*kind), color: Some(colors::object(*kind, cx)), open: Some(open) });
                    if open {
                        for o in hits {
                            out.push(Line { key: format!("{key}:{}:{}", o.name, o.detail), node: Node::Object { conn: k.id.clone(), db: db.into(), object: (*o).clone() }, depth: depth + 1, label: o.name.clone().into(), note: if o.detail.is_empty() || *kind == ObjectKind::Table { "".into() } else { Str::from(o.detail.clone()) }, icon: kind_icon(*kind), color: Some(colors::object(*kind, cx)), open: None });
                        }
                    }
                }
            };
            if e.has_schemas() {
                for sc in s.cached_schemas(db).iter().flat_map(|v| v.iter()) {
                    let key = format!("s:{}:{db}:{sc}", k.id);
                    let open = self.open.contains(&key) || searching;
                    let at = out.len();
                    out.push(Line { key: key.clone(), node: Node::Schema { conn: k.id.clone(), db: db.into(), schema: sc.clone() }, depth: d + 1, label: sc.clone().into(), note: "".into(), icon: I::Box, color: live(s.cached_objects(db, sc, ObjectKind::Table).is_some()), open: Some(open) });
                    if open {
                        info(&key, d + 2, out);
                        push_kinds(sc, d + 2, false, out);
                    }
                    if searching && out.len() == at + 1 && !fold(sc).contains(f) {
                        out.pop();
                    }
                }
                push_kinds("", d + 1, false, out);
            } else {
                push_kinds("", d + 1, true, out);
            }
        }
        if searching && out.len() == start + 1 && !fold(db).contains(f) {
            out.pop();
        }
    }

    fn done(&mut self, key: &str, r: Result<()>, cx: &mut Context<Self>) {
        self.loading.remove(key);
        if let Err(e) = r {
            self.errors.insert(key.into(), format!("{} {}", e.explain(), e.message));
        }
        self.rebuild(cx);
    }

    pub fn toggle(&mut self, key: &str, node: &Node, window: &mut Window, cx: &mut Context<Self>) {
        if let Node::Group(_) = node {
            let k = format!("{key}:fermé");
            if !self.open.remove(&k) {
                self.open.insert(k);
            }
        } else if !self.open.remove(key) {
            self.open.insert(key.into());
            self.load(key.into(), node.clone(), window, cx);
        }
        let (st, o) = (core(cx).store.clone(), self.open.clone());
        runtime().spawn_blocking(move || st.set("tree_open", &o).ok());
        self.rebuild(cx);
    }

    /// Charge les enfants d'un nœud en tâche de fond (ARB-01).
    fn load(&mut self, key: String, node: Node, window: &mut Window, cx: &mut Context<Self>) {
        self.errors.remove(&key);
        let this = cx.entity();
        match node {
            Node::Conn(id) => {
                self.loading.insert(key.clone());
                window.defer(cx, move |window, cx| {
                    let t = this.clone();
                    let (i, k) = (id.clone(), key.clone());
                    with_session(&id, window, cx, move |s, window, cx| {
                        t.update(cx, |_, cx| {
                            let s2 = s.clone();
                            bg(window, cx, async move { s2.databases().await }, move |t: &mut Self, r, window, cx| {
                                let r = r.map(|d| {
                                    let base = s.default_db();
                                    let one = (d.len() == 1).then(|| d[0].clone());
                                    t.dbs.insert(i.clone(), d);
                                    // La base demandée par la connexion s'ouvre toute seule.
                                    let want = core(cx).conn(&i).map(|c| c.database.clone()).filter(|b| !b.is_empty()).or(one).unwrap_or(base);
                                    if t.dbs[&i].contains(&want) {
                                        let k = format!("d:{i}:{want}");
                                        if t.open.insert(k.clone()) {
                                            t.load(k, Node::Db { conn: i.clone(), db: want }, window, cx);
                                        }
                                    }
                                });
                                t.done(&k, r, cx);
                            })
                        })
                    });
                    // Ouverture abandonnée ou en échec : le nœud se referme.
                    let (t, k2, i2) = (this.clone(), key.clone(), id.clone());
                    window
                        .spawn(cx, async move |cx| loop {
                            cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                            let stop = cx.update(|_, cx| {
                                if core(cx).opening.contains_key(&i2) {
                                    return false;
                                }
                                if !core(cx).sessions.contains_key(&i2) {
                                    t.update(cx, |t, cx| {
                                        t.loading.remove(&k2);
                                        t.open.remove(&k2);
                                        t.rebuild(cx);
                                    });
                                }
                                true
                            });
                            if !matches!(stop, Ok(false)) {
                                break;
                            }
                        })
                        .detach();
                });
            }
            Node::Db { conn, db } => {
                let Some(s) = core(cx).sessions.get(&conn).cloned() else { return };
                self.loading.insert(key.clone());
                let (k, d) = (key.clone(), db.clone());
                bg(
                    window,
                    cx,
                    async move {
                        let kinds = s.driver.caps().kinds;
                        if s.engine().has_schemas() {
                            let v = s.schemas(&d).await?;
                            for k in kinds.iter().filter(|k| db_level(**k)) {
                                s.objects(&d, "", *k).await.ok();
                            }
                            Ok(v.to_vec())
                        } else {
                            Self::objects(&s, &d, "", kinds).await?;
                            Ok(vec![])
                        }
                    },
                    move |t: &mut Self, r: Result<Vec<String>>, window, cx| {
                        let r = r.map(|v| {
                            if let Some(e) = core(cx).conn(&conn).map(|c| c.engine) {
                                let sc = v.iter().find(|s| *s == e.default_schema()).or(v.first()).cloned();
                                if let Some(sc) = sc {
                                    let k = format!("s:{conn}:{db}:{sc}");
                                    if t.open.insert(k.clone()) {
                                        t.load(k, Node::Schema { conn: conn.clone(), db: db.clone(), schema: sc }, window, cx);
                                    }
                                } else {
                                    t.open_main(&conn, &db, "");
                                }
                            }
                        });
                        t.done(&k, r, cx);
                    },
                );
            }
            Node::Schema { conn, db, schema } => {
                let Some(s) = core(cx).sessions.get(&conn).cloned() else { return };
                self.loading.insert(key.clone());
                let (d, sc) = (db.clone(), schema.clone());
                bg(
                    window,
                    cx,
                    async move {
                        let kinds = s.driver.caps().kinds;
                        Self::objects(&s, &d, &sc, kinds).await?;
                        // La structure sert à la complétion : on la prépare tout de suite.
                        tokio::spawn(async move { s.tables(&d, &sc).await.map(|_| ()) });
                        Ok(())
                    },
                    move |t: &mut Self, r: Result<()>, _, cx| {
                        t.open_main(&conn, &db, &schema);
                        t.done(&key, r, cx);
                    },
                );
            }
            _ => {}
        }
    }

    fn open_main(&mut self, conn: &str, db: &str, schema: &str) {
        for k in [ObjectKind::Table, ObjectKind::Collection] {
            self.open.insert(format!("k:{conn}:{db}:{schema}:{k:?}"));
        }
    }

    async fn objects(s: &Arc<Session>, db: &str, schema: &str, kinds: &[ObjectKind]) -> Result<()> {
        for k in kinds {
            if schema.is_empty() && s.engine().has_schemas() == !db_level(*k) && s.engine().has_schemas() {
                continue;
            }
            // Un droit manquant sur une nature d'objets ne cache pas les autres.
            match s.objects(db, schema, *k).await {
                Err(e) if matches!(k, ObjectKind::Table | ObjectKind::Collection) => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// Ouvre une connexion et déplie son nœud.
    pub fn expand(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let key = format!("c:{id}");
        self.selected = key.clone();
        if self.open.insert(key.clone()) || !core(cx).sessions.contains_key(id) {
            self.load(key, Node::Conn(id.into()), window, cx);
        }
        self.rebuild(cx);
    }
    /// Oublie ce qui dépendait d'une session fermée.
    pub fn closed(&mut self, id: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.open.retain(|k| k != &format!("c:{id}") && !["d", "s", "k"].iter().any(|p| k.starts_with(&format!("{p}:{id}:"))));
        self.dbs.remove(id);
        self.rebuild(cx);
    }

    /// Vide le cache d'une base et relit ce qui est ouvert.
    pub fn refresh_db(&mut self, conn: &str, db: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = core(cx).sessions.get(conn).cloned() else { return };
        s.refresh(db);
        let mut v: Vec<(String, Node)> = vec![];
        for k in &self.open {
            if let Some(d) = k.strip_prefix(&format!("d:{conn}:")) {
                if db.is_empty() || d == db {
                    v.push((k.clone(), Node::Db { conn: conn.into(), db: d.into() }));
                }
            } else if let Some((d, sc)) = k.strip_prefix(&format!("s:{conn}:")).and_then(|x| x.split_once(':')) {
                if db.is_empty() || d == db {
                    v.push((k.clone(), Node::Schema { conn: conn.into(), db: d.into(), schema: sc.into() }));
                }
            }
        }
        for (k, n) in v {
            self.load(k, n, window, cx);
        }
    }

    pub fn refresh_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(l) = self.line().cloned() else { return };
        match &l.node {
            Node::Conn(_) => {
                if let (Some(c), Some(s)) = (l.node.conn(), l.node.conn().and_then(|c| core(cx).sessions.get(c))) {
                    s.refresh("");
                    let c = c.to_string();
                    self.load(l.key.clone(), l.node.clone(), window, cx);
                    self.refresh_db(&c, "", window, cx);
                }
            }
            n => {
                if let (Some(c), Some((_, d, _))) = (n.conn(), self.target()) {
                    let c = c.to_string();
                    self.refresh_db(&c, &d, window, cx);
                }
            }
        }
    }

    fn activate(&mut self, l: &Line, window: &mut Window, cx: &mut Context<Self>) {
        match &l.node {
            Node::Object { conn, db, object } => {
                let (c, d, o) = (conn.clone(), db.clone(), object.clone());
                window.defer(cx, move |w, cx| crate::tools::open_object(&c, &d, &o, w, cx));
            }
            Node::Query(q) => {
                let q = q.clone();
                window.defer(cx, move |w, cx| crate::query::open_saved(q, w, cx));
            }
            Node::Info => {}
            _ if l.open.is_some() => self.toggle(&l.key, &l.node, window, cx),
            _ => {}
        }
    }

    fn key(&mut self, e: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.lines.len();
        if n == 0 {
            return;
        }
        let at = self.lines.iter().position(|l| l.key == self.selected);
        let i = at.unwrap_or(0);
        let l = self.lines[i].clone();
        let go = |t: &mut Self, i: usize| {
            t.selected = t.lines[i].key.clone();
            t.scroll.scroll_to_item(i, gpui::ScrollStrategy::Nearest);
        };
        match e.keystroke.key.as_str() {
            "down" => go(self, if at.is_none() { 0 } else { (i + 1).min(n - 1) }),
            "up" => go(self, i.saturating_sub(1)),
            "home" => go(self, 0),
            "end" => go(self, n - 1),
            "right" if l.open == Some(false) => self.toggle(&l.key, &l.node, window, cx),
            "right" => go(self, (i + 1).min(n - 1)),
            "left" if l.open == Some(true) => self.toggle(&l.key, &l.node, window, cx),
            "left" => {
                if let Some(p) = (0..i).rev().find(|p| self.lines[*p].depth < l.depth) {
                    go(self, p)
                }
            }
            "enter" => self.activate(&l, window, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Focusable for Tree {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Tree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lines = self.lines.clone();
        let n = lines.len();
        v_flex().size_full().bg(cx.theme().sidebar).border_r_1().border_color(cx.theme().border).child(div().p_2().child(Input::new(&self.filter).small().cleanable(true).prefix(Icon::new(I::Search).small()))).child(
            div().id("tree").flex_1().min_h_0().track_focus(&self.focus).key_context("Tree").on_key_down(cx.listener(Self::key)).child(
                uniform_list(
                    "tree-lines",
                    n,
                    cx.processor(move |t: &mut Self, range: std::ops::Range<usize>, _, cx| {
                        range
                            .filter_map(|i| lines.get(i).cloned())
                            .map(|l| {
                                let sel = l.key == t.selected;
                                let (l1, l2) = (l.clone(), l.clone());
                                let arrow = l.open.map(|o| if o { I::ChevronDown } else { I::ChevronRight });
                                h_flex()
                                    .id(Str::from(l.key.clone()))
                                    .w_full()
                                    .h(px(25.))
                                    .pl(px(6. + 14. * l.depth as f32))
                                    .pr_2()
                                    .gap_1p5()
                                    .when(sel, |d| d.bg(cx.theme().list_active))
                                    .hover(|d| d.bg(cx.theme().list_hover))
                                    .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |t, _, _, cx| {
                                        t.selected = l1.key.clone();
                                        cx.notify();
                                    }))
                                    .on_click(cx.listener(move |t, e: &ClickEvent, window, cx| {
                                        t.selected = l2.key.clone();
                                        t.focus.focus(window, cx);
                                        if e.click_count() == 2 && l2.open.is_none() {
                                            t.activate(&l2, window, cx);
                                        } else if e.click_count() == 1 && l2.open.is_some() {
                                            t.toggle(&l2.key, &l2.node, window, cx);
                                        }
                                        cx.notify();
                                    }))
                                    .child(div().w(px(14.)).flex_shrink_0().when_some(arrow, |d, a| d.child(Icon::new(a).xsmall().text_color(cx.theme().muted_foreground))))
                                    .child(Icon::new(l.icon).xsmall().flex_shrink_0().text_color(l.color.unwrap_or(cx.theme().muted_foreground)))
                                    .child(div().flex_1().min_w_0().truncate().child(l.label.clone()))
                                    .when(!l.note.is_empty(), |d| d.child(div().max_w(px(120.)).truncate().text_xs().text_color(cx.theme().muted_foreground).child(l.note.clone())))
                                    .context_menu(move |m, _, cx| crate::tools::node_menu(&l.node, &l.key, m.max_h(px(760.)), cx))
                                    .into_any_element()
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .size_full(),
            ),
        )
    }
}
