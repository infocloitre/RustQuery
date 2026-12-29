//! Pilote MongoDB (pilote officiel), version 4.4 et plus.

use super::*;
use crate::config::{Auth, TlsMode};
use crate::mongo_lang::{self, Op};
use bson::{doc, Bson, Document};
use futures::TryStreamExt;
use mongodb::options::{AuthMechanism, ClientOptions, Credential, ServerAddress, Socks5Proxy, Tls, TlsOptions};
use mongodb::Client;

pub struct Mongo {
    client: Client,
    cfg: Connection,
    _tunnel: Option<Tunnel>,
    _pem: Option<tempfile::NamedTempFile>,
}

pub struct MongoConn {
    pub client: Client,
    pub db: String,
    read_only: bool,
}

impl Mongo {
    pub async fn new(t: Target) -> Result<Self> {
        let c = &t.cfg;
        let mut pem = None;
        let mut o = if c.srv {
            ClientOptions::parse(format!("mongodb+srv://{}/", c.host)).await?
        } else {
            let hosts = c.host.split(',').map(|h| ServerAddress::parse(if h.contains(':') { h.trim().to_string() } else { format!("{}:{}", h.trim(), c.port) })).collect::<std::result::Result<Vec<_>, _>>()?;
            ClientOptions::builder().hosts(hosts).build()
        };
        if !c.srv && !c.host.contains(',') && c.replica_set.is_empty() {
            o.direct_connection = Some(true);
        }
        if !c.replica_set.is_empty() {
            o.repl_set_name = Some(c.replica_set.clone());
        }
        o.app_name = Some("RustQuery".into());
        o.server_selection_timeout = Some(std::time::Duration::from_secs(15));
        o.connect_timeout = Some(std::time::Duration::from_secs(10));
        let mech = match c.auth {
            Auth::Integrated => {
                #[cfg(any(windows, feature = "kerberos"))]
                {
                    Some(AuthMechanism::Gssapi)
                }
                #[cfg(not(any(windows, feature = "kerberos")))]
                return Err(Error::unsupported(tr("Kerberos pour MongoDB demande une version compilée avec l'option « kerberos ».", "Kerberos for MongoDB needs a build with the \"kerberos\" feature.")));
            }
            Auth::Ldap => Some(AuthMechanism::Plain),
            _ => None,
        };
        if c.auth == Auth::Ldap && matches!(c.tls.mode, TlsMode::Disable | TlsMode::Prefer) {
            return Err(Error::new(ErrKind::Tls, tr("LDAP envoie le mot de passe tel quel : choisissez un mode TLS obligatoire.", "LDAP sends the password as is: choose a mandatory TLS mode.")));
        }
        if c.auth != Auth::None && !c.user.is_empty() {
            let source = match c.auth {
                Auth::Ldap | Auth::Integrated => "$external".to_string(),
                _ if c.auth_source.is_empty() => "admin".into(),
                _ => c.auth_source.clone(),
            };
            let mut cr = Credential::builder().username(c.user.clone()).source(source).build();
            cr.password = (!t.secrets.password.is_empty()).then(|| t.secrets.password.clone());
            cr.mechanism = mech;
            o.credential = Some(cr);
        }
        if !matches!(c.tls.mode, TlsMode::Disable | TlsMode::Prefer) {
            let mut tls = TlsOptions::default();
            if c.tls.mode == TlsMode::Require {
                tls.allow_invalid_certificates = Some(true);
            }
            if !c.tls.ca.is_empty() {
                tls.ca_file_path = Some((&c.tls.ca).into());
            }
            if !c.tls.cert.is_empty() {
                if c.tls.key.is_empty() || c.tls.key == c.tls.cert {
                    tls.cert_key_file_path = Some((&c.tls.cert).into());
                } else {
                    // Le pilote attend certificat et clé dans un seul fichier.
                    use std::io::Write;
                    let mut f = tempfile::NamedTempFile::new()?;
                    f.write_all(&std::fs::read(&c.tls.cert)?)?;
                    f.write_all(b"\n")?;
                    f.write_all(&std::fs::read(&c.tls.key)?)?;
                    tls.cert_key_file_path = Some(f.path().into());
                    pem = Some(f);
                }
            }
            o.tls = Some(Tls::Enabled(tls));
        } else if c.srv && c.tls.mode == TlsMode::Disable {
            o.tls = Some(Tls::Disabled);
        }
        if let Some(t) = &t.tunnel {
            o.socks5_proxy = Some(Socks5Proxy::builder().host("127.0.0.1").port(t.port).build());
        }
        Ok(Mongo { client: Client::with_options(o)?, cfg: t.cfg, _tunnel: t.tunnel, _pem: pem })
    }

    fn db(&self, name: &str) -> mongodb::Database {
        self.client.database(if name.is_empty() { default_db(&self.cfg) } else { name })
    }

    async fn collections(&self, db: &str) -> Result<Vec<Document>> {
        Ok(self.db(db).run_cursor_command(doc! { "listCollections": 1, "nameOnly": false }).await?.try_collect().await?)
    }
}

fn default_db(c: &Connection) -> &str {
    if c.database.is_empty() {
        "test"
    } else {
        &c.database
    }
}

pub fn to_cell(d: Document) -> Cell {
    Cell::Json(Bson::Document(d).into_relaxed_extjson())
}

pub fn doc_column() -> Column {
    Column::new("", "document", Kind::Document)
}

impl MongoConn {
    async fn cursor(&self, db: &str, mut cmd: Document, sink: Sink<'_>, cancel: &CancellationToken) -> Result<()> {
        // L'étiquette permet de retrouver l'opération pour l'arrêter.
        let tag = format!("rustquery-{}", uuid::Uuid::new_v4());
        if !cmd.contains_key("listIndexes") && !cmd.contains_key("listCollections") {
            cmd.insert("comment", &tag);
        }
        let work = async {
            let mut c = self.client.database(db).run_cursor_command(cmd).await?;
            sink(Event::Columns(vec![doc_column()]))?;
            let mut batch = Vec::with_capacity(BATCH);
            while let Some(d) = c.try_next().await? {
                batch.push(vec![to_cell(d)]);
                if batch.len() >= BATCH {
                    sink(Event::Rows(std::mem::take(&mut batch)))?;
                }
            }
            if !batch.is_empty() {
                sink(Event::Rows(batch))?;
            }
            sink(Event::Done(None))
        };
        tokio::select! {
            r = work => r,
            _ = cancel.cancelled() => {
                self.kill_tag(&tag).await;
                Err(Error::cancelled())
            }
        }
    }

    async fn kill_tag(&self, tag: &str) {
        let admin = self.client.database("admin");
        let Ok(r) = admin.run_command(doc! { "currentOp": 1, "$or": [{ "command.comment": tag }, { "cursor.originatingCommand.comment": tag }] }).await else { return };
        for o in r.get_array("inprog").into_iter().flatten() {
            if let Some(id) = o.as_document().and_then(|d| d.get("opid")) {
                let _ = admin.run_command(doc! { "killOp": 1, "op": id.clone() }).await;
            }
        }
    }
}

#[async_trait::async_trait]
impl Conn for MongoConn {
    async fn run(&mut self, q: &Query, sink: Sink<'_>, cancel: &CancellationToken) -> Result<()> {
        // Paramètres nommés : le nom voyage dans `type_name`.
        let params = q.params.iter().map(|p| (p.type_name.clone(), match &p.value { Cell::Null => Bson::Null, v => mongo_lang::parse_value(&v.str()) })).collect();
        let op = mongo_lang::parse(&q.sql, &params)?;
        if self.read_only && mongo_lang::is_write(&op) {
            return Err(Error::new(ErrKind::ReadOnly, tr("Écriture bloquée", "Write blocked")));
        }
        let names = |v: Vec<String>, sink: Sink<'_>| -> Result<()> {
            sink(Event::Columns(vec![doc_column()]))?;
            sink(Event::Rows(v.into_iter().map(|n| vec![to_cell(doc! { "name": n })]).collect()))?;
            sink(Event::Done(None))
        };
        match op {
            Op::Use(db) => {
                self.db = db.clone();
                sink(Event::Message(format!("db = {db}")))?;
                sink(Event::Done(Some(0)))
            }
            Op::ShowDbs => names(self.client.list_database_names().await?, sink),
            Op::ShowCollections => {
                let mut v = self.client.database(&self.db).list_collection_names().await?;
                v.sort();
                names(v, sink)
            }
            Op::Cursor { db, cmd } => self.cursor(&db.unwrap_or(self.db.clone()), cmd, sink, cancel).await,
            Op::Distinct { cmd } => {
                let r = self.client.database(&self.db).run_command(cmd).await?;
                sink(Event::Columns(vec![doc_column()]))?;
                sink(Event::Rows(r.get_array("values").cloned().unwrap_or_default().into_iter().map(|v| vec![to_cell(doc! { "value": v })]).collect()))?;
                sink(Event::Done(None))
            }
            Op::Command { db, mut cmd } => {
                let tag = format!("rustquery-{}", uuid::Uuid::new_v4());
                if cmd.contains_key("explain") {
                    cmd.insert("comment", &tag);
                }
                let d = self.client.database(&db.unwrap_or(self.db.clone()));
                let r = tokio::select! {
                    r = d.run_command(cmd) => r?,
                    _ = cancel.cancelled() => {
                        self.kill_tag(&tag).await;
                        return Err(Error::cancelled());
                    }
                };
                sink(Event::Columns(vec![doc_column()]))?;
                sink(Event::Rows(vec![vec![to_cell(r)]]))?;
                sink(Event::Done(None))
            }
            Op::Write { mut cmd } => {
                let mut target = self.db.clone();
                if let Some(c) = cmd.get_str("renameCollection").ok().map(String::from) {
                    let to = cmd.get_str("to").unwrap_or("").to_string();
                    cmd = doc! { "renameCollection": format!("{}.{c}", self.db), "to": format!("{}.{to}", self.db) };
                    target = "admin".into();
                }
                let n = write(&self.client, &target, cmd).await?;
                sink(Event::Done(Some(n)))
            }
        }
    }
    async fn begin(&mut self) -> Result<()> {
        Ok(())
    }
    async fn commit(&mut self) -> Result<()> {
        Ok(())
    }
    async fn rollback(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Les erreurs d'écriture reviennent dans une réponse « ok » : on les remonte.
pub async fn write(client: &Client, db: &str, cmd: Document) -> Result<u64> {
    let update = cmd.contains_key("update");
    let r = client.database(db).run_command(cmd).await?;
    if let Some(e) = r.get_array("writeErrors").ok().and_then(|a| a.first()).and_then(|e| e.as_document()) {
        let mut m = e.get_str("errmsg").unwrap_or("").to_string();
        if let Ok(i) = e.get_document("errInfo") {
            m += &format!("\n{}", Bson::Document(i.clone()).into_relaxed_extjson());
        }
        let mut x = Error::new(ErrKind::Constraint, m);
        x.code = e.get("code").map(|c| c.to_string());
        return Err(x);
    }
    if let Ok(e) = r.get_document("writeConcernError") {
        return Err(Error::new(ErrKind::Other, e.get_str("errmsg").unwrap_or("").to_string()));
    }
    let n = |k: &str| r.get(k).and_then(|b| b.as_i32().map(|i| i as u64).or(b.as_i64().map(|i| i as u64)));
    Ok(n("n").filter(|_| update || r.contains_key("n")).unwrap_or(0))
}

/// Déduit les champs d'un échantillon de documents : MongoDB n'impose pas de schéma.
pub fn infer(docs: &[Document]) -> Vec<ColumnDef> {
    fn name(b: &Bson) -> &'static str {
        match b {
            Bson::Double(_) => "double",
            Bson::String(_) => "string",
            Bson::Array(_) => "array",
            Bson::Document(_) => "object",
            Bson::Boolean(_) => "bool",
            Bson::Null => "null",
            Bson::Int32(_) => "int",
            Bson::Int64(_) => "long",
            Bson::Decimal128(_) => "decimal",
            Bson::DateTime(_) => "date",
            Bson::ObjectId(_) => "objectId",
            Bson::Binary(_) => "binData",
            Bson::RegularExpression(_) => "regex",
            Bson::Timestamp(_) => "timestamp",
            _ => "other",
        }
    }
    fn walk(prefix: &str, d: &Document, depth: usize, out: &mut Vec<(String, Vec<&'static str>, usize)>) {
        for (k, v) in d {
            let p = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
            let t = name(v);
            match out.iter_mut().find(|x| x.0 == p) {
                Some(x) => {
                    x.2 += 1;
                    if !x.1.contains(&t) {
                        x.1.push(t);
                    }
                }
                None => out.push((p.clone(), vec![t], 1)),
            }
            if depth < 4 {
                match v {
                    Bson::Document(d) => walk(&p, d, depth + 1, out),
                    Bson::Array(a) => {
                        for x in a.iter().take(5).filter_map(|x| x.as_document()) {
                            walk(&p, x, depth + 1, out);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    let mut out = vec![];
    for d in docs {
        walk("", d, 0, &mut out);
    }
    out.into_iter()
        .map(|(n, t, seen)| {
            let real: Vec<_> = t.iter().filter(|t| **t != "null").copied().collect();
            ColumnDef { kind: Engine::Mongo.kind_of(real.first().unwrap_or(&"null")), type_name: if real.is_empty() { "null".into() } else { real.join(" | ") }, nullable: n != "_id" && (t.len() > real.len() || seen < docs.len()), name: n, ..Default::default() }
        })
        .collect()
}

const KINDS: &[ObjectKind] = &[ObjectKind::Collection, ObjectKind::View, ObjectKind::Bucket];

#[async_trait::async_trait]
impl Driver for Mongo {
    fn caps(&self) -> Caps {
        Caps { sql: false, schemas: false, transactions: false, server_read_only: false, foreign_keys: false, designer: false, debugger: false, kinds: KINDS, creatable: &[ObjectKind::Collection, ObjectKind::View] }
    }
    async fn connect(&self, db: &str, read_only: bool) -> Result<Box<dyn Conn>> {
        let db = if db.is_empty() { default_db(&self.cfg) } else { db };
        self.client.database(db).run_command(doc! { "ping": 1 }).await?;
        Ok(Box::new(MongoConn { client: self.client.clone(), db: db.into(), read_only }))
    }
    async fn version(&self, _: &mut dyn Conn) -> Result<String> {
        Ok(self.client.database("admin").run_command(doc! { "buildInfo": 1 }).await?.get_str("version").unwrap_or("").into())
    }
    async fn databases(&self, _: &mut dyn Conn) -> Result<Vec<String>> {
        let mut v = match self.client.list_database_names().await {
            Ok(v) => v,
            // Sans le droit listDatabases, il reste la base de la connexion.
            Err(_) if !self.cfg.database.is_empty() => vec![self.cfg.database.clone()],
            Err(e) => return Err(e.into()),
        };
        v.sort_by_key(|n| (matches!(n.as_str(), "admin" | "config" | "local"), n.clone()));
        Ok(v)
    }
    async fn schemas(&self, _: &mut dyn Conn) -> Result<Vec<String>> {
        Ok(vec![String::new()])
    }
    async fn objects(&self, _: &mut dyn Conn, db: &str, _: &str, kind: ObjectKind) -> Result<Vec<DbObject>> {
        let all = self.collections(db).await?;
        let mut v: Vec<DbObject> = all
            .iter()
            .filter_map(|c| {
                let n = c.get_str("name").ok()?;
                let view = c.get_str("type").ok() == Some("view");
                match kind {
                    ObjectKind::Collection if !view && !n.starts_with("system.") => Some(DbObject::new(kind, "", n)),
                    ObjectKind::View if view => Some(DbObject::new(kind, "", n)),
                    ObjectKind::Bucket => n.strip_suffix(".files").map(|b| DbObject::new(kind, "", b)),
                    _ => None,
                }
            })
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(v)
    }
    async fn tables(&self, _: &mut dyn Conn, db: &str, _: &str, name: Option<&str>) -> Result<Vec<TableDef>> {
        let mut out = vec![];
        for c in self.collections(db).await? {
            let n = c.get_str("name").unwrap_or("").to_string();
            if name.is_some_and(|x| x != n) || (name.is_none() && n.starts_with("system.")) {
                continue;
            }
            let view = c.get_str("type").ok() == Some("view");
            let d = self.db(db);
            let size = self.cfg.sample_size.clamp(1, 10_000) as i32;
            let docs: Vec<Document> = match d.collection::<Document>(&n).aggregate([doc! { "$sample": { "size": size } }]).await {
                Ok(c) => c.try_collect().await?,
                Err(_) => vec![],
            };
            let mut t = TableDef { name: n.clone(), view, columns: infer(&docs), primary_key: vec!["_id".into()], ..Default::default() };
            if !view {
                if let Ok(c) = d.run_cursor_command(doc! { "listIndexes": &n }).await {
                    for i in c.try_collect::<Vec<Document>>().await? {
                        let keys = i.get_document("key").cloned().unwrap_or_default();
                        t.indexes.push(IndexDef { name: i.get_str("name").unwrap_or("").into(), columns: keys.keys().cloned().collect(), unique: i.get_bool("unique").unwrap_or(i.get_str("name").ok() == Some("_id_")), method: Bson::Document(keys).into_relaxed_extjson().to_string(), ..Default::default() });
                    }
                }
            }
            if let Ok(o) = c.get_document("options") {
                if let Some(v) = o.get("validator") {
                    t.checks.push(CheckDef { name: "validator".into(), expr: v.clone().into_relaxed_extjson().to_string() });
                }
            }
            out.push(t);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }
    async fn source(&self, _: &mut dyn Conn, db: &str, o: &DbObject) -> Result<String> {
        let c = self.collections(db).await?.into_iter().find(|c| c.get_str("name").ok() == Some(&o.name)).ok_or_else(|| Error::new(ErrKind::NotFound, o.name.clone()))?;
        let opts = c.get_document("options").cloned().unwrap_or_default();
        let js = |b: Bson| serde_json::to_string_pretty(&b.into_relaxed_extjson()).unwrap_or_default();
        let name = serde_json::Value::String(o.name.clone());
        if c.get_str("type").ok() == Some("view") {
            return Ok(format!("db.createView({name}, {}, {})", serde_json::Value::String(opts.get_str("viewOn").unwrap_or("").into()), js(opts.get("pipeline").cloned().unwrap_or(Bson::Array(vec![])))));
        }
        let mut s = if opts.is_empty() { format!("db.createCollection({name})") } else { format!("db.createCollection({name}, {})", js(Bson::Document(opts))) };
        if let Ok(c) = self.db(db).run_cursor_command(doc! { "listIndexes": &o.name }).await {
            for mut i in c.try_collect::<Vec<Document>>().await? {
                if i.get_str("name").ok() == Some("_id_") {
                    continue;
                }
                let k = i.remove("key").unwrap_or(Bson::Null);
                i.remove("v");
                s += &format!(";\ndb[{name}].createIndex({}, {})", k.into_relaxed_extjson(), Bson::Document(i).into_relaxed_extjson());
            }
        }
        Ok(s)
    }
    async fn activity(&self, _: &mut dyn Conn) -> Result<Vec<ServerSession>> {
        let r = self.client.database("admin").run_command(doc! { "currentOp": 1, "$all": true }).await?;
        Ok(r.get_array("inprog")
            .into_iter()
            .flatten()
            .filter_map(|o| o.as_document())
            .filter(|o| o.contains_key("client"))
            .map(|o| {
                let s = |k: &str| o.get(k).map(|b| match b { Bson::String(s) => s.clone(), b => b.clone().into_relaxed_extjson().to_string() }).unwrap_or_default();
                let user = o.get_array("effectiveUsers").ok().and_then(|a| a.first()).and_then(|u| u.as_document()).and_then(|u| u.get_str("user").ok()).unwrap_or("");
                ServerSession {
                    id: s("opid"),
                    user: user.into(),
                    database: s("ns"),
                    client: format!("{} {}", s("appName"), s("client")),
                    state: if o.get_bool("active").unwrap_or(false) { s("op") } else { "idle".into() },
                    seconds: o.get("secs_running").and_then(|b| b.as_i64().or(b.as_i32().map(|i| i as i64))),
                    blocked_by: String::new(),
                    wait: if o.get_bool("waitingForLock").unwrap_or(false) { tr("attend un verrou", "waiting for lock").into() } else { String::new() },
                    query: o.get_document("command").map(|d| Bson::Document(d.clone()).into_relaxed_extjson().to_string()).unwrap_or_default(),
                }
            })
            .collect())
    }
    async fn kill(&self, _: &mut dyn Conn, id: &str) -> Result<()> {
        let op = id.parse::<i64>().map(Bson::Int64).unwrap_or(Bson::String(id.into()));
        self.client.database("admin").run_command(doc! { "killOp": 1, "op": op }).await?;
        Ok(())
    }
}
