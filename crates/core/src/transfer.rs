//! Copie de tables, aussi entre moteurs différents (OUT-05).

use crate::driver::Event;
use crate::import::Report;
use crate::*;
use std::sync::Arc;

/// Équivalent d'un type dans un autre moteur ; `true` si la conversion peut perdre de la précision.
pub fn map_type(from: Engine, to: Engine, c: &ColumnDef) -> (String, bool) {
    if from == to {
        return (c.type_name.clone(), false);
    }
    let t = c.type_name.to_ascii_lowercase();
    let args = t.split_once('(').and_then(|x| x.1.split_once(')')).map(|x| x.0.to_string()).unwrap_or_default();
    let len: Option<u32> = args.split(',').next().and_then(|s| s.trim().parse().ok());
    let base = t.split(['(', ' ']).next().unwrap_or("");
    let big = matches!(base, "bigint" | "int8" | "bigserial" | "long") || (base == "int" && t.contains("unsigned"));
    let pick = |pg: &str, my: &str, ms: &str| match to {
        Engine::Postgres => pg.to_string(),
        Engine::MySql => my.to_string(),
        Engine::SqlServer => ms.to_string(),
        Engine::Mongo => match c.kind {
            Kind::Int => "long",
            Kind::Float => "double",
            Kind::Decimal => "decimal",
            Kind::Bool => "bool",
            Kind::Date | Kind::DateTime => "date",
            Kind::Binary => "binData",
            Kind::Json | Kind::Document => "object",
            Kind::Array => "array",
            _ => "string",
        }
        .to_string(),
    };
    let short = |l: Option<u32>| match l {
        Some(l) if l <= 4000 => pick(&format!("varchar({l})"), &format!("varchar({l})"), &format!("nvarchar({l})")),
        _ => pick("text", "longtext", "nvarchar(max)"),
    };
    match c.kind {
        Kind::Int if t.contains("unsigned") && base == "bigint" => (pick("numeric(20,0)", "bigint unsigned", "decimal(20,0)"), false),
        Kind::Int if big => (pick("bigint", "bigint", "bigint"), false),
        Kind::Int if matches!(base, "smallint" | "tinyint" | "int2" | "smallserial") => (pick("smallint", "smallint", "smallint"), false),
        Kind::Int => (pick("integer", "int", "int"), false),
        Kind::Float if matches!(base, "real" | "float4") || (base == "float" && from == Engine::MySql) => (pick("real", "float", "real"), false),
        Kind::Float => (pick("double precision", "double", "float"), false),
        Kind::Decimal if base == "money" => (pick("numeric(19,4)", "decimal(19,4)", "decimal(19,4)"), false),
        Kind::Decimal if args.is_empty() => (pick("numeric", "decimal(38,10)", "decimal(38,10)"), to != Engine::Postgres && to != Engine::Mongo),
        Kind::Decimal => {
            let (p, s) = args.split_once(',').map_or((args.trim(), "0"), |x| (x.0.trim(), x.1.trim()));
            let p: u32 = p.parse().unwrap_or(38);
            let lossy = to == Engine::SqlServer && p > 38;
            (pick(&format!("numeric({p},{s})"), &format!("decimal({},{s})", p.min(65)), &format!("decimal({},{s})", p.min(38))), lossy)
        }
        Kind::Bool => (pick("boolean", "tinyint(1)", "bit"), false),
        Kind::Text if len.is_some() || matches!(base, "char" | "character" | "nchar" | "bpchar") => (short(len.or(Some(1))), false),
        Kind::Text => (short(None), false),
        Kind::Enum => match to {
            Engine::MySql if !c.values.is_empty() => (format!("enum({})", c.values.iter().map(|v| to.string(v)).collect::<Vec<_>>().join(",")), false),
            _ => (short(Some(255)), false),
        },
        Kind::Date => (pick("date", "date", "date"), false),
        Kind::Time => (pick("time", "time(6)", "time"), false),
        Kind::DateTime => {
            let zoned = t.contains("with time zone") || matches!(base, "timestamptz" | "datetimeoffset");
            (pick(if zoned { "timestamptz" } else { "timestamp" }, "datetime(6)", if zoned { "datetimeoffset" } else { "datetime2" }), zoned && to == Engine::MySql)
        }
        Kind::Json | Kind::Document => (pick("jsonb", "json", "nvarchar(max)"), false),
        Kind::Array => (pick("jsonb", "json", "nvarchar(max)"), false),
        Kind::Xml => (pick("xml", "longtext", "xml"), false),
        Kind::Binary => (pick("bytea", "longblob", "varbinary(max)"), false),
        Kind::Uuid => (pick("uuid", "char(36)", "uniqueidentifier"), false),
        Kind::ObjectId => (pick("varchar(24)", "varchar(24)", "nvarchar(24)"), false),
        Kind::Bit | Kind::Other => (short(None), c.kind == Kind::Other),
    }
}

/// Valeur par défaut comprise partout, ou rien.
fn map_default(from: Engine, to: Engine, kind: Kind, d: &str) -> Option<String> {
    if from == to {
        return Some(d.into());
    }
    let mut s = d.trim();
    while s.starts_with('(') && s.ends_with(')') && s.len() > 1 {
        s = s[1..s.len() - 1].trim();
    }
    let s = s.split("::").next().unwrap_or(s).trim();
    let low = s.to_ascii_lowercase();
    if kind.temporal() && ["now()", "current_timestamp", "getdate()", "sysdatetime()", "current_date", "localtimestamp"].iter().any(|x| low.starts_with(x)) {
        return Some(match (to, kind) {
            (Engine::MySql, Kind::DateTime) => "CURRENT_TIMESTAMP(6)".into(),
            (Engine::MySql, _) => return None,
            (Engine::Postgres, Kind::Date) => "CURRENT_DATE".into(),
            _ => "CURRENT_TIMESTAMP".into(),
        });
    }
    if kind == Kind::Bool {
        let v = matches!(low.trim_matches('\''), "1" | "true" | "t" | "b'1'");
        return Some(match to { Engine::Postgres => v.to_string(), _ => (v as u8).to_string() });
    }
    if s.parse::<f64>().is_ok() {
        return Some(s.into());
    }
    let s = s.strip_prefix('N').filter(|r| r.starts_with('\'')).unwrap_or(s);
    // MySQL refuse une valeur par défaut simple sur un texte long.
    (s.len() > 1 && s.starts_with('\'') && s.ends_with('\'')).then(|| s.to_string())
}

/// Adapte une table à un autre moteur. Rend aussi ce qui n'a pas pu être repris.
pub fn map_table(from: Engine, to: Engine, t: &TableDef, schema: &str) -> (TableDef, Vec<String>) {
    let mut notes = vec![];
    let mut n = t.clone();
    n.schema = schema.into();
    n.foreign_keys.iter_mut().for_each(|f| if f.ref_schema == t.schema || f.ref_schema.is_empty() || !to.has_schemas() { f.ref_schema = schema.into() });
    if from == to {
        return (n, notes);
    }
    if from == Engine::Mongo {
        // Seuls les champs de premier niveau deviennent des colonnes.
        n.columns.retain(|c| !c.name.contains('.'));
        n.checks.clear();
        n.indexes.retain(|i| i.name != "_id_" && i.columns.iter().all(|c| !c.contains('.')));
        for c in &mut n.columns {
            if c.type_name.contains(" | ") {
                notes.push(format!("{}.{} : {}", t.name, c.name, tr("types mélangés, convertis en texte", "mixed types, converted to text")));
                c.kind = Kind::Text;
                c.type_name = "string".into();
            }
        }
    }
    let keyed: Vec<String> = n.primary_key.iter().chain(n.indexes.iter().flat_map(|i| &i.columns)).chain(n.foreign_keys.iter().flat_map(|f| &f.columns)).cloned().collect();
    for c in &mut n.columns {
        let (mut ty, lossy) = map_type(from, to, c);
        if lossy {
            notes.push(format!("{}.{} : {} → {ty}, {}", t.name, c.name, c.type_name, tr("précision réduite", "reduced precision")));
        }
        // Un texte sans limite ne s'indexe pas.
        if keyed.contains(&c.name) && matches!(ty.as_str(), "longtext" | "nvarchar(max)") {
            ty = if to == Engine::MySql { "varchar(255)".into() } else { "nvarchar(255)".into() };
        }
        if let Some(g) = c.generated.take() {
            notes.push(format!("{}.{} : {} ({g})", t.name, c.name, tr("colonne calculée copiée comme valeur", "computed column copied as a value")));
        }
        c.kind = to.kind_of(&ty);
        if let Some(d) = c.default.take().filter(|_| !c.auto_increment) {
            c.default = map_default(from, to, c.kind, &d).filter(|_| ty != "longtext" && ty != "json");
            if c.default.is_none() {
                notes.push(format!("{}.{} : {} {d}", t.name, c.name, tr("valeur par défaut non reprise :", "default not kept:")));
            }
        }
        c.type_name = ty;
    }
    n.pk_name.clear();
    n.indexes.retain(|i| {
        let ok = i.definition.is_none() && i.columns.iter().all(|c| t.column(c).is_some()) && (from != Engine::Mongo || !i.method.contains('"') || !i.method.contains("text"));
        if !ok {
            notes.push(format!("{} {} : {}", t.name, i.name, tr("index propre au moteur, non repris", "engine-specific index, not kept")));
        }
        ok
    });
    n.indexes.iter_mut().for_each(|i| i.method = String::new());
    // Des colonnes nulles multiples passent dans un index unique ailleurs que dans SQL Server.
    if !n.checks.is_empty() {
        notes.push(format!("{} : {}", t.name, tr("contraintes CHECK non reprises", "CHECK constraints not kept")));
        n.checks.clear();
    }
    if !n.triggers.is_empty() {
        notes.push(format!("{} : {}", t.name, tr("déclencheurs non repris", "triggers not kept")));
        n.triggers.clear();
    }
    (n, notes)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub create: bool,
    /// Remplace les tables de même nom.
    pub drop: bool,
    pub empty: bool,
    pub data: bool,
}
impl Default for Options {
    fn default() -> Self {
        Options { create: true, drop: false, empty: false, data: true }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub table: String,
    pub done: usize,
    pub total: usize,
    pub rows: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Outcome {
    /// Table, lignes copiées, erreurs.
    pub tables: Vec<(String, Report)>,
    pub notes: Vec<String>,
}

/// Lit une table et livre ses lignes dans l'ordre des colonnes demandées.
pub(crate) async fn stream(s: &Session, t: &TableRef, cols: &[String], order: &[String], cancel: &CancellationToken, tx: tokio::sync::mpsc::Sender<Vec<Row>>) -> Result<()> {
    let e = s.engine();
    let q = if e == Engine::Mongo {
        let sort = if order.is_empty() { String::new() } else { format!(".sort({{ {} }})", order.iter().map(|o| format!("{}: 1", serde_json::Value::String(o.clone()))).collect::<Vec<_>>().join(", ")) };
        format!("db.getCollection({}).find({{}}){sort}", serde_json::Value::String(t.name.clone()))
    } else {
        let o = if order.is_empty() { String::new() } else { format!(" ORDER BY {}", order.iter().map(|c| e.ident(c)).collect::<Vec<_>>().join(", ")) };
        format!("SELECT {} FROM {}{o}", cols.iter().map(|c| e.ident(c)).collect::<Vec<_>>().join(", "), e.full(t))
    };
    let mut c = s.connect(&t.db).await?;
    // La lecture va par paquets ; la file attend si l'écriture est plus lente.
    let (raw_tx, mut raw_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<Row>>();
    let gate = Arc::new(tokio::sync::Semaphore::new(16));
    let stop = cancel.child_token();
    let cols: Vec<String> = cols.to_vec();
    let mongo = e == Engine::Mongo;
    let (g2, s2) = (gate.clone(), stop.clone());
    let forward = async move {
        while let Some(rows) = raw_rx.recv().await {
            let rows = if mongo {
                rows.into_iter()
                    .map(|mut r| match r.pop() {
                        Some(Cell::Json(serde_json::Value::Object(mut o))) => cols.iter().map(|c| o.remove(c).map_or(Cell::Null, json_cell)).collect(),
                        _ => vec![],
                    })
                    .collect()
            } else {
                rows
            };
            if tx.send(rows).await.is_err() {
                s2.cancel();
                return;
            }
            g2.add_permits(1);
        }
    };
    let q: Query = q.into();
    let read = async move {
        let r = c
            .run(&q, &mut |ev| {
                if let Event::Rows(r) = ev {
                    // Attente bloquante mais courte : ce fil ne sert que la copie.
                    while gate.available_permits() == 0 {
                        if stop.is_cancelled() {
                            return Err(Error::cancelled());
                        }
                        tokio::task::block_in_place(|| std::thread::sleep(std::time::Duration::from_millis(2)));
                    }
                    if let Ok(p) = gate.try_acquire() {
                        p.forget();
                    }
                    let _ = raw_tx.send(r);
                }
                Ok(())
            }, &stop)
            .await;
        drop(raw_tx);
        r
    };
    tokio::join!(read, forward).0
}

fn json_cell(v: serde_json::Value) -> Cell {
    match &v {
        serde_json::Value::Object(_) | serde_json::Value::Array(_) => Cell::Json(v),
        _ => Cell::from_json(&v),
    }
}

/// Une valeur MongoDB typée devient un texte simple pour un moteur SQL.
pub(crate) fn plain(from: Engine, to: Engine, c: &ColumnDef, v: Cell) -> Cell {
    match v {
        Cell::Json(j) if to != Engine::Mongo => {
            if value::json_kind(&j) == Kind::Binary {
                use base64::Engine as _;
                if let Some(b) = j["$binary"]["base64"].as_str().and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok()) {
                    return Cell::Bytes(b);
                }
            }
            Cell::text(value::json_display(&j))
        }
        // Tableau PostgreSQL `{a,b}` vers du JSON.
        Cell::Text(s) if from == Engine::Postgres && to != from && s.starts_with('{') && matches!(c.kind, Kind::Json | Kind::Text | Kind::Array) && c.type_name != "text" => pg_array(&s).map_or(Cell::Text(s), |v| Cell::text(v.to_string())),
        v => v,
    }
}

/// Lit `{a,"b c",NULL,{1,2}}`.
pub(crate) fn pg_array(s: &str) -> Option<serde_json::Value> {
    fn go(it: &mut std::iter::Peekable<std::str::Chars>) -> Option<serde_json::Value> {
        use serde_json::Value as V;
        if it.next()? != '{' {
            return None;
        }
        let mut v = vec![];
        loop {
            match *it.peek()? {
                '}' => {
                    it.next();
                    return Some(V::Array(v));
                }
                ',' => drop(it.next()),
                '{' => v.push(go(it)?),
                '"' => {
                    it.next();
                    let mut s = String::new();
                    loop {
                        match it.next()? {
                            '\\' => s.push(it.next()?),
                            '"' => break,
                            c => s.push(c),
                        }
                    }
                    v.push(V::String(s));
                }
                _ => {
                    let mut s = String::new();
                    while !matches!(it.peek()?, ',' | '}') {
                        s.push(it.next()?);
                    }
                    v.push(if s == "NULL" { V::Null } else { serde_json::from_str(&s).ok().filter(|x: &V| x.is_number()).unwrap_or(V::String(s)) });
                }
            }
        }
    }
    let mut it = s.chars().peekable();
    let v = go(&mut it)?;
    it.next().is_none().then_some(v)
}

pub async fn run(src: &Session, sdb: &str, dst: &Session, ddb: &str, dschema: &str, tables: &[TableDef], o: &Options, progress: &(dyn Fn(&Progress) + Send + Sync), cancel: &CancellationToken) -> Result<Outcome> {
    dst.writable()?;
    let (from, to) = (src.engine(), dst.engine());
    let mut out = Outcome::default();
    let mut defs = vec![];
    for t in tables {
        let (d, n) = map_table(from, to, t, dschema);
        out.notes.extend(n);
        defs.push(d);
    }
    let mut c = dst.connect(ddb).await?;
    let exists: Vec<String> = dst.driver.objects(&mut *c, ddb, dschema, if to == Engine::Mongo { ObjectKind::Collection } else { ObjectKind::Table }).await?.into_iter().map(|o| o.name).collect();
    let mut after = vec![];
    if o.create {
        if o.drop {
            // Les clés étrangères entre tables remplacées partent d'abord.
            let old = dst.driver.tables(&mut *c, ddb, dschema, None).await?;
            for t in old.iter().filter(|_| to.is_sql()) {
                for f in t.foreign_keys.iter().filter(|f| defs.iter().any(|d| d.name == f.ref_table)) {
                    c.exec(format!("ALTER TABLE {} DROP {} {}", to.table(dschema, &t.name), if to == Engine::MySql { "FOREIGN KEY" } else { "CONSTRAINT" }, to.ident(&f.name)).into()).await?;
                }
            }
            for d in defs.iter().filter(|d| exists.contains(&d.name)) {
                c.exec(design::drop_object(to, &DbObject::new(ObjectKind::Table, dschema, &d.name)).into()).await?;
            }
        }
        let new: Vec<TableDef> = defs.iter().filter(|d| o.drop || !exists.contains(&d.name)).cloned().collect();
        for d in &new {
            if to == Engine::Mongo {
                c.exec(design::create_table(to, d).remove(0).into()).await?;
                if !d.primary_key.is_empty() && d.primary_key != ["_id"] {
                    after.push(format!("db.getCollection({}).createIndex({{ {} }}, {{ unique: true }})", serde_json::Value::String(d.name.clone()), d.primary_key.iter().map(|k| format!("{}: 1", serde_json::Value::String(k.clone()))).collect::<Vec<_>>().join(", ")));
                }
                continue;
            }
            // Clés étrangères et déclencheurs après les données.
            for q in design::create_table(to, &TableDef { foreign_keys: vec![], triggers: vec![], ..d.clone() }) {
                c.exec(q.into()).await.map_err(|e| Error { message: format!("{} : {}", d.name, e.message), ..e })?;
            }
            let all = design::create_table(to, d);
            let base = design::create_table(to, &TableDef { foreign_keys: vec![], triggers: vec![], ..d.clone() }).len();
            // Une clé vers une table absente de la copie ne peut pas être créée.
            let missing = d.foreign_keys.iter().any(|f| f.ref_schema == dschema && !defs.iter().any(|x| x.name == f.ref_table) && !exists.contains(&f.ref_table));
            if missing {
                out.notes.push(format!("{} : {}", d.name, tr("clé étrangère vers une table non copiée, laissée de côté", "foreign key to a table that is not copied, skipped")));
            }
            after.extend(all.into_iter().skip(base).filter(|q| !missing || !q.contains("FOREIGN KEY")));
        }
    }
    if o.empty && !o.drop {
        for d in defs.iter().rev().filter(|d| exists.contains(&d.name)) {
            c.exec(if to == Engine::Mongo { design::empty_table(to, dschema, &d.name) } else { format!("DELETE FROM {}", to.table(dschema, &d.name)) }.into()).await?;
        }
    }
    if o.data {
        for (i, (s, d)) in tables.iter().zip(&defs).enumerate() {
            let real = if to == Engine::Mongo { d.clone() } else { dst.driver.tables(&mut *c, ddb, dschema, Some(&d.name)).await?.into_iter().next().unwrap_or(d.clone()) };
            let cols: Vec<&ColumnDef> = real.columns.iter().filter(|c| c.generated.is_none() && d.column(&c.name).is_some()).collect();
            let names: Vec<String> = cols.iter().map(|c| s.column(&c.name).map_or(c.name.clone(), |x| x.name.clone())).collect();
            let mut rep = Report::default();
            progress(&Progress { table: d.name.clone(), done: i, total: tables.len(), rows: 0 });
            if !cols.is_empty() {
                let name = if to == Engine::Mongo { d.name.clone() } else { to.table(dschema, &d.name) };
                let forced = to == Engine::SqlServer && cols.iter().any(|c| c.auto_increment);
                if forced {
                    c.exec(format!("SET IDENTITY_INSERT {name} ON").into()).await?;
                }
                let (tx, mut rx) = tokio::sync::mpsc::channel(8);
                let tref = TableRef::new(sdb, &s.schema, &s.name);
                let read = stream(src, &tref, &names, &[], cancel, tx);
                let size = if to == Engine::Mongo { 500 } else { import::batch_size(to, cols.len()) };
                let write = async {
                    let mut batch: Vec<(u64, Row)> = vec![];
                    while let Some(rows) = rx.recv().await {
                        for r in rows {
                            rep.read += 1;
                            batch.push((rep.read, r.into_iter().zip(&cols).map(|(v, c)| plain(from, to, c, v)).collect()));
                            if batch.len() >= size {
                                import::write_batch(&mut *c, to, &name, &cols, &batch, &mut rep).await?;
                                batch.clear();
                                progress(&Progress { table: d.name.clone(), done: i, total: tables.len(), rows: rep.written });
                            }
                        }
                    }
                    import::write_batch(&mut *c, to, &name, &cols, &batch, &mut rep).await
                };
                // Un échec d'écriture ferme la file, ce qui arrête la lecture.
                let (r, w) = tokio::join!(read, async { let r = write.await; r });
                w?;
                r?;
                if forced {
                    c.exec(format!("SET IDENTITY_INSERT {name} OFF").into()).await?;
                }
                if to == Engine::Postgres {
                    import::sync_sequences(&mut *c, &real, &name, &cols).await?;
                }
            }
            out.tables.push((d.name.clone(), rep));
        }
    }
    for q in after {
        if let Err(x) = c.exec(q.clone().into()).await {
            out.notes.push(format!("{q} : {}", x.message));
        }
    }
    dst.refresh(ddb);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn types() {
        let c = |e: Engine, t: &str| ColumnDef { name: "a".into(), type_name: t.into(), kind: e.kind_of(t), ..Default::default() };
        let m = |f: Engine, t: &str, to: Engine| map_type(f, to, &c(f, t)).0;
        use Engine::*;
        assert_eq!(m(Postgres, "character varying(80)", SqlServer), "nvarchar(80)");
        assert_eq!(m(Postgres, "timestamp with time zone", MySql), "datetime(6)");
        assert_eq!(m(MySql, "tinyint(1)", Postgres), "boolean");
        assert_eq!(m(MySql, "bigint unsigned", Postgres), "numeric(20,0)");
        assert_eq!(m(SqlServer, "nvarchar(max)", MySql), "longtext");
        assert_eq!(m(SqlServer, "decimal(10,2)", Postgres), "numeric(10,2)");
        assert_eq!(m(Postgres, "text[]", MySql), "json");
        assert_eq!(map_default(Postgres, SqlServer, Kind::Text, "'x'::character varying"), Some("'x'".into()));
        assert_eq!(map_default(SqlServer, Postgres, Kind::Int, "((0))"), Some("0".into()));
        assert_eq!(pg_array("{a,\"b,c\",NULL,{1,2}}").unwrap().to_string(), "[\"a\",\"b,c\",null,[1,2]]");
    }
}
