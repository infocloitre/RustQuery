//! Recherche : floue sur les noms (Ctrl+P), et de texte dans toute une base (ARB-02, ARB-05).

use crate::driver::SqlBuf;
use crate::*;
use std::sync::Arc;

/// Texte sans accent ni majuscule.
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'â' | 'ä' | 'á' | 'ã' | 'å' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' | 'í' | 'ì' => 'i',
            'ô' | 'ö' | 'ó' | 'ò' | 'õ' => 'o',
            'ù' | 'û' | 'ü' | 'ú' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

/// Note de ressemblance ; `None` si les lettres ne sont pas toutes là, dans l'ordre.
/// Accents et casse sont ignorés par l'appelant, qui passe des textes passés par `fold`.
pub fn fuzzy(needle: &str, hay: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    if let Some(i) = hay.find(needle) {
        let edge = i == 0 || !hay.as_bytes()[i - 1].is_ascii_alphanumeric();
        return Some(1000 + if hay.len() == needle.len() { 500 } else { 0 } + if edge { 200 } else { 0 } - (hay.len() as i32).min(200));
    }
    let mut score = 0;
    let mut prev = None;
    let mut it = hay.char_indices();
    for c in needle.chars().filter(|c| !c.is_whitespace()) {
        let (i, _) = it.find(|x| x.1 == c)?;
        score += match prev {
            Some(p) if p + 1 == i => 10,
            _ if i == 0 || !hay.as_bytes()[i - 1].is_ascii_alphanumeric() => 8,
            _ => 1,
        };
        prev = Some(i);
    }
    Some(score - (hay.len() as i32) / 8)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum HitKind {
    Name,
    Column,
    Code,
    Data,
}

#[derive(Clone, Debug, Serialize)]
pub struct Hit {
    pub kind: HitKind,
    pub object: DbObject,
    pub column: String,
    /// Extrait autour du texte trouvé.
    pub snippet: String,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub structure: bool,
    pub data: bool,
    /// Résultats au plus par table.
    pub per_table: u32,
    pub schemas: Vec<String>,
}

pub fn excerpt(text: &str, needle: &str) -> String {
    let low = text.to_lowercase();
    let at = low.find(&needle.to_lowercase()).unwrap_or(0);
    // `to_lowercase` peut décaler les octets : on se recale en caractères.
    let n = low.get(..at).map_or(0, |s| s.chars().count());
    let start = n.saturating_sub(30);
    let s: String = text.chars().skip(start).take(needle.chars().count() + 80).map(|c| if c.is_control() { ' ' } else { c }).collect();
    format!("{}{}", if start > 0 { "…" } else { "" }, s.trim())
}

/// Cherche partout et rend chaque trouvaille dès qu'elle arrive.
pub async fn run(s: &Arc<Session>, db: &str, text: &str, o: &Options, hit: &(dyn Fn(Hit) + Send + Sync), progress: &(dyn Fn(usize, usize) + Send + Sync), cancel: &CancellationToken) -> Result<usize> {
    let e = s.engine();
    let low = text.trim().to_lowercase();
    if low.is_empty() {
        return Ok(0);
    }
    let schemas = if !o.schemas.is_empty() { o.schemas.clone() } else if e.has_schemas() { s.schemas(db).await?.to_vec() } else { vec![e.default_schema().into()] };
    let mut n = 0;
    let mut tables = vec![];
    let mut found = |h: Hit| {
        n += 1;
        hit(h)
    };
    for sc in &schemas {
        if cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        let defs = s.tables(db, sc).await?;
        if o.structure {
            for t in defs.iter() {
                let ob = DbObject::new(if t.view { ObjectKind::View } else if e == Engine::Mongo { ObjectKind::Collection } else { ObjectKind::Table }, sc, &t.name);
                if t.name.to_lowercase().contains(&low) || t.comment.to_lowercase().contains(&low) {
                    found(Hit { kind: HitKind::Name, object: ob.clone(), column: String::new(), snippet: t.comment.clone() });
                }
                for c in t.columns.iter().filter(|c| c.name.to_lowercase().contains(&low) || c.comment.to_lowercase().contains(&low)) {
                    found(Hit { kind: HitKind::Column, object: ob.clone(), column: c.name.clone(), snippet: format!("{} {}", c.type_name, c.comment).trim().into() });
                }
            }
            for k in s.driver.caps().kinds.iter().filter(|k| !matches!(k, ObjectKind::Table | ObjectKind::Collection | ObjectKind::Bucket | ObjectKind::LinkedServer)) {
                for ob in s.objects(db, sc, *k).await.unwrap_or_default().iter() {
                    if cancel.is_cancelled() {
                        return Err(Error::cancelled());
                    }
                    if *k != ObjectKind::View && ob.name.to_lowercase().contains(&low) {
                        found(Hit { kind: HitKind::Name, object: ob.clone(), column: String::new(), snippet: ob.detail.clone() });
                    }
                    if k.is_code() {
                        if let Ok(src) = s.ddl(db, ob).await {
                            if src.to_lowercase().contains(&low) {
                                found(Hit { kind: HitKind::Code, object: ob.clone(), column: String::new(), snippet: excerpt(&src, text) });
                            }
                        }
                    }
                }
            }
        }
        tables.extend(defs.iter().filter(|t| !t.view).cloned().map(|t| (sc.clone(), t)));
    }
    if !o.data {
        return Ok(n);
    }
    let total = tables.len();
    let mut c = s.connect(db).await?;
    for (i, (sc, t)) in tables.iter().enumerate() {
        progress(i, total);
        let q = data_query(e, sc, t, text.trim(), o.per_table);
        let Some(q) = q else { continue };
        let mut rows = vec![];
        let mut cols = vec![];
        let r = c
            .run(&q, &mut |ev| {
                match ev {
                    driver::Event::Columns(c) => cols = c,
                    driver::Event::Rows(r) => rows.extend(r),
                    _ => {}
                }
                Ok(())
            }, cancel)
            .await;
        match r {
            Err(x) if matches!(x.kind, ErrKind::Cancelled | ErrKind::Network) => return Err(x),
            // Une table illisible (droits) n'arrête pas la recherche.
            Err(_) => continue,
            Ok(()) => {}
        }
        let ob = DbObject::new(if e == Engine::Mongo { ObjectKind::Collection } else { ObjectKind::Table }, sc, &t.name);
        for r in &rows {
            if let Some(Cell::Json(doc)) = r.first().filter(|_| e == Engine::Mongo) {
                let s = doc.to_string();
                found(Hit { kind: HitKind::Data, object: ob.clone(), column: String::new(), snippet: excerpt(&s, text.trim()) });
                continue;
            }
            for (c, v) in cols.iter().zip(r) {
                let v = v.str();
                if v.to_lowercase().contains(&low) {
                    found(Hit { kind: HitKind::Data, object: ob.clone(), column: c.name.clone(), snippet: excerpt(&v, text.trim()) });
                }
            }
        }
    }
    progress(total, total);
    Ok(n)
}

fn data_query(e: Engine, schema: &str, t: &TableDef, text: &str, limit: u32) -> Option<Query> {
    if e == Engine::Mongo {
        let rx = builder::js(&serde_json::json!({ "$regex": regex::escape(text), "$options": "i" }));
        let or: Vec<String> = t.columns.iter().filter(|c| c.type_name.contains("string")).map(|c| format!("{{ {}: {rx} }}", serde_json::Value::String(c.name.clone()))).collect();
        return (!or.is_empty()).then(|| format!("db.getCollection({}).find({{ $or: [{}] }}).limit({limit})", serde_json::Value::String(t.name.clone()), or.join(", ")).into());
    }
    let number = text.parse::<f64>().is_ok();
    let cols: Vec<&ColumnDef> = t.columns.iter().filter(|c| matches!(c.kind, Kind::Text | Kind::Enum | Kind::Json | Kind::Array | Kind::Xml | Kind::Uuid) || (number && c.kind.numeric())).collect();
    if cols.is_empty() {
        return None;
    }
    let pat = format!("%{}%", text.replace('!', "!!").replace('%', "!%").replace('_', "!_"));
    let mut b = SqlBuf::new(e);
    b.push(format!("SELECT {}{} FROM {} WHERE ", if e == Engine::SqlServer { format!("TOP {limit} ") } else { String::new() }, cols.iter().map(|c| e.ident(&c.name)).collect::<Vec<_>>().join(", "), e.table(schema, &t.name)));
    for (i, c) in cols.iter().enumerate() {
        let n = e.ident(&c.name);
        b.push(if i > 0 { " OR " } else { "" });
        b.push(match e {
            Engine::Postgres => format!("{n}::text ILIKE "),
            Engine::MySql => format!("CAST({n} AS CHAR) LIKE "),
            _ => format!("CAST({n} AS nvarchar(max)) LIKE "),
        });
        b.bind(Cell::text(&pat), Kind::Text, "").push(" ESCAPE '!'");
    }
    if e != Engine::SqlServer {
        b.push(format!(" LIMIT {limit}"));
    }
    Some(b.query())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn floue() {
        assert!(fuzzy("cli", "clients") > fuzzy("cli", "public.old_clinic"));
        assert!(fuzzy("cmdl", "commandes_lignes").is_none_or(|s| s < 1000));
        assert!(fuzzy("cdl", "commandes_lignes").is_some());
        assert_eq!(fuzzy("xyz", "clients"), None);
        assert_eq!(excerpt("abc Été def", "été"), "abc Été def");
    }
}
