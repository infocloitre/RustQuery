//! Profil d'une colonne : vides, valeurs distinctes, extrêmes, fréquences (DON-11).

use crate::*;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Profile {
    pub rows: u64,
    pub nulls: u64,
    pub empty: u64,
    pub distinct: u64,
    pub min: Option<String>,
    pub max: Option<String>,
    pub avg: Option<String>,
    /// Valeurs les plus fréquentes et leur nombre.
    pub top: Vec<(Option<String>, u64)>,
}

fn queries(e: Engine, t: &TableRef, c: &ColumnDef) -> (Query, Query) {
    if e == Engine::Mongo {
        let coll = format!("db.getCollection({})", serde_json::Value::String(t.name.clone()));
        let f = serde_json::Value::String(format!("${}", c.name));
        let avg = if c.kind.numeric() { format!(", avg: {{ $avg: {f} }}") } else { String::new() };
        return (
            format!("{coll}.aggregate([{{ $group: {{ _id: {f}, n: {{ $sum: 1 }} }} }}, {{ $group: {{ _id: null, rows: {{ $sum: \"$n\" }}, nulls: {{ $sum: {{ $cond: [{{ $eq: [{{ $ifNull: [\"$_id\", null] }}, null] }}, \"$n\", 0] }} }}, empty: {{ $sum: {{ $cond: [{{ $eq: [\"$_id\", \"\"] }}, \"$n\", 0] }} }}, distinct: {{ $sum: {{ $cond: [{{ $eq: [{{ $ifNull: [\"$_id\", null] }}, null] }}, 0, 1] }} }}, min: {{ $min: \"$_id\" }}, max: {{ $max: \"$_id\" }}{} }} }}], {{ allowDiskUse: true }})", avg.replace(&f.to_string(), "\"$_id\"")).into(),
            format!("{coll}.aggregate([{{ $group: {{ _id: {f}, n: {{ $sum: 1 }} }} }}, {{ $sort: {{ n: -1, _id: 1 }} }}, {{ $limit: 20 }}], {{ allowDiskUse: true }})").into(),
        );
    }
    let n = e.ident(&c.name);
    let from = e.full(t);
    // Types sans égalité ni ordre : on compare leur texte.
    let odd = matches!(c.kind, Kind::Json | Kind::Xml | Kind::Array | Kind::Other) || (c.type_name.contains("text") && e == Engine::SqlServer);
    let x = match e {
        _ if !odd => n.clone(),
        Engine::Postgres => format!("{n}::text"),
        Engine::MySql => format!("CAST({n} AS CHAR)"),
        _ => format!("CAST({n} AS nvarchar(max))"),
    };
    let minmax = if matches!(c.kind, Kind::Binary | Kind::Bool | Kind::Bit) || (e == Engine::Postgres && c.kind == Kind::Uuid) { "NULL, NULL".into() } else { format!("MIN({x}), MAX({x})") };
    let avg = if c.kind.numeric() { format!("AVG({}{n}{})", if e == Engine::SqlServer { "CAST(" } else { "" }, if e == Engine::SqlServer { " AS float)" } else { "" }) } else { "NULL".into() };
    let empty = if c.kind == Kind::Text { format!("COUNT(CASE WHEN {x} = '' THEN 1 END)") } else { "0".into() };
    let binary = c.kind == Kind::Binary && e == Engine::SqlServer;
    let distinct = if binary { "0".into() } else { format!("COUNT(DISTINCT {x})") };
    (
        format!("SELECT COUNT(*), COUNT({n}), {empty}, {distinct}, {minmax}, {avg} FROM {from}").into(),
        format!("SELECT {}{x}, COUNT(*) FROM {from} GROUP BY {x} ORDER BY COUNT(*) DESC{}", if e == Engine::SqlServer { "TOP 20 " } else { "" }, if e == Engine::SqlServer { "" } else { " LIMIT 20" }).into(),
    )
}

pub async fn column(s: &Session, t: &TableRef, c: &ColumnDef) -> Result<Profile> {
    let e = s.engine();
    let (a, b) = queries(e, t, c);
    let mut conn = s.connect(&t.db).await?;
    let r = conn.rows(a).await?;
    let top = conn.rows(b).await?;
    let mut p = Profile::default();
    if e == Engine::Mongo {
        if let Some(Cell::Json(v)) = r.first().and_then(|r| r.first()) {
            let n = |k: &str| v[k].as_u64().unwrap_or(0);
            let o = |k: &str| v.get(k).filter(|x| !x.is_null()).map(value::json_display);
            p = Profile { rows: n("rows"), nulls: n("nulls"), empty: n("empty"), distinct: n("distinct"), min: o("min"), max: o("max"), avg: o("avg"), top: vec![] };
        }
        p.top = top.iter().filter_map(|r| if let Some(Cell::Json(v)) = r.first() { Some((v.get("_id").filter(|x| !x.is_null()).map(value::json_display), v["n"].as_u64().unwrap_or(0))) } else { None }).collect();
        return Ok(p);
    }
    if let Some(r) = r.first() {
        let n = |i: usize| r[i].i64().unwrap_or(0) as u64;
        p = Profile { rows: n(0), nulls: n(0) - n(1), empty: n(2), distinct: n(3), min: r[4].opt(), max: r[5].opt(), avg: r[6].f64().map(|f| format!("{f:.4}").trim_end_matches('0').trim_end_matches('.').to_string()), top: vec![] };
    }
    p.top = top.iter().map(|r| (r[0].opt(), r[1].i64().unwrap_or(0) as u64)).collect();
    Ok(p)
}
