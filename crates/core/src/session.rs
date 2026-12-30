//! Session ouverte sur un serveur : catalogue en cache, exécution, annulation
//! et transactions. Rien ici ne bloque le fil d'affichage.

use crate::driver::{self, Conn, Driver, Event, SqlBuf};
use crate::result::ResultSet;
use crate::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedMutexGuard};

pub struct Meta {
    pub conn: Box<dyn Conn>,
    used: Instant,
}

impl std::ops::Deref for Meta {
    type Target = Box<dyn Conn>;
    fn deref(&self) -> &Self::Target {
        &self.conn
    }
}
impl std::ops::DerefMut for Meta {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.conn
    }
}

/// Relance une lecture du catalogue si la connexion de service était tombée.
macro_rules! retry {
    ($s:expr, $db:expr, $m:ident => $e:expr) => {{
        let mut $m = $s.meta($db).await?;
        match $e.await {
            Err(x) if x.kind == ErrKind::Network => {
                *$m.0 = None;
                drop($m);
                let mut $m = $s.meta($db).await?;
                $e.await
            }
            r => r,
        }
    }};
}

type Slot = Arc<AsyncMutex<Option<Meta>>>;

pub struct Session {
    pub cfg: Connection,
    pub driver: Arc<dyn Driver>,
    pub version: String,
    meta: Mutex<HashMap<String, Slot>>,
    /// Structure des tables par (base, schéma).
    cache: RwLock<HashMap<(String, String), Arc<Vec<TableDef>>>>,
    names: RwLock<HashMap<(String, String, ObjectKind), Arc<Vec<DbObject>>>>,
    schemas: RwLock<HashMap<String, Arc<Vec<String>>>>,
    /// Une seule lecture complète du catalogue à la fois.
    loading: AsyncMutex<()>,
}

/// Verrou sur une connexion de service.
pub struct MetaGuard(OwnedMutexGuard<Option<Meta>>);
impl std::ops::Deref for MetaGuard {
    type Target = Meta;
    fn deref(&self) -> &Meta {
        self.0.as_ref().unwrap()
    }
}
impl std::ops::DerefMut for MetaGuard {
    fn deref_mut(&mut self) -> &mut Meta {
        self.0.as_mut().unwrap()
    }
}

impl Session {
    pub async fn open(cfg: Connection, secrets: Secrets) -> Result<Arc<Session>> {
        // Sans cela, pas de messages du serveur : ne dépend pas d'un oubli de l'appelant.
        crate::init();
        let driver = driver::open(cfg.clone(), secrets).await?;
        let mut conn = driver.connect("", cfg.read_only).await?;
        let version = driver.version(&mut *conn).await.unwrap_or_default();
        let s = Session { cfg, driver, version, meta: Default::default(), cache: Default::default(), names: Default::default(), schemas: Default::default(), loading: Default::default() };
        s.meta.lock().unwrap().insert(String::new(), Arc::new(AsyncMutex::new(Some(Meta { conn, used: Instant::now() }))));
        Ok(Arc::new(s))
    }

    /// Ouvre, lit la version, puis ferme (CNX-01).
    pub async fn test(cfg: Connection, secrets: Secrets) -> Result<String> {
        let t = Instant::now();
        let s = Self::open(cfg, secrets).await?;
        Ok(format!("{} {} · {} ms", s.cfg.engine.label(), s.version, t.elapsed().as_millis()))
    }

    pub fn engine(&self) -> Engine {
        self.cfg.engine
    }

    /// Base ouverte par défaut.
    pub fn default_db(&self) -> String {
        match (&self.cfg.database, self.cfg.engine) {
            (d, _) if !d.is_empty() => d.clone(),
            (_, Engine::Postgres) => "postgres".into(),
            (_, Engine::SqlServer) => "master".into(),
            (_, Engine::Mongo) => "test".into(),
            _ => String::new(),
        }
    }

    /// Connexion de service pour une base, rouverte si elle est tombée.
    pub async fn meta(&self, db: &str) -> Result<MetaGuard> {
        let key = if db == self.cfg.database { "" } else { db };
        let slot = self.meta.lock().unwrap().entry(key.into()).or_default().clone();
        let mut g = slot.lock_owned().await;
        if let Some(m) = g.as_mut() {
            if m.used.elapsed() > Duration::from_secs(30) && self.cfg.engine.is_sql() {
                let ok = tokio::time::timeout(Duration::from_secs(5), m.conn.rows("SELECT 1".into())).await;
                if !matches!(ok, Ok(Ok(_))) {
                    *g = None;
                }
            }
        }
        if g.is_none() {
            *g = Some(Meta { conn: self.driver.connect(key, self.cfg.read_only).await?, used: Instant::now() });
        }
        g.as_mut().unwrap().used = Instant::now();
        Ok(MetaGuard(g))
    }

    /// Nouvelle connexion dédiée (onglet de requête, tâche).
    pub async fn connect(&self, db: &str) -> Result<Box<dyn Conn>> {
        self.driver.connect(db, self.cfg.read_only).await
    }

    /// Refuse toute écriture si la connexion est en lecture seule.
    pub fn writable(&self) -> Result<()> {
        if self.cfg.read_only {
            return Err(Error::new(ErrKind::ReadOnly, self.cfg.label()));
        }
        Ok(())
    }

    pub async fn databases(&self) -> Result<Vec<String>> {
        retry!(self, "", m => self.driver.databases(&mut *m.conn))
    }
    pub async fn schemas(&self, db: &str) -> Result<Arc<Vec<String>>> {
        if let Some(s) = self.schemas.read().unwrap().get(db) {
            return Ok(s.clone());
        }
        let v = Arc::new(retry!(self, db, m => self.driver.schemas(&mut *m.conn))?);
        self.schemas.write().unwrap().insert(db.into(), v.clone());
        Ok(v)
    }
    pub async fn objects(&self, db: &str, schema: &str, kind: ObjectKind) -> Result<Arc<Vec<DbObject>>> {
        let key = (db.to_string(), schema.to_string(), kind);
        if let Some(o) = self.names.read().unwrap().get(&key) {
            return Ok(o.clone());
        }
        let v = Arc::new(retry!(self, db, m => self.driver.objects(&mut *m.conn, db, schema, kind))?);
        self.names.write().unwrap().insert(key, v.clone());
        Ok(v)
    }

    /// Structure de toutes les tables d'un schéma, gardée en cache pour la complétion.
    pub async fn tables(&self, db: &str, schema: &str) -> Result<Arc<Vec<TableDef>>> {
        let key = (db.to_string(), schema.to_string());
        if let Some(t) = self.cache.read().unwrap().get(&key) {
            return Ok(t.clone());
        }
        // Lecture longue sur une grande base : sa propre connexion, pour ne pas retarder l'ouverture d'une table,
        // et une seule à la fois, car plusieurs écrans la demandent ensemble.
        let _one = self.loading.lock().await;
        if let Some(t) = self.cache.read().unwrap().get(&key) {
            return Ok(t.clone());
        }
        let mut c = self.driver.connect(db, true).await?;
        let v = Arc::new(self.driver.tables(&mut *c, db, schema, None).await?);
        self.cache.write().unwrap().insert(key, v.clone());
        Ok(v)
    }
    /// Structure en cache, sans aucune attente.
    pub fn cached_tables(&self, db: &str, schema: &str) -> Option<Arc<Vec<TableDef>>> {
        self.cache.read().unwrap().get(&(db.to_string(), schema.to_string())).cloned()
    }
    pub fn cached_schemas(&self, db: &str) -> Option<Arc<Vec<String>>> {
        self.schemas.read().unwrap().get(db).cloned()
    }
    pub fn cached_objects(&self, db: &str, schema: &str, kind: ObjectKind) -> Option<Arc<Vec<DbObject>>> {
        self.names.read().unwrap().get(&(db.to_string(), schema.to_string(), kind)).cloned()
    }
    /// Tous les objets déjà lus, avec leur base (recherche globale).
    pub fn cached_everything(&self) -> Vec<(String, DbObject)> {
        let mut seen = std::collections::HashSet::new();
        let mut v = vec![];
        for ((db, ..), l) in self.names.read().unwrap().iter() {
            for o in l.iter() {
                if seen.insert((db.clone(), o.schema.clone(), o.name.clone(), o.kind.sql())) {
                    v.push((db.clone(), o.clone()));
                }
            }
        }
        let mongo = self.cfg.engine == Engine::Mongo;
        for ((db, _), l) in self.cache.read().unwrap().iter() {
            for t in l.iter() {
                let k = if t.view { ObjectKind::View } else if mongo { ObjectKind::Collection } else { ObjectKind::Table };
                if seen.insert((db.clone(), t.schema.clone(), t.name.clone(), k.sql())) {
                    v.push((db.clone(), DbObject::new(k, &t.schema, &t.name)));
                }
            }
        }
        v
    }
    /// Structure à jour d'une table.
    pub async fn table(&self, t: &TableRef) -> Result<TableDef> {
        let v = retry!(self, &t.db, m => self.driver.tables(&mut *m.conn, &t.db, &t.schema, Some(&t.name)))?;
        v.into_iter().find(|x| x.name == t.name).ok_or_else(|| Error::new(ErrKind::NotFound, self.cfg.engine.table(&t.schema, &t.name)))
    }
    /// Oublie le catalogue en cache d'une base, ou de toutes si `db` est vide.
    pub fn refresh(&self, db: &str) {
        self.cache.write().unwrap().retain(|k, _| !db.is_empty() && k.0 != db);
        self.names.write().unwrap().retain(|k, _| !db.is_empty() && k.0 != db);
        self.schemas.write().unwrap().retain(|k, _| !db.is_empty() && k != db);
    }

    /// Code de création d'un objet (STR-01).
    pub async fn ddl(&self, db: &str, o: &DbObject) -> Result<String> {
        if o.kind == ObjectKind::Table && self.cfg.engine != Engine::MySql {
            let t = self.table(&TableRef::new(db, &o.schema, &o.name)).await?;
            return Ok(design::create_table(self.cfg.engine, &t).join(";\n\n") + ";");
        }
        let mut s = retry!(self, db, m => self.driver.source(&mut *m.conn, db, o))?;
        if o.kind == ObjectKind::Table {
            s.push(';');
        }
        Ok(s)
    }

    /// Petite lecture ponctuelle sur la connexion de service.
    pub async fn rows(&self, db: &str, q: impl Into<Query>) -> Result<(Vec<Column>, Vec<Row>)> {
        let q = q.into();
        retry!(self, db, m => m.conn.table(q.clone()))
    }

    /// Exécute une suite d'instructions d'écriture dans une transaction.
    pub async fn apply(&self, db: &str, stmts: &[String]) -> Result<()> {
        self.writable()?;
        let mut c = self.connect(db).await?;
        c.begin().await?;
        for s in stmts {
            if let Err(e) = c.run(&s.as_str().into(), &mut |_| Ok(()), &CancellationToken::new()).await {
                let _ = c.rollback().await;
                return Err(Error { message: format!("{}\n\n{s}", e.message), position: None, ..e });
            }
        }
        c.commit().await?;
        self.refresh(db);
        Ok(())
    }
}

/// Une instruction à exécuter, et sa place dans le texte de l'éditeur.
#[derive(Clone, Debug)]
pub struct Statement {
    pub text: String,
    pub offset: usize,
}

pub fn statements(src: &str, engine: Engine, base: usize) -> Vec<Statement> {
    lexer::split(src, engine).into_iter().map(|r| Statement { text: src[r.clone()].to_string(), offset: base + r.start }).collect()
}

#[derive(Clone, Debug)]
pub struct Message {
    pub text: String,
    pub error: bool,
}

#[derive(Default, Clone)]
pub struct ExecState {
    pub results: Vec<Arc<ResultSet>>,
    pub messages: Vec<Message>,
    pub error: Option<Error>,
    pub done: bool,
    pub elapsed: Duration,
    pub affected: u64,
    pub rows: usize,
}

/// Exécution en cours : l'écran lit l'état et attend les changements.
pub struct Execution {
    pub state: Mutex<ExecState>,
    pub cancel: CancellationToken,
    pub started: Instant,
    changed: Notify,
    /// Levé dès que `done` est vrai.
    pub ended: CancellationToken,
}

impl Execution {
    fn new() -> Arc<Self> {
        Arc::new(Execution { state: Default::default(), cancel: CancellationToken::new(), started: Instant::now(), changed: Notify::new(), ended: CancellationToken::new() })
    }
    pub fn snapshot(&self) -> ExecState {
        let mut s = self.state.lock().unwrap().clone();
        if !s.done {
            s.elapsed = self.started.elapsed();
        }
        s
    }
    /// Attend un changement d'état.
    pub async fn changed(&self) {
        self.changed.notified().await
    }
    pub async fn wait(&self) -> ExecState {
        loop {
            if self.state.lock().unwrap().done {
                return self.snapshot();
            }
            let _ = tokio::time::timeout(Duration::from_millis(200), self.changed()).await;
        }
    }
    fn update(&self, f: impl FnOnce(&mut ExecState)) {
        f(&mut self.state.lock().unwrap());
        self.changed.notify_one();
    }
}

/// Exécuteur d'un onglet : une connexion dédiée et son mode de transaction.
pub struct Runner {
    pub session: Arc<Session>,
    pub db: String,
    pub schema: String,
    conn: AsyncMutex<Option<Box<dyn Conn>>>,
    /// Validation manuelle (REQ-08).
    manual: AtomicBool,
    /// Une transaction manuelle est ouverte.
    pending: AtomicBool,
    pub stop_on_error: AtomicBool,
    pub max_rows: std::sync::atomic::AtomicUsize,
}

impl Runner {
    pub fn new(session: Arc<Session>, db: impl Into<String>, schema: impl Into<String>) -> Arc<Self> {
        Arc::new(Runner { session, db: db.into(), schema: schema.into(), conn: AsyncMutex::new(None), manual: AtomicBool::new(false), pending: AtomicBool::new(false), stop_on_error: AtomicBool::new(true), max_rows: 1_000_000.into() })
    }
    pub fn manual(&self) -> bool {
        self.manual.load(Ordering::Relaxed)
    }
    pub fn set_manual(&self, on: bool) {
        self.manual.store(on, Ordering::Relaxed);
    }
    pub fn pending(&self) -> bool {
        self.pending.load(Ordering::Relaxed)
    }

    async fn ensure<'a>(&self, g: &'a mut Option<Box<dyn Conn>>) -> Result<&'a mut Box<dyn Conn>> {
        if g.is_none() {
            let mut c = self.session.connect(&self.db).await?;
            if self.session.engine() == Engine::Postgres && !self.schema.is_empty() && self.schema != "public" {
                c.exec(format!("SET search_path TO {}, public", Engine::Postgres.quote(&self.schema)).into()).await?;
            }
            *g = Some(c);
        }
        Ok(g.as_mut().unwrap())
    }

    pub async fn commit(&self) -> Result<()> {
        if let Some(c) = self.conn.lock().await.as_mut() {
            c.commit().await?;
        }
        self.pending.store(false, Ordering::Relaxed);
        Ok(())
    }
    pub async fn rollback(&self) -> Result<()> {
        if let Some(c) = self.conn.lock().await.as_mut() {
            c.rollback().await?;
        }
        self.pending.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// Lance l'exécution en tâche de fond et rend la main tout de suite.
    pub fn execute(self: &Arc<Self>, stmts: Vec<Statement>, params: HashMap<String, Option<String>>) -> Arc<Execution> {
        let ex = Execution::new();
        let (me, e) = (self.clone(), ex.clone());
        runtime().spawn(async move {
            // Une panique d'un pilote ne doit pas laisser l'onglet « en cours » pour toujours.
            use futures::FutureExt;
            let r = std::panic::AssertUnwindSafe(me.run(stmts, params, &e)).catch_unwind().await.unwrap_or_else(|p| {
                let m = p.downcast_ref::<String>().cloned().or(p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                Err(Error::new(ErrKind::Other, format!("{} {m}", tr("Erreur interne :", "Internal error:"))))
            });
            e.update(|s| {
                if let Err(x) = r {
                    s.messages.push(Message { text: x.full(), error: true });
                    s.error = Some(x);
                }
                s.elapsed = e.started.elapsed();
                for r in &s.results {
                    r.finish(None);
                }
                s.done = true;
            });
            e.changed.notify_waiters();
            e.ended.cancel();
        });
        ex
    }

    async fn run(&self, stmts: Vec<Statement>, params: HashMap<String, Option<String>>, ex: &Arc<Execution>) -> Result<()> {
        let engine = self.session.engine();
        if self.session.cfg.read_only {
            if let Some(s) = stmts.iter().find(|s| safety::classify(&s.text, engine).write) {
                return Err(Error { position: Some(s.offset), ..Error::new(ErrKind::ReadOnly, s.text.lines().next().unwrap_or("").to_string()) });
            }
        }
        let mut g = tokio::select! {
            g = self.conn.lock() => g,
            _ = ex.cancel.cancelled() => return Err(Error::cancelled()),
        };
        let mut failed = None;
        for s in stmts {
            if ex.cancel.is_cancelled() {
                return Err(Error::cancelled());
            }
            let conn = tokio::select! {
                c = self.ensure(&mut g) => c?,
                _ = ex.cancel.cancelled() => return Err(Error::cancelled()),
            };
            if self.manual() && !self.pending() && self.session.driver.caps().transactions {
                conn.begin().await?;
                self.pending.store(true, Ordering::Relaxed);
            }
            let q = bind(&mut **conn, engine, &s.text, &params).await.map_err(|mut e| {
                e.position = Some(s.offset + e.position.unwrap_or(0));
                e
            })?;
            let max = self.max_rows.load(Ordering::Relaxed);
            let stop = ex.cancel.child_token();
            let mut cur: Option<Arc<ResultSet>> = None;
            let mut full = false;
            let r = {
                let stop2 = stop.clone();
                let mut sink = |ev: Event| {
                    match ev {
                        Event::Columns(c) => {
                            let r = Arc::new(ResultSet::new(s.text.clone(), c));
                            cur = Some(r.clone());
                            ex.update(|st| st.results.push(r));
                        }
                        Event::Rows(mut rows) => {
                            if let Some(r) = cur.as_ref().filter(|_| !full) {
                                let room = max.saturating_sub(r.len());
                                if rows.len() > room {
                                    rows.truncate(room);
                                    full = true;
                                    r.set_truncated();
                                    stop2.cancel();
                                }
                                r.push(&rows)?;
                                ex.update(|st| st.rows += rows.len());
                            }
                        }
                        Event::Done(n) => {
                            if let Some(r) = cur.take() {
                                r.finish(n);
                            }
                            ex.update(|st| {
                                if let Some(n) = n {
                                    st.affected += n;
                                    st.messages.push(Message { text: format!("{} : {n} {}", first_words(&s.text), tr("ligne(s) touchée(s)", "row(s) affected")), error: false });
                                }
                            });
                        }
                        Event::Message(m) => ex.update(|st| st.messages.push(Message { text: m, error: false })),
                    }
                    Ok(())
                };
                conn.run(&q, &mut sink, &stop).await
            };
            if full {
                ex.update(|st| st.messages.push(Message { text: format!("{} {max} {}", tr("Résultat limité à", "Result limited to"), tr("lignes", "rows")), error: false }));
                continue;
            }
            if let Err(mut e) = r {
                e.position = e.position.map(|p| s.offset + original_position(&s.text, engine, p, &q.sql));
                if e.position.is_none() && e.kind != ErrKind::Cancelled {
                    e.position = Some(s.offset);
                }
                if e.kind == ErrKind::Network {
                    *g = None;
                    self.pending.store(false, Ordering::Relaxed);
                }
                if self.stop_on_error.load(Ordering::Relaxed) || matches!(e.kind, ErrKind::Cancelled | ErrKind::Network) {
                    return Err(e);
                }
                ex.update(|st| st.messages.push(Message { text: e.full(), error: true }));
                failed.get_or_insert(e);
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

fn first_words(s: &str) -> String {
    let t: Vec<_> = s.split_whitespace().take(3).collect();
    t.join(" ").chars().take(40).collect()
}

/// Ramène une position du SQL envoyé à celle du SQL écrit, dont les paramètres ont changé de longueur.
fn original_position(src: &str, engine: Engine, pos: usize, sent: &str) -> usize {
    if src.len() == sent.len() || !engine.is_sql() {
        return pos.min(src.len());
    }
    let (mut a, mut b) = (0usize, 0usize);
    let toks = lexer::lex(src, engine);
    for (k, t) in toks.iter().enumerate() {
        let len = if t.kind == lexer::Tok::Param {
            // Longueur du marqueur : jusqu'au texte qui suit.
            let next = toks.get(k + 1).map(|n| n.text(src)).unwrap_or("");
            if next.is_empty() { sent.len() - b } else { sent[b..].find(next).unwrap_or(0) }
        } else {
            t.end - t.start
        };
        if b + len > pos {
            return if t.kind == lexer::Tok::Param { a } else { a + pos - b };
        }
        a = t.end;
        b += len;
    }
    a
}

/// Transforme les `:nom` en paramètres du moteur ; leur type est demandé au serveur (REQ-09).
pub async fn bind(conn: &mut dyn Conn, engine: Engine, text: &str, values: &HashMap<String, Option<String>>) -> Result<Query> {
    if engine == Engine::Mongo {
        let params = mongo_lang::params(text).into_iter().filter_map(|n| values.get(&n).map(|v| driver::Param { value: v.clone().map_or(Cell::Null, Cell::Text), kind: Kind::Text, type_name: n })).collect();
        return Ok(Query { sql: text.into(), params });
    }
    let names = lexer::params(text, engine);
    if names.is_empty() {
        return Ok(text.into());
    }
    if let Some(n) = names.iter().find(|n| !values.contains_key(*n)) {
        return Err(Error::invalid(format!("{} :{n}", tr("Valeur manquante pour", "Missing value for"))));
    }
    // Types attendus, dans l'ordre des noms ; à défaut, du texte.
    let types: Vec<String> = match engine {
        Engine::Postgres => {
            let sql = lexer::replace_params(text, engine, |n| format!("${}", names.iter().position(|x| x == n).unwrap() + 1));
            // Hors transaction, l'échec est sans suite ; dedans, il l'aurait été aussi à l'exécution.
            conn.exec(format!("PREPARE rq_types AS {sql}").into()).await?;
            let r = conn.rows("SELECT array_to_string(parameter_types::text[], E'\\x1f') FROM pg_prepared_statements WHERE name = 'rq_types'".into()).await?;
            conn.exec("DEALLOCATE rq_types".into()).await?;
            r.first().map(|r| r[0].str().split('\u{1f}').map(String::from).collect()).unwrap_or_default()
        }
        Engine::SqlServer => {
            let sql = lexer::replace_params(text, engine, |n| format!("@P{}", names.iter().position(|x| x == n).unwrap() + 1));
            match conn.rows(format!("EXEC sp_describe_undeclared_parameters @tsql = N'{}'", sql.replace('\'', "''")).into()).await {
                Ok(rows) => {
                    let mut t = vec![String::new(); names.len()];
                    for r in rows {
                        if let Some(i) = r[1].str().trim_start_matches("@P").parse::<usize>().ok().filter(|i| (1..=t.len()).contains(i)) {
                            t[i - 1] = r[3].str();
                        }
                    }
                    t
                }
                Err(_) => vec![],
            }
        }
        _ => vec![],
    };
    let mut b = SqlBuf::new(engine);
    let mut prev_limit = false;
    for t in lexer::lex(text, engine) {
        let x = t.text(text);
        if t.kind == lexer::Tok::Param {
            let i = names.iter().position(|n| n == &x[1..]).unwrap();
            let v = values[&x[1..]].clone().map_or(Cell::Null, Cell::Text);
            let ty = types.get(i).map(|s| s.as_str()).unwrap_or("");
            let kind = if ty.is_empty() {
                // MySQL : un nombre se compare comme un nombre.
                if v.str().parse::<i64>().is_ok() && !v.str().starts_with('0') { Kind::Int } else { Kind::Text }
            } else {
                engine.kind_of(ty)
            };
            if prev_limit && engine == Engine::MySql {
                // LIMIT n'accepte que des entiers : on vérifie puis on écrit.
                b.push(v.str().parse::<u64>().map_err(|_| Error::invalid(format!("LIMIT {}", v.str())))?.to_string());
            } else {
                b.bind(v, kind, ty);
            }
        } else {
            b.push(x);
        }
        if !matches!(t.kind, lexer::Tok::Space | lexer::Tok::Comment) {
            prev_limit = t.is(text, "LIMIT") || t.is(text, "OFFSET");
        }
    }
    Ok(b.query())
}
