//! Pilote PostgreSQL (SQLx), version 13 et plus.

use super::*;
use crate::config::{Auth, TlsMode};

use futures::TryStreamExt;
use sqlx::postgres::{PgConnectOptions, PgConnection, PgSslMode, PgTypeKind, PgValueFormat};
use sqlx::{AssertSqlSafe, Column as _, Connection as _, Either, Executor, Row as _, TypeInfo, ValueRef};

pub struct Pg {
    t: Target,
    /// Connexion réservée aux annulations : l'ordre part sans attendre (PER-08).
    ctl: Arc<tokio::sync::Mutex<Option<PgConnection>>>,
}

pub struct PgConn {
    c: PgConnection,
    pid: i32,
    in_tx: bool,
    opts: PgConnectOptions,
    ctl: Arc<tokio::sync::Mutex<Option<PgConnection>>>,
}

impl Pg {
    pub fn new(t: Target) -> Self {
        Pg { t, ctl: Default::default() }
    }
    fn options(&self, db: &str) -> Result<PgConnectOptions> {
        let c = &self.t.cfg;
        let mut o = PgConnectOptions::new_without_pgpass().host(&c.host).port(c.port).username(&c.user).application_name("RustQuery").statement_cache_capacity(0).ssl_mode(match c.tls.mode {
            TlsMode::Disable => PgSslMode::Disable,
            TlsMode::Prefer => PgSslMode::Prefer,
            TlsMode::Require => PgSslMode::Require,
            TlsMode::VerifyCa => PgSslMode::VerifyCa,
            TlsMode::VerifyFull => PgSslMode::VerifyFull,
        });
        if c.auth == Auth::Integrated {
            #[cfg(any(windows, feature = "kerberos"))]
            {
                o = o.gss(crate::kerberos::start);
            }
            #[cfg(not(any(windows, feature = "kerberos")))]
            return Err(Error::unsupported(crate::tr("Kerberos demande Windows, ou une version compilée avec l'option « kerberos ».", "Kerberos needs Windows, or a build with the \"kerberos\" feature.")));
        }
        if let Some(t) = &self.t.tunnel {
            // Le nom d'hôte reste celui du serveur : le certificat se vérifie à travers le tunnel.
            o = o.hostaddr(std::net::IpAddr::from([127, 0, 0, 1])).port(t.port);
        }
        if !self.t.secrets.password.is_empty() {
            o = o.password(&self.t.secrets.password);
        }
        let db = if db.is_empty() { &c.database } else { db };
        o = o.database(if db.is_empty() { "postgres" } else { db });
        if !c.tls.ca.is_empty() {
            o = o.ssl_root_cert(&c.tls.ca);
        }
        if !c.tls.cert.is_empty() {
            o = o.ssl_client_cert(&c.tls.cert).ssl_client_key(&c.tls.key);
        }
        Ok(o)
    }
}

fn kind_of(t: &sqlx::postgres::PgTypeInfo) -> Kind {
    match t.kind() {
        PgTypeKind::Array(_) => Kind::Array,
        PgTypeKind::Enum(_) => Kind::Enum,
        PgTypeKind::Domain(b) => kind_of(b),
        _ => match t.name() {
            "\"CHAR\"" => Kind::Text,
            n if n.ends_with("[]") => Kind::Array,
            n => Engine::Postgres.kind_of(n),
        },
    }
}

/// Le protocole simple renvoie du texte pour tous les types.
fn cell(v: sqlx::postgres::PgValueRef<'_>, kind: Kind) -> Cell {
    if v.is_null() {
        return Cell::Null;
    }
    if v.format() == PgValueFormat::Text {
        let s = v.as_str().unwrap_or("");
        return match kind {
            Kind::Int => s.parse().map(Cell::Int).unwrap_or_else(|_| Cell::text(s)),
            Kind::Float => s.parse::<f64>().ok().filter(|f| f.is_finite()).map(Cell::Float).unwrap_or_else(|| Cell::text(s)),
            Kind::Bool => Cell::Bool(s == "t"),
            Kind::Binary => s.strip_prefix("\\x").and_then(|h| hex::decode(h).ok()).map(Cell::Bytes).unwrap_or_else(|| Cell::text(s)),
            _ => Cell::text(s),
        };
    }
    // Binaire : seulement pour RETURNING avec paramètres.
    let b = v.as_bytes().unwrap_or(&[]);
    match (kind, b.len()) {
        (Kind::Bool, 1) => Cell::Bool(b[0] != 0),
        (Kind::Int, 2) => Cell::Int(i16::from_be_bytes(b.try_into().unwrap()) as i64),
        (Kind::Int, 4) => Cell::Int(i32::from_be_bytes(b.try_into().unwrap()) as i64),
        (Kind::Int, 8) => Cell::Int(i64::from_be_bytes(b.try_into().unwrap())),
        (Kind::Float, 4) => Cell::Float(f32::from_be_bytes(b.try_into().unwrap()) as f64),
        (Kind::Float, 8) => Cell::Float(f64::from_be_bytes(b.try_into().unwrap())),
        (Kind::Uuid, 16) => Cell::text(uuid::Uuid::from_slice(b).unwrap().to_string()),
        (Kind::Decimal, _) => <sqlx::types::BigDecimal as sqlx::Decode<sqlx::Postgres>>::decode(v).map(|d| Cell::text(d.to_plain_string())).unwrap_or(Cell::Null),
        (Kind::Text | Kind::Enum | Kind::Xml, _) => Cell::text(String::from_utf8_lossy(b)),
        (Kind::Json, _) => Cell::text(String::from_utf8_lossy(if b.first() == Some(&1) { &b[1..] } else { b })),
        _ => Cell::Bytes(b.to_vec()),
    }
}

impl PgConn {
    async fn stream(&mut self, sql: String, sink: Sink<'_>, cancel: &CancellationToken, params: Option<&[Param]>, mut fetch: Option<&mut (usize, bool)>) -> Result<()> {
        use sqlx::Arguments;
        let src = sql.clone();
        let mut killed = false;
        let messages: Arc<Mutex<Vec<String>>> = Default::default();
        let mut cols: Vec<Column> = vec![];
        let mut open = false;
        let mut batch: Vec<Row> = Vec::with_capacity(BATCH);
        let mut stream = match params {
            Some(p) => {
                let mut a = sqlx::postgres::PgArguments::default();
                for p in p {
                    match (&p.value, p.kind) {
                        (Cell::Bytes(b), _) => a.add(format!("\\x{}", hex::encode(b))),
                        (v, _) => a.add(v.display()),
                    }
                    .map_err(|e| Error::invalid(e.to_string()))?;
                }
                self.c.fetch_many(sqlx::query_with(AssertSqlSafe(sql), a).persistent(false))
            }
            None => self.c.fetch_many(sqlx::raw_sql(AssertSqlSafe(sql))),
        };
        // Une requête lente montre ses NOTICE et ses premières lignes sans attendre la fin.
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(150));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let next = with_messages(messages.clone(), stream.try_next());
            let item = tokio::select! {
                biased;
                r = next => r,
                _ = tick.tick() => {
                    for m in messages.lock().unwrap().drain(..) {
                        sink(Event::Message(m))?;
                    }
                    if !batch.is_empty() && !killed {
                        sink(Event::Rows(std::mem::take(&mut batch)))?;
                    }
                    continue;
                }
                _ = cancel.cancelled(), if !killed => {
                    killed = true;
                    tokio::spawn(kill(self.ctl.clone(), self.opts.clone(), self.pid));
                    continue;
                }
            };
            for m in messages.lock().unwrap().drain(..) {
                sink(Event::Message(m))?;
            }
            match item {
                Ok(Some(Either::Right(row))) => {
                    if cols.is_empty() {
                        cols = row.columns().iter().map(|c| Column::new(c.name(), c.type_info().name().to_lowercase(), kind_of(c.type_info()))).collect();
                    }
                    if !open {
                        open = true;
                        if fetch.as_ref().is_none_or(|f| !f.1) {
                            sink(Event::Columns(cols.clone()))?;
                        }
                        if let Some(f) = &mut fetch {
                            f.1 = true;
                        }
                    }
                    let mut r = Vec::with_capacity(cols.len());
                    for (i, c) in cols.iter().enumerate() {
                        r.push(cell(row.try_get_raw(i)?, c.kind));
                    }
                    batch.push(r);
                    if let Some(f) = &mut fetch {
                        f.0 += 1;
                    }
                    if batch.len() >= BATCH && !killed {
                        sink(Event::Rows(std::mem::take(&mut batch)))?;
                    }
                }
                Ok(Some(Either::Left(done))) => {
                    if !batch.is_empty() {
                        sink(Event::Rows(std::mem::take(&mut batch)))?;
                    }
                    if fetch.is_none() {
                        sink(Event::Done(if open { None } else { Some(done.rows_affected()) }))?;
                    }
                    open = false;
                    cols.clear();
                }
                Ok(None) => break,
                Err(e) => {
                    if !batch.is_empty() && !killed {
                        sink(Event::Rows(batch))?;
                    }
                    if killed {
                        return Err(Error::cancelled());
                    }
                    let mut e = Error::from(e);
                    e.position = e.position.map(|p| src.char_indices().nth(p).map_or(src.len(), |x| x.0));
                    return Err(e);
                }
            }
        }
        if killed {
            return Err(Error::cancelled());
        }
        Ok(())
    }

    /// Colonnes d'une lecture qui n'a renvoyé aucune ligne : le protocole simple
    /// de SQLx ne les donne qu'avec une ligne.
    async fn describe(&mut self, sql: &str) -> Vec<Column> {
        let Ok(s) = (&mut self.c).prepare(sqlx::SqlSafeStr::into_sql_str(AssertSqlSafe(sql.to_string()))).await else { return vec![] };
        sqlx::Statement::columns(&s).iter().map(|c| Column::new(c.name(), c.type_info().name().to_lowercase(), kind_of(c.type_info()))).collect()
    }
}

async fn kill(ctl: Arc<tokio::sync::Mutex<Option<PgConnection>>>, o: PgConnectOptions, pid: i32) {
    let mut g = ctl.lock().await;
    for _ in 0..2 {
        if g.is_none() {
            *g = PgConnection::connect_with(&o).await.ok();
        }
        if let Some(c) = g.as_mut() {
            if c.execute(sqlx::raw_sql(AssertSqlSafe(format!("SELECT pg_cancel_backend({pid})")))).await.is_ok() {
                return;
            }
        }
        *g = None;
    }
}

fn reads(sql: &str) -> bool {
    let t = lexer::significant(sql, Engine::Postgres);
    t.first().is_some_and(|f| ["SELECT", "WITH", "VALUES", "TABLE"].iter().any(|w| f.is(sql, w)) || f.text(sql) == "(") && !crate::safety::classify(sql, Engine::Postgres).write
}

#[async_trait::async_trait]
impl Conn for PgConn {
    async fn run(&mut self, q: &Query, sink: Sink<'_>, cancel: &CancellationToken) -> Result<()> {
        if q.params.is_empty() {
            let mut any = false;
            let first = lexer::significant(&q.sql, Engine::Postgres).first().map(|t| t.text(&q.sql).to_ascii_uppercase()).unwrap_or_default();
            let read = matches!(first.as_str(), "SELECT" | "WITH" | "VALUES" | "TABLE" | "SHOW");
            let mut empty_done = false;
            let r = self
                .stream(
                    q.sql.clone(),
                    &mut |e| {
                        match &e {
                            Event::Columns(_) => any = true,
                            Event::Done(_) if read && !any => {
                                empty_done = true;
                                return Ok(());
                            }
                            _ => {}
                        }
                        sink(e)
                    },
                    cancel,
                    None,
                    None,
                )
                .await;
            match first.as_str() {
                "BEGIN" | "START" => self.in_tx = r.is_ok() || self.in_tx,
                "COMMIT" | "END" | "ABORT" => self.in_tx = false,
                "ROLLBACK" if !q.sql.to_ascii_uppercase().contains(" TO ") => self.in_tx = false,
                _ => {}
            }
            r?;
            if empty_done {
                let c = self.describe(&q.sql).await;
                if c.is_empty() {
                    sink(Event::Done(None))?;
                } else {
                    sink(Event::Columns(c))?;
                    sink(Event::Done(None))?;
                }
            }
            return Ok(());
        }
        if !reads(&q.sql) {
            return self.stream(q.sql.clone(), sink, cancel, Some(&q.params), None).await;
        }
        // Lecture paramétrée : un curseur rend les lignes en texte et par paquets.
        let own = !self.in_tx;
        if own {
            (&mut self.c).execute(sqlx::raw_sql("BEGIN")).await?;
        }
        const HEAD: &str = "DECLARE rq_cur NO SCROLL CURSOR FOR ";
        let r = async {
            self.stream(format!("{HEAD}{}", q.sql), &mut |_| Ok(()), cancel, Some(&q.params), None).await.map_err(|mut e| {
                e.position = e.position.map(|p| p.saturating_sub(HEAD.len()));
                e
            })?;
            let mut st = (0usize, false);
            loop {
                let before = st.0;
                self.stream(format!("FETCH {BATCH} FROM rq_cur"), sink, cancel, None, Some(&mut st)).await?;
                if st.0 - before < BATCH {
                    break;
                }
            }
            if !st.1 {
                let c = self.describe("FETCH 0 FROM rq_cur").await;
                sink(Event::Columns(c))?;
            }
            (&mut self.c).execute(sqlx::raw_sql("CLOSE rq_cur")).await?;
            sink(Event::Done(None))
        }
        .await;
        if own {
            let _ = (&mut self.c).execute(sqlx::raw_sql("ROLLBACK")).await;
        }
        r
    }
    async fn begin(&mut self) -> Result<()> {
        (&mut self.c).execute(sqlx::raw_sql("BEGIN")).await?;
        self.in_tx = true;
        Ok(())
    }
    async fn commit(&mut self) -> Result<()> {
        self.in_tx = false;
        (&mut self.c).execute(sqlx::raw_sql("COMMIT")).await?;
        Ok(())
    }
    async fn rollback(&mut self) -> Result<()> {
        self.in_tx = false;
        (&mut self.c).execute(sqlx::raw_sql("ROLLBACK")).await?;
        Ok(())
    }
}

const KINDS: &[ObjectKind] = &[ObjectKind::Table, ObjectKind::View, ObjectKind::MatView, ObjectKind::Function, ObjectKind::Procedure, ObjectKind::Trigger, ObjectKind::Sequence, ObjectKind::Extension];

fn lit(s: &str) -> String {
    Engine::Postgres.string(s)
}

fn list(c: &Cell) -> Vec<String> {
    c.opt().map(|s| s.split('\u{1f}').filter(|s| !s.is_empty()).map(String::from).collect()).unwrap_or_default()
}

#[async_trait::async_trait]
impl Driver for Pg {
    fn caps(&self) -> Caps {
        Caps {
            sql: true,
            schemas: true,
            transactions: true,
            server_read_only: true,
            foreign_keys: true,
            designer: true,
            debugger: true,
            kinds: KINDS,
            creatable: &[ObjectKind::Table, ObjectKind::View, ObjectKind::MatView, ObjectKind::Function, ObjectKind::Procedure, ObjectKind::Trigger, ObjectKind::Sequence],
        }
    }

    async fn connect(&self, db: &str, read_only: bool) -> Result<Box<dyn Conn>> {
        let mut opts = self.options(db)?;
        if read_only {
            opts = opts.options([("default_transaction_read_only", "on")]);
        }
        let mut c = tokio::time::timeout(std::time::Duration::from_secs(20), PgConnection::connect_with(&opts)).await.map_err(|_| Error::new(ErrKind::Timeout, format!("{}:{}", self.t.cfg.host, self.t.cfg.port)))??;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut c).await?;
        // Ouvre d'avance la connexion d'annulation.
        let (ctl, o) = (self.ctl.clone(), opts.clone());
        tokio::spawn(async move {
            let mut g = ctl.lock().await;
            if g.is_none() {
                *g = PgConnection::connect_with(&o).await.ok();
            }
        });
        Ok(Box::new(PgConn { c, pid, in_tx: false, opts, ctl: self.ctl.clone() }))
    }

    async fn version(&self, c: &mut dyn Conn) -> Result<String> {
        Ok(c.rows("SHOW server_version".into()).await?[0][0].str())
    }

    async fn databases(&self, c: &mut dyn Conn) -> Result<Vec<String>> {
        Ok(c.rows("SELECT datname FROM pg_database WHERE NOT datistemplate AND has_database_privilege(datname, 'CONNECT') ORDER BY datname = 'postgres', datname".into()).await?.iter().map(|r| r[0].str()).collect())
    }

    async fn schemas(&self, c: &mut dyn Conn) -> Result<Vec<String>> {
        Ok(c.rows("SELECT nspname FROM pg_namespace WHERE nspname NOT LIKE 'pg\\_%' AND nspname <> 'information_schema' ORDER BY nspname <> 'public', nspname".into()).await?.iter().map(|r| r[0].str()).collect())
    }

    async fn objects(&self, c: &mut dyn Conn, _db: &str, schema: &str, kind: ObjectKind) -> Result<Vec<DbObject>> {
        let s = lit(schema);
        let rel = |k: &str| format!("SELECT c.relname, '', coalesce(obj_description(c.oid, 'pg_class'), '') FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {s} AND c.relkind IN ({k}) ORDER BY 1");
        let proc = |k: &str| format!("SELECT p.proname, pg_get_function_identity_arguments(p.oid), coalesce(obj_description(p.oid, 'pg_proc'), '') FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = {s} AND p.prokind IN ({k}) AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = p.oid AND d.deptype = 'e') ORDER BY 1, 2");
        let sql = match kind {
            ObjectKind::Table => format!("SELECT c.relname, '', coalesce(obj_description(c.oid, 'pg_class'), '') FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {s} AND c.relkind IN ('r','p','f') AND NOT c.relispartition ORDER BY 1"),
            ObjectKind::View => rel("'v'"),
            ObjectKind::MatView => rel("'m'"),
            // Le détail nomme la colonne à qui la séquence appartient.
            ObjectKind::Sequence => format!("SELECT c.relname::text, coalesce((SELECT t.relname || '.' || a.attname FROM pg_depend d JOIN pg_class t ON t.oid = d.refobjid JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = d.refobjsubid WHERE d.objid = c.oid AND d.classid = 'pg_class'::regclass AND d.deptype IN ('a','i') LIMIT 1), ''), coalesce(obj_description(c.oid, 'pg_class'), '') FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'S' AND n.nspname = {s} ORDER BY 1"),
            ObjectKind::Function => proc("'f','w'"),
            ObjectKind::Procedure => proc("'p'"),
            ObjectKind::Trigger => format!("SELECT t.tgname, c.relname, '' FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {s} AND NOT t.tgisinternal ORDER BY 1"),
            ObjectKind::Extension => "SELECT extname, extversion, coalesce(obj_description(oid, 'pg_extension'), '') FROM pg_extension ORDER BY 1".into(),
            _ => return Ok(vec![]),
        };
        Ok(c.rows(sql.into()).await?.into_iter().map(|r| DbObject { kind, schema: schema.into(), name: r[0].str(), detail: r[1].str(), comment: r[2].str() }).collect())
    }

    async fn tables(&self, c: &mut dyn Conn, _db: &str, schema: &str, name: Option<&str>) -> Result<Vec<TableDef>> {
        let mut w = format!("n.nspname = {}", lit(schema));
        if let Some(n) = name {
            w += &format!(" AND c.relname = {}", lit(n));
        }
        let from = "FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace";
        let rel = c.rows(format!("SELECT c.oid::int8, c.relname, c.relkind::text, coalesce(obj_description(c.oid, 'pg_class'), '') {from} WHERE {w} AND c.relkind IN ('r','p','f','v','m') AND NOT c.relispartition ORDER BY c.relname").into()).await?;
        let key = |r: &Row| r[0].i64().unwrap_or(0);
        let cols = c.rows(format!("SELECT c.oid::int8, a.attname, format_type(a.atttypid, a.atttypmod), a.attnotnull, pg_get_expr(d.adbin, d.adrelid), a.attidentity::text, a.attgenerated::text, coalesce(col_description(c.oid, a.attnum), ''), t.typtype::text, (SELECT string_agg(e.enumlabel, E'\\x1f' ORDER BY e.enumsortorder) FROM pg_enum e WHERE e.enumtypid = t.oid) {from} JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped JOIN pg_type t ON t.oid = a.atttypid LEFT JOIN pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum WHERE {w} AND c.relkind IN ('r','p','f','v','m') ORDER BY c.oid, a.attnum").into()).await?;
        let mut cols = group(cols, key);
        let idx = c.rows(format!("SELECT c.oid::int8, i.relname, x.indisunique, x.indisprimary, am.amname, pg_get_indexdef(x.indexrelid), (SELECT string_agg(coalesce(a.attname, ''), E'\\x1f' ORDER BY k.o) FROM unnest(x.indkey::int2[]) WITH ORDINALITY k(n, o) LEFT JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.n WHERE k.o <= x.indnkeyatts), x.indexprs IS NOT NULL OR x.indpred IS NOT NULL, EXISTS (SELECT 1 FROM pg_constraint k WHERE k.conindid = x.indexrelid AND k.contype = 'u') {from} JOIN pg_index x ON x.indrelid = c.oid JOIN pg_class i ON i.oid = x.indexrelid JOIN pg_am am ON am.oid = i.relam WHERE {w} ORDER BY i.relname").into()).await?;
        let mut idx = group(idx, key);
        let act = |c: &str| format!("CASE {c} WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL' WHEN 'd' THEN 'SET DEFAULT' WHEN 'r' THEN 'RESTRICT' ELSE '' END");
        let con = c.rows(format!("SELECT c.oid::int8, k.conname, k.contype::text, (SELECT string_agg(a.attname, E'\\x1f' ORDER BY u.o) FROM unnest(k.conkey) WITH ORDINALITY u(n, o) JOIN pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = u.n), fn.nspname, f.relname, (SELECT string_agg(a.attname, E'\\x1f' ORDER BY u.o) FROM unnest(k.confkey) WITH ORDINALITY u(n, o) JOIN pg_attribute a ON a.attrelid = k.confrelid AND a.attnum = u.n), {}, {}, pg_get_constraintdef(k.oid) {from} JOIN pg_constraint k ON k.conrelid = c.oid LEFT JOIN pg_class f ON f.oid = k.confrelid LEFT JOIN pg_namespace fn ON fn.oid = f.relnamespace WHERE {w} AND k.contype IN ('p','f','c') ORDER BY k.conname", act("k.confdeltype"), act("k.confupdtype")).into()).await?;
        let mut con = group(con, key);
        let trg = c.rows(format!("SELECT c.oid::int8, t.tgname, pg_get_triggerdef(t.oid) {from} JOIN pg_trigger t ON t.tgrelid = c.oid AND NOT t.tgisinternal WHERE {w} ORDER BY t.tgname").into()).await?;
        let mut trg = group(trg, key);
        Ok(rel
            .into_iter()
            .map(|r| {
                let oid = key(&r);
                let mut t = TableDef { schema: schema.into(), name: r[1].str(), view: matches!(r[2].str().as_str(), "v" | "m"), comment: r[3].str(), ..Default::default() };
                for c in cols.remove(&oid).unwrap_or_default() {
                    let ty = c[2].str();
                    let en = c[8].str() == "e";
                    let default = c[4].opt();
                    let generated = !c[6].str().is_empty();
                    let serial = default.as_deref().is_some_and(|d| d.starts_with("nextval("));
                    t.columns.push(ColumnDef {
                        name: c[1].str(),
                        kind: if en { Kind::Enum } else { Engine::Postgres.kind_of(&ty) },
                        type_name: ty,
                        nullable: !c[3].bool(),
                        auto_increment: serial || !c[5].str().is_empty(),
                        default: if generated || serial { None } else { default.clone() },
                        generated: generated.then(|| default.unwrap_or_default()),
                        comment: c[7].str(),
                        values: list(&c[9]),
                    });
                }
                for i in idx.remove(&oid).unwrap_or_default() {
                    if !i[3].bool() {
                        t.indexes.push(IndexDef { name: i[1].str(), unique: i[2].bool(), method: i[4].str(), columns: list(&i[6]), definition: i[7].bool().then(|| i[5].str()), constraint: i[8].bool() });
                    }
                }
                for k in con.remove(&oid).unwrap_or_default() {
                    match k[2].str().as_str() {
                        "p" => {
                            t.pk_name = k[1].str();
                            t.primary_key = list(&k[3]);
                        }
                        "f" => t.foreign_keys.push(ForeignKey { name: k[1].str(), columns: list(&k[3]), ref_schema: k[4].str(), ref_table: k[5].str(), ref_columns: list(&k[6]), on_delete: k[7].str(), on_update: k[8].str() }),
                        _ => {
                            let d = k[9].str();
                            let e = d.strip_prefix("CHECK (").and_then(|d| d.rfind(')').map(|p| d[..p].to_string())).unwrap_or(d);
                            t.checks.push(CheckDef { name: k[1].str(), expr: e });
                        }
                    }
                }
                t.triggers = trg.remove(&oid).unwrap_or_default().into_iter().map(|r| TriggerDef { name: r[1].str(), ddl: r[2].str() }).collect();
                t
            })
            .collect())
    }

    async fn source(&self, c: &mut dyn Conn, _db: &str, o: &DbObject) -> Result<String> {
        let (s, n) = (lit(&o.schema), lit(&o.name));
        let q = Engine::Postgres.table(&o.schema, &o.name);
        let reg = format!("(SELECT c.oid FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {s} AND c.relname = {n})");
        let sql = match o.kind {
            ObjectKind::View => format!("SELECT {} || pg_get_viewdef({reg}, true)", lit(&format!("CREATE OR REPLACE VIEW {q} AS\n"))),
            ObjectKind::MatView => format!("SELECT {} || pg_get_viewdef({reg}, true)", lit(&format!("CREATE MATERIALIZED VIEW {q} AS\n"))),
            ObjectKind::Function | ObjectKind::Procedure => format!("SELECT pg_get_functiondef(p.oid) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = {s} AND p.proname = {n} AND ({d} = '' OR pg_get_function_identity_arguments(p.oid) = {d})", d = lit(&o.detail)),
            ObjectKind::Trigger => format!("SELECT pg_get_triggerdef(t.oid, true) || ';' FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {s} AND t.tgname = {n} AND ({d} = '' OR c.relname = {d})", d = lit(&o.detail)),
            ObjectKind::Sequence => format!("SELECT format('CREATE SEQUENCE {} AS %s START WITH %s INCREMENT BY %s MINVALUE %s MAXVALUE %s CACHE %s%s;', format_type(seqtypid, NULL), seqstart, seqincrement, seqmin, seqmax, seqcache, CASE WHEN seqcycle THEN ' CYCLE' ELSE '' END) FROM pg_sequence WHERE seqrelid = {reg}", q.replace('\'', "''").replace('%', "%%")),
            ObjectKind::Extension => return Ok(format!("CREATE EXTENSION IF NOT EXISTS {} VERSION {};", Engine::Postgres.ident(&o.name), lit(&o.detail))),
            _ => return Err(Error::unsupported("DDL")),
        };
        c.rows(sql.into()).await?.first().map(|r| r[0].str()).ok_or_else(|| Error::new(ErrKind::NotFound, o.name.clone()))
    }

    async fn activity(&self, c: &mut dyn Conn) -> Result<Vec<ServerSession>> {
        let r = c.rows("SELECT pid, coalesce(usename, ''), coalesce(datname, ''), concat_ws(' ', application_name, host(client_addr)), coalesce(state, ''), extract(epoch FROM clock_timestamp() - coalesce(CASE WHEN state = 'active' THEN query_start ELSE state_change END, backend_start))::int8, array_to_string(pg_blocking_pids(pid), ', '), concat_ws(' · ', wait_event_type, wait_event), query FROM pg_stat_activity WHERE backend_type = 'client backend' AND pid <> pg_backend_pid() ORDER BY state = 'active' DESC, 6 DESC".into()).await?;
        Ok(r.into_iter().map(session_row).collect())
    }
    async fn kill(&self, c: &mut dyn Conn, id: &str) -> Result<()> {
        let id: i32 = id.parse()?;
        c.rows(format!("SELECT pg_terminate_backend({id})").into()).await?;
        Ok(())
    }
}

pub(super) fn session_row(r: Row) -> ServerSession {
    ServerSession { id: r[0].str(), user: r[1].str(), database: r[2].str(), client: r[3].str(), state: r[4].str(), seconds: r[5].i64(), blocked_by: r[6].str(), wait: r[7].str(), query: r[8].str() }
}
