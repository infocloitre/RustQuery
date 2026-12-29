//! Pilote SQL Server (tiberius-ng), version 2019 et plus.

use super::*;
use crate::config::{Auth, TlsMode};
use futures::TryStreamExt;
use tiberius::{AuthMethod, Client, ColumnData, ColumnType, Config, EncryptionLevel, QueryItem};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

pub struct Ms {
    t: Target,
}

pub struct MsConn {
    c: Client<Compat<TcpStream>>,
    /// Après une erreur fatale de protocole, la connexion ne sert plus.
    in_tx: bool,
}

impl Ms {
    pub fn new(t: Target) -> Self {
        Ms { t }
    }
    fn config(&self, db: &str, read_only: bool) -> Result<Config> {
        let c = &self.t.cfg;
        let mut o = Config::new();
        o.host(&c.host);
        o.port(c.port);
        o.application_name("RustQuery");
        o.lossy_codepage_decoding(true);
        let db = if db.is_empty() { &c.database } else { db };
        if !db.is_empty() {
            o.database(db);
        }
        if read_only {
            o.readonly(true);
        }
        match c.auth {
            Auth::Integrated => {
                #[cfg(any(windows, feature = "kerberos"))]
                o.authentication(AuthMethod::Integrated);
                #[cfg(not(any(windows, feature = "kerberos")))]
                return Err(Error::unsupported(tr("Le compte Windows de la session n'est disponible que sous Windows.", "The Windows session account is only available on Windows.")));
            }
            Auth::Entra => o.authentication(AuthMethod::aad_token(&self.t.secrets.password)),
            #[cfg(windows)]
            _ if c.user.contains('\\') => o.authentication(AuthMethod::windows(&c.user, &self.t.secrets.password)),
            _ => o.authentication(AuthMethod::sql_server(&c.user, &self.t.secrets.password)),
        }
        match c.tls.mode {
            TlsMode::Disable => o.encryption(EncryptionLevel::NotSupported),
            TlsMode::Prefer => {
                o.encryption(EncryptionLevel::On);
                o.trust_cert();
            }
            TlsMode::Require => {
                o.encryption(EncryptionLevel::Required);
                o.trust_cert();
            }
            TlsMode::VerifyCa | TlsMode::VerifyFull => {
                o.encryption(EncryptionLevel::Required);
                if !c.tls.ca.is_empty() {
                    o.trust_cert_ca(&c.tls.ca);
                }
                o.hostname_in_certificate(&c.host);
            }
        }
        if !c.tls.cert.is_empty() {
            o.client_certificate(&c.tls.cert, &c.tls.key);
        }
        Ok(o)
    }
}

fn kind_of(t: ColumnType) -> (Kind, &'static str) {
    use ColumnType as C;
    match t {
        C::Bit | C::Bitn => (Kind::Bool, "bit"),
        C::Int1 => (Kind::Int, "tinyint"),
        C::Int2 => (Kind::Int, "smallint"),
        C::Int4 | C::Intn => (Kind::Int, "int"),
        C::Int8 => (Kind::Int, "bigint"),
        C::Float4 => (Kind::Float, "real"),
        C::Float8 | C::Floatn => (Kind::Float, "float"),
        C::Money | C::Money4 => (Kind::Decimal, "money"),
        C::Decimaln | C::Numericn => (Kind::Decimal, "decimal"),
        C::Guid => (Kind::Uuid, "uniqueidentifier"),
        C::Daten => (Kind::Date, "date"),
        C::Timen => (Kind::Time, "time"),
        C::Datetime | C::Datetime4 | C::Datetimen => (Kind::DateTime, "datetime"),
        C::Datetime2 => (Kind::DateTime, "datetime2"),
        C::DatetimeOffsetn => (Kind::DateTime, "datetimeoffset"),
        C::BigVarBin | C::BigBinary => (Kind::Binary, "varbinary"),
        C::Xml => (Kind::Xml, "xml"),
        C::BigVarChar => (Kind::Text, "varchar"),
        C::BigChar => (Kind::Text, "char"),
        C::NVarchar => (Kind::Text, "nvarchar"),
        C::NChar => (Kind::Text, "nchar"),
        _ => (Kind::Text, "text"),
    }
}

fn cell(d: &ColumnData<'static>) -> Cell {
    use tiberius::FromSql;
    let dt = |s: Option<String>| s.map(|s| Cell::text(s.trim_end_matches('0').trim_end_matches('.').to_string()));
    let v: Option<Cell> = match d {
        ColumnData::U8(v) => v.map(|v| Cell::Int(v as i64)),
        ColumnData::I16(v) => v.map(|v| Cell::Int(v as i64)),
        ColumnData::I32(v) => v.map(|v| Cell::Int(v as i64)),
        ColumnData::I64(v) => v.map(Cell::Int),
        ColumnData::F32(v) => v.map(|v| Cell::Float(v.to_string().parse().unwrap_or(v as f64))),
        ColumnData::F64(v) => v.map(Cell::Float),
        ColumnData::Bit(v) => v.map(Cell::Bool),
        ColumnData::String(v) => v.as_ref().map(|s| Cell::text(s.to_string())),
        ColumnData::Guid(v) => v.map(|g| Cell::text(g.to_string())),
        ColumnData::Binary(v) => v.as_ref().map(|b| Cell::Bytes(b.to_vec())),
        ColumnData::Numeric(v) => v.map(|n| Cell::text(bigdecimal::BigDecimal::new(n.value().into(), n.scale() as i64).to_plain_string())),
        ColumnData::Xml(v) => v.as_ref().map(|x| Cell::text(x.as_ref().clone().into_string())),
        ColumnData::Date(_) => chrono::NaiveDate::from_sql(d).ok().flatten().map(|x| Cell::text(x.to_string())),
        ColumnData::Time(_) => dt(chrono::NaiveTime::from_sql(d).ok().flatten().map(|x| x.format("%H:%M:%S%.9f").to_string())),
        ColumnData::DateTimeOffset(_) => chrono::DateTime::<chrono::FixedOffset>::from_sql(d).ok().flatten().map(|x| Cell::text(x.format("%Y-%m-%d %H:%M:%S%.f %:z").to_string())),
        _ => dt(chrono::NaiveDateTime::from_sql(d).ok().flatten().map(|x| x.format("%Y-%m-%d %H:%M:%S%.9f").to_string())),
    };
    v.unwrap_or(Cell::Null)
}

impl MsConn {
    async fn simple(&mut self, s: &str) -> Result<()> {
        self.c.simple_query(s).await?.into_results().await?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl Conn for MsConn {
    async fn run(&mut self, q: &Query, sink: Sink<'_>, cancel: &CancellationToken) -> Result<()> {
        let messages: Arc<Mutex<Vec<String>>> = Default::default();
        let mut sets = 0;
        let mut batch: Vec<Row> = Vec::with_capacity(BATCH);
        // Le bloc rend la main sur la connexion avant l'ordre d'annulation.
        let r: Result<bool> = {
            let work = async {
                let mut stream = if q.params.is_empty() {
                    self.c.simple_query(q.sql.as_str()).await?
                } else {
                    let mut s = tiberius::Query::new(q.sql.as_str());
                    for p in &q.params {
                        match &p.value {
                            Cell::Bytes(b) => s.bind(b.clone()),
                            Cell::Null if p.kind == Kind::Binary => s.bind(None::<Vec<u8>>),
                            v => s.bind(v.display()),
                        }
                    }
                    s.query(&mut self.c).await?
                };
                while let Some(item) = stream.try_next().await? {
                    match item {
                        QueryItem::Metadata(m) => {
                            if !batch.is_empty() {
                                sink(Event::Rows(std::mem::take(&mut batch)))?;
                            }
                            if sets > 0 {
                                sink(Event::Done(None))?;
                            }
                            sets += 1;
                            sink(Event::Columns(
                                m.columns()
                                    .iter()
                                    .map(|c| {
                                        let (k, n) = kind_of(c.column_type());
                                        Column::new(c.name(), n, k)
                                    })
                                    .collect(),
                            ))?;
                        }
                        QueryItem::Row(r) => {
                            batch.push(r.cells().map(|(_, d)| cell(d)).collect());
                            if batch.len() >= BATCH {
                                sink(Event::Rows(std::mem::take(&mut batch)))?;
                            }
                        }
                    }
                    for m in messages.lock().unwrap().drain(..) {
                        sink(Event::Message(m))?;
                    }
                }
                Ok(true)
            };
            tokio::select! {
                r = with_messages(messages.clone(), work) => r,
                _ = cancel.cancelled() => Ok(false),
            }
        };
        if !matches!(r, Ok(false)) {
            if !batch.is_empty() {
                sink(Event::Rows(batch))?;
            }
            for m in messages.lock().unwrap().drain(..) {
                sink(Event::Message(m))?;
            }
        }
        match r {
            Ok(true) => {}
            Ok(false) => {
                // Signal « Attention » du protocole TDS.
                tokio::time::timeout(std::time::Duration::from_secs(10), self.c.cancel_query()).await.map_err(|_| Error::new(ErrKind::Network, tr("Le serveur n'a pas confirmé l'annulation", "The server did not confirm the cancellation")))??;
                return Err(Error::cancelled());
            }
            Err(mut e) => {
                if let Some(l) = e.line {
                    let start = q.sql.split_inclusive('\n').take(l.saturating_sub(1) as usize).map(|x| x.len()).sum::<usize>();
                    let line = q.sql[start..].lines().next().unwrap_or("");
                    // Le serveur ne donne que la ligne ; le mot cité affine la position.
                    let word = e.message.split('\'').nth(1).filter(|w| !w.is_empty());
                    let at = word.and_then(|w| line.find(w)).unwrap_or(line.len() - line.trim_start().len());
                    e.position = Some(start + at);
                }
                return Err(e);
            }
        }
        if sets > 0 {
            sink(Event::Done(None))?;
        } else if q.params.is_empty() {
            let n = self.c.simple_query("SELECT ROWCOUNT_BIG()").await?.into_row().await?.and_then(|r| r.get::<i64, _>(0));
            let t = lexer::significant(&q.sql, Engine::SqlServer);
            let dml = t.iter().any(|t| ["INSERT", "UPDATE", "DELETE", "MERGE", "EXEC", "EXECUTE"].iter().any(|w| t.is(&q.sql, w)));
            sink(Event::Done(if dml { n.map(|n| n as u64) } else { Some(0) }))?;
        } else {
            sink(Event::Done(None))?;
        }
        Ok(())
    }
    /// Le nombre de lignes vient du protocole, y compris avec des paramètres.
    async fn exec(&mut self, q: Query) -> Result<u64> {
        if q.params.is_empty() {
            // `execute` passe par sp_executesql : un SET y serait défait à la sortie, un CREATE VIEW refusé.
            let t = lexer::significant(&q.sql, Engine::SqlServer);
            if t.first().is_some_and(|t| ["SET", "CREATE", "ALTER", "DROP"].iter().any(|w| t.is(&q.sql, w))) {
                self.simple(&q.sql).await?;
                return Ok(0);
            }
            return Ok(self.c.execute(q.sql.as_str(), &[]).await?.total());
        }
        let mut s = tiberius::Query::new(q.sql.as_str());
        for p in &q.params {
            match &p.value {
                Cell::Bytes(b) => s.bind(b.clone()),
                Cell::Null if p.kind == Kind::Binary => s.bind(None::<Vec<u8>>),
                v => s.bind(v.display()),
            }
        }
        Ok(s.execute(&mut self.c).await?.total())
    }
    async fn begin(&mut self) -> Result<()> {
        self.in_tx = true;
        self.simple("BEGIN TRANSACTION").await
    }
    async fn commit(&mut self) -> Result<()> {
        self.in_tx = false;
        self.simple("IF @@TRANCOUNT > 0 COMMIT").await
    }
    async fn rollback(&mut self) -> Result<()> {
        self.in_tx = false;
        self.simple("IF @@TRANCOUNT > 0 ROLLBACK").await
    }
}

const KINDS: &[ObjectKind] = &[ObjectKind::Table, ObjectKind::View, ObjectKind::Function, ObjectKind::Procedure, ObjectKind::Trigger, ObjectKind::Sequence, ObjectKind::Synonym, ObjectKind::LinkedServer];

fn lit(s: &str) -> String {
    Engine::SqlServer.string(s)
}

#[async_trait::async_trait]
impl Driver for Ms {
    fn caps(&self) -> Caps {
        Caps {
            sql: true,
            schemas: true,
            transactions: true,
            server_read_only: false,
            foreign_keys: true,
            designer: true,
            debugger: false,
            kinds: KINDS,
            creatable: &[ObjectKind::Table, ObjectKind::View, ObjectKind::Function, ObjectKind::Procedure, ObjectKind::Trigger, ObjectKind::Sequence, ObjectKind::Synonym],
        }
    }

    async fn connect(&self, db: &str, read_only: bool) -> Result<Box<dyn Conn>> {
        let mut o = self.config(db, read_only)?;
        let cfg = &self.t.cfg;
        let wait = std::time::Duration::from_secs(20);
        let late = || Error::new(ErrKind::Timeout, format!("{}:{}", cfg.host, cfg.port));
        let tcp = if let Some(t) = &self.t.tunnel {
            TcpStream::connect(("127.0.0.1", t.port)).await?
        } else if !cfg.instance.is_empty() {
            use tiberius::SqlBrowser;
            o.instance_name(&cfg.instance);
            o.port(1434);
            tokio::time::timeout(wait, TcpStream::connect_named(&o)).await.map_err(|_| late())??
        } else {
            tokio::time::timeout(wait, TcpStream::connect((cfg.host.as_str(), cfg.port))).await.map_err(|_| late())?.map_err(|e| Error::new(ErrKind::Network, e.to_string()))?
        };
        tcp.set_nodelay(true)?;
        let mut c = tokio::time::timeout(wait, Client::connect(o, tcp.compat_write())).await.map_err(|_| late())??;
        c.simple_query("SET XACT_ABORT OFF; SET QUOTED_IDENTIFIER ON; SET ANSI_NULLS ON; SET ANSI_PADDING ON; SET ANSI_WARNINGS ON; SET CONCAT_NULL_YIELDS_NULL ON; SET ARITHABORT ON; SET TEXTSIZE 2147483647").await?.into_results().await?;
        Ok(Box::new(MsConn { c, in_tx: false }))
    }

    async fn version(&self, c: &mut dyn Conn) -> Result<String> {
        Ok(c.rows("SELECT CONCAT(CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(60)), N' ', CAST(SERVERPROPERTY('Edition') AS nvarchar(100)))".into()).await?[0][0].str())
    }

    async fn databases(&self, c: &mut dyn Conn) -> Result<Vec<String>> {
        Ok(c.rows("SELECT name FROM sys.databases WHERE HAS_DBACCESS(name) = 1 ORDER BY CASE WHEN database_id <= 4 THEN 1 ELSE 0 END, name".into()).await?.iter().map(|r| r[0].str()).collect())
    }
    async fn schemas(&self, c: &mut dyn Conn) -> Result<Vec<String>> {
        Ok(c.rows("SELECT name FROM sys.schemas WHERE schema_id < 16384 AND name NOT IN ('sys','guest','INFORMATION_SCHEMA') ORDER BY CASE WHEN name = 'dbo' THEN 0 ELSE 1 END, name".into()).await?.iter().map(|r| r[0].str()).collect())
    }

    async fn objects(&self, c: &mut dyn Conn, _db: &str, schema: &str, kind: ObjectKind) -> Result<Vec<DbObject>> {
        let s = lit(schema);
        let of = |ty: &str| format!("SELECT o.name, N'', COALESCE(CAST(e.value AS nvarchar(4000)), N'') FROM sys.objects o LEFT JOIN sys.extended_properties e ON e.class = 1 AND e.major_id = o.object_id AND e.minor_id = 0 AND e.name = 'MS_Description' WHERE o.schema_id = SCHEMA_ID({s}) AND o.type IN ({ty}) AND o.is_ms_shipped = 0 ORDER BY o.name");
        let sql = match kind {
            ObjectKind::Table => of("'U'"),
            ObjectKind::View => of("'V'"),
            ObjectKind::Function => of("'FN','IF','TF','FS','FT'"),
            ObjectKind::Procedure => of("'P','PC'"),
            ObjectKind::Sequence => of("'SO'"),
            ObjectKind::Trigger => format!("SELECT t.name, OBJECT_NAME(t.parent_id), N'' FROM sys.triggers t JOIN sys.objects o ON o.object_id = t.parent_id WHERE o.schema_id = SCHEMA_ID({s}) ORDER BY 1"),
            ObjectKind::Synonym => format!("SELECT name, base_object_name, N'' FROM sys.synonyms WHERE schema_id = SCHEMA_ID({s}) ORDER BY 1"),
            ObjectKind::LinkedServer => "SELECT name, COALESCE(data_source, N''), COALESCE(product, N'') FROM sys.servers WHERE is_linked = 1 ORDER BY 1".into(),
            _ => return Ok(vec![]),
        };
        Ok(c.rows(sql.into()).await?.into_iter().map(|r| DbObject { kind, schema: schema.into(), name: r[0].str(), detail: r[1].str(), comment: r[2].str() }).collect())
    }

    async fn tables(&self, c: &mut dyn Conn, _db: &str, schema: &str, name: Option<&str>) -> Result<Vec<TableDef>> {
        let mut w = format!("o.schema_id = SCHEMA_ID({}) AND o.type IN ('U','V') AND o.is_ms_shipped = 0", lit(schema));
        if let Some(n) = name {
            w += &format!(" AND o.name = {}", lit(n));
        }
        let desc = |minor: &str| format!("(SELECT CAST(e.value AS nvarchar(4000)) FROM sys.extended_properties e WHERE e.class = 1 AND e.major_id = o.object_id AND e.minor_id = {minor} AND e.name = 'MS_Description')");
        let key = |r: &Row| r[0].i64().unwrap_or(0);
        let rel = c.rows(format!("SELECT o.object_id, o.name, RTRIM(o.type), {} FROM sys.objects o WHERE {w} ORDER BY o.name", desc("0")).into()).await?;
        let mut cols = group(c.rows(format!("SELECT o.object_id, c.name, t.name, c.max_length, c.precision, c.scale, c.is_nullable, d.definition, c.is_identity, g.definition, {}, ty2.name, d.name FROM sys.objects o JOIN sys.columns c ON c.object_id = o.object_id JOIN sys.types t ON t.user_type_id = c.user_type_id LEFT JOIN sys.types ty2 ON ty2.user_type_id = c.system_type_id LEFT JOIN sys.default_constraints d ON d.object_id = c.default_object_id LEFT JOIN sys.computed_columns g ON g.object_id = c.object_id AND g.column_id = c.column_id WHERE {w} ORDER BY o.object_id, c.column_id", desc("c.column_id")).into()).await?, key);
        let mut idx = group(c.rows(format!("SELECT o.object_id, i.name, i.is_unique, i.is_primary_key, LOWER(i.type_desc), c.name, i.filter_definition, i.is_unique_constraint FROM sys.objects o JOIN sys.indexes i ON i.object_id = o.object_id AND i.index_id > 0 AND i.is_hypothetical = 0 JOIN sys.index_columns x ON x.object_id = i.object_id AND x.index_id = i.index_id AND x.is_included_column = 0 JOIN sys.columns c ON c.object_id = x.object_id AND c.column_id = x.column_id WHERE {w} ORDER BY o.object_id, i.is_primary_key DESC, i.name, x.key_ordinal").into()).await?, key);
        let mut fks = group(c.rows(format!("SELECT o.object_id, f.name, c.name, SCHEMA_NAME(ro.schema_id), ro.name, rc.name, REPLACE(f.delete_referential_action_desc, '_', ' '), REPLACE(f.update_referential_action_desc, '_', ' ') FROM sys.objects o JOIN sys.foreign_keys f ON f.parent_object_id = o.object_id JOIN sys.foreign_key_columns x ON x.constraint_object_id = f.object_id JOIN sys.columns c ON c.object_id = x.parent_object_id AND c.column_id = x.parent_column_id JOIN sys.objects ro ON ro.object_id = f.referenced_object_id JOIN sys.columns rc ON rc.object_id = x.referenced_object_id AND rc.column_id = x.referenced_column_id WHERE {w} ORDER BY o.object_id, f.name, x.constraint_column_id").into()).await?, key);
        let mut chk = group(c.rows(format!("SELECT o.object_id, k.name, k.definition FROM sys.objects o JOIN sys.check_constraints k ON k.parent_object_id = o.object_id WHERE {w} ORDER BY k.name").into()).await?, key);
        let mut trg = group(c.rows(format!("SELECT o.object_id, t.name, OBJECT_DEFINITION(t.object_id) FROM sys.objects o JOIN sys.triggers t ON t.parent_id = o.object_id WHERE {w} ORDER BY t.name").into()).await?, key);
        let strip = |s: String| {
            let mut s = s;
            while s.starts_with('(') && s.ends_with(')') && balanced(&s[1..s.len() - 1]) {
                s = s[1..s.len() - 1].to_string();
            }
            s
        };
        Ok(rel
            .into_iter()
            .map(|r| {
                let id = key(&r);
                let n = r[1].str();
                let mut t = TableDef { schema: schema.into(), name: n.clone(), view: r[2].str() == "V", comment: r[3].str(), ..Default::default() };
                for c in cols.remove(&id).unwrap_or_default() {
                    let base = c[2].str();
                    let len = c[3].i64().unwrap_or(0);
                    let ty = match base.as_str() {
                        "varchar" | "char" | "varbinary" | "binary" => format!("{base}({})", if len < 0 { "max".into() } else { len.to_string() }),
                        "nvarchar" | "nchar" => format!("{base}({})", if len < 0 { "max".into() } else { (len / 2).to_string() }),
                        "decimal" | "numeric" => format!("{base}({},{})", c[4].str(), c[5].str()),
                        "datetime2" | "datetimeoffset" | "time" if c[5].i64() != Some(7) => format!("{base}({})", c[5].str()),
                        _ => base,
                    };
                    let sys = c[11].opt().unwrap_or_default();
                    let mut kind = Engine::SqlServer.kind_of(&ty);
                    if kind == Kind::Other && !sys.is_empty() {
                        kind = Engine::SqlServer.kind_of(&sys);
                    }
                    t.columns.push(ColumnDef { name: c[1].str(), type_name: ty, kind, nullable: c[6].bool(), default: c[7].opt().map(strip), auto_increment: c[8].bool(), generated: c[9].opt().map(strip), comment: c[10].str(), values: vec![] });
                }
                for i in idx.remove(&id).unwrap_or_default() {
                    if i[3].bool() {
                        t.pk_name = i[1].str();
                        t.primary_key.push(i[5].str());
                        continue;
                    }
                    let name = i[1].str();
                    if t.indexes.last().map(|x| &x.name) != Some(&name) {
                        t.indexes.push(IndexDef { name, unique: i[2].bool(), method: i[4].str(), definition: i[6].opt(), constraint: i[7].bool(), ..Default::default() });
                    }
                    t.indexes.last_mut().unwrap().columns.push(i[5].str());
                }
                for i in &mut t.indexes {
                    if let Some(f) = i.definition.take() {
                        i.definition = Some(format!("CREATE {}INDEX {} ON {} ({}) WHERE {f}", if i.unique { "UNIQUE " } else { "" }, Engine::SqlServer.ident(&i.name), Engine::SqlServer.table(schema, &n), i.columns.iter().map(|c| Engine::SqlServer.ident(c)).collect::<Vec<_>>().join(", ")));
                    }
                }
                for f in fks.remove(&id).unwrap_or_default() {
                    let name = f[1].str();
                    if t.foreign_keys.last().map(|x| &x.name) != Some(&name) {
                        let rule = |s: String| if s == "NO ACTION" { String::new() } else { s };
                        t.foreign_keys.push(ForeignKey { name, ref_schema: f[3].str(), ref_table: f[4].str(), on_delete: rule(f[6].str()), on_update: rule(f[7].str()), ..Default::default() });
                    }
                    let x = t.foreign_keys.last_mut().unwrap();
                    x.columns.push(f[2].str());
                    x.ref_columns.push(f[5].str());
                }
                t.checks = chk.remove(&id).unwrap_or_default().into_iter().map(|r| CheckDef { name: r[1].str(), expr: strip(r[2].str()) }).collect();
                t.triggers = trg.remove(&id).unwrap_or_default().into_iter().map(|r| TriggerDef { name: r[1].str(), ddl: r[2].str() }).collect();
                t
            })
            .collect())
    }

    async fn source(&self, c: &mut dyn Conn, _db: &str, o: &DbObject) -> Result<String> {
        let e = Engine::SqlServer;
        let q = e.table(&o.schema, &o.name);
        let sql = match o.kind {
            ObjectKind::Synonym => return Ok(format!("CREATE SYNONYM {q} FOR {};", o.detail)),
            ObjectKind::Sequence => format!("SELECT CONCAT(N'CREATE SEQUENCE {} AS ', TYPE_NAME(user_type_id), N' START WITH ', CAST(start_value AS nvarchar(50)), N' INCREMENT BY ', CAST(increment AS nvarchar(50)), N';') FROM sys.sequences WHERE object_id = OBJECT_ID({})", q.replace('\'', "''"), lit(&format!("{}.{}", e.quote(&o.schema), e.quote(&o.name)))),
            ObjectKind::LinkedServer => return Ok(format!("EXEC sp_addlinkedserver @server = {}, @srvproduct = N'', @provider = N'MSOLEDBSQL', @datasrc = {};", lit(&o.name), lit(&o.detail))),
            _ => format!("SELECT OBJECT_DEFINITION(OBJECT_ID({}))", lit(&format!("{}.{}", e.quote(&o.schema), e.quote(&o.name)))),
        };
        c.rows(sql.into()).await?.first().and_then(|r| r[0].opt()).ok_or_else(|| Error::new(ErrKind::NotFound, format!("{q} ({})", tr("code absent ou chiffré", "source missing or encrypted"))))
    }

    async fn activity(&self, c: &mut dyn Conn) -> Result<Vec<ServerSession>> {
        let r = c.rows("SELECT s.session_id, s.login_name, COALESCE(DB_NAME(COALESCE(r.database_id, s.database_id)), N''), CONCAT(s.program_name, N' ', s.host_name), COALESCE(r.status, s.status), DATEDIFF(SECOND, COALESCE(r.start_time, s.last_request_end_time, s.login_time), SYSDATETIME()), CASE WHEN r.blocking_session_id > 0 THEN CAST(r.blocking_session_id AS nvarchar(20)) ELSE N'' END, COALESCE(r.wait_type, N''), COALESCE(t.text, t2.text, N'') FROM sys.dm_exec_sessions s LEFT JOIN sys.dm_exec_requests r ON r.session_id = s.session_id LEFT JOIN sys.dm_exec_connections k ON k.session_id = s.session_id AND k.parent_connection_id IS NULL OUTER APPLY sys.dm_exec_sql_text(r.sql_handle) t OUTER APPLY sys.dm_exec_sql_text(k.most_recent_sql_handle) t2 WHERE s.is_user_process = 1 AND s.session_id <> @@SPID ORDER BY CASE WHEN r.session_id IS NULL THEN 1 ELSE 0 END, 6 DESC".into()).await?;
        Ok(r.into_iter().map(super::pg::session_row).collect())
    }
    async fn kill(&self, c: &mut dyn Conn, id: &str) -> Result<()> {
        let id: u32 = id.parse()?;
        c.run(&format!("KILL {id}").into(), &mut |_| Ok(()), &CancellationToken::new()).await
    }
}

fn balanced(s: &str) -> bool {
    let mut d = 0;
    for t in lexer::lex(s, Engine::SqlServer) {
        match t.text(s) {
            "(" => d += 1,
            ")" => {
                d -= 1;
                if d < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    d == 0
}
