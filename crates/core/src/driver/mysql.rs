//! Pilote MySQL (SQLx), version 8.0 et plus.

use super::*;
use crate::config::{Auth, TlsMode};
use futures::TryStreamExt;
use sqlx::mysql::types::MySqlTime;
use sqlx::mysql::{MySqlConnectOptions, MySqlConnection, MySqlSslMode, MySqlValueRef};
use sqlx::{AssertSqlSafe, Column as _, Connection as _, Decode, Either, Executor, MySql, Row as _, TypeInfo, ValueRef};

type Ctl = Arc<tokio::sync::Mutex<Option<MySqlConnection>>>;

pub struct My {
    t: Target,
    ctl: Ctl,
}

pub struct MyConn {
    c: MySqlConnection,
    id: u64,
    opts: MySqlConnectOptions,
    ctl: Ctl,
}

impl My {
    pub fn new(t: Target) -> Self {
        My { t, ctl: Default::default() }
    }
    fn options(&self, db: &str) -> Result<MySqlConnectOptions> {
        let c = &self.t.cfg;
        if c.auth == Auth::Integrated {
            return Err(Error::unsupported(tr("MySQL ne gère pas Kerberos ici. Utilisez LDAP ou un mot de passe.", "Kerberos is not supported for MySQL here. Use LDAP or a password.")));
        }
        let tls = match c.tls.mode {
            TlsMode::Disable => MySqlSslMode::Disabled,
            TlsMode::Prefer => MySqlSslMode::Preferred,
            TlsMode::Require => MySqlSslMode::Required,
            TlsMode::VerifyCa => MySqlSslMode::VerifyCa,
            TlsMode::VerifyFull => MySqlSslMode::VerifyIdentity,
        };
        if c.auth != Auth::Password && matches!(c.tls.mode, TlsMode::Disable | TlsMode::Prefer) {
            // LDAP et Entra envoient le secret en clair : la liaison doit être chiffrée.
            return Err(Error::new(ErrKind::Tls, tr("Cette authentification envoie le mot de passe tel quel : choisissez un mode TLS obligatoire.", "This authentication sends the password as is: choose a mandatory TLS mode.")));
        }
        let mut o = MySqlConnectOptions::new().host(&c.host).port(c.port).username(&c.user).ssl_mode(tls).statement_cache_capacity(0).charset("utf8mb4").pipes_as_concat(false).no_engine_substitution(false).timezone(None).enable_cleartext_plugin(c.auth != Auth::Password);
        if let Some(t) = &self.t.tunnel {
            o = o.host("127.0.0.1").port(t.port).tls_sni_servername(&c.host);
        }
        if !self.t.secrets.password.is_empty() {
            o = o.password(&self.t.secrets.password);
        }
        let db = if db.is_empty() { &c.database } else { db };
        if !db.is_empty() {
            o = o.database(db);
        }
        if !c.tls.ca.is_empty() {
            o = o.ssl_ca(&c.tls.ca);
        }
        if !c.tls.cert.is_empty() {
            o = o.ssl_client_cert(&c.tls.cert).ssl_client_key(&c.tls.key);
        }
        Ok(o)
    }
}

fn kind_of(name: &str) -> Kind {
    Engine::MySql.kind_of(name)
}

/// SQLx annonce VARBINARY ou BLOB pour un texte dont la collation finit par `_bin`
/// (tout information_schema, par exemple). Seule la collation 63 est vraiment binaire.
fn column(name: &str, t: &sqlx::mysql::MySqlTypeInfo) -> Column {
    let ty = t.name();
    let bin = matches!(ty, "VARBINARY" | "BINARY" | "TINYBLOB" | "BLOB" | "MEDIUMBLOB" | "LONGBLOB");
    let (ty, kind) = if bin && <str as sqlx::Type<MySql>>::compatible(t) {
        (match ty { "VARBINARY" => "VARCHAR", "BINARY" => "CHAR", _ => "TEXT" }, Kind::Text)
    } else {
        (ty, kind_of(ty))
    };
    Column::new(name, ty.to_lowercase(), kind)
}

fn cell(v: MySqlValueRef<'_>, kind: Kind, ty: &str, text: bool) -> Cell {
    if v.is_null() {
        return Cell::Null;
    }
    let bytes = |v: MySqlValueRef<'_>| <&[u8] as Decode<MySql>>::decode(v).map(|b| b.to_vec()).unwrap_or_default();
    if kind == Kind::Bit {
        let b = bytes(v);
        return Cell::Int(b.iter().take(8).fold(0i64, |a, x| (a << 8) | *x as i64));
    }
    if kind == Kind::Binary || ty == "GEOMETRY" || ty == "VECTOR" {
        return Cell::Bytes(bytes(v));
    }
    if text {
        let b = bytes(v);
        let s = String::from_utf8_lossy(&b);
        return match kind {
            Kind::Int => s.parse().map(Cell::Int).unwrap_or_else(|_| Cell::text(s)),
            Kind::Bool => Cell::Bool(s != "0"),
            Kind::Float => s.parse().map(Cell::Float).unwrap_or_else(|_| Cell::text(s)),
            _ => Cell::text(s),
        };
    }
    let raw = v.clone();
    let done: Option<Cell> = match kind {
        Kind::Int if ty.contains("UNSIGNED") || ty == "YEAR" => <u64 as Decode<MySql>>::decode(v).ok().map(|u| i64::try_from(u).map(Cell::Int).unwrap_or_else(|_| Cell::text(u.to_string()))),
        Kind::Int => <i64 as Decode<MySql>>::decode(v).ok().map(Cell::Int),
        Kind::Bool => <i64 as Decode<MySql>>::decode(v).ok().map(|i| Cell::Bool(i != 0)),
        Kind::Float if ty == "FLOAT" => <f32 as Decode<MySql>>::decode(v).ok().map(|f| Cell::Float(f.to_string().parse().unwrap_or(f as f64))),
        Kind::Float => <f64 as Decode<MySql>>::decode(v).ok().map(Cell::Float),
        Kind::Date => <chrono::NaiveDate as Decode<MySql>>::decode(v).ok().map(|d| Cell::text(d.to_string())).or(Some(Cell::text("0000-00-00"))),
        Kind::DateTime => <chrono::NaiveDateTime as Decode<MySql>>::decode(v).ok().map(|d| Cell::text(d.format("%Y-%m-%d %H:%M:%S%.f").to_string())).or(Some(Cell::text("0000-00-00 00:00:00"))),
        Kind::Time => <MySqlTime as Decode<MySql>>::decode(v).ok().map(|t| {
            let us = t.microseconds();
            Cell::text(format!("{}{:02}:{:02}:{:02}{}", if t.is_negative() { "-" } else { "" }, t.hours(), t.minutes(), t.seconds(), if us > 0 { format!(".{us:06}") } else { String::new() }))
        }),
        _ => None,
    };
    done.unwrap_or_else(|| Cell::text(String::from_utf8_lossy(&bytes(raw))))
}

async fn kill(ctl: Ctl, o: MySqlConnectOptions, id: u64) {
    let mut g = ctl.lock().await;
    for _ in 0..2 {
        if g.is_none() {
            *g = MySqlConnection::connect_with(&o).await.ok();
        }
        if let Some(c) = g.as_mut() {
            if c.execute(sqlx::raw_sql(AssertSqlSafe(format!("KILL QUERY {id}")))).await.is_ok() {
                return;
            }
        }
        *g = None;
    }
}

impl MyConn {
    async fn simple(&mut self, s: &'static str) -> Result<()> {
        (&mut self.c).execute(sqlx::raw_sql(s)).await?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl Conn for MyConn {
    async fn run(&mut self, q: &Query, sink: Sink<'_>, cancel: &CancellationToken) -> Result<()> {
        let mut killed = false;
        let mut cols: Vec<Column> = vec![];
        let mut open = false;
        let mut any = false;
        let mut writes = false;
        let text = q.params.is_empty();
        let mut batch: Vec<Row> = Vec::with_capacity(BATCH);
        {
            let mut stream = if q.params.is_empty() {
                (&mut self.c).fetch_many(sqlx::raw_sql(AssertSqlSafe(q.sql.clone())))
            } else {
                let mut s = sqlx::query(AssertSqlSafe(q.sql.clone())).persistent(false);
                for p in &q.params {
                    s = match (&p.value, p.kind) {
                        (Cell::Bytes(b), _) => s.bind(b.clone()),
                        (Cell::Int(i), _) => s.bind(*i),
                        (Cell::Bool(b), _) => s.bind(*b as i64),
                        (Cell::Float(f), _) => s.bind(*f),
                        (Cell::Text(t), Kind::Int | Kind::Bool) => match (t.trim().parse::<i64>(), t.trim().parse::<u64>()) {
                            (Ok(i), _) => s.bind(i),
                            (_, Ok(u)) => s.bind(u),
                            _ if p.kind == Kind::Bool => s.bind(p.value.bool() as i64),
                            _ => s.bind(t.clone()),
                        },
                        (v, _) => s.bind(v.display()),
                    };
                }
                (&mut self.c).fetch_many(s)
            };
            loop {
                let item = tokio::select! {
                    r = stream.try_next() => r,
                    _ = cancel.cancelled(), if !killed => {
                        killed = true;
                        tokio::spawn(kill(self.ctl.clone(), self.opts.clone(), self.id));
                        continue;
                    }
                };
                match item {
                    Ok(Some(Either::Right(row))) => {
                        if !open {
                            open = true;
                            any = true;
                            cols = row.columns().iter().map(|c| column(c.name(), c.type_info())).collect();
                            sink(Event::Columns(cols.clone()))?;
                        }
                        let mut r = Vec::with_capacity(cols.len());
                        for (i, c) in cols.iter().enumerate() {
                            r.push(cell(row.try_get_raw(i)?, c.kind, row.column(i).type_info().name(), text));
                        }
                        batch.push(r);
                        if batch.len() >= BATCH && !killed {
                            sink(Event::Rows(std::mem::take(&mut batch)))?;
                        }
                    }
                    Ok(Some(Either::Left(d))) => {
                        if !batch.is_empty() {
                            sink(Event::Rows(std::mem::take(&mut batch)))?;
                        }
                        writes |= !open;
                        sink(Event::Done(if open { None } else { Some(d.rows_affected()) }))?;
                        open = false;
                    }
                    Ok(None) => break,
                    Err(_) if killed => return Err(Error::cancelled()),
                    Err(e) => {
                        if !batch.is_empty() {
                            sink(Event::Rows(batch))?;
                        }
                        let mut e = Error::from(e);
                        // « near '…' at line n » : retrouve la position dans le texte.
                        if let (ErrKind::Syntax, Some(a)) = (e.kind, e.message.find("near '")) {
                            let near = &e.message[a + 6..];
                            if let Some(b) = near.rfind("' at line") {
                                let near = &near[..b];
                                e.position = if near.is_empty() { Some(q.sql.len()) } else { q.sql.rfind(near) };
                            }
                        }
                        return Err(e);
                    }
                }
            }
        }
        if killed {
            return Err(Error::cancelled());
        }
        let first = lexer::significant(&q.sql, Engine::MySql).first().map(|t| t.text(&q.sql).to_ascii_uppercase()).unwrap_or_default();
        if !any && matches!(first.as_str(), "SELECT" | "WITH" | "SHOW" | "TABLE" | "VALUES" | "(") {
            // Aucune ligne : les colonnes viennent de la préparation.
            if let Ok(s) = (&mut self.c).prepare(sqlx::SqlSafeStr::into_sql_str(AssertSqlSafe(q.sql.clone()))).await {
                let c = sqlx::Statement::columns(&s).iter().map(|c| column(c.name(), c.type_info())).collect::<Vec<_>>();
                if !c.is_empty() {
                    sink(Event::Columns(c))?;
                    sink(Event::Done(None))?;
                }
            }
        }
        if writes && matches!(first.as_str(), "INSERT" | "UPDATE" | "REPLACE" | "LOAD" | "CREATE" | "ALTER" | "DROP" | "CALL") {
            for r in (&mut self.c).fetch_all(sqlx::raw_sql("SHOW WARNINGS")).await.unwrap_or_default() {
                let g = |i: usize| r.try_get_raw(i).map(|v| cell(v, Kind::Text, "", true)).unwrap_or_default().str();
                sink(Event::Message(format!("{} {} : {}", g(0), g(1), g(2))))?;
            }
        }
        Ok(())
    }
    async fn begin(&mut self) -> Result<()> {
        self.simple("START TRANSACTION").await
    }
    async fn commit(&mut self) -> Result<()> {
        self.simple("COMMIT").await
    }
    async fn rollback(&mut self) -> Result<()> {
        self.simple("ROLLBACK").await
    }
}

const KINDS: &[ObjectKind] = &[ObjectKind::Table, ObjectKind::View, ObjectKind::Function, ObjectKind::Procedure, ObjectKind::Trigger, ObjectKind::Event];

fn lit(s: &str) -> String {
    Engine::MySql.string(s)
}

/// Valeurs d'un type `enum('a','b')`.
pub fn enum_values(ty: &str) -> Vec<String> {
    lexer::significant(ty, Engine::MySql).iter().filter(|t| t.kind == lexer::Tok::Str).map(|t| t.text(ty).trim_matches('\'').replace("''", "'")).collect()
}

#[async_trait::async_trait]
impl Driver for My {
    fn caps(&self) -> Caps {
        Caps {
            sql: true,
            schemas: false,
            transactions: true,
            server_read_only: true,
            foreign_keys: true,
            designer: true,
            debugger: false,
            kinds: KINDS,
            creatable: KINDS,
        }
    }

    async fn connect(&self, db: &str, read_only: bool) -> Result<Box<dyn Conn>> {
        let opts = self.options(db)?;
        let mut c = tokio::time::timeout(std::time::Duration::from_secs(20), MySqlConnection::connect_with(&opts)).await.map_err(|_| Error::new(ErrKind::Timeout, format!("{}:{}", self.t.cfg.host, self.t.cfg.port)))??;
        let id: u64 = sqlx::query_scalar("SELECT CONNECTION_ID()").fetch_one(&mut c).await?;
        // Les dates nulles et les anciennes valeurs doivent rester lisibles ; les vues d'information, à jour.
        c.execute(sqlx::raw_sql("SET SESSION information_schema_stats_expiry = 0")).await.ok();
        if read_only {
            c.execute(sqlx::raw_sql("SET SESSION TRANSACTION READ ONLY")).await?;
        }
        let (ctl, o) = (self.ctl.clone(), opts.clone());
        tokio::spawn(async move {
            let mut g = ctl.lock().await;
            if g.is_none() {
                *g = MySqlConnection::connect_with(&o).await.ok();
            }
        });
        Ok(Box::new(MyConn { c, id, opts, ctl: self.ctl.clone() }))
    }

    async fn version(&self, c: &mut dyn Conn) -> Result<String> {
        Ok(c.rows("SELECT VERSION()".into()).await?[0][0].str())
    }

    async fn databases(&self, c: &mut dyn Conn) -> Result<Vec<String>> {
        Ok(c.rows("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME IN ('information_schema','mysql','performance_schema','sys'), SCHEMA_NAME".into()).await?.iter().map(|r| r[0].str()).collect())
    }
    async fn schemas(&self, _: &mut dyn Conn) -> Result<Vec<String>> {
        Ok(vec![String::new()])
    }

    async fn objects(&self, c: &mut dyn Conn, db: &str, _schema: &str, kind: ObjectKind) -> Result<Vec<DbObject>> {
        let d = lit(db);
        let sql = match kind {
            ObjectKind::Table => format!("SELECT TABLE_NAME, '', TABLE_COMMENT FROM information_schema.TABLES WHERE TABLE_SCHEMA = {d} AND TABLE_TYPE IN ('BASE TABLE','SYSTEM VIEW') ORDER BY 1"),
            ObjectKind::View => format!("SELECT TABLE_NAME, '', '' FROM information_schema.VIEWS WHERE TABLE_SCHEMA = {d} ORDER BY 1"),
            ObjectKind::Function | ObjectKind::Procedure => format!("SELECT ROUTINE_NAME, '', ROUTINE_COMMENT FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = {d} AND ROUTINE_TYPE = '{}' ORDER BY 1", kind.sql()),
            ObjectKind::Trigger => format!("SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE, '' FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {d} ORDER BY 1"),
            ObjectKind::Event => format!("SELECT EVENT_NAME, STATUS, EVENT_COMMENT FROM information_schema.EVENTS WHERE EVENT_SCHEMA = {d} ORDER BY 1"),
            _ => return Ok(vec![]),
        };
        Ok(c.rows(sql.into()).await?.into_iter().map(|r| DbObject { kind, schema: String::new(), name: r[0].str(), detail: r[1].str(), comment: r[2].str() }).collect())
    }

    async fn tables(&self, c: &mut dyn Conn, db: &str, _schema: &str, name: Option<&str>) -> Result<Vec<TableDef>> {
        let d = lit(db);
        let w = |col: &str| name.map(|n| format!(" AND {col} = {}", lit(n))).unwrap_or_default();
        let rel = c.rows(format!("SELECT TABLE_NAME, TABLE_TYPE, TABLE_COMMENT FROM information_schema.TABLES WHERE TABLE_SCHEMA = {d}{} ORDER BY 1", w("TABLE_NAME")).into()).await?;
        let key = |r: &Row| r[0].str();
        let mut cols = group(c.rows(format!("SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, EXTRA, GENERATION_EXPRESSION, COLUMN_COMMENT, DATA_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = {d}{} ORDER BY TABLE_NAME, ORDINAL_POSITION", w("TABLE_NAME")).into()).await?, key);
        let mut idx = group(c.rows(format!("SELECT TABLE_NAME, INDEX_NAME, NON_UNIQUE, INDEX_TYPE, COLUMN_NAME, EXPRESSION, SUB_PART FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = {d}{} ORDER BY TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX", w("TABLE_NAME")).into()).await?, key);
        let mut fks = group(c.rows(format!("SELECT k.TABLE_NAME, k.CONSTRAINT_NAME, k.COLUMN_NAME, k.REFERENCED_TABLE_SCHEMA, k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME, r.DELETE_RULE, r.UPDATE_RULE FROM information_schema.KEY_COLUMN_USAGE k JOIN information_schema.REFERENTIAL_CONSTRAINTS r ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND r.TABLE_NAME = k.TABLE_NAME WHERE k.TABLE_SCHEMA = {d}{} AND k.REFERENCED_TABLE_NAME IS NOT NULL ORDER BY k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION", w("k.TABLE_NAME")).into()).await?, key);
        // CHECK_CONSTRAINTS n'existe qu'à partir de 8.0.16.
        let mut chk = group(c.rows(format!("SELECT t.TABLE_NAME, c.CONSTRAINT_NAME, c.CHECK_CLAUSE FROM information_schema.TABLE_CONSTRAINTS t JOIN information_schema.CHECK_CONSTRAINTS c ON c.CONSTRAINT_SCHEMA = t.CONSTRAINT_SCHEMA AND c.CONSTRAINT_NAME = t.CONSTRAINT_NAME WHERE t.TABLE_SCHEMA = {d}{} AND t.CONSTRAINT_TYPE = 'CHECK' ORDER BY 1, 2", w("t.TABLE_NAME")).into()).await.unwrap_or_default(), key);
        let mut trg = group(c.rows(format!("SELECT EVENT_OBJECT_TABLE, TRIGGER_NAME, ACTION_TIMING, EVENT_MANIPULATION, ACTION_STATEMENT FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {d}{} ORDER BY 1, 2", w("EVENT_OBJECT_TABLE")).into()).await?, key);
        Ok(rel
            .into_iter()
            .map(|r| {
                let n = r[0].str();
                let view = r[1].str().contains("VIEW");
                let mut t = TableDef { name: n.clone(), view, comment: if view { String::new() } else { r[2].str() }, ..Default::default() };
                for c in cols.remove(&n).unwrap_or_default() {
                    let ty = c[2].str();
                    let extra = c[5].str().to_ascii_uppercase();
                    let kind = kind_of(&ty);
                    let default = c[4].opt().map(|v| {
                        // information_schema rend les constantes sans apostrophes.
                        if extra.contains("DEFAULT_GENERATED") {
                            if v.to_ascii_uppercase().starts_with("CURRENT_TIMESTAMP") || v.starts_with('(') { v } else { format!("({v})") }
                        } else if kind.numeric() || kind == Kind::Bool || v.starts_with("b'") || v.eq_ignore_ascii_case("null") {
                            v
                        } else {
                            lit(&v)
                        }
                    });
                    let on_update = extra.find("ON UPDATE").map(|i| extra[i..].to_string());
                    t.columns.push(ColumnDef {
                        name: c[1].str(),
                        kind,
                        nullable: c[3].str() == "YES",
                        default: match (default, on_update) {
                            (Some(d), Some(u)) => Some(format!("{d} {u}")),
                            (d, _) => d,
                        },
                        auto_increment: extra.contains("AUTO_INCREMENT"),
                        generated: c[6].opt().filter(|s| !s.is_empty()).map(|s| s.replace("\\'", "'")),
                        comment: c[7].str(),
                        values: if kind == Kind::Enum { enum_values(&ty) } else { vec![] },
                        type_name: ty,
                    });
                }
                // Un index sur expression ou sur préfixe garde sa définition complète.
                let q = |s: &str| Engine::MySql.ident(s);
                let mut parts: Vec<(Vec<String>, bool)> = vec![];
                for i in idx.remove(&n).unwrap_or_default() {
                    let name = i[1].str();
                    let col = i[4].opt();
                    if name == "PRIMARY" {
                        t.primary_key.extend(col);
                        continue;
                    }
                    if t.indexes.last().map(|x| &x.name) != Some(&name) {
                        let method = i[3].str().to_lowercase();
                        parts.push((vec![], method != "btree"));
                        t.indexes.push(IndexDef { name, unique: i[2].i64() == Some(0), method, ..Default::default() });
                    }
                    let p = parts.last_mut().unwrap();
                    match (&col, i[6].opt()) {
                        (Some(c), Some(len)) => {
                            p.0.push(format!("{}({len})", q(c)));
                            p.1 = true;
                        }
                        (Some(c), None) => p.0.push(q(c)),
                        (None, _) => {
                            p.0.push(format!("({})", i[5].str().replace("\\'", "'")));
                            p.1 = true;
                        }
                    }
                    t.indexes.last_mut().unwrap().columns.extend(col);
                }
                for (i, (cols, special)) in t.indexes.iter_mut().zip(parts) {
                    let kind = match i.method.as_str() {
                        _ if i.unique => "UNIQUE ",
                        "fulltext" => "FULLTEXT ",
                        "spatial" => "SPATIAL ",
                        _ => "",
                    };
                    i.definition = special.then(|| format!("CREATE {kind}INDEX {} ON {} ({})", q(&i.name), q(&n), cols.join(", ")));
                }
                for f in fks.remove(&n).unwrap_or_default() {
                    let name = f[1].str();
                    if t.foreign_keys.last().map(|x| &x.name) != Some(&name) {
                        let rule = |s: String| if s == "NO ACTION" { String::new() } else { s };
                        let other = f[3].str();
                        t.foreign_keys.push(ForeignKey { name, ref_schema: if other == db { String::new() } else { other }, ref_table: f[4].str(), on_delete: rule(f[6].str()), on_update: rule(f[7].str()), ..Default::default() });
                    }
                    let x = t.foreign_keys.last_mut().unwrap();
                    x.columns.push(f[2].str());
                    x.ref_columns.push(f[5].str());
                }
                t.checks = chk.remove(&n).unwrap_or_default().into_iter().map(|r| { let e = r[2].str().replace("\\'", "'"); CheckDef { name: r[1].str(), expr: e.strip_prefix('(').and_then(|x| x.strip_suffix(')')).map(String::from).unwrap_or(e) } }).collect();
                t.triggers = trg.remove(&n).unwrap_or_default().into_iter().map(|r| TriggerDef { ddl: format!("CREATE TRIGGER {} {} {} ON {} FOR EACH ROW {}", Engine::MySql.ident(&r[1].str()), r[2].str(), r[3].str(), Engine::MySql.ident(&n), r[4].str()), name: r[1].str() }).collect();
                t
            })
            .collect())
    }

    async fn source(&self, c: &mut dyn Conn, db: &str, o: &DbObject) -> Result<String> {
        let col = match o.kind {
            ObjectKind::Table | ObjectKind::View => 1,
            ObjectKind::Function | ObjectKind::Procedure | ObjectKind::Trigger => 2,
            ObjectKind::Event => 3,
            _ => return Err(Error::unsupported("DDL")),
        };
        let name = Engine::MySql.full(&TableRef::new(db, "", &o.name));
        let r = c.rows(format!("SHOW CREATE {} {name}", o.kind.sql()).into()).await?;
        let s = r.first().and_then(|r| r.get(col)).and_then(|c| c.opt()).ok_or_else(|| Error::new(ErrKind::Denied, name))?;
        // Le compte créateur n'a pas de sens sur un autre serveur.
        Ok(regex::Regex::new(r"(?i)\s+(ALGORITHM=\w+\s+)?DEFINER=(`[^`]*`|\S+)@(`[^`]*`|\S+)(\s+SQL SECURITY (DEFINER|INVOKER))?").unwrap().replace(&s, "").into_owned())
    }

    async fn activity(&self, c: &mut dyn Conn) -> Result<Vec<ServerSession>> {
        let blocked = c.rows("SELECT waiting_pid, blocking_pid FROM sys.innodb_lock_waits".into()).await.unwrap_or_default();
        let r = c.rows("SELECT ID, USER, COALESCE(DB, ''), HOST, COMMAND, TIME, '', COALESCE(STATE, ''), COALESCE(INFO, '') FROM information_schema.PROCESSLIST WHERE ID <> CONNECTION_ID() AND COMMAND <> 'Daemon' ORDER BY COMMAND = 'Sleep', TIME DESC".into()).await?;
        Ok(r.into_iter()
            .map(|r| {
                let mut s = super::pg::session_row(r);
                s.blocked_by = blocked.iter().filter(|b| b[0].str() == s.id).map(|b| b[1].str()).collect::<Vec<_>>().join(", ");
                s
            })
            .collect())
    }
    async fn kill(&self, c: &mut dyn Conn, id: &str) -> Result<()> {
        let id: u64 = id.parse()?;
        c.exec(format!("KILL {id}").into()).await?;
        Ok(())
    }
}
