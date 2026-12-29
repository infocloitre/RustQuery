//! Assistant de requête (AST-01 à AST-09).

use crate::cmd::Cmd;
use crate::docs::{Docs, How};
use crate::grid::{Grid, GridEvent};
use crate::palette::Entry;
use crate::prelude::*;
use crate::query::{Code, QueryPage};
use crate::workspace::open_page;
use gpui::{canvas, point, Bounds, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Point};
use rustquery_core::builder::{self as b, Agg, Built, Field, Join, JoinKind, Node, Op, Sort, Spec};
use rustquery_core::complete::Catalog;
use rustquery_core::session::{ExecState, Execution, Runner, Statement};

// ------------------------------------------------ petit résultat intégré

/// Exécute une requête et montre son résultat sous l'éditeur en cours.
pub struct Peek {
    conn: String,
    runner: Option<Arc<Runner>>,
    exec: Option<Arc<Execution>>,
    pub state: ExecState,
    grid: Option<Entity<Grid>>,
    docs: Option<Entity<Docs>>,
    _subs: Vec<Subscription>,
}

impl Peek {
    pub fn new(conn: &str) -> Self {
        Peek { conn: conn.into(), runner: None, exec: None, state: Default::default(), grid: None, docs: None, _subs: vec![] }
    }
    pub fn running(&self) -> bool {
        self.exec.is_some()
    }
    pub fn cancel(&mut self) {
        if let Some(e) = &self.exec {
            e.cancel.cancel();
        }
    }
    pub fn run(&mut self, db: &str, schema: &str, sql: String, params: HashMap<String, Option<String>>, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel();
        let this = cx.entity();
        let (id, db, schema) = (self.conn.clone(), db.to_string(), schema.to_string());
        window.defer(cx, move |w, cx| {
            with_session(&id, w, cx, move |s, w, cx| {
                this.update(cx, |t, cx| {
                    if t.runner.as_ref().is_none_or(|r| !Arc::ptr_eq(&r.session, &s)) {
                        t.runner = Some(Runner::new(s, db, schema));
                    }
                    let ex = t.runner.clone().unwrap().execute(vec![Statement { text: sql, offset: 0 }], params);
                    t.exec = Some(ex.clone());
                    t.state = Default::default();
                    let mut made = false;
                    poll(w, cx, 40, move |t: &mut Self, w, cx| {
                        if t.exec.as_ref().is_none_or(|e| !Arc::ptr_eq(e, &ex)) {
                            return false;
                        }
                        t.state = ex.snapshot();
                        if let (false, Some(set)) = (made, t.state.results.first().cloned()) {
                            made = true;
                            let e = core(cx).conn(&t.conn).map(|c| c.engine).unwrap_or_default();
                            let g = cx.new(|cx| Grid::new(e, set, w, cx));
                            t._subs = vec![cx.subscribe_in(&g, w, |_, g, ev: &GridEvent, w, cx| {
                                if let GridEvent::View { row, col } = ev {
                                    let (g, r, c) = (g.clone(), *row, *col);
                                    w.defer(cx, move |w, cx| crate::grid::view_cell(&g, r, c, w, cx));
                                }
                            })];
                            t.grid = Some(g);
                            t.docs = (e == Engine::Mongo).then(|| cx.new(|cx| Docs::new(w, cx)));
                            if let Some(d) = &t.docs {
                                t._subs.push(cx.observe(d, |_, _, cx| cx.notify()));
                            }
                        }
                        if let Some(g) = &t.grid {
                            g.update(cx, |g, cx| g.grew(cx));
                        }
                        if t.state.done {
                            t.exec = None;
                            if let (Some(d), Some(s)) = (&t.docs, t.state.results.first()) {
                                d.update(cx, |d, cx| d.load(s, w, cx));
                            }
                        }
                        !t.state.done
                    });
                    cx.notify();
                })
            })
        });
        cx.notify();
    }
}

impl Render for Peek {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let err = self.state.error.clone().filter(|e| e.kind != ErrKind::Cancelled);
        let failed = err.is_some();
        let doc = self.docs.clone().filter(|d| d.read(cx).how != How::Grid);
        v_flex()
            .size_full()
            .child(
                bar(cx)
                    .child(div().font_semibold().text_sm().child(tr("Résultat", "Result")))
                    .when(self.running(), |d| d.child(Spinner::new().small()).child(Button::new("stop").xsmall().danger().label(tr("Annuler", "Cancel")).on_click(cx.listener(|t, _, _, _| t.cancel()))))
                    .child(div().flex_1())
                    .when_some(self.docs.as_ref(), |d, x| d.child(Docs::switch(x, cx)))
                    .when(!self.state.results.is_empty(), |d| d.child(note(format!("{} {} · {}", count(self.state.rows as u64), tr("lignes", "rows"), ms(self.state.elapsed.as_millis())), cx))),
            )
            .when_some(err, |d, e| d.child(banner(format!("{}\n{}", e.explain(), e.message), true, cx)))
            .child(match (doc, &self.grid) {
                (Some(d), _) => div().flex_1().min_h_0().child(d),
                (_, Some(g)) => div().flex_1().min_h_0().child(g.clone()),
                _ if failed => div(),
                _ => v_flex().flex_1().items_center().justify_center().child(note(tr("Le résultat s'affiche ici.", "The result appears here."), cx)),
            })
    }
}

// ------------------------------------------------ page

const W: f32 = 210.;
const HEAD: f32 = 28.;
const ROW: f32 = 24.;
const ROWS: usize = 9;

enum Drag {
    Table(usize, Point<Pixels>, f32, f32),
    /// Tirer une colonne vers une autre crée la jointure (AST-07).
    Link(usize, String),
}

pub struct BuilderPage {
    conn: String,
    db: String,
    schema: String,
    cat: Option<Arc<Catalog>>,
    /// La lecture de la structure a déjà été demandée.
    asked: bool,
    error: Option<Str>,
    spec: Spec,
    built: Option<Built>,
    problem: Option<Str>,
    code: Entity<Code>,
    peek: Entity<Peek>,
    ran: bool,
    target: Option<WeakEntity<QueryPage>>,
    /// Requête à rouvrir quand le catalogue est là.
    source: String,
    first: String,
    inputs: HashMap<String, (Entity<InputState>, Subscription)>,
    limit: Entity<InputState>,
    drag: Option<Drag>,
    mouse: Point<Pixels>,
    origin: std::rc::Rc<std::cell::Cell<Point<Pixels>>>,
    _subs: Vec<Subscription>,
}

/// Ouvre l'assistant, éventuellement sur une requête existante (AST-08).
pub fn open(conn: &str, db: &str, schema: &str, sql: &str, target: Option<WeakEntity<QueryPage>>, window: &mut Window, cx: &mut App) {
    make(conn, db, schema, sql, "", target, window, cx)
}
pub fn open_on(conn: &str, db: &str, schema: &str, table: &str, window: &mut Window, cx: &mut App) {
    make(conn, db, schema, "", table, None, window, cx)
}

#[allow(clippy::too_many_arguments)]
fn make(conn: &str, db: &str, schema: &str, sql: &str, table: &str, target: Option<WeakEntity<QueryPage>>, window: &mut Window, cx: &mut App) {
    let Some(c) = core(cx).conn(conn) else { return };
    // Une commande aggregate se rouvre dans l'éditeur de pipeline.
    if c.engine == Engine::Mongo && sql.contains(".aggregate") {
        return crate::pipeline::open(conn, db, "", sql, target, window, cx);
    }
    let p = cx.new(|cx| {
        let mut p = BuilderPage::new(conn, db, schema, window, cx);
        p.source = sql.trim().into();
        p.first = table.into();
        p.target = target;
        p.load(window, cx);
        p
    });
    open_page(p, window, cx);
}

type Pick = std::rc::Rc<dyn Fn(&mut BuilderPage, usize, String)>;

impl BuilderPage {
    fn new(conn: &str, db: &str, schema: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let e = core(cx).conn(conn).map(|c| c.engine).unwrap_or_default();
        let limit = text("100", "", window, cx);
        let _subs = vec![cx.subscribe_in(&limit, window, |t: &mut Self, i, ev: &InputEvent, w, cx| {
            if matches!(ev, InputEvent::Change) {
                t.spec.limit = val(i, cx).trim().parse().ok();
                t.rebuild(w, cx);
            }
        })];
        BuilderPage {
            conn: conn.into(),
            db: db.into(),
            schema: schema.into(),
            cat: None,
            asked: false,
            error: None,
            spec: Spec { limit: Some(100), ..Default::default() },
            built: None,
            problem: None,
            code: cx.new(|cx| Code::new(e, conn, "", window, cx).locked()),
            peek: cx.new(|_| Peek::new(conn)),
            ran: false,
            target: None,
            source: String::new(),
            first: String::new(),
            inputs: HashMap::new(),
            limit,
            drag: None,
            mouse: Default::default(),
            origin: Default::default(),
            _subs,
        }
    }

    pub fn restore(s: &Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut p = Self::new(&s.conn, &s.db, &s.schema, window, cx);
        if let Ok(x) = serde_json::from_value::<Spec>(s.json.clone()) {
            set_val(&p.limit, x.limit.map(|n| n.to_string()).unwrap_or_default(), window, cx);
            p.spec = x;
        }
        p
    }

    fn engine(&self, cx: &App) -> Engine {
        core(cx).conn(&self.conn).map(|c| c.engine).unwrap_or_default()
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        self.asked = true;
        let this = cx.entity();
        let id = self.conn.clone();
        window.defer(cx, move |w, cx| {
            with_session(&id, w, cx, move |s, w, cx| {
                this.update(cx, |t, cx| {
                    if t.db.is_empty() {
                        t.db = s.default_db();
                    }
                    if t.schema.is_empty() {
                        t.schema = s.engine().default_schema().into();
                    }
                    let (db, sc) = (t.db.clone(), t.schema.clone());
                    bg(w, cx, async move { Catalog::load(&s, &db, &sc).await }, |t: &mut Self, r, w, cx| match r {
                        Ok(c) => {
                            t.cat = Some(Arc::new(c));
                            t.start(w, cx);
                        }
                        Err(e) => t.error = Some(e.full().into()),
                    });
                })
            })
        });
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cat = self.cat.clone().unwrap();
        let src = std::mem::take(&mut self.source);
        if !src.is_empty() {
            match b::parse(self.engine(cx), &cat, &src) {
                Ok((s, _)) => {
                    set_val(&self.limit, s.limit.map(|n| n.to_string()).unwrap_or_default(), window, cx);
                    self.spec = s;
                    // Une requête ouverte sans place reçoit une disposition lisible.
                    if self.spec.tables.iter().all(|t| t.x == 0. && t.y == 0.) {
                        for (i, t) in self.spec.tables.iter_mut().enumerate() {
                            t.x = 24. + (i % 3) as f32 * 270.;
                            t.y = 20. + (i / 3) as f32 * 270.;
                        }
                    }
                }
                Err(e) => self.error = Some(format!("{} {}", tr("Cette requête ne peut pas être rouverte dans l'assistant :", "This query cannot be reopened in the assistant:"), e.message).into()),
            }
        }
        let t = std::mem::take(&mut self.first);
        if !t.is_empty() {
            let s = self.schema.clone();
            self.spec.add_table(&cat, &s, &t);
        }
        self.changed(window, cx);
    }

    /// La forme a changé : champs recréés et SQL refait.
    fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inputs.clear();
        self.rebuild(window, cx);
    }

    fn rebuild(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cat) = &self.cat else { return };
        self.problem = None;
        self.built = None;
        if self.spec.tables.is_empty() {
            self.problem = self.spec.problem().map(Into::into);
        } else {
            match self.spec.build(self.engine(cx), cat) {
                Ok(b) => self.built = Some(b),
                Err(e) => self.problem = Some(e.message.into()),
            }
        }
        let s = self.built.as_ref().map(|b| b.sql.clone()).unwrap_or_default();
        self.code.update(cx, |c, cx| {
            if c.text(cx) != s {
                c.set_text(&s, window, cx)
            }
        });
        cx.notify();
    }

    /// Requête prête : Mongo reçoit ses valeurs dans le texte, le SQL garde ses paramètres.
    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.built else { return };
        let (sql, p, db, sc) = (b.sql.clone(), b.values(), self.db.clone(), self.schema.clone());
        self.ran = true;
        self.peek.update(cx, |k, cx| k.run(&db, &sc, sql, p, window, cx));
        cx.notify();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = self.built.clone() else { return };
        let (c, d, s) = (self.conn.clone(), self.db.clone(), self.schema.clone());
        let target = self.target.clone().and_then(|t| t.upgrade());
        window.defer(cx, move |w, cx| {
            let p = match target {
                Some(p) => {
                    p.update(cx, |p, cx| p.code.update(cx, |k, cx| k.insert(&b.sql, w, cx)));
                    open_page(p.clone(), w, cx);
                    Some(p)
                }
                None => crate::query::open(&c, &d, &s, &b.sql, false, w, cx),
            };
            if let Some(p) = p {
                p.update(cx, |p, _| p.params.extend(b.values()));
            }
        });
    }

    fn input(&mut self, key: String, value: &str, hint: &str, window: &mut Window, cx: &mut Context<Self>, set: impl Fn(&mut Self, String) + 'static) -> Entity<InputState> {
        if let Some(i) = self.inputs.get(&key) {
            return i.0.clone();
        }
        let i = text(value.to_string(), hint, window, cx);
        let s = cx.subscribe_in(&i, window, move |t: &mut Self, i, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::Change) {
                let v = val(i, cx);
                set(t, v);
                t.rebuild(w, cx);
            }
        });
        self.inputs.insert(key, (i.clone(), s));
        i
    }

    fn act(cx: &Context<Self>, f: impl Fn(&mut Self) + 'static) -> Box<dyn Fn(&ClickEvent, &mut Window, &mut App)> {
        Box::new(cx.listener(move |t, _: &ClickEvent, w, cx| {
            f(t);
            t.changed(w, cx);
        }))
    }

    fn pick<T: Clone + 'static>(cx: &Context<Self>, id: impl Into<gpui::ElementId>, now: impl Into<Str>, opts: Vec<(Str, T)>, f: impl Fn(&mut Self, T) + 'static) -> AnyElement {
        let this = cx.entity();
        div().child(choice(id, now, opts, move |v, w, cx| {
            this.update(cx, |t, cx| {
                f(t, v);
                t.changed(w, cx)
            })
        }))
        .into_any_element()
    }

    fn name(&self, t: usize) -> String {
        self.spec.tables.get(t).map(|t| if t.alias.is_empty() || t.alias == t.name { t.name.clone() } else { format!("{} ({})", t.name, t.alias) }).unwrap_or_default()
    }
    fn columns(&self, t: usize) -> Vec<ColumnDef> {
        let (Some(c), Some(t)) = (&self.cat, self.spec.tables.get(t)) else { return vec![] };
        c.table(&t.schema, &t.name).map(|d| d.columns.clone()).unwrap_or_default()
    }

    /// Bouton de choix d'une colonne parmi les tables présentes.
    fn column_btn(&self, id: String, t: usize, col: &str, only: Option<usize>, cx: &Context<Self>, f: Pick) -> impl IntoElement + use<> {
        let label = if col.is_empty() { tr("Colonne…", "Column…").to_string() } else { format!("{}.{col}", self.spec.tables.get(t).map(|t| t.name.as_str()).unwrap_or("")) };
        let mut v = vec![];
        for i in 0..self.spec.tables.len() {
            if only.is_none_or(|o| o == i) {
                for c in self.columns(i) {
                    v.push((i, self.spec.tables[i].name.clone(), c));
                }
            }
        }
        let this = cx.entity();
        Button::new(Str::from(id)).small().outline().label(label).dropdown_caret(true).on_click(move |_, w, cx| {
            let all = v
                .iter()
                .map(|(i, t, c)| {
                    let (this, f, i, n) = (this.clone(), f.clone(), *i, c.name.clone());
                    Entry::new(I::Columns2, format!("{t}.{}", c.name), c.type_name.clone(), move |w, cx| {
                        this.update(cx, |p, cx| {
                            f(p, i, n.clone());
                            p.changed(w, cx);
                        })
                    })
                })
                .collect();
            crate::palette::list(tr("Choisir une colonne", "Choose a column"), tr("Chercher…", "Search…"), all, w, cx);
        })
    }

    fn pick_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cat) = self.cat.clone() else { return };
        let this = cx.entity();
        let all = cat
            .all_tables()
            .map(|t| {
                let (this, cat, s, n) = (this.clone(), cat.clone(), t.schema.clone(), t.name.clone());
                Entry::new(if t.view { I::Eye } else { I::Table }, t.name.clone(), t.schema.clone(), move |w, cx| {
                    this.update(cx, |p, cx| {
                        p.spec.add_table(&cat, &s, &n);
                        p.changed(w, cx);
                    })
                })
            })
            .collect();
        window.defer(cx, move |w, cx| crate::palette::list(tr("Ajouter une table", "Add a table"), tr("Chercher une table…", "Search a table…"), all, w, cx));
    }

    /// Propose les valeurs déjà présentes dans la colonne (AST-06).
    fn suggest(&mut self, path: Vec<usize>, k: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Node::Cond { table, column, .. }) = self.spec.filter.at(&path).map(|n| n.clone()) else { return };
        let Some(t) = self.spec.tables.get(table).cloned() else { return };
        if column.is_empty() {
            return;
        }
        let Some(s) = core(cx).sessions.get(&self.conn).cloned() else { return };
        let (db, col) = (self.db.clone(), column.clone());
        bg(
            window,
            cx,
            async move {
                let q = b::values_query(s.engine(), &t.schema, &t.name, &col, "");
                s.rows(&db, q).await
            },
            move |t: &mut Self, r, window, cx| match r {
                Ok((_, rows)) => {
                    let this = cx.entity();
                    let all = rows
                        .iter()
                        .filter_map(|r| r.first())
                        .map(|c| match c {
                            // Mongo rend un document { _id: valeur }.
                            Cell::Json(serde_json::Value::Object(o)) if o.len() == 1 => o.values().next().map(|v| v.as_str().map(|s| s.to_string()).unwrap_or(v.to_string())).unwrap_or_default(),
                            c => c.str(),
                        })
                        .map(|v| {
                            let (this, path, v2) = (this.clone(), path.clone(), v.clone());
                            Entry::new(I::Tag, v, "", move |w, cx| {
                                this.update(cx, |p, cx| {
                                    if let Some(Node::Cond { op, values, .. }) = p.spec.filter.at(&path) {
                                        if op.arity().is_none() && !values.iter().any(|v| v == &v2) {
                                            values.retain(|v| !v.is_empty());
                                            values.push(v2.clone());
                                        } else {
                                            while values.len() <= k {
                                                values.push(String::new());
                                            }
                                            values[k] = v2.clone();
                                        }
                                    }
                                    p.changed(w, cx);
                                })
                            })
                        })
                        .collect();
                    window.defer(cx, move |w, cx| crate::palette::list(tr("Valeurs présentes", "Existing values"), tr("Chercher une valeur…", "Search a value…"), all, w, cx));
                }
                Err(e) => t.error = Some(e.full().into()),
            },
        );
    }

    // -------------------------------------------- 1. tables

    fn row_y(&self, t: usize, col: &str) -> f32 {
        let i = self.columns(t).iter().position(|c| c.name == col).unwrap_or(0).min(ROWS - 1);
        self.spec.tables[t].y + HEAD + ROW * i as f32 + ROW / 2.
    }

    fn plan(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let (mut w, mut h) = (600f32, 120f32);
        for (i, t) in self.spec.tables.iter().enumerate() {
            w = w.max(t.x + W + 40.);
            h = h.max(t.y + HEAD + ROW * self.columns(i).len().min(ROWS) as f32 + 24.);
        }
        let mut lines: Vec<(f32, f32, f32, f32)> = vec![];
        for j in &self.spec.joins {
            let (Some(a), Some(b)) = (self.spec.tables.get(j.left), self.spec.tables.get(j.right)) else { continue };
            let on = if j.on.is_empty() { vec![(String::new(), String::new())] } else { j.on.clone() };
            for (l, r) in on {
                let (ya, yb) = (self.row_y(j.left, &l), self.row_y(j.right, &r));
                // Le trait part du côté le plus proche.
                if a.x <= b.x {
                    lines.push((a.x + W, ya, b.x, yb));
                } else {
                    lines.push((a.x, ya, b.x + W, yb));
                }
            }
        }
        let mut free = None;
        if let Some(Drag::Link(t, c)) = &self.drag {
            let o = self.origin.get();
            free = Some((self.spec.tables[*t].x + W, self.row_y(*t, c), f32::from(self.mouse.x - o.x), f32::from(self.mouse.y - o.y)));
        }
        let (color, soft) = (cx.theme().primary, cx.theme().muted_foreground);
        let origin = self.origin.clone();
        let mongo = self.engine(cx) == Engine::Mongo;
        div()
            .id("plan")
            .w_full()
            .max_h(px(420.))
            .overflow_scroll()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted.opacity(0.3))
            .child(
                div()
                    .relative()
                    .w(px(w))
                    .h(px(h))
                    .on_mouse_move(cx.listener(|t, e: &MouseMoveEvent, _, cx| {
                        t.mouse = e.position;
                        match &t.drag {
                            Some(Drag::Table(i, from, x, y)) => {
                                let (i, nx, ny) = (*i, x + f32::from(e.position.x - from.x), y + f32::from(e.position.y - from.y));
                                if let Some(k) = t.spec.tables.get_mut(i) {
                                    (k.x, k.y) = (nx.max(0.), ny.max(0.));
                                }
                                cx.notify();
                            }
                            Some(_) => cx.notify(),
                            None => {}
                        }
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(|t, _: &MouseUpEvent, _, cx| {
                        t.drag = None;
                        cx.notify();
                    }))
                    .child(
                        canvas(move |b: Bounds<Pixels>, _, _| origin.set(b.origin), move |b, _, window, _| {
                            for (k, (x1, y1, x2, y2)) in lines.iter().chain(free.iter()).enumerate() {
                                let p = |x: f32, y: f32| point(b.origin.x + px(x), b.origin.y + px(y));
                                let mut s = PathBuilder::stroke(px(2.));
                                let d = ((x2 - x1).abs() / 2.).max(24.) * if x2 >= x1 { 1. } else { -1. };
                                s.move_to(p(*x1, *y1));
                                s.cubic_bezier_to(p(*x2, *y2), p(x1 + d, *y1), p(x2 - d, *y2));
                                if let Ok(s) = s.build() {
                                    window.paint_path(s, if k < lines.len() { color } else { soft });
                                }
                            }
                        })
                        .absolute()
                        .size_full(),
                    )
                    .children(self.spec.tables.iter().enumerate().map(|(i, t)| {
                        let cols = self.columns(i);
                        v_flex()
                            .absolute()
                            .left(px(t.x))
                            .top(px(t.y))
                            .w(px(W))
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().background)
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .id(("head", i))
                                    .h(px(HEAD))
                                    .px_2()
                                    .bg(cx.theme().muted)
                                    .cursor_move()
                                    .font_semibold()
                                    .text_sm()
                                    .child(div().flex_1().truncate().child(self.name(i)))
                                    .child(Button::new(("x", i)).xsmall().ghost().icon(Icon::new(I::X)).on_click(Self::act(cx, move |t| t.spec.remove_table(i))))
                                    .on_mouse_down(MouseButton::Left, cx.listener(move |t, e: &MouseDownEvent, _, _| {
                                        if let Some(k) = t.spec.tables.get(i) {
                                            t.drag = Some(Drag::Table(i, e.position, k.x, k.y));
                                        }
                                    })),
                            )
                            .child(div().id(("cols", i)).max_h(px(ROW * ROWS as f32)).overflow_y_scroll().children(cols.iter().enumerate().map(|(k, c)| {
                                let on = self.spec.fields.iter().any(|f| f.table == i && f.column == c.name);
                                let (n, n2, n3) = (c.name.clone(), c.name.clone(), c.name.clone());
                                h_flex()
                                    .id(("c", k))
                                    .h(px(ROW))
                                    .px_2()
                                    .gap_2()
                                    .text_sm()
                                    .hover(|d| d.bg(cx.theme().list_hover))
                                    .child(Checkbox::new(("k", k)).small().checked(on).on_click(cx.listener(move |t, _: &bool, w, cx| {
                                        t.spec.toggle_field(i, &n);
                                        t.changed(w, cx);
                                    })))
                                    .child(
                                        div()
                                            .id(("n", k))
                                            .flex_1()
                                            .truncate()
                                            .child(c.name.clone())
                                            .when(!mongo, |d| d.cursor_grab().on_mouse_down(MouseButton::Left, cx.listener(move |t, e: &MouseDownEvent, _, _| {
                                                t.mouse = e.position;
                                                t.drag = Some(Drag::Link(i, n2.clone()));
                                            }))),
                                    )
                                    .child(div().text_xs().text_color(cx.theme().muted_foreground).max_w(px(70.)).truncate().child(c.type_name.clone()))
                                    .on_mouse_up(MouseButton::Left, cx.listener(move |t, _: &MouseUpEvent, w, cx| {
                                        if let Some(Drag::Link(a, col)) = t.drag.take() {
                                            if a != i {
                                                t.link(a, col, i, n3.clone());
                                                t.changed(w, cx);
                                            }
                                        }
                                        cx.notify();
                                    }))
                            })))
                    })),
            )
    }

    fn link(&mut self, a: usize, ca: String, b: usize, cb: String) {
        let (l, r, pair) = if a < b { (a, b, (ca, cb)) } else { (b, a, (cb, ca)) };
        match self.spec.joins.iter_mut().find(|j| j.left == l && j.right == r) {
            Some(j) => j.on.push(pair),
            None => self.spec.joins.push(Join { kind: JoinKind::Inner, left: l, right: r, on: vec![pair] }),
        }
    }

    fn joins(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        v_flex().gap_1().children(self.spec.joins.iter().enumerate().map(|(i, j)| {
            let kinds = JoinKind::ALL.iter().map(|k| (Str::from(k.label()), *k)).collect();
            h_flex()
                .gap_1()
                .flex_wrap()
                .text_sm()
                .child(format!("{} ⟷ {}", self.name(j.left), self.name(j.right)))
                .child(Self::pick(cx, ("jk", i), j.kind.label(), kinds, move |t, k| t.spec.joins[i].kind = k))
                .children(j.on.iter().enumerate().map(|(k, (l, r))| {
                    h_flex()
                        .gap_1()
                        .child(self.column_btn(format!("jl{i}.{k}"), j.left, l, Some(j.left), cx, std::rc::Rc::new(move |t, _, c| t.spec.joins[i].on[k].0 = c)))
                        .child("=")
                        .child(self.column_btn(format!("jr{i}.{k}"), j.right, r, Some(j.right), cx, std::rc::Rc::new(move |t, _, c| t.spec.joins[i].on[k].1 = c)))
                }))
                .child(Button::new(("jx", i)).xsmall().ghost().icon(Icon::new(I::X)).tooltip(tr("Retirer la jointure", "Remove join")).on_click(Self::act(cx, move |t| drop(t.spec.joins.remove(i)))))
        }))
    }

    // -------------------------------------------- 2. filtres

    fn filter(&mut self, path: Vec<usize>, node: &Node, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let id = path.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(".");
        match node {
            Node::Group { any, items } => {
                let kids: Vec<_> = items
                    .iter()
                    .enumerate()
                    .map(|(i, n)| {
                        let mut p = path.clone();
                        p.push(i);
                        self.filter(p, n, window, cx)
                    })
                    .collect();
                let (p1, p2, p3, p4) = (path.clone(), path.clone(), path.clone(), path.clone());
                let opts = vec![(Str::from(tr("Toutes les conditions (ET)", "All conditions (AND)")), false), (tr("Au moins une condition (OU)", "At least one condition (OR)").into(), true)];
                v_flex()
                    .gap_1()
                    .when(!path.is_empty(), |d| d.pl_3().border_l_2().border_color(cx.theme().border))
                    .when(items.len() > 1 || !path.is_empty(), |d| {
                        d.child(h_flex().gap_1().child(Self::pick(cx, Str::from(format!("any{id}")), opts[*any as usize].0.clone(), opts.clone(), move |t, v| {
                            if let Some(Node::Group { any, .. }) = t.spec.filter.at(&p1) {
                                *any = v
                            }
                        })).when(!path.is_empty(), |d| d.child(Button::new(Str::from(format!("gx{id}"))).xsmall().ghost().icon(Icon::new(I::X)).on_click(Self::act(cx, move |t| t.spec.filter.remove(&p4))))))
                    })
                    .children(kids)
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Button::new(Str::from(format!("+c{id}"))).small().ghost().label(tr("+ Condition", "+ Condition")).disabled(self.spec.tables.is_empty()).on_click(Self::act(cx, move |t| {
                                if let Some(Node::Group { items, .. }) = t.spec.filter.at(&p2) {
                                    items.push(Node::Cond { table: 0, column: String::new(), op: Op::Eq, values: vec![String::new()] });
                                }
                            })))
                            .child(Button::new(Str::from(format!("+g{id}"))).small().ghost().label(tr("+ Groupe ET / OU", "+ AND / OR group")).disabled(self.spec.tables.is_empty()).on_click(Self::act(cx, move |t| {
                                if let Some(Node::Group { items, any }) = t.spec.filter.at(&p3) {
                                    let any = !*any;
                                    items.push(Node::Group { any, items: vec![Node::Cond { table: 0, column: String::new(), op: Op::Eq, values: vec![String::new()] }] });
                                }
                            }))),
                    )
                    .into_any_element()
            }
            Node::Cond { table, column, op, values } => {
                let n = op.arity().unwrap_or(values.len().max(1));
                let vals: Vec<AnyElement> = (0..n)
                    .map(|k| {
                        let p = path.clone();
                        let hint = if op.arity().is_none() { tr("valeur", "value") } else { "" };
                        let i = self.input(format!("f{id}:{k}"), values.get(k).map(|s| s.as_str()).unwrap_or(""), hint, window, cx, move |t, v| {
                            if let Some(Node::Cond { values, .. }) = t.spec.filter.at(&p) {
                                while values.len() <= k {
                                    values.push(String::new());
                                }
                                values[k] = v;
                            }
                        });
                        let p = path.clone();
                        h_flex()
                            .gap_0p5()
                            .child(div().w(px(150.)).child(Input::new(&i).small()))
                            .child(icon_btn(Str::from(format!("s{id}:{k}")), I::ListFilter, tr("Choisir parmi les valeurs présentes", "Pick from existing values")).xsmall().on_click(cx.listener(move |t, _, w, cx| t.suggest(p.clone(), k, w, cx))))
                            .into_any_element()
                    })
                    .collect();
                let (p1, p2, p3, p4) = (path.clone(), path.clone(), path.clone(), path.clone());
                let ops = Op::ALL.iter().map(|o| (Str::from(o.label()), *o)).collect();
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(self.column_btn(format!("fc{id}"), *table, column, None, cx, std::rc::Rc::new(move |t, i, c| {
                        if let Some(Node::Cond { table, column, .. }) = t.spec.filter.at(&p1) {
                            (*table, *column) = (i, c);
                        }
                    })))
                    .child(Self::pick(cx, Str::from(format!("fo{id}")), op.label(), ops, move |t, o| {
                        if let Some(Node::Cond { op, values, .. }) = t.spec.filter.at(&p2) {
                            *op = o;
                            values.resize(o.arity().unwrap_or(values.len().max(1)), String::new());
                        }
                    }))
                    .children(vals)
                    .when(op.arity().is_none(), |d| d.child(Button::new(Str::from(format!("fv{id}"))).xsmall().ghost().label("+").on_click(Self::act(cx, move |t| {
                        if let Some(Node::Cond { values, .. }) = t.spec.filter.at(&p3) {
                            values.push(String::new());
                        }
                    }))))
                    .child(Button::new(Str::from(format!("fx{id}"))).xsmall().ghost().icon(Icon::new(I::X)).on_click(Self::act(cx, move |t| t.spec.filter.remove(&p4))))
                    .into_any_element()
            }
        }
    }

    // -------------------------------------------- 3. calculs

    fn fields(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mongo = self.engine(cx) == Engine::Mongo;
        let fields = self.spec.fields.clone();
        let rows: Vec<AnyElement> = fields
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let alias = self.input(format!("a{i}"), &f.alias, tr("nom affiché", "display name"), window, cx, move |t, v| t.spec.fields[i].alias = v.trim().into());
                let aggs = Agg::ALL.iter().map(|a| (Str::from(a.label()), *a)).collect();
                h_flex()
                    .gap_1()
                    .text_sm()
                    .when(!mongo, |d| d.child(Self::pick(cx, ("ag", i), f.agg.label(), aggs, move |t, a| t.spec.fields[i].agg = a)))
                    .child(div().min_w(px(160.)).child(if f.column == "*" { tr("lignes", "rows").to_string() } else { format!("{}.{}", self.spec.tables[f.table].name, f.column) }))
                    .when(!mongo, |d| d.child(tr("nommée", "named")).child(div().w(px(140.)).child(Input::new(&alias).small())))
                    .child(Button::new(("fu", i)).xsmall().ghost().icon(Icon::new(I::ArrowUp)).disabled(i == 0).on_click(Self::act(cx, move |t| t.swap_fields(i - 1, i))))
                    .child(Button::new(("fx", i)).xsmall().ghost().icon(Icon::new(I::X)).on_click(Self::act(cx, move |t| t.spec.remove_field(i))))
                    .into_any_element()
            })
            .collect();
        let grouped = fields.iter().any(|f| f.agg != Agg::None);
        let by: Vec<String> = fields.iter().filter(|f| f.agg == Agg::None).map(|f| f.column.clone()).collect();
        let having: Vec<AnyElement> = self
            .spec
            .having
            .clone()
            .iter()
            .enumerate()
            .map(|(i, (fi, op, values))| {
                let ops = Op::ALL.iter().map(|o| (Str::from(o.label()), *o)).collect();
                let label = |f: &Field| Str::from(if f.alias.is_empty() { format!("{} {}", f.agg.label(), f.column) } else { f.alias.clone() });
                let of = fields.iter().enumerate().filter(|(_, f)| f.agg != Agg::None).map(|(i, f)| (label(f), i)).collect();
                let vals: Vec<_> = (0..op.arity().unwrap_or(values.len().max(1)))
                    .map(|k| {
                        let e = self.input(format!("h{i}:{k}"), values.get(k).map(|s| s.as_str()).unwrap_or(""), "", window, cx, move |t, v| {
                            let vs = &mut t.spec.having[i].2;
                            vs.resize(vs.len().max(k + 1), String::new());
                            vs[k] = v;
                        });
                        div().w(px(120.)).child(Input::new(&e).small())
                    })
                    .collect();
                h_flex()
                    .gap_1()
                    .text_sm()
                    .child(tr("Garder si", "Keep if"))
                    .child(Self::pick(cx, ("hf", i), fields.get(*fi).map(label).unwrap_or_default(), of, move |t, f| t.spec.having[i].0 = f))
                    .child(Self::pick(cx, ("ho", i), op.label(), ops, move |t, o| t.spec.having[i].1 = o))
                    .children(vals)
                    .child(Button::new(("hx", i)).xsmall().ghost().icon(Icon::new(I::X)).on_click(Self::act(cx, move |t| drop(t.spec.having.remove(i)))))
                    .into_any_element()
            })
            .collect();
        v_flex()
            .gap_1()
            .when(fields.is_empty(), |d| d.child(note(tr("Aucune colonne cochée : toutes les colonnes sont affichées.", "No column ticked: every column is shown."), cx)))
            .children(rows)
            .when(grouped, |d| d.child(note(if by.is_empty() { tr("Un seul total pour toutes les lignes.", "A single total for all rows.").to_string() } else { format!("{} {}", tr("Regroupé par", "Grouped by"), by.join(", ")) }, cx)))
            .children(having)
            .when(!mongo, |d| {
                d.child(
                    h_flex()
                        .gap_1()
                        .child(Button::new("count").small().ghost().label(tr("+ Nombre de lignes", "+ Row count")).disabled(self.spec.tables.is_empty()).on_click(Self::act(cx, |t| t.spec.fields.push(Field { table: 0, column: "*".into(), agg: Agg::Count, alias: tr("nombre", "count").into() }))))
                        .when(grouped, |d| d.child(Button::new("having").small().ghost().label(tr("+ Condition sur un calcul", "+ Condition on a total")).on_click(Self::act(cx, |t| {
                            if let Some(i) = t.spec.fields.iter().position(|f| f.agg != Agg::None) {
                                t.spec.having.push((i, Op::Gt, vec![String::new()]));
                            }
                        }))))
                        .child(Checkbox::new("distinct").small().label(tr("Sans doublons", "Distinct rows")).checked(self.spec.distinct).on_click(cx.listener(|t, v: &bool, w, cx| {
                            t.spec.distinct = *v;
                            t.changed(w, cx);
                        }))),
                )
            })
    }

    fn swap_fields(&mut self, a: usize, b: usize) {
        self.spec.fields.swap(a, b);
        let m = |i: &mut usize| *i = if *i == a { b } else if *i == b { a } else { *i };
        self.spec.sort.iter_mut().filter_map(|s| s.field.as_mut()).for_each(m);
        self.spec.having.iter_mut().for_each(|h| m(&mut h.0));
    }

    // -------------------------------------------- 4. tri et limite

    fn sorts(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let mut opts: Vec<(Str, Sort)> = self.spec.fields.iter().enumerate().map(|(i, f)| (Str::from(if f.alias.is_empty() { format!("{} {}", if f.agg == Agg::None { "" } else { f.agg.label() }, f.column).trim().to_string() } else { f.alias.clone() }), Sort { field: Some(i), ..Default::default() })).collect();
        // Un regroupement ne trie que par ce qu'il affiche.
        if self.spec.fields.iter().all(|f| f.agg == Agg::None) {
            for t in 0..self.spec.tables.len() {
                opts.extend(self.columns(t).into_iter().map(|c| (Str::from(format!("{}.{}", self.spec.tables[t].name, c.name)), Sort { field: None, table: t, column: c.name, desc: false })));
            }
        }
        let rows: Vec<_> = self
            .spec
            .sort
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let now = opts.iter().find(|(_, o)| o.field == s.field && (s.field.is_some() || (o.table == s.table && o.column == s.column))).map(|o| o.0.clone()).unwrap_or_default();
                let desc = s.desc;
                h_flex()
                    .gap_1()
                    .child(Self::pick(cx, ("so", i), now, opts.clone(), move |t, o| {
                        let d = t.spec.sort[i].desc;
                        t.spec.sort[i] = Sort { desc: d, ..o };
                    }))
                    .child(Self::pick(cx, ("sd", i), if desc { tr("décroissant", "descending") } else { tr("croissant", "ascending") }, vec![(tr("croissant", "ascending").into(), false), (tr("décroissant", "descending").into(), true)], move |t, d| t.spec.sort[i].desc = d))
                    .child(Button::new(("sx", i)).xsmall().ghost().icon(Icon::new(I::X)).on_click(Self::act(cx, move |t| drop(t.spec.sort.remove(i)))))
            })
            .collect();
        let first = opts.first().map(|o| o.1.clone());
        v_flex()
            .gap_1()
            .children(rows)
            .child(h_flex().child(Button::new("+s").small().ghost().label(tr("+ Tri", "+ Sort")).disabled(first.is_none()).on_click(Self::act(cx, move |t| t.spec.sort.extend(first.clone())))))
            .child(h_flex().gap_2().text_sm().child(div().w(px(90.)).child(Input::new(&self.limit).small())).child(tr("lignes maximum (vide : sans limite)", "rows maximum (empty: no limit)")))
    }
}

impl Page for BuilderPage {
    fn title(&self, _: &App) -> Str {
        match self.spec.tables.first() {
            Some(t) => format!("Assistant · {}", t.name).into(),
            None => "Assistant".into(),
        }
    }
    fn icon(&self) -> I {
        I::WandSparkles
    }
    fn conn(&self) -> Option<String> {
        Some(self.conn.clone())
    }
    fn place(&self, _: &App) -> (String, String) {
        (self.db.clone(), self.schema.clone())
    }
    fn saved(&self, _: &App) -> Option<Saved> {
        Some(Saved { kind: "builder".into(), conn: self.conn.clone(), db: self.db.clone(), schema: self.schema.clone(), json: serde_json::to_value(&self.spec).unwrap_or_default(), ..Default::default() })
    }
    fn on(&mut self, c: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        match c {
            Cmd::RunAll | Cmd::RunCurrent => self.run(window, cx),
            Cmd::Cancel => self.peek.update(cx, |p, _| p.cancel()),
            Cmd::Refresh => {
                if let Some(s) = core(cx).sessions.get(&self.conn) {
                    s.refresh(&self.db);
                }
                self.load(window, cx)
            }
            _ => {}
        }
    }
    fn closing(&mut self, cx: &mut Context<Self>) {
        self.peek.update(cx, |p, _| p.cancel());
    }
}

impl Render for BuilderPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let e = self.engine(cx);
        let mongo = e == Engine::Mongo;
        let title = |s: &str| div().pt_3().pb_1().font_semibold().child(s.to_string());
        let root = self.spec.filter.clone();
        let filter = self.filter(vec![], &root, window, cx);
        let fields = self.fields(window, cx);
        let ready = self.cat.is_some();
        // Onglet restauré : la structure est lue dès que la connexion est ouverte ailleurs.
        if !ready && !self.asked && core(cx).sessions.contains_key(&self.conn) {
            self.load(window, cx);
        }
        let hint = match e {
            Engine::SqlServer => tr("SQL Server : la limite s'écrit TOP.", "SQL Server: the limit is written TOP."),
            Engine::Mongo => tr("La commande find est prête pour l'éditeur.", "The find command is ready for the editor."),
            _ => tr("Les valeurs partent toujours comme paramètres.", "Values are always sent as parameters."),
        };
        let left = div().id("left").size_full().overflow_y_scroll().px_4().pb_4().child(
            v_flex()
                .when_some(self.error.clone(), |d, e| d.child(div().pt_2().child(banner(e, true, cx))))
                .when(!ready && self.error.is_none(), |d| {
                    d.child(h_flex().pt_3().gap_2().child(note(tr("Structure de la base à lire.", "Database structure to be read."), cx)).child(Button::new("load").small().primary().label(tr("Se connecter", "Connect")).on_click(cx.listener(|t, _, w, cx| t.load(w, cx)))))
                })
                .child(h_flex().gap_3().child(title(if mongo { tr("1. Collection et champs", "1. Collection and fields") } else { tr("1. Tables et colonnes", "1. Tables and columns") })).child(
                    Button::new("add").small().outline().icon(Icon::new(I::Plus)).label(if mongo { tr("Collection", "Collection") } else { tr("Table", "Table") }).disabled(!ready || (mongo && !self.spec.tables.is_empty())).on_click(cx.listener(|t, _, w, cx| t.pick_table(w, cx))),
                ))
                .child(self.plan(cx))
                .when(self.spec.tables.len() > 1, |d| d.child(note(tr("Tirez une colonne vers une autre table pour créer une jointure.", "Drag a column onto another table to create a join."), cx)).child(self.joins(cx)))
                .child(title(tr("2. Filtres", "2. Filters")))
                .child(filter)
                .child(title(if mongo { tr("3. Champs affichés", "3. Shown fields") } else { tr("3. Calculs et regroupement", "3. Totals and grouping") }))
                .child(fields)
                .child(title(tr("4. Tri et limite", "4. Sort and limit")))
                .child(self.sorts(cx)),
        );
        let right = v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .border_l_1()
            .border_color(cx.theme().border)
            .child(div().font_semibold().child(if mongo { tr("Commande générée", "Generated command") } else { tr("SQL généré", "Generated SQL") }))
            .child(div().flex_1().min_h_0().child(self.code.clone()))
            .when_some(self.problem.clone(), |d, p| d.child(banner(p, false, cx)))
            .child(note(hint, cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(Button::new("send").small().outline().flex_1().label(tr("Vers l'éditeur", "To the editor")).disabled(self.built.is_none()).on_click(cx.listener(|t, _, w, cx| t.send(w, cx))))
                    .child(Button::new("run").small().primary().flex_1().icon(Icon::new(I::Play)).label(tr("Exécuter", "Run")).disabled(self.built.is_none()).on_click(cx.listener(|t, _, w, cx| t.run(w, cx)))),
            )
            .when(mongo, |d| {
                d.child(Button::new("pipe").small().ghost().label(tr("Continuer en pipeline d'agrégation", "Continue as aggregation pipeline")).disabled(self.spec.tables.is_empty()).on_click(cx.listener(|t, _, w, cx| {
                    let (c, d, n) = (t.conn.clone(), t.db.clone(), t.spec.tables[0].name.clone());
                    w.defer(cx, move |w, cx| crate::pipeline::open(&c, &d, &n, "", None, w, cx));
                })))
            });
        let top = h_resizable("asst").child(resizable_panel().child(left)).child(resizable_panel().size(px(360.)).child(right));
        if self.ran {
            v_resizable("asst-v").child(resizable_panel().child(top)).child(resizable_panel().size(px(240.)).child(self.peek.clone())).into_any_element()
        } else {
            div().size_full().child(top).into_any_element()
        }
    }
}
