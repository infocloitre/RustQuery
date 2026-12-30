//! Interface commune des pilotes. Chaque moteur l'implémente et déclare ce
//! qu'il sait faire ; l'écran masque le reste.

pub mod mongo;
pub mod mssql;
pub mod mysql;
pub mod pg;

use crate::ssh::Tunnel;
use crate::*;
use std::sync::{Arc, Mutex};

/// Ce qu'un moteur sait faire.
#[derive(Clone, Debug)]
pub struct Caps {
    pub sql: bool,
    pub schemas: bool,
    pub transactions: bool,
    /// La session peut être mise en lecture seule côté serveur (SEC-03).
    pub server_read_only: bool,
    pub foreign_keys: bool,
    pub designer: bool,
    pub debugger: bool,
    pub kinds: &'static [ObjectKind],
    pub creatable: &'static [ObjectKind],
}

/// Paramètre lié à une requête. Le type guide la conversion côté serveur.
#[derive(Clone, Debug, Default)]
pub struct Param {
    pub value: Cell,
    pub kind: Kind,
    pub type_name: String,
}

impl Param {
    pub fn text(v: impl Into<String>) -> Self {
        Param { value: Cell::Text(v.into()), kind: Kind::Text, type_name: String::new() }
    }
    pub fn typed(value: Cell, kind: Kind, type_name: impl Into<String>) -> Self {
        Param { value, kind, type_name: type_name.into() }
    }
}

/// Requête prête pour le moteur : marqueurs `$1`, `?` ou `@P1` et valeurs séparées.
#[derive(Clone, Debug, Default)]
pub struct Query {
    pub sql: String,
    pub params: Vec<Param>,
}

impl From<&str> for Query {
    fn from(s: &str) -> Self {
        Query { sql: s.into(), params: vec![] }
    }
}
impl From<String> for Query {
    fn from(sql: String) -> Self {
        Query { sql, params: vec![] }
    }
}

/// Construit une requête paramétrée morceau par morceau (SEC-04).
pub struct SqlBuf {
    pub engine: Engine,
    pub sql: String,
    pub params: Vec<Param>,
}

impl SqlBuf {
    pub fn new(engine: Engine) -> Self {
        SqlBuf { engine, sql: String::new(), params: vec![] }
    }
    pub fn push(&mut self, s: impl AsRef<str>) -> &mut Self {
        self.sql.push_str(s.as_ref());
        self
    }
    pub fn bind(&mut self, value: Cell, kind: Kind, type_name: &str) -> &mut Self {
        self.params.push(Param::typed(value, kind, type_name));
        let p = self.engine.placeholder(self.params.len(), type_name, kind);
        self.sql.push_str(&p);
        self
    }
    pub fn query(self) -> Query {
        Query { sql: self.sql, params: self.params }
    }
}

/// Ce qu'une requête renvoie, au fil de l'eau.
#[derive(Debug)]
pub enum Event {
    Columns(Vec<Column>),
    Rows(Vec<Row>),
    /// Fin d'une instruction, avec le nombre de lignes touchées si connu.
    Done(Option<u64>),
    Message(String),
}

pub type Sink<'a> = &'a mut (dyn FnMut(Event) -> Result<()> + Send);

/// Taille des paquets de lignes.
pub const BATCH: usize = 500;

/// Une connexion ouverte sur le serveur.
#[async_trait::async_trait]
pub trait Conn: Send {
    /// Exécute une instruction. `cancel` demande l'arrêt au serveur.
    async fn run(&mut self, q: &Query, sink: Sink<'_>, cancel: &CancellationToken) -> Result<()>;
    async fn begin(&mut self) -> Result<()>;
    async fn commit(&mut self) -> Result<()>;
    async fn rollback(&mut self) -> Result<()>;

    /// Lit toutes les lignes du premier résultat ; réservé aux petites lectures du catalogue.
    async fn rows(&mut self, q: Query) -> Result<Vec<Row>> {
        Ok(self.table(q).await?.1)
    }
    async fn table(&mut self, q: Query) -> Result<(Vec<Column>, Vec<Row>)> {
        let mut cols = vec![];
        let mut out = vec![];
        let mut sets = 0;
        self.run(
            &q,
            &mut |e| {
                match e {
                    Event::Columns(c) => {
                        sets += 1;
                        if sets == 1 {
                            cols = c;
                        }
                    }
                    Event::Rows(r) if sets <= 1 => out.extend(r),
                    _ => {}
                }
                Ok(())
            },
            &CancellationToken::new(),
        )
        .await?;
        Ok((cols, out))
    }
    /// Exécute et renvoie le nombre de lignes touchées.
    async fn exec(&mut self, q: Query) -> Result<u64> {
        let mut n = 0;
        self.run(
            &q,
            &mut |e| {
                if let Event::Done(Some(x)) = e {
                    n += x;
                }
                Ok(())
            },
            &CancellationToken::new(),
        )
        .await?;
        Ok(n)
    }
}

/// Session d'activité côté serveur (OUT-11).
#[derive(Clone, Debug, Default)]
pub struct ServerSession {
    pub id: String,
    pub user: String,
    pub database: String,
    pub client: String,
    pub state: String,
    pub seconds: Option<i64>,
    pub blocked_by: String,
    pub wait: String,
    pub query: String,
}

#[async_trait::async_trait]
pub trait Driver: Send + Sync {
    fn caps(&self) -> Caps;
    /// Ouvre une connexion ; `db` vide prend la base par défaut.
    async fn connect(&self, db: &str, read_only: bool) -> Result<Box<dyn Conn>>;
    async fn version(&self, c: &mut dyn Conn) -> Result<String>;
    async fn databases(&self, c: &mut dyn Conn) -> Result<Vec<String>>;
    async fn schemas(&self, c: &mut dyn Conn) -> Result<Vec<String>>;
    /// Objets d'un schéma, d'une seule nature ou de toutes.
    async fn objects(&self, c: &mut dyn Conn, db: &str, schema: &str, kind: ObjectKind) -> Result<Vec<DbObject>>;
    /// Structure des tables et vues d'un schéma, ou d'une seule si `name` est donné.
    async fn tables(&self, c: &mut dyn Conn, db: &str, schema: &str, name: Option<&str>) -> Result<Vec<TableDef>>;
    /// Code de création d'une vue, fonction, procédure, déclencheur…
    async fn source(&self, c: &mut dyn Conn, db: &str, o: &DbObject) -> Result<String>;
    async fn activity(&self, c: &mut dyn Conn) -> Result<Vec<ServerSession>>;
    async fn kill(&self, c: &mut dyn Conn, id: &str) -> Result<()>;
}

/// Tout ce qu'il faut pour joindre un serveur.
pub struct Target {
    pub cfg: Connection,
    pub secrets: Secrets,
    pub tunnel: Option<Tunnel>,
}

impl Target {
    pub async fn open(cfg: Connection, secrets: Secrets) -> Result<Target> {
        use crate::config::{Auth, TlsMode};
        if cfg.auth == Auth::Entra && matches!(cfg.tls.mode, TlsMode::Disable | TlsMode::Prefer) {
            // Le jeton part tel quel : jamais sur une liaison qui peut être en clair.
            return Err(Error::new(ErrKind::Tls, tr("Entra ID envoie un jeton d'accès : choisissez un mode TLS obligatoire.", "Entra ID sends an access token: choose a mandatory TLS mode.")));
        }
        let tunnel = if cfg.ssh.enabled {
            let to = (cfg.engine != Engine::Mongo).then(|| (cfg.host.clone(), cfg.port));
            Some(Tunnel::start(&cfg.ssh, &secrets.ssh, to).await?)
        } else {
            None
        };
        Ok(Target { cfg, secrets, tunnel })
    }
}

pub async fn open(cfg: Connection, secrets: Secrets) -> Result<Arc<dyn Driver>> {
    let engine = cfg.engine;
    let t = Target::open(cfg, secrets).await?;
    Ok(match engine {
        Engine::Postgres => Arc::new(pg::Pg::new(t)),
        Engine::MySql => Arc::new(mysql::My::new(t)),
        Engine::SqlServer => Arc::new(mssql::Ms::new(t)),
        Engine::Mongo => Arc::new(mongo::Mongo::new(t).await?),
    })
}

/// Regroupe des lignes triées par clé.
pub(crate) fn group<K: std::hash::Hash + Eq>(rows: Vec<Row>, key: impl Fn(&Row) -> K) -> std::collections::HashMap<K, Vec<Row>> {
    let mut m = std::collections::HashMap::new();
    for r in rows {
        m.entry(key(&r)).or_insert_with(Vec::new).push(r);
    }
    m
}

// ---------------------------------------------------------------- messages du serveur
// SQLx et tiberius-ng n'exposent les NOTICE et PRINT que par `tracing`. L'événement
// est émis dans la tâche qui lit la connexion : une variable de tâche le recueille.

tokio::task_local! {
    static MESSAGES: Arc<Mutex<Vec<String>>>;
}

/// Exécute `f` en recueillant les messages du serveur dans `into`.
pub(crate) async fn with_messages<F: std::future::Future>(into: Arc<Mutex<Vec<String>>>, f: F) -> F::Output {
    MESSAGES.scope(into, f).await
}

struct Capture;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
    fn on_event(&self, e: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let m = e.metadata();
        let ms = m.target().ends_with("tds::stream::token");
        if !(m.target() == "sqlx::postgres::notice" || (ms && *m.level() == tracing::Level::DEBUG)) {
            return;
        }
        struct V(String);
        impl tracing::field::Visit for V {
            fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) {
                if f.name() == "message" {
                    self.0 = format!("{v:?}");
                }
            }
            fn record_str(&mut self, f: &tracing::field::Field, v: &str) {
                if f.name() == "message" {
                    self.0 = v.into();
                }
            }
        }
        let mut v = V(String::new());
        e.record(&mut v);
        // Changements d'environnement TDS, sans intérêt pour l'utilisateur.
        const ENV: [&str; 9] = ["Database change", "Packet size change", "SQL collation change", "Begin transaction", "Commit transaction", "Rollback transaction", "Defect transaction", "Ignored env", "Microsoft SQL Server version"];
        if v.0.is_empty() || (ms && ENV.iter().any(|p| v.0.starts_with(p))) {
            return;
        }
        let _ = MESSAGES.try_with(|l| l.lock().unwrap().push(v.0));
    }
    fn enabled(&self, m: &tracing::Metadata<'_>, _: tracing_subscriber::layer::Context<'_, S>) -> bool {
        !m.is_span() && (m.target() == "sqlx::postgres::notice" || (m.target().ends_with("tds::stream::token") && *m.level() == tracing::Level::DEBUG))
    }
}

pub(crate) fn capture_messages() {
    use tracing_subscriber::layer::SubscriberExt;
    let _ = tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Capture));
}
