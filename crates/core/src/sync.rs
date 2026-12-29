//! Comparaison de structures et de données, et script d'alignement (OUT-06, OUT-07).

use crate::result::ResultSet;
use crate::*;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum State {
    /// Présent seulement dans la source : à créer.
    Added,
    /// Présent seulement dans la cible : à supprimer.
    Removed,
    Changed,
}

#[derive(Clone, Debug, Serialize)]
pub struct Diff {
    pub kind: ObjectKind,
    pub name: String,
    pub state: State,
    /// Code des deux côtés, pour les afficher face à face.
    pub source: String,
    pub target: String,
    pub script: Vec<String>,
    /// Table à créer, pour regrouper les clés étrangères à la fin.
    #[serde(skip)]
    pub table: Option<TableDef>,
}

/// Ce qu'on compare : structure et code d'un schéma.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub engine: Engine,
    pub schema: String,
    pub tables: Vec<TableDef>,
    pub code: Vec<(DbObject, String)>,
}

pub async fn snapshot(s: &Session, db: &str, schema: &str) -> Result<Snapshot> {
    let e = s.engine();
    let mut c = s.connect(db).await?;
    let mut tables = s.driver.tables(&mut *c, db, schema, None).await?;
    tables.retain(|t| !t.view);
    let mut code = vec![];
    for k in s.driver.caps().kinds.iter().filter(|k| k.is_code() || matches!(k, ObjectKind::Sequence | ObjectKind::Synonym)) {
        for o in s.driver.objects(&mut *c, db, schema, *k).await? {
            // Les déclencheurs de table sont déjà dans la structure de leur table.
            if *k == ObjectKind::Trigger && tables.iter().any(|t| t.triggers.iter().any(|x| x.name == o.name)) {
                continue;
            }
            // Une séquence liée à une colonne est créée avec sa table.
            if *k == ObjectKind::Sequence && !o.detail.is_empty() {
                continue;
            }
            let src = s.driver.source(&mut *c, db, &o).await?;
            let src = if e == Engine::MySql { src.replace(&format!("`{db}`."), "") } else { src };
            code.push((o, src));
        }
    }
    Ok(Snapshot { engine: e, schema: schema.into(), tables, code })
}

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches(';').to_string()
}

/// Différences à appliquer à `target` pour qu'elle ressemble à `source`.
pub fn compare(source: &Snapshot, target: &Snapshot) -> Vec<Diff> {
    let e = target.engine;
    let cross = source.engine != e;
    let show = |t: &TableDef| design::create_table(e, t).join(";\n") + ";";
    let mut out = vec![];
    let mut want: Vec<TableDef> = vec![];
    for t in &source.tables {
        let (mut n, _) = transfer::map_table(source.engine, e, t, &target.schema);
        if let Some(old) = target.tables.iter().find(|x| x.name == n.name) {
            n.pk_name = old.pk_name.clone();
            if cross {
                loosen(&mut n, old);
            }
            // Une contrainte anonyme reçoit un nom au hasard : on compare son contenu.
            for f in &mut n.foreign_keys {
                if let Some(o) = old.foreign_keys.iter().find(|o| o.columns == f.columns && o.ref_table == f.ref_table && o.ref_columns == f.ref_columns) {
                    f.name = o.name.clone();
                }
            }
            for i in &mut n.indexes {
                if let Some(o) = old.indexes.iter().find(|o| i.constraint && o.constraint && o.columns == i.columns) {
                    i.name = o.name.clone();
                }
            }
        }
        want.push(n);
    }
    for n in &want {
        match target.tables.iter().find(|x| x.name == n.name) {
            None => out.push(Diff { kind: ObjectKind::Table, name: n.name.clone(), state: State::Added, source: show(n), target: String::new(), script: design::create_table(e, n), table: Some(n.clone()) }),
            Some(old) => {
                let script = if e == Engine::Mongo { vec![] } else { design::alter_table(e, old, n, &[]) };
                if !script.is_empty() {
                    out.push(Diff { kind: ObjectKind::Table, name: n.name.clone(), state: State::Changed, source: show(n), target: show(old), script, table: None });
                }
            }
        }
    }
    for t in target.tables.iter().filter(|t| !want.iter().any(|n| n.name == t.name)) {
        out.push(Diff { kind: ObjectKind::Table, name: t.name.clone(), state: State::Removed, source: String::new(), target: show(t), script: vec![design::drop_object(e, &DbObject::new(ObjectKind::Table, &target.schema, &t.name))], table: None });
    }
    if cross {
        // Le code d'une vue ou d'une fonction ne se traduit pas d'un moteur à l'autre.
        return out;
    }
    let key = |o: &DbObject| (o.kind, o.name.clone(), if matches!(o.kind, ObjectKind::Function | ObjectKind::Procedure) { o.detail.clone() } else { String::new() });
    let relocate = |s: &str| if source.schema != target.schema && !source.schema.is_empty() { s.replace(&format!("{}.", e.ident(&source.schema)), &format!("{}.", e.ident(&target.schema))).replace(&format!("[{}].", source.schema), &format!("[{}].", target.schema)) } else { s.to_string() };
    for (o, src) in &source.code {
        let src = relocate(src);
        let old = target.code.iter().find(|x| key(&x.0) == key(o));
        let moved = DbObject { schema: target.schema.clone(), ..o.clone() };
        match old {
            None => out.push(Diff { kind: o.kind, name: o.name.clone(), state: State::Added, script: vec![src.trim_end().trim_end_matches(';').to_string()], source: src, target: String::new(), table: None }),
            Some((_, t)) if squash(t) != squash(&src) => {
                let script = if e == Engine::MySql || matches!(o.kind, ObjectKind::Sequence | ObjectKind::Synonym | ObjectKind::MatView) || (e == Engine::Postgres && o.kind == ObjectKind::View) || e == Engine::Mongo {
                    vec![design::drop_object(e, &moved), src.trim_end().trim_end_matches(';').to_string()]
                } else {
                    vec![design::editable(e, &moved, &src).trim_end().trim_end_matches(';').to_string()]
                };
                out.push(Diff { kind: o.kind, name: o.name.clone(), state: State::Changed, source: src, target: t.clone(), script, table: None });
            }
            _ => {}
        }
    }
    for (o, t) in target.code.iter().filter(|(o, _)| !source.code.iter().any(|x| key(&x.0) == key(o))) {
        out.push(Diff { kind: o.kind, name: o.name.clone(), state: State::Removed, source: String::new(), target: t.clone(), script: vec![design::drop_object(e, o)], table: None });
    }
    out
}

/// Entre moteurs, un type de même nature vaut le même type.
fn loosen(n: &mut TableDef, old: &TableDef) {
    n.triggers = old.triggers.clone();
    n.checks = old.checks.clone();
    n.comment = old.comment.clone();
    for c in &mut n.columns {
        if let Some(o) = old.column(&c.name) {
            let text = |k: Kind| if matches!(k, Kind::Enum | Kind::Other | Kind::Xml) { Kind::Text } else { k };
            if text(o.kind) == text(c.kind) {
                c.type_name = o.type_name.clone();
            }
            c.default = o.default.clone();
            c.generated = o.generated.clone();
            c.comment = o.comment.clone();
            c.auto_increment = o.auto_increment;
        }
    }
    for i in &mut n.indexes {
        if let Some(o) = old.indexes.iter().find(|o| o.columns == i.columns && o.unique == i.unique) {
            *i = o.clone();
        }
    }
    // Index créés d'office par le moteur cible pour ses clés étrangères.
    for o in old.indexes.iter().filter(|o| old.foreign_keys.iter().any(|f| f.columns == o.columns)) {
        if !n.indexes.iter().any(|i| i.name == o.name) {
            n.indexes.push(o.clone());
        }
    }
}

/// Script complet, dans un ordre qui respecte les dépendances.
pub fn script(e: Engine, diffs: &[&Diff]) -> Vec<String> {
    let rank = |k: ObjectKind| match k {
        ObjectKind::Sequence => 0,
        ObjectKind::Table | ObjectKind::Collection => 1,
        ObjectKind::Function => 2,
        ObjectKind::View => 3,
        ObjectKind::MatView => 4,
        ObjectKind::Procedure => 5,
        _ => 6,
    };
    let mut v: Vec<&&Diff> = diffs.iter().collect();
    v.sort_by_key(|d| rank(d.kind));
    let mut out = vec![];
    // Suppressions : le code d'abord, les tables ensuite.
    for d in v.iter().rev().filter(|d| d.state == State::Removed) {
        out.extend(d.script.clone());
    }
    let new: Vec<TableDef> = v.iter().filter_map(|d| d.table.clone()).collect();
    let mut created = false;
    for d in v.iter().filter(|d| d.state != State::Removed) {
        if d.table.is_some() {
            if !std::mem::replace(&mut created, true) {
                out.extend(if e == Engine::Mongo { new.iter().flat_map(|t| design::create_table(e, t)).collect() } else { design::create_tables(e, &new) });
            }
        } else {
            out.extend(d.script.clone());
        }
    }
    out
}

/// Texte exécutable du script, avec le séparateur du moteur.
pub fn text(e: Engine, stmts: &[String]) -> String {
    match e {
        Engine::SqlServer => stmts.iter().map(|s| format!("{s}\nGO\n")).collect(),
        Engine::MySql => {
            let code = |s: &str| s.contains(';');
            stmts.iter().map(|s| if code(s) { format!("DELIMITER $$\n{s}$$\nDELIMITER ;\n") } else { format!("{s};\n") }).collect()
        }
        _ => stmts.iter().map(|s| format!("{s};\n")).collect(),
    }
}

// ------------------------------------------------ données

#[derive(Clone, Debug, PartialEq)]
pub struct RowDiff {
    pub state: State,
    pub source: Option<Row>,
    pub target: Option<Row>,
    /// Colonnes différentes.
    pub columns: Vec<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct DataDiff {
    pub columns: Vec<Column>,
    pub key: Vec<String>,
    pub rows: Vec<RowDiff>,
    pub same: u64,
    /// Plus de différences que la limite : la liste est coupée.
    pub truncated: bool,
}

/// Forme comparable d'une valeur, quel que soit le moteur d'origine.
fn canon(v: &Cell, k: Kind) -> String {
    let s = match v {
        Cell::Null => return "\u{0}".into(),
        Cell::Bool(b) => return (*b as u8).to_string(),
        v => v.str(),
    };
    match k {
        Kind::Bool => (Cell::Text(s).bool() as u8).to_string(),
        Kind::Int | Kind::Decimal => {
            let t = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { s.as_str() };
            t.trim_start_matches('+').to_string()
        }
        Kind::Float => s.parse::<f64>().map(|f| format!("{:e}", f)).unwrap_or(s),
        Kind::DateTime | Kind::Time | Kind::Date => {
            let s = s.replacen('T', " ", 1);
            let s = s.trim_end_matches('Z').trim_end_matches("+00:00").trim_end_matches("+00").trim_end();
            let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { s };
            s.strip_suffix(" 00:00:00").unwrap_or(s).to_string()
        }
        Kind::Uuid => s.to_lowercase(),
        Kind::Json => serde_json::from_str::<serde_json::Value>(&s).map(|v| v.to_string()).unwrap_or(s),
        _ => s,
    }
}

/// Plus petit écart qu'une colonne de date ou d'heure sait garder, en nanosecondes.
fn tick(e: Engine, c: Option<&ColumnDef>) -> i64 {
    let t = c.map(|c| c.type_name.to_lowercase()).unwrap_or_default();
    let digits = t.split_once('(').and_then(|x| x.1.split(')').next()?.trim().parse::<u32>().ok());
    let n = match (e, t.as_str()) {
        (Engine::SqlServer, "smalldatetime") => return 60_000_000_000,
        // Le vieux type `datetime` arrondit à 3 ou 4 ms.
        (Engine::SqlServer, "datetime") => return 4_000_000,
        (Engine::SqlServer, _) => digits.unwrap_or(7),
        (Engine::Postgres, _) => digits.unwrap_or(6),
        (Engine::MySql, _) => digits.unwrap_or(0),
        (Engine::Mongo, _) => 3,
    };
    10i64.pow(9 - n.min(9))
}

/// Même instant, à la précision de la cible près : SQL Server garde 7 décimales, PostgreSQL 6, MongoDB 3.
fn same_time(a: &str, b: &str, tick: i64) -> bool {
    use chrono::NaiveDateTime;
    let at = |s: &str| {
        let day = format!("{s} 00:00:00");
        let hour = format!("2000-01-01 {s}");
        let read = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f").ok();
        read(s).or_else(|| read(&day)).or_else(|| read(&hour))
    };
    match (at(a), at(b)) {
        (Some(x), Some(y)) => (x - y).num_nanoseconds().is_some_and(|d| d.abs() < tick),
        _ => false,
    }
}

async fn load(s: &Session, t: &TableRef, cancel: &CancellationToken, progress: &(dyn Fn(u64) + Send + Sync)) -> Result<ResultSet> {
    let e = s.engine();
    let q = if e == Engine::Mongo { format!("db.getCollection({}).find({{}})", serde_json::Value::String(t.name.clone())) } else { format!("SELECT * FROM {}", e.full(t)) };
    let mut c = s.connect(&t.db).await?;
    let mut set = None;
    let mut n = 0;
    c.run(&q.into(), &mut |ev| {
        match ev {
            driver::Event::Columns(c) => set = Some(ResultSet::new("", c)),
            driver::Event::Rows(r) => {
                n += r.len() as u64;
                if let Some(s) = &set {
                    s.push(&r)?;
                }
                progress(n);
            }
            _ => {}
        }
        Ok(())
    }, cancel).await?;
    Ok(set.unwrap_or_default())
}

/// Compare deux tables ligne à ligne sur la clé de la cible.
pub async fn compare_data(src: &Session, a: &TableRef, dst: &Session, b: &TableRef, max: usize, progress: &(dyn Fn(u64) + Send + Sync), cancel: &CancellationToken) -> Result<DataDiff> {
    let def = dst.table(b).await?;
    let key = def.row_key().ok_or_else(|| Error::invalid(grid::read_only_reason(&def).unwrap_or_default()))?;
    let (sa, sb) = tokio::try_join!(load(src, a, cancel, progress), load(dst, b, cancel, &|_| {}))?;
    tokio::task::block_in_place(|| diff_sets(dst.engine(), &sa, &sb, &def, key, max, cancel))
}

fn diff_sets(e: Engine, sa: &ResultSet, sb: &ResultSet, def: &TableDef, key: Vec<String>, max: usize, cancel: &CancellationToken) -> Result<DataDiff> {
    use std::hash::{Hash, Hasher};
    let ca = sa.columns();
    let cb = if sb.is_empty() && sb.is_docs() { ca.clone() } else { sb.columns() };
    // Colonnes communes, dans l'ordre de la source. MongoDB : tout, un champ absent valant NULL.
    let mut columns: Vec<Column> = ca.iter().filter(|c| sb.is_docs() || cb.iter().any(|x| x.name.eq_ignore_ascii_case(&c.name))).cloned().collect();
    if sb.is_docs() {
        columns.extend(cb.iter().filter(|c| !ca.iter().any(|x| x.name == c.name)).cloned());
    }
    columns.retain(|c| def.column(&c.name).is_none_or(|d| d.generated.is_none()));
    let pick = |from: &[Column]| -> Vec<Option<usize>> { columns.iter().map(|c| from.iter().position(|x| x.name.eq_ignore_ascii_case(&c.name))).collect() };
    let (pa, pb) = (pick(&ca), pick(&cb));
    let kinds: Vec<Kind> = columns.iter().map(|c| def.column(&c.name).map_or(c.kind, |d| d.kind)).collect();
    let ticks: Vec<i64> = columns.iter().map(|c| tick(e, def.column(&c.name))).collect();
    let ki: Vec<usize> = key.iter().map(|k| columns.iter().position(|c| c.name.eq_ignore_ascii_case(k)).ok_or_else(|| Error::invalid(format!("{} {k}", tr("Clé absente de la source :", "Key missing in the source:"))))).collect::<Result<_>>()?;
    let project = |r: &Row, p: &[Option<usize>]| -> Row { p.iter().map(|i| i.and_then(|i| r.get(i)).cloned().unwrap_or_default()).collect() };
    let k = |r: &Row| ki.iter().map(|i| canon(&r[*i], kinds[*i])).collect::<Vec<_>>().join("\u{1}");
    let h = |r: &Row| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        r.iter().zip(&kinds).for_each(|(v, k)| canon(v, *k).hash(&mut h));
        h.finish()
    };
    let mut index: HashMap<String, (usize, u64)> = HashMap::with_capacity(sb.len());
    let mut n = 0;
    sb.for_each(&mut |rows| {
        for r in rows {
            let r = project(r, &pb);
            index.insert(k(&r), (n, h(&r)));
            n += 1;
        }
        if cancel.is_cancelled() { Err(Error::cancelled()) } else { Ok(()) }
    })?;
    let mut out = DataDiff { columns: columns.clone(), key, ..Default::default() };
    sa.for_each(&mut |rows| {
        for r in rows {
            let r = project(r, &pa);
            match index.remove(&k(&r)) {
                Some((_, x)) if x == h(&r) => out.same += 1,
                None if out.rows.len() >= max => out.truncated = true,
                None => out.rows.push(RowDiff { state: State::Added, source: Some(r), target: None, columns: vec![] }),
                Some((i, _)) => {
                    let t = project(&sb.rows(i..i + 1)?.pop().unwrap_or_default(), &pb);
                    let d: Vec<usize> = (0..r.len())
                        .filter(|c| {
                            let (x, y) = (canon(&r[*c], kinds[*c]), canon(&t[*c], kinds[*c]));
                            x != y && !(matches!(kinds[*c], Kind::DateTime | Kind::Time) && same_time(&x, &y, ticks[*c]))
                        })
                        .collect();
                    if d.is_empty() {
                        out.same += 1;
                        continue;
                    }
                    if out.rows.len() >= max {
                        out.truncated = true;
                        continue;
                    }
                    out.rows.push(RowDiff { state: State::Changed, source: Some(r), target: Some(t), columns: d });
                }
            }
        }
        if cancel.is_cancelled() { Err(Error::cancelled()) } else { Ok(()) }
    })?;
    let mut left: Vec<usize> = index.into_values().map(|x| x.0).collect();
    left.sort();
    for i in left {
        if out.rows.len() >= max {
            out.truncated = true;
            break;
        }
        out.rows.push(RowDiff { state: State::Removed, source: None, target: Some(project(&sb.rows(i..i + 1)?.pop().unwrap_or_default(), &pb)), columns: vec![] });
    }
    Ok(out)
}

/// Instructions qui appliquent les différences choisies à la cible.
pub fn data_statements(e: Engine, def: &TableDef, t: &TableRef, d: &DataDiff, chosen: &[&RowDiff]) -> Result<Vec<grid::Stmt>> {
    let conv = |i: usize, v: &Cell| -> grid::Val {
        let c = def.column(&d.columns[i].name).cloned().unwrap_or(ColumnDef { kind: d.columns[i].kind, ..Default::default() });
        grid::Val::Set(import::adapt(e, &c, v))
    };
    let order = |s: State| match s { State::Removed => 0, State::Changed => 1, State::Added => 2 };
    let mut v: Vec<&&RowDiff> = chosen.iter().collect();
    v.sort_by_key(|r| order(r.state));
    let ch: Vec<grid::Change> = v
        .iter()
        .map(|r| match r.state {
            State::Added => grid::Change::Insert { values: r.source.iter().flatten().enumerate().filter(|(_, v)| e != Engine::Mongo || !v.is_null()).map(|(i, v)| (d.columns[i].name.clone(), conv(i, v))).collect() },
            State::Removed => grid::Change::Delete { old: r.target.clone().unwrap_or_default() },
            State::Changed => grid::Change::Update { old: r.target.clone().unwrap_or_default(), set: r.columns.iter().map(|i| (d.columns[*i].name.clone(), conv(*i, &r.source.as_ref().unwrap()[*i]))).collect() },
        })
        .collect();
    grid::statements(e, def, t, &d.columns, &ch)
}

/// Aligne entièrement une table, pour les tâches planifiées.
pub async fn sync_table(src: &Session, a: &TableRef, dst: &Session, b: &TableRef, delete: bool, cancel: &CancellationToken) -> Result<(u64, u64)> {
    let d = compare_data(src, a, dst, b, 1_000_000, &|_| {}, cancel).await?;
    let def = dst.table(b).await?;
    let chosen: Vec<&RowDiff> = d.rows.iter().filter(|r| delete || r.state != State::Removed).collect();
    let st = data_statements(dst.engine(), &def, b, &d, &chosen)?;
    let mut n = 0;
    for part in st.chunks(1000) {
        n += grid::apply(dst, &b.db, part).await?;
    }
    Ok((n, d.same))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precision_des_dates() {
        assert!(same_time("2026-12-29 16:34:34.1433333", "2026-12-29 16:34:34.143333", tick(Engine::Postgres, None)));
        assert!(same_time("2026-12-29 16:34:34.8566667", "2026-12-29 16:34:34.856667", tick(Engine::Postgres, None)));
        assert!(!same_time("2026-12-29 16:34:34.143331", "2026-12-29 16:34:34.143333", tick(Engine::Postgres, None)));
        assert!(!same_time("2026-12-29 16:34:34.1433333", "2026-12-29 16:34:34.1433334", tick(Engine::SqlServer, None)));
        assert!(!same_time("2026-12-29", "2026-12-28 23:59:59", tick(Engine::MySql, None)));
    }
}
