//! Sauvegarde et restauration avec les outils de chaque moteur (OUT-08).
//! Le mot de passe passe par l'environnement ou l'entrée standard, jamais par la ligne de commande.

use crate::config::{Auth, TlsMode};
use crate::driver::Target;
use crate::*;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// pg_dump, mysqldump, BACKUP DATABASE ou mongodump.
    #[default]
    Native,
    /// Script écrit par RustQuery, sans outil externe.
    Script,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Options {
    pub method: Method,
    /// Dossier des outils ; vide : recherchés.
    pub tools: String,
    pub structure_only: bool,
    /// Restauration : supprime d'abord ce qui existe.
    pub clean: bool,
}

type Log<'a> = &'a (dyn Fn(&str) + Send + Sync);

pub fn tool_name(e: Engine, restore: bool) -> &'static str {
    match (e, restore) {
        (Engine::Postgres, false) => "pg_dump",
        (Engine::Postgres, true) => "pg_restore",
        (Engine::MySql, false) => "mysqldump",
        (Engine::MySql, true) => "mysql",
        (Engine::Mongo, false) => "mongodump",
        (Engine::Mongo, true) => "mongorestore",
        (Engine::SqlServer, _) => "",
    }
}

/// Extension proposée pour le fichier.
pub fn extension(e: Engine, m: Method) -> &'static str {
    match (e, m) {
        (Engine::Mongo, Method::Script) => "js",
        (_, Method::Script) | (Engine::MySql, _) => "sql",
        (Engine::Postgres, _) => "dump",
        (Engine::SqlServer, _) => "bak",
        (Engine::Mongo, _) => "archive.gz",
    }
}

/// Cherche un outil : dossier choisi, PATH, puis dossiers d'installation habituels de Windows.
pub fn find_tool(name: &str, dir: &str) -> Option<PathBuf> {
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    let mut dirs: Vec<PathBuf> = vec![];
    if !dir.is_empty() {
        dirs.push(dir.into());
    }
    dirs.extend(std::env::var_os("PATH").iter().flat_map(std::env::split_paths));
    for root in ["ProgramFiles", "ProgramFiles(x86)"].iter().filter_map(std::env::var_os) {
        for vendor in ["PostgreSQL", "MySQL", "MongoDB", "MongoDB/Tools"] {
            let mut v: Vec<PathBuf> = std::fs::read_dir(Path::new(&root).join(vendor)).into_iter().flatten().flatten().map(|d| d.path().join("bin")).collect();
            // La version la plus récente d'abord.
            v.sort();
            v.reverse();
            dirs.extend(v);
        }
    }
    dirs.into_iter().map(|d| d.join(&file)).find(|p| p.is_file())
}

fn need_tool(name: &str, dir: &str) -> Result<PathBuf> {
    find_tool(name, dir).ok_or_else(|| Error::new(ErrKind::NotFound, format!("{name} : {}", tr("outil introuvable. Installez les outils du moteur, indiquez leur dossier dans les réglages, ou choisissez la sauvegarde par script.", "tool not found. Install the engine tools, set their folder in the settings, or choose the script backup."))))
}

/// Adresse à joindre, au travers du tunnel s'il y en a un.
fn address(t: &Target) -> (String, u16) {
    match &t.tunnel {
        Some(x) if t.cfg.engine != Engine::Mongo => ("127.0.0.1".into(), x.port),
        _ => (t.cfg.host.clone(), t.cfg.port),
    }
}

fn pg_env(cmd: &mut tokio::process::Command, t: &Target) {
    let c = &t.cfg;
    let mode = match c.tls.mode {
        TlsMode::Disable => "disable",
        TlsMode::Prefer => "prefer",
        TlsMode::Require => "require",
        TlsMode::VerifyCa => "verify-ca",
        // Au travers du tunnel, le nom du certificat ne peut plus correspondre.
        TlsMode::VerifyFull if t.tunnel.is_some() => "verify-ca",
        TlsMode::VerifyFull => "verify-full",
    };
    cmd.env("PGPASSWORD", &t.secrets.password).env("PGSSLMODE", mode).env("PGAPPNAME", "RustQuery");
    for (k, v) in [("PGSSLROOTCERT", &c.tls.ca), ("PGSSLCERT", &c.tls.cert), ("PGSSLKEY", &c.tls.key)] {
        if !v.is_empty() {
            cmd.env(k, v);
        }
    }
}

fn my_args(cmd: &mut tokio::process::Command, t: &Target) {
    let (h, p) = address(t);
    let c = &t.cfg;
    cmd.env("MYSQL_PWD", &t.secrets.password).args(["--protocol=TCP", &format!("--host={h}"), &format!("--port={p}"), &format!("--user={}", c.user), "--default-character-set=utf8mb4"]);
    if c.tls.mode != TlsMode::Prefer {
        cmd.arg(format!("--ssl-mode={}", match c.tls.mode { TlsMode::Disable => "DISABLED", TlsMode::VerifyCa => "VERIFY_CA", TlsMode::VerifyFull => "VERIFY_IDENTITY", _ => "REQUIRED" }));
    }
    for (k, v) in [("ca", &c.tls.ca), ("cert", &c.tls.cert), ("key", &c.tls.key)] {
        if !v.is_empty() {
            cmd.arg(format!("--ssl-{k}={v}"));
        }
    }
}

fn mongo_args(cmd: &mut tokio::process::Command, t: &Target) -> Result<Option<String>> {
    let c = &t.cfg;
    if t.tunnel.is_some() {
        return Err(Error::unsupported(tr("mongodump ne passe pas par le tunnel SSH de RustQuery : utilisez la sauvegarde par script.", "mongodump cannot use RustQuery's SSH tunnel: use the script backup.")));
    }
    if c.srv {
        cmd.arg(format!("--uri=mongodb+srv://{}/", c.host));
    } else if !c.replica_set.is_empty() {
        cmd.arg(format!("--host={}/{}:{}", c.replica_set, c.host, c.port));
    } else {
        cmd.args([format!("--host={}", c.host), format!("--port={}", c.port)]);
    }
    if !matches!(c.tls.mode, TlsMode::Disable | TlsMode::Prefer) {
        cmd.arg("--ssl");
        if c.tls.mode == TlsMode::Require {
            // Comme la connexion de l'application : chiffrée, sans contrôle du certificat.
            cmd.arg("--tlsInsecure");
        }
        if !c.tls.ca.is_empty() {
            cmd.arg(format!("--sslCAFile={}", c.tls.ca));
        }
    }
    if c.auth == Auth::None || c.user.is_empty() {
        return Ok(None);
    }
    cmd.arg(format!("--username={}", c.user)).arg(format!("--authenticationDatabase={}", if matches!(c.auth, Auth::Ldap | Auth::Integrated) { "$external" } else if c.auth_source.is_empty() { "admin" } else { &c.auth_source }));
    if c.auth == Auth::Integrated {
        // Le ticket de la session suffit : aucun mot de passe à donner.
        cmd.arg("--authenticationMechanism=GSSAPI");
        return Ok(None);
    }
    if c.auth == Auth::Ldap {
        cmd.arg("--authenticationMechanism=PLAIN");
    }
    // Sans --password, l'outil lit le mot de passe sur l'entrée standard.
    Ok(Some(t.secrets.password.clone()))
}

/// Lance un outil et suit ses messages.
async fn launch(mut cmd: tokio::process::Command, stdin: Option<String>, log: Log<'_>, cancel: &CancellationToken) -> Result<()> {
    #[cfg(windows)]
    cmd.creation_flags(crate::NO_CONSOLE);
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut p = cmd.spawn()?;
    if let Some(s) = stdin {
        let mut i = p.stdin.take().unwrap();
        i.write_all(format!("{s}\n").as_bytes()).await?;
    }
    let mut err = tokio::io::BufReader::new(p.stderr.take().unwrap()).lines();
    let mut out = tokio::io::BufReader::new(p.stdout.take().unwrap()).lines();
    let mut tail: Vec<String> = vec![];
    let follow = async {
        let (mut a, mut b) = (true, true);
        while a || b {
            let l = tokio::select! {
                l = err.next_line(), if a => match l? { Some(l) => l, None => { a = false; continue } },
                l = out.next_line(), if b => match l? { Some(l) => l, None => { b = false; continue } },
            };
            log(&l);
            tail.push(l);
            if tail.len() > 20 {
                tail.remove(0);
            }
        }
        Ok::<_, std::io::Error>(p.wait().await?)
    };
    let st = tokio::select! {
        r = follow => r?,
        _ = cancel.cancelled() => return Err(Error::cancelled()),
    };
    if !st.success() {
        return Err(Error::new(ErrKind::Io, tail.join("\n")));
    }
    Ok(())
}

pub async fn backup(cfg: &Connection, secrets: &Secrets, db: &str, path: &str, o: &Options, log: Log<'_>, cancel: &CancellationToken) -> Result<()> {
    let e = cfg.engine;
    if o.method == Method::Script {
        let s = Session::open(cfg.clone(), secrets.clone()).await?;
        return dump_script(&s, db, Path::new(path), !o.structure_only, log, cancel).await;
    }
    if e == Engine::SqlServer {
        let s = Session::open(Connection { read_only: false, ..cfg.clone() }, secrets.clone()).await?;
        let mut c = s.connect("master").await?;
        let q = format!("BACKUP DATABASE {} TO DISK = {} WITH INIT, COPY_ONLY, CHECKSUM, STATS = 10", e.quote(db), e.string(path));
        return c.run(&q.into(), &mut |ev| { if let driver::Event::Message(m) = ev { log(&m) } Ok(()) }, cancel).await;
    }
    let tool = need_tool(tool_name(e, false), &o.tools)?;
    let t = Target::open(cfg.clone(), secrets.clone()).await?;
    let mut cmd = tokio::process::Command::new(tool);
    let mut stdin = None;
    // On écrit à côté, puis on renomme : une sauvegarde interrompue n'écrase pas la précédente.
    let part = format!("{path}.part");
    match e {
        Engine::Postgres => {
            let (h, p) = address(&t);
            pg_env(&mut cmd, &t);
            cmd.args(["--host", &h, "--port", &p.to_string(), "--username", &cfg.user, "--no-password", "--format=custom", "--verbose", "--file", &part]);
            if o.structure_only {
                cmd.arg("--schema-only");
            }
            cmd.args(["--dbname", db]);
        }
        Engine::MySql => {
            my_args(&mut cmd, &t);
            cmd.args(["--single-transaction", "--routines", "--triggers", "--events", "--hex-blob", "--verbose", &format!("--result-file={part}")]);
            if o.structure_only {
                cmd.arg("--no-data");
            }
            cmd.arg(db);
        }
        _ => {
            stdin = mongo_args(&mut cmd, &t)?;
            cmd.args([format!("--db={db}"), format!("--archive={part}"), "--gzip".into()]);
        }
    }
    match launch(cmd, stdin, log, cancel).await {
        Ok(()) => Ok(std::fs::rename(&part, path)?),
        Err(x) => {
            let _ = std::fs::remove_file(&part);
            Err(x)
        }
    }
}

/// Restaure dans la base `db`, créée au besoin.
pub async fn restore(cfg: &Connection, secrets: &Secrets, db: &str, path: &str, o: &Options, log: Log<'_>, cancel: &CancellationToken) -> Result<()> {
    let e = cfg.engine;
    let s = Session::open(cfg.clone(), secrets.clone()).await?;
    s.writable()?;
    if e == Engine::SqlServer && !path.ends_with(".sql") {
        return restore_mssql(&s, db, path, log, cancel).await;
    }
    if e.is_sql() && !s.databases().await?.iter().any(|d| d == db) {
        s.connect("").await?.exec(format!("CREATE DATABASE {}", e.quote(db)).into()).await?;
        log(&format!("CREATE DATABASE {db}"));
    }
    // Texte SQL (le nôtre, mysqldump, pg_dump en clair) ou script mongosh.
    if path.ends_with(".sql") || path.ends_with(".js") {
        let last = std::sync::atomic::AtomicU64::new(0);
        let r = script::run(&s, db, Path::new(path), &Default::default(), &|r| {
            let pc = r.bytes * 100 / r.size.max(1);
            if last.swap(pc, std::sync::atomic::Ordering::Relaxed) != pc {
                log(&format!("{pc} %"));
            }
        }, cancel)
        .await?;
        log(&format!("{} {}", r.done, tr("instructions exécutées", "statements run")));
        return Ok(());
    }
    let tool = need_tool(tool_name(e, true), &o.tools)?;
    let t = Target::open(cfg.clone(), secrets.clone()).await?;
    let mut cmd = tokio::process::Command::new(tool);
    let mut stdin = None;
    match e {
        Engine::Postgres => {
            let (h, p) = address(&t);
            pg_env(&mut cmd, &t);
            cmd.args(["--host", &h, "--port", &p.to_string(), "--username", &cfg.user, "--no-password", "--verbose", "--no-owner", "--exit-on-error", "--dbname", db]);
            if o.clean {
                cmd.args(["--clean", "--if-exists"]);
            }
            cmd.arg(path);
        }
        _ => {
            stdin = mongo_args(&mut cmd, &t)?;
            cmd.args([format!("--archive={path}"), "--gzip".into(), "--nsFrom=$db$.$coll$".into(), format!("--nsTo={db}.$coll$")]);
            if o.clean {
                cmd.arg("--drop");
            }
        }
    }
    launch(cmd, stdin, log, cancel).await
}

async fn restore_mssql(s: &Session, db: &str, path: &str, log: Log<'_>, cancel: &CancellationToken) -> Result<()> {
    let e = Engine::SqlServer;
    let mut c = s.connect("master").await?;
    let (cols, files) = c.table(format!("RESTORE FILELISTONLY FROM DISK = {}", e.string(path)).into()).await?;
    let col = |n: &str| cols.iter().position(|c| c.name.eq_ignore_ascii_case(n)).unwrap_or(0);
    let dirs = c.rows("SELECT CAST(SERVERPROPERTY('InstanceDefaultDataPath') AS nvarchar(400)), CAST(SERVERPROPERTY('InstanceDefaultLogPath') AS nvarchar(400))".into()).await?;
    let mut mv = String::new();
    for (i, f) in files.iter().enumerate() {
        let is_log = f[col("Type")].str() == "L";
        let dir = dirs[0][is_log as usize].str();
        mv += &format!(", MOVE {} TO {}", e.string(&f[col("LogicalName")].str()), e.string(&format!("{dir}{db}{}.{}", if i == 0 { String::new() } else { format!("_{i}") }, if is_log { "ldf" } else if i == 0 { "mdf" } else { "ndf" })));
    }
    let exists = !c.rows(format!("SELECT 1 FROM sys.databases WHERE name = {}", e.string(db)).into()).await?.is_empty();
    if exists {
        c.exec(format!("ALTER DATABASE {} SET SINGLE_USER WITH ROLLBACK IMMEDIATE", e.quote(db)).into()).await?;
    }
    let r = c.run(&format!("RESTORE DATABASE {} FROM DISK = {} WITH REPLACE, STATS = 10{mv}", e.quote(db), e.string(path)).into(), &mut |ev| { if let driver::Event::Message(m) = ev { log(&m) } Ok(()) }, cancel).await;
    if exists {
        // Une restauration réussie remet elle-même la base en accès partagé.
        let _ = c.exec(format!("ALTER DATABASE {} SET MULTI_USER", e.quote(db)).into()).await;
    }
    r
}

/// Sauvegarde logique écrite par RustQuery : structure, données, puis code.
pub async fn dump_script(s: &Session, db: &str, path: &Path, data: bool, log: Log<'_>, cancel: &CancellationToken) -> Result<()> {
    let e = s.engine();
    let part = path.with_extension("part");
    let mut f = std::io::BufWriter::new(std::fs::File::create(&part)?);
    let sep = if e == Engine::SqlServer { "\nGO\n" } else { ";\n" };
    writeln!(f, "{} RustQuery · {} {} · {db} · {}", if e == Engine::Mongo { "//" } else { "--" }, e.label(), s.version, store::now())?;
    let schemas = if e.has_schemas() { s.schemas(db).await?.to_vec() } else { vec![String::new()] };
    let mut snaps = vec![];
    for sc in &schemas {
        let name = if e.has_schemas() { sc.as_str() } else { e.default_schema() };
        snaps.push(sync::snapshot(s, db, name).await?);
        if e.has_schemas() && sc != e.default_schema() {
            write!(f, "{}{sep}", if e == Engine::Postgres { format!("CREATE SCHEMA IF NOT EXISTS {}", e.quote(sc)) } else { format!("IF SCHEMA_ID({}) IS NULL EXEC('CREATE SCHEMA {}')", e.string(sc), e.quote(sc).replace('\'', "''")) })?;
        }
    }
    let put = |f: &mut std::io::BufWriter<std::fs::File>, q: &str| -> std::io::Result<()> {
        let q = q.trim_end().trim_end_matches(';');
        if e == Engine::MySql && q.contains(';') { writeln!(f, "DELIMITER $$\n{q}$$\nDELIMITER ;") } else { write!(f, "{q}{sep}") }
    };
    let all: Vec<&TableDef> = snaps.iter().flat_map(|s| &s.tables).collect();
    for sn in &snaps {
        for (_, c) in sn.code.iter().filter(|c| c.0.kind == ObjectKind::Sequence) {
            put(&mut f, c)?;
        }
    }
    for t in &all {
        if e == Engine::Mongo {
            let mut c = s.connect(db).await?;
            put(&mut f, &s.driver.source(&mut *c, db, &DbObject::new(ObjectKind::Collection, "", &t.name)).await?)?;
        } else {
            for q in design::create_table(e, &TableDef { foreign_keys: vec![], triggers: vec![], ..(*t).clone() }) {
                put(&mut f, &q)?;
            }
        }
    }
    if data {
        for t in &all {
            log(&t.name);
            let name = if e == Engine::Mongo { t.name.clone() } else { e.table(&t.schema, &t.name) };
            let cols: Vec<&ColumnDef> = if e == Engine::Mongo { vec![] } else { t.columns.iter().filter(|c| c.generated.is_none() && !(e == Engine::SqlServer && matches!(c.type_name.as_str(), "timestamp" | "rowversion"))).collect() };
            let names: Vec<String> = cols.iter().map(|c| c.name.clone()).collect();
            let forced = e == Engine::SqlServer && cols.iter().any(|c| c.auto_increment);
            let list = cols.iter().map(|c| e.ident(&c.name)).collect::<Vec<_>>().join(", ");
            let mut n = 0u64;
            let mut c = s.connect(db).await?;
            let q = if e == Engine::Mongo { format!("db.getCollection({}).find({{}})", serde_json::Value::String(name.clone())) } else { format!("SELECT {} FROM {name}", names.iter().map(|c| e.ident(c)).collect::<Vec<_>>().join(", ")) };
            c.run(&q.into(), &mut |ev| {
                let driver::Event::Rows(rows) = ev else { return Ok(()) };
                for p in rows.chunks(100) {
                    if e == Engine::Mongo {
                        let docs: Vec<String> = p.iter().filter_map(|r| if let Some(Cell::Json(v)) = r.first() { bson::Bson::try_from(v.clone()).ok() } else { None }).map(|b| builder::shell(&b)).collect();
                        write!(f, "db.getCollection({}).insertMany([\n{}\n]);\n", serde_json::Value::String(name.clone()), docs.join(",\n"))?;
                    } else {
                        let v: Vec<String> = p.iter().map(|r| format!("({})", r.iter().zip(&cols).map(|(v, c)| e.literal(v, c.kind)).collect::<Vec<_>>().join(", "))).collect();
                        // IDENTITY_INSERT ne tient que dans son propre lot.
                        let (a, b) = if forced { (format!("SET IDENTITY_INSERT {name} ON;\n"), format!(";\nSET IDENTITY_INSERT {name} OFF")) } else { Default::default() };
                        write!(f, "{a}INSERT INTO {name} ({list}) VALUES\n{}{b}{sep}", v.join(",\n"))?;
                    }
                }
                n += rows.len() as u64;
                Ok(())
            }, cancel).await?;
            log(&format!("{} : {n} {}", t.name, tr("lignes", "rows")));
            if e == Engine::Postgres {
                for k in t.columns.iter().filter(|k| k.auto_increment) {
                    let id = e.ident(&k.name);
                    put(&mut f, &format!("SELECT setval(pg_get_serial_sequence({}, {}), coalesce(max({id}), 0) + 1, false) FROM {name}", e.string(&name), e.string(&k.name)))?;
                }
            }
        }
    }
    if e.is_sql() {
        let owned: Vec<TableDef> = all.iter().map(|t| (*t).clone()).collect();
        let base: usize = owned.iter().map(|t| design::create_table(e, &TableDef { foreign_keys: vec![], triggers: vec![], ..t.clone() }).len()).sum();
        // Les fonctions précèdent les déclencheurs qui les appellent.
        for k in [ObjectKind::Function, ObjectKind::View, ObjectKind::MatView, ObjectKind::Procedure, ObjectKind::Synonym] {
            for sn in &snaps {
                for (_, c) in sn.code.iter().filter(|c| c.0.kind == k) {
                    put(&mut f, c)?;
                }
            }
        }
        for q in design::create_tables(e, &owned).into_iter().skip(base) {
            put(&mut f, &q)?;
        }
        for sn in &snaps {
            for (_, c) in sn.code.iter().filter(|c| matches!(c.0.kind, ObjectKind::Trigger | ObjectKind::Event)) {
                put(&mut f, c)?;
            }
        }
    } else {
        for (_, c) in &snaps[0].code {
            put(&mut f, c)?;
        }
    }
    f.flush()?;
    drop(f);
    Ok(std::fs::rename(&part, path)?)
}
