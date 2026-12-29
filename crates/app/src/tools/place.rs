//! Choix d'une connexion, d'une base et d'un schéma, commun à tous les outils.

use crate::prelude::*;

pub struct Place {
    pub conn: String,
    pub db: String,
    pub schema: String,
    dbs: Vec<String>,
    schemas: Vec<String>,
    /// Les outils sans notion de schéma le cachent.
    pub with_schema: bool,
    pub error: Option<String>,
    busy: bool,
}
pub struct Moved;
impl EventEmitter<Moved> for Place {}

impl Place {
    pub fn new(conn: &str, db: &str, schema: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut p = Place { conn: conn.into(), db: db.into(), schema: schema.into(), dbs: vec![], schemas: vec![], with_schema: true, error: None, busy: false };
        p.load(window, cx);
        p
    }
    pub fn engine(&self, cx: &App) -> Engine {
        core(cx).conn(&self.conn).map(|c| c.engine).unwrap_or_default()
    }
    pub fn session(&self, cx: &App) -> Option<Arc<Session>> {
        core(cx).sessions.get(&self.conn).cloned()
    }
    pub fn table(&self, name: &str) -> TableRef {
        TableRef::new(&self.db, &self.schema, name)
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if core(cx).conn(&self.conn).is_none() {
            return;
        }
        self.busy = true;
        self.error = None;
        let this = cx.entity();
        let id = self.conn.clone();
        window.defer(cx, move |w, cx| {
            with_session(&id, w, cx, move |s, w, cx| {
                this.update(cx, |t, cx| {
                    let mut db = t.db.clone();
                    if db.is_empty() {
                        db = core(cx).conn(&t.conn).map(|c| c.database.clone()).unwrap_or_default();
                    }
                    if db.is_empty() {
                        db = s.default_db();
                    }
                    let e = s.engine();
                    let d2 = db.clone();
                    bg(
                        w,
                        cx,
                        async move {
                            let dbs = s.databases().await?;
                            let sc = if e.has_schemas() { s.schemas(&d2).await?.to_vec() } else { vec![] };
                            Ok::<_, Error>((dbs, sc))
                        },
                        move |t: &mut Self, r, _, cx| {
                            t.busy = false;
                            match r {
                                Ok((d, s)) => {
                                    t.db = db;
                                    if !s.contains(&t.schema) {
                                        t.schema = s.iter().find(|x| *x == e.default_schema()).or(s.first()).cloned().unwrap_or_default();
                                    }
                                    t.dbs = d;
                                    t.schemas = s;
                                    cx.emit(Moved);
                                }
                                Err(e) => t.error = Some(e.full()),
                            }
                        },
                    )
                })
            })
        });
    }

    fn set(&mut self, conn: Option<String>, db: Option<String>, schema: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(c) = conn {
            self.conn = c;
            self.db.clear();
            self.schema.clear();
            self.dbs.clear();
            self.schemas.clear();
        }
        if let Some(d) = db {
            self.db = d;
        }
        if let Some(s) = schema {
            self.schema = s;
            cx.emit(Moved);
            return cx.notify();
        }
        self.load(window, cx);
        cx.notify();
    }
}

impl Render for Place {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = core(cx).conn(&self.conn).cloned().unwrap_or_default();
        let conns: Vec<(Str, String)> = core(cx).conns.iter().map(|c| (c.label().into(), c.id.clone())).collect();
        let list = |v: &[String]| v.iter().map(|s| (Str::from(s.clone()), s.clone())).collect::<Vec<_>>();
        let (a, b, d) = (cx.entity(), cx.entity(), cx.entity());
        h_flex()
            .gap_1()
            .flex_wrap()
            .child(div().size(px(8.)).rounded_full().bg(conn_color(&c, cx)))
            .child(choice("conn", c.label(), conns, move |v, w, cx| a.update(cx, |t, cx| t.set(Some(v), None, None, w, cx))))
            .child(choice("db", self.db.clone(), list(&self.dbs), move |v, w, cx| b.update(cx, |t, cx| t.set(None, Some(v), None, w, cx))))
            .when(self.with_schema && c.engine.has_schemas(), |e| e.child(choice("schema", self.schema.clone(), list(&self.schemas), move |v, w, cx| d.update(cx, |t, cx| t.set(None, None, Some(v), w, cx)))))
            .when(self.busy, |d| d.child(Spinner::new().small()))
            .when_some(self.error.clone(), |d, e| d.child(div().text_sm().text_color(cx.theme().danger).child(e)))
    }
}

pub fn place(conn: &str, db: &str, schema: &str, window: &mut Window, cx: &mut App) -> Entity<Place> {
    cx.new(|cx| Place::new(conn, db, schema, window, cx))
}
