//! Grille de données : lecture paginée, filtres et modifications (DON-01 à DON-10).
//! Les valeurs saisies partent toujours en paramètres (SEC-04).

use crate::builder::Op;
use crate::driver::SqlBuf;
use crate::*;

#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    pub column: String,
    pub op: Op,
    pub values: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct View {
    pub table: TableRef,
    pub filters: Vec<Filter>,
    /// Condition libre, écrite par l'utilisateur dans le dialecte du moteur.
    pub condition: String,
    pub sort: Vec<(String, bool)>,
    pub limit: u64,
    pub offset: u64,
}

/// Lit une saisie de filtre : `>5`, `<>x`, `a..b`, `=x`, `null`, `!null`, `x*`, `*x`, `a|b`, ou un texte à chercher.
pub fn parse_filter(column: &str, text: &str, kind: Kind) -> Option<Filter> {
    let t = text.trim();
    let f = |op: Op, v: Vec<&str>| Some(Filter { column: column.into(), op, values: v.into_iter().map(|s| s.trim().to_string()).collect() });
    if t.is_empty() {
        return None;
    }
    match t.to_ascii_lowercase().as_str() {
        "null" => return f(Op::Null, vec![]),
        "!null" | "not null" => return f(Op::NotNull, vec![]),
        _ => {}
    }
    for (p, op) in [("<>", Op::Ne), ("!=", Op::Ne), (">=", Op::Ge), ("<=", Op::Le), (">", Op::Gt), ("<", Op::Lt), ("=", Op::Eq)] {
        if let Some(r) = t.strip_prefix(p) {
            return f(op, vec![r]);
        }
    }
    if let Some((a, b)) = t.split_once("..").filter(|(a, b)| !a.is_empty() && !b.is_empty()) {
        return f(Op::Between, vec![a, b]);
    }
    if t.contains('|') {
        return f(Op::In, t.split('|').filter(|s| !s.trim().is_empty()).collect());
    }
    if let Some(r) = t.strip_prefix('!') {
        return f(if matches!(kind, Kind::Text | Kind::Other) { Op::NotContains } else { Op::Ne }, vec![r]);
    }
    match (t.strip_prefix('*'), t.strip_suffix('*')) {
        (Some(r), None) => return f(Op::Ends, vec![r]),
        (None, Some(r)) => return f(Op::Starts, vec![r]),
        _ => {}
    }
    let exact = kind.numeric() || matches!(kind, Kind::Bool | Kind::Uuid | Kind::ObjectId | Kind::Bit);
    f(if exact { Op::Eq } else { Op::Contains }, vec![t.trim_matches('*')])
}

fn like(v: &str) -> String {
    v.replace('!', "!!").replace('%', "!%").replace('_', "!_")
}

fn bind(b: &mut SqlBuf, c: Option<&ColumnDef>, v: &str) {
    let (k, t) = c.map(|c| (c.kind, c.type_name.as_str())).unwrap_or_default();
    b.bind(Cell::text(v), k, t);
}

fn as_text(e: Engine, c: &str, kind: Kind) -> String {
    match e {
        Engine::Postgres => format!("{c}::text"),
        Engine::MySql if kind != Kind::Text => format!("CAST({c} AS CHAR)"),
        Engine::SqlServer if kind != Kind::Text => format!("CAST({c} AS nvarchar(max))"),
        _ => c.to_string(),
    }
}

fn condition(b: &mut SqlBuf, def: &TableDef, f: &Filter) {
    let e = b.engine;
    let d = def.column(&f.column);
    let c = e.ident(&f.column);
    let kind = d.map(|d| d.kind).unwrap_or_default();
    let v = |i: usize| f.values.get(i).map(|s| s.as_str()).unwrap_or("");
    match f.op {
        Op::Null => drop(b.push(format!("{c} IS NULL"))),
        Op::NotNull => drop(b.push(format!("{c} IS NOT NULL"))),
        Op::Contains | Op::NotContains | Op::Starts | Op::Ends => {
            let p = match f.op {
                Op::Starts => format!("{}%", like(v(0))),
                Op::Ends => format!("%{}", like(v(0))),
                _ => format!("%{}%", like(v(0))),
            };
            let neg = if f.op == Op::NotContains { "NOT " } else { "" };
            b.push(format!("{} {neg}{} ", as_text(e, &c, kind), if e == Engine::Postgres { "ILIKE" } else { "LIKE" }));
            b.bind(Cell::text(p), Kind::Text, "");
            b.push(" ESCAPE '!'");
        }
        Op::Between => {
            b.push(format!("{c} BETWEEN "));
            bind(b, d, v(0));
            b.push(" AND ");
            bind(b, d, v(1));
        }
        Op::In | Op::NotIn => {
            b.push(format!("{c} {}IN (", if f.op == Op::NotIn { "NOT " } else { "" }));
            for (i, x) in f.values.iter().enumerate() {
                if i > 0 {
                    b.push(", ");
                }
                bind(b, d, x);
            }
            b.push(")");
        }
        op => {
            b.push(format!("{c} {} ", match op { Op::Ne => "<>", Op::Lt => "<", Op::Le => "<=", Op::Gt => ">", Op::Ge => ">=", _ => "=" }));
            bind(b, d, v(0));
        }
    }
}

fn mongo_filter(def: &TableDef, v: &View) -> Result<String> {
    use crate::builder::{js, mongo_value};
    let mut parts = vec![];
    for f in &v.filters {
        let ty = def.column(&f.column).map(|c| c.type_name.clone()).unwrap_or_default();
        let val = |i: usize| mongo_value(&ty, f.values.get(i).map(|s| s.as_str()).unwrap_or(""));
        let list = || f.values.iter().map(|x| mongo_value(&ty, x)).collect::<Vec<_>>().join(", ");
        let rx = |a: &str, b: &str| js(&serde_json::json!({ "$regex": format!("{a}{}{b}", regex::escape(&f.values[0])), "$options": "i" }));
        let k = serde_json::Value::String(f.column.clone());
        // Une valeur saisie devient une valeur BSON, jamais du code.
        let safe = |s: String| if matches!(mongo_lang::parse_value(&s), bson::Bson::String(_)) && !s.starts_with('"') { serde_json::Value::String(s).to_string() } else { s };
        let list = || if f.values.is_empty() { String::new() } else { list() };
        let c = match f.op {
            Op::Null => "null".into(),
            Op::NotNull => "{$ne: null}".into(),
            Op::Contains => rx("", ""),
            Op::NotContains => format!("{{$not: {}}}", rx("", "")),
            Op::Starts => rx("^", ""),
            Op::Ends => rx("", "$"),
            Op::Between => format!("{{$gte: {}, $lte: {}}}", safe(val(0)), safe(val(1))),
            Op::In => format!("{{$in: [{}]}}", list()),
            Op::NotIn => format!("{{$nin: [{}]}}", list()),
            Op::Eq => format!("{{$eq: {}}}", safe(val(0))),
            Op::Ne => format!("{{$ne: {}}}", safe(val(0))),
            Op::Lt => format!("{{$lt: {}}}", safe(val(0))),
            Op::Le => format!("{{$lte: {}}}", safe(val(0))),
            Op::Gt => format!("{{$gt: {}}}", safe(val(0))),
            Op::Ge => format!("{{$gte: {}}}", safe(val(0))),
        };
        parts.push(format!("{{{k}: {c}}}"));
    }
    if !v.condition.trim().is_empty() {
        mongo_lang::parse_document(&v.condition)?;
        parts.push(v.condition.trim().to_string());
    }
    Ok(match parts.len() {
        0 => "{}".into(),
        1 => parts.remove(0),
        _ => format!("{{$and: [{}]}}", parts.join(", ")),
    })
}

fn coll(name: &str) -> String {
    format!("db.getCollection({})", serde_json::Value::String(name.into()))
}

fn where_clause(b: &mut SqlBuf, def: &TableDef, v: &View) -> Result<()> {
    let e = b.engine;
    if v.condition.contains(';') && lexer::significant(&v.condition, e).iter().any(|t| t.text(&v.condition) == ";") {
        return Err(Error::invalid(tr("La condition ne peut pas contenir « ; »", "The condition cannot contain \";\"")));
    }
    let mut first = true;
    let mut sep = |b: &mut SqlBuf| {
        b.push(if std::mem::take(&mut first) { " WHERE " } else { " AND " });
    };
    for f in &v.filters {
        sep(b);
        condition(b, def, f);
    }
    if !v.condition.trim().is_empty() {
        sep(b);
        b.push(format!("({}\n)", v.condition.trim()));
    }
    Ok(())
}

/// Requête d'une page. Le tri finit par la clé pour que les pages soient stables.
pub fn select(e: Engine, def: &TableDef, v: &View) -> Result<Query> {
    if e == Engine::Mongo {
        let mut s = format!("{}.find({})", coll(&v.table.name), mongo_filter(def, v)?);
        if !v.sort.is_empty() {
            let m: serde_json::Map<_, _> = v.sort.iter().map(|(c, d)| (c.clone(), if *d { -1 } else { 1 }.into())).collect();
            s += &format!(".sort({})", serde_json::Value::from(m));
        }
        if v.offset > 0 {
            s += &format!(".skip({})", v.offset);
        }
        return Ok(format!("{s}.limit({})", v.limit).into());
    }
    let mut b = SqlBuf::new(e);
    b.push(format!("SELECT * FROM {}", e.full(&v.table)));
    where_clause(&mut b, def, v)?;
    let mut order: Vec<String> = v.sort.iter().map(|(c, d)| format!("{}{}", e.ident(c), if *d { " DESC" } else { "" })).collect();
    for k in def.row_key().unwrap_or_default() {
        if !v.sort.iter().any(|s| s.0 == k) {
            order.push(e.ident(&k));
        }
    }
    let ordered = !order.is_empty();
    if ordered {
        b.push(format!(" ORDER BY {}", order.join(", ")));
    }
    // Sans limite : export de toutes les lignes filtrées.
    if v.limit > 0 {
        b.sql = e.paginate(&b.sql, v.limit, v.offset, ordered);
    }
    Ok(b.query())
}

pub fn count(e: Engine, def: &TableDef, v: &View) -> Result<Query> {
    if e == Engine::Mongo {
        return Ok(format!("{}.countDocuments({})", coll(&v.table.name), mongo_filter(def, v)?).into());
    }
    let mut b = SqlBuf::new(e);
    b.push(format!("SELECT COUNT(*) FROM {}", e.full(&v.table)));
    where_clause(&mut b, def, v)?;
    Ok(b.query())
}

/// Nombre de lignes, tiré du premier résultat de [`count`].
pub fn count_value(rows: &[Row]) -> u64 {
    match rows.first().and_then(|r| r.first()) {
        Some(Cell::Json(v)) => v.get("count").and_then(|n| n.as_u64()).unwrap_or(0),
        Some(c) => c.i64().unwrap_or(0) as u64,
        None => 0,
    }
}

/// Valeur modifiée : « par défaut » n'est ni NULL, ni une chaîne vide (DON-04).
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Val {
    #[default]
    Default,
    Set(Cell),
}

/// Modifications en attente dans la grille (DON-02).
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Insert { values: Vec<(String, Val)> },
    /// `old` : ligne telle que lue, dans l'ordre des colonnes données à [`statements`].
    Update { old: Row, set: Vec<(String, Val)> },
    Delete { old: Row },
}

/// Instruction prête, avec sa version lisible pour l'aperçu.
#[derive(Clone, Debug)]
pub struct Stmt {
    pub query: Query,
    pub preview: String,
}

/// Transforme une saisie en cellule selon la colonne.
pub fn parse_input(e: Engine, c: &ColumnDef, text: &str) -> Cell {
    if e == Engine::Mongo {
        let b = match c.kind {
            Kind::Text => bson::Bson::String(text.into()),
            _ => mongo_lang::parse_value(&builder::mongo_value(&c.type_name, text)),
        };
        return Cell::Json(b.into_relaxed_extjson());
    }
    match c.kind {
        Kind::Int => text.trim().parse().map(Cell::Int).unwrap_or_else(|_| Cell::text(text)),
        Kind::Bool => match text.trim().to_lowercase().as_str() {
            "true" | "t" | "1" | "vrai" | "oui" | "yes" => Cell::Bool(true),
            "false" | "f" | "0" | "faux" | "non" | "no" => Cell::Bool(false),
            _ => Cell::text(text),
        },
        Kind::Binary => {
            let h = text.trim();
            match h.strip_prefix("0x").or(h.strip_prefix("\\x")).and_then(|h| hex::decode(h.replace([' ', '\n'], "")).ok()) {
                Some(b) => Cell::Bytes(b),
                None => Cell::Bytes(text.as_bytes().to_vec()),
            }
        }
        _ => Cell::text(text),
    }
}

/// Une valeur lue peut être comparée sans risque de faux écart (arrondi, type sans égalité).
fn comparable(e: Engine, c: &ColumnDef) -> bool {
    let long = |t: &str| t.contains("max") || t.contains("text") || t == "ntext";
    match c.kind {
        Kind::Int | Kind::Bool | Kind::Decimal | Kind::Uuid | Kind::Enum | Kind::Date => true,
        Kind::Text => !(e == Engine::SqlServer && long(&c.type_name)),
        _ => false,
    }
}

fn bind_cell(b: &mut SqlBuf, lit: &mut String, c: &ColumnDef, v: &Cell) {
    lit.push_str(&b.engine.literal(v, c.kind));
    b.bind(v.clone(), c.kind, &c.type_name);
}

/// Traduit les modifications en instructions paramétrées.
pub fn statements(e: Engine, def: &TableDef, t: &TableRef, columns: &[Column], changes: &[Change]) -> Result<Vec<Stmt>> {
    let Some(key) = def.row_key() else { return Err(Error::new(ErrKind::ReadOnly, read_only_reason(def).unwrap_or_default())) };
    if e == Engine::Mongo {
        return changes.iter().map(|c| mongo_stmt(t, columns, c)).collect();
    }
    let name = e.full(t);
    let unknown = |c: &str| Error::new(ErrKind::NotFound, c.to_string());
    let get = |c: &str| def.column(c).ok_or_else(|| unknown(c));
    let old_value = |old: &Row, c: &str| columns.iter().position(|x| x.name.eq_ignore_ascii_case(c)).and_then(|i| old.get(i)).cloned().ok_or_else(|| unknown(c));
    let mut out = vec![];
    for ch in changes {
        let mut b = SqlBuf::new(e);
        let mut p = String::new();
        let both = |b: &mut SqlBuf, p: &mut String, s: &str| {
            b.push(s);
            p.push_str(s);
        };
        let filter = |b: &mut SqlBuf, p: &mut String, old: &Row, extra: &[(String, Val)]| -> Result<()> {
            let mut names: Vec<&str> = key.iter().map(|s| s.as_str()).collect();
            for (c, _) in extra {
                if !names.contains(&c.as_str()) && comparable(e, get(c)?) {
                    names.push(c);
                }
            }
            for (i, c) in names.iter().enumerate() {
                let v = old_value(old, c)?;
                let s = format!("{}{}", if i == 0 { " WHERE " } else { " AND " }, e.ident(c));
                b.push(&s);
                p.push_str(&s);
                if v.is_null() {
                    b.push(" IS NULL");
                    p.push_str(" IS NULL");
                } else {
                    b.push(" = ");
                    p.push_str(" = ");
                    bind_cell(b, p, get(c)?, &v);
                }
            }
            Ok(())
        };
        match ch {
            Change::Insert { values } => {
                let set: Vec<(&ColumnDef, &Cell)> = values.iter().filter_map(|(c, v)| if let Val::Set(v) = v { Some((c, v)) } else { None }).map(|(c, v)| Ok((get(c)?, v))).collect::<Result<_>>()?;
                if set.is_empty() {
                    both(&mut b, &mut p, &format!("INSERT INTO {name} {}", if e == Engine::MySql { "() VALUES ()" } else { "DEFAULT VALUES" }));
                } else {
                    let forced = e == Engine::SqlServer && set.iter().any(|(c, _)| c.auto_increment);
                    if forced {
                        both(&mut b, &mut p, &format!("SET IDENTITY_INSERT {name} ON; "));
                    }
                    both(&mut b, &mut p, &format!("INSERT INTO {name} ({}) VALUES (", set.iter().map(|(c, _)| e.ident(&c.name)).collect::<Vec<_>>().join(", ")));
                    for (i, (c, v)) in set.iter().enumerate() {
                        if i > 0 {
                            both(&mut b, &mut p, ", ");
                        }
                        bind_cell(&mut b, &mut p, c, v);
                    }
                    both(&mut b, &mut p, ")");
                    if forced {
                        both(&mut b, &mut p, &format!("; SET IDENTITY_INSERT {name} OFF"));
                    }
                }
            }
            Change::Update { old, set } => {
                if set.is_empty() {
                    continue;
                }
                both(&mut b, &mut p, &format!("UPDATE {name} SET "));
                for (i, (c, v)) in set.iter().enumerate() {
                    let d = get(c)?;
                    both(&mut b, &mut p, &format!("{}{} = ", if i > 0 { ", " } else { "" }, e.ident(c)));
                    match v {
                        Val::Default => both(&mut b, &mut p, "DEFAULT"),
                        Val::Set(v) => bind_cell(&mut b, &mut p, d, v),
                    }
                }
                filter(&mut b, &mut p, old, set)?;
            }
            Change::Delete { old } => {
                both(&mut b, &mut p, &format!("DELETE FROM {name}"));
                filter(&mut b, &mut p, old, &[])?;
            }
        }
        out.push(Stmt { query: b.query(), preview: p + ";" });
    }
    Ok(out)
}

/// Document entier d'une ligne MongoDB : la première cellule porte alors le document.
fn mongo_stmt(t: &TableRef, columns: &[Column], ch: &Change) -> Result<Stmt> {
    let c = coll(&t.name);
    let shell = |v: &Cell| -> String {
        match v {
            Cell::Null => "null".into(),
            Cell::Json(j) => bson::Bson::try_from(j.clone()).map(|b| builder::shell(&b)).unwrap_or_else(|_| j.to_string()),
            Cell::Text(s) => serde_json::Value::String(s.clone()).to_string(),
            v => v.str(),
        }
    };
    let id = |old: &Row| columns.iter().position(|x| x.name == "_id").and_then(|i| old.get(i)).map(&shell).ok_or_else(|| Error::invalid("_id"));
    let obj = |v: Vec<(&String, String)>| format!("{{ {} }}", v.iter().map(|(k, v)| format!("{}: {v}", serde_json::Value::String(k.to_string()))).collect::<Vec<_>>().join(", "));
    let s = match ch {
        Change::Insert { values } => format!("{c}.insertOne({})", obj(values.iter().filter_map(|(k, v)| if let Val::Set(v) = v { Some((k, shell(v))) } else { None }).collect())),
        Change::Update { old, set } => {
            let sets: Vec<_> = set.iter().filter_map(|(k, v)| if let Val::Set(v) = v { Some((k, shell(v))) } else { None }).collect();
            // « Par défaut » : MongoDB n'en a pas, le champ est retiré du document.
            let unsets: Vec<_> = set.iter().filter(|(_, v)| *v == Val::Default).map(|(k, _)| (k, "\"\"".to_string())).collect();
            let mut u = vec![];
            if !sets.is_empty() {
                u.push(format!("$set: {}", obj(sets)));
            }
            if !unsets.is_empty() {
                u.push(format!("$unset: {}", obj(unsets)));
            }
            format!("{c}.updateOne({{ _id: {} }}, {{ {} }})", id(old)?, u.join(", "))
        }
        Change::Delete { old } => format!("{c}.deleteOne({{ _id: {} }})", id(old)?),
    };
    Ok(Stmt { query: s.clone().into(), preview: s })
}

/// Remplacement d'un document MongoDB entier depuis la vue JSON.
pub fn replace_document(t: &TableRef, id: &serde_json::Value, text: &str) -> Result<Stmt> {
    let mut d = mongo_lang::parse_document(text)?;
    let id = bson::Bson::try_from(id.clone()).map_err(|e| Error::invalid(e.to_string()))?;
    if d.get("_id").is_some_and(|x| *x != id) {
        return Err(Error::invalid(tr("Le champ _id ne peut pas changer", "The _id field cannot change")));
    }
    d.remove("_id");
    let s = format!("{}.replaceOne({{ _id: {} }}, {})", coll(&t.name), builder::shell(&id), builder::shell(&bson::Bson::Document(d)));
    Ok(Stmt { query: s.clone().into(), preview: s })
}

pub fn read_only_reason(def: &TableDef) -> Option<String> {
    if def.view {
        Some(tr("Une vue ne se modifie pas dans la grille.", "A view cannot be edited in the grid.").into())
    } else if def.row_key().is_none() {
        Some(tr("Cette table n'a ni clé primaire ni index unique obligatoire : impossible de désigner une seule ligne à coup sûr. Elle s'affiche en lecture seule.", "This table has no primary key and no required unique index: a single row cannot be identified for sure. It is shown read-only.").into())
    } else {
        None
    }
}

/// Écrit tout, ou rien : chaque instruction doit toucher exactement une ligne.
pub async fn apply(s: &Session, db: &str, stmts: &[Stmt]) -> Result<u64> {
    s.writable()?;
    let mut c = s.connect(db).await?;
    let tx = s.driver.caps().transactions;
    c.begin().await?;
    let mut done = 0;
    for x in stmts {
        let e = match c.exec(x.query.clone()).await {
            Ok(1) => {
                done += 1;
                continue;
            }
            Ok(n) => Error::new(ErrKind::Conflict, format!("{n} {} : {}", tr("ligne touchée au lieu d'une", "row affected instead of one"), x.preview)),
            Err(e) => Error { message: format!("{}\n\n{}", e.message, x.preview), position: None, ..e },
        };
        let _ = c.rollback().await;
        return Err(if tx || done == 0 { e } else { Error { message: format!("{}\n\n{done} {}", e.message, tr("modification(s) déjà écrite(s) : MongoDB ne les annule pas.", "change(s) already written: MongoDB does not undo them.")), ..e } });
    }
    c.commit().await?;
    Ok(done)
}

// ------------------------------------------------ clés étrangères (DON-09)

/// Valeurs possibles d'une clé étrangère : la clé, puis un libellé lisible.
pub fn foreign_values(e: Engine, target: &TableDef, t: &TableRef, column: &str, search: &str) -> Query {
    let label = target.columns.iter().find(|c| c.kind == Kind::Text && c.name != column);
    let mut b = SqlBuf::new(e);
    let c = e.ident(column);
    let kind = target.column(column).map(|c| c.kind).unwrap_or_default();
    b.push(format!("SELECT {}{c}{} FROM {}", if e == Engine::SqlServer { "TOP 100 " } else { "" }, label.map(|l| format!(", {}", e.ident(&l.name))).unwrap_or_default(), e.full(t)));
    if !search.is_empty() {
        let op = if e == Engine::Postgres { "ILIKE" } else { "LIKE" };
        let pat = Cell::text(format!("%{}%", like(search)));
        b.push(format!(" WHERE ({} {op} ", as_text(e, &c, kind)));
        b.bind(pat.clone(), Kind::Text, "").push(" ESCAPE '!'");
        if let Some(l) = label {
            b.push(format!(" OR {} {op} ", as_text(e, &e.ident(&l.name), l.kind)));
            b.bind(pat, Kind::Text, "").push(" ESCAPE '!'");
        }
        b.push(")");
    }
    b.push(format!(" ORDER BY {c}{}", if e == Engine::SqlServer { "" } else { " LIMIT 100" }));
    b.query()
}

// ------------------------------------------------ copie (DON-05)

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyAs {
    Text,
    Csv,
    Json,
    Insert,
}

pub fn copy(e: Engine, table: &str, columns: &[Column], rows: &[Row], how: CopyAs, header: bool) -> String {
    match how {
        CopyAs::Text => {
            let mut v: Vec<String> = vec![];
            if header {
                v.push(columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>().join("\t"));
            }
            v.extend(rows.iter().map(|r| r.iter().map(|c| c.display().unwrap_or("NULL".into())).collect::<Vec<_>>().join("\t")));
            v.join("\n")
        }
        CopyAs::Csv => {
            let mut w = csv::Writer::from_writer(vec![]);
            if header {
                w.write_record(columns.iter().map(|c| &c.name)).ok();
            }
            for r in rows {
                w.write_record(r.iter().map(|c| c.str())).ok();
            }
            String::from_utf8(w.into_inner().unwrap_or_default()).unwrap_or_default()
        }
        CopyAs::Json => serde_json::to_string_pretty(&rows.iter().map(|r| serde_json::Value::Object(columns.iter().zip(r).map(|(c, v)| (c.name.clone(), v.to_json(c.kind))).collect())).collect::<Vec<_>>()).unwrap_or_default(),
        CopyAs::Insert if e == Engine::Mongo => {
            let docs: Vec<String> = rows
                .iter()
                .map(|r| {
                    let o: serde_json::Map<_, _> = columns.iter().zip(r).filter(|(_, v)| !v.is_null()).map(|(c, v)| (c.name.clone(), v.to_json(c.kind))).collect();
                    bson::Bson::try_from(serde_json::Value::Object(o)).map(|b| builder::shell(&b)).unwrap_or_default()
                })
                .collect();
            format!("{}.insertMany([\n  {}\n])", coll(table), docs.join(",\n  "))
        }
        CopyAs::Insert => {
            let cols = columns.iter().map(|c| e.ident(&c.name)).collect::<Vec<_>>().join(", ");
            rows.iter().map(|r| format!("INSERT INTO {table} ({cols}) VALUES ({});", r.iter().zip(columns).map(|(v, c)| e.literal(v, c.kind)).collect::<Vec<_>>().join(", "))).collect::<Vec<_>>().join("\n")
        }
    }
}

/// Reconnaît une image d'après ses premiers octets (DON-08).
pub fn image_format(b: &[u8]) -> Option<&'static str> {
    match b {
        [0x89, b'P', b'N', b'G', ..] => Some("png"),
        [0xff, 0xd8, 0xff, ..] => Some("jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("gif"),
        [b'B', b'M', ..] if b.len() > 26 => Some("bmp"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("webp"),
        _ => None,
    }
}

/// Vue hexadécimale classique : adresse, octets, texte.
pub fn hex_dump(b: &[u8]) -> String {
    b.chunks(16)
        .enumerate()
        .map(|(i, c)| {
            let h: Vec<String> = c.iter().map(|x| format!("{x:02x}")).collect();
            let t: String = c.iter().map(|x| if (32..127).contains(x) { *x as char } else { '.' }).collect();
            format!("{:08x}  {:<48} {t}", i * 16, h.join(" "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Relit une vue hexadécimale modifiée, ou une simple suite d'octets.
pub fn parse_hex(s: &str) -> Result<Vec<u8>> {
    let mut out = vec![];
    for l in s.lines() {
        let l = l.trim_end();
        let dump = l.len() > 10 && l.as_bytes()[..8].iter().all(|c| c.is_ascii_hexdigit()) && l[8..].starts_with("  ");
        let part = if dump { l[10..].chars().take(48).collect::<String>() } else { l.trim_start_matches("0x").to_string() };
        out.extend(hex::decode(part.replace(' ', "")).map_err(|e| Error::invalid(e.to_string()))?);
    }
    Ok(out)
}

/// Mise en page d'un XML simple.
pub fn pretty_xml(s: &str) -> String {
    let mut r = quick_xml::Reader::from_str(s);
    r.config_mut().trim_text(true);
    let mut w = quick_xml::Writer::new_with_indent(Vec::new(), ' ', 2);
    loop {
        match r.read_event() {
            Ok(quick_xml::events::Event::Eof) => break,
            Ok(e) => {
                if w.write_event(e).is_err() {
                    return s.into();
                }
            }
            Err(_) => return s.into(),
        }
    }
    String::from_utf8(w.into_inner()).unwrap_or_else(|_| s.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::complete::tests::cat;
    #[test]
    fn filtres() {
        let f = |s: &str, k: Kind| parse_filter("a", s, k).map(|f| (f.op, f.values.join(",")));
        assert_eq!(f(">= 5", Kind::Int), Some((Op::Ge, "5".into())));
        assert_eq!(f("1..9", Kind::Int), Some((Op::Between, "1,9".into())));
        assert_eq!(f("null", Kind::Text), Some((Op::Null, "".into())));
        assert_eq!(f("abc*", Kind::Text), Some((Op::Starts, "abc".into())));
        assert_eq!(f("abc", Kind::Text), Some((Op::Contains, "abc".into())));
        assert_eq!(f("12", Kind::Int), Some((Op::Eq, "12".into())));
        assert_eq!(f("  ", Kind::Int), None);
    }
    #[test]
    fn requetes() {
        let k = cat(Engine::Postgres);
        let d = k.table("", "clients").unwrap();
        let t = TableRef::new("v", "public", "clients");
        let v = View { table: t.clone(), filters: vec![Filter { column: "ville".into(), op: Op::Contains, values: vec!["50%".into()] }], sort: vec![("nom".into(), true)], limit: 100, ..Default::default() };
        let q = select(Engine::Postgres, d, &v).unwrap();
        assert_eq!(q.sql, "SELECT * FROM public.clients WHERE ville::text ILIKE $1::text ESCAPE '!' ORDER BY nom DESC, id LIMIT 100");
        assert_eq!(q.params[0].value, Cell::text("%50!%%"));
        let cols = [Column::new("id", "int", Kind::Int), Column::new("nom", "varchar", Kind::Text)];
        let old = vec![Cell::Int(1), Cell::Null];
        let s = statements(Engine::Postgres, d, &t, &cols, &[Change::Update { old: old.clone(), set: vec![("nom".into(), Val::Set(Cell::text("L'été")))] }, Change::Delete { old }, Change::Insert { values: vec![("nom".into(), Val::Set(Cell::text(""))), ("ville".into(), Val::Default)] }]).unwrap();
        assert_eq!(s[0].preview, "UPDATE public.clients SET nom = 'L''été' WHERE id = 1 AND nom IS NULL;");
        assert_eq!(s[1].preview, "DELETE FROM public.clients WHERE id = 1;");
        assert_eq!(s[2].preview, "INSERT INTO public.clients (nom) VALUES ('');");
        assert_eq!(s[0].query.params.len(), 2);
    }
    #[test]
    fn hexa() {
        let b: Vec<u8> = (0..40).collect();
        assert_eq!(parse_hex(&hex_dump(&b)).unwrap(), b);
        assert_eq!(pretty_xml("<a><b>1</b></a>"), "<a>\n  <b>1</b>\n</a>");
    }
}
