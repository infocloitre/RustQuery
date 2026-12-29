//! Résultat d'une requête. Les lignes arrivent par paquets ; au-delà d'un seuil
//! elles passent sur disque (PER-09). On relit seulement la partie affichée.

use crate::value::{decode_row, encode_row, json_kind};
use crate::*;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::sync::Mutex;

/// Mémoire gardée par résultat avant le passage sur disque.
const MEMORY: usize = 8 << 20;
/// Une adresse est retenue toutes les `BLOCK` lignes.
const BLOCK: usize = 64;

#[derive(Default)]
struct Inner {
    columns: Vec<Column>,
    docs: bool,
    buf: Vec<u8>,
    file: Option<File>,
    len: u64,
    index: Vec<u64>,
    rows: usize,
    complete: bool,
    affected: Option<u64>,
    truncated: bool,
}

#[derive(Default)]
pub struct ResultSet {
    pub sql: String,
    inner: Mutex<Inner>,
}

impl ResultSet {
    pub fn new(sql: impl Into<String>, columns: Vec<Column>) -> Self {
        let docs = columns.len() == 1 && columns[0].kind == Kind::Document && columns[0].name.is_empty();
        ResultSet { sql: sql.into(), inner: Mutex::new(Inner { columns: if docs { vec![] } else { columns }, docs, ..Default::default() }) }
    }

    pub fn from_rows(sql: impl Into<String>, columns: Vec<Column>, rows: &[Row]) -> Self {
        let r = Self::new(sql, columns);
        r.push(rows).ok();
        r.finish(None);
        r
    }

    pub fn push(&self, rows: &[Row]) -> Result<()> {
        let mut i = self.inner.lock().unwrap();
        let i = &mut *i;
        let mut b = vec![];
        for r in rows {
            if i.docs {
                if let Some(Cell::Json(serde_json::Value::Object(o))) = r.first() {
                    for (k, v) in o {
                        let n = i.columns.len();
                        match i.columns.iter_mut().find(|c| &c.name == k) {
                            Some(c) if c.kind == Kind::Other => {
                                c.kind = json_kind(v);
                                c.type_name = kind_name(c.kind).into();
                            }
                            Some(_) => {}
                            None if n < 500 => i.columns.push(Column::new(k, kind_name(json_kind(v)), json_kind(v))),
                            None => {}
                        }
                    }
                }
            }
            if i.rows % BLOCK == 0 {
                i.index.push(i.len + b.len() as u64);
            }
            encode_row(r, &mut b);
            i.rows += 1;
        }
        i.len += b.len() as u64;
        if let Some(f) = &mut i.file {
            f.seek(SeekFrom::End(0))?;
            f.write_all(&b)?;
        } else {
            i.buf.extend(b);
            if i.buf.len() > MEMORY {
                // Fichier temporaire anonyme : il disparaît avec le résultat.
                let mut f = tempfile::tempfile()?;
                f.write_all(&i.buf)?;
                i.file = Some(f);
                i.buf = Vec::new();
            }
        }
        Ok(())
    }

    pub fn finish(&self, affected: Option<u64>) {
        let mut i = self.inner.lock().unwrap();
        i.complete = true;
        i.affected = affected;
    }
    pub fn set_truncated(&self) {
        self.inner.lock().unwrap().truncated = true;
    }
    pub fn truncated(&self) -> bool {
        self.inner.lock().unwrap().truncated
    }
    pub fn columns(&self) -> Vec<Column> {
        self.inner.lock().unwrap().columns.clone()
    }
    pub fn is_docs(&self) -> bool {
        self.inner.lock().unwrap().docs
    }
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().rows
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn complete(&self) -> bool {
        self.inner.lock().unwrap().complete
    }
    pub fn on_disk(&self) -> bool {
        self.inner.lock().unwrap().file.is_some()
    }

    fn raw(&self, range: Range<usize>) -> Result<Vec<Row>> {
        let mut i = self.inner.lock().unwrap();
        let end = range.end.min(i.rows);
        if range.start >= end {
            return Ok(vec![]);
        }
        let first = range.start / BLOCK;
        let from = i.index[first];
        let to = i.index.get(end.div_ceil(BLOCK)).copied().unwrap_or(i.len);
        let owned;
        let bytes: &[u8] = if let Some(f) = &mut i.file {
            let mut b = vec![0; (to - from) as usize];
            f.seek(SeekFrom::Start(from))?;
            f.read_exact(&mut b)?;
            owned = b;
            &owned
        } else {
            &i.buf[from as usize..to as usize]
        };
        let mut b = bytes;
        let mut out = Vec::with_capacity(end - range.start);
        for k in first * BLOCK..end {
            let r = decode_row(&mut b);
            if k >= range.start {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// Lignes d'une plage ; les documents sont dépliés selon leurs champs.
    pub fn rows(&self, range: Range<usize>) -> Result<Vec<Row>> {
        let rows = self.raw(range)?;
        if !self.is_docs() {
            return Ok(rows);
        }
        let cols = self.columns();
        Ok(rows.into_iter().map(|r| expand(r.into_iter().next(), &cols)).collect())
    }

    /// Documents entiers, pour les vues arbre et JSON. Une ligne SQL devient un objet.
    pub fn docs(&self, range: Range<usize>) -> Result<Vec<serde_json::Value>> {
        let docs = self.is_docs();
        let cols = self.columns();
        Ok(self
            .raw(range)?
            .into_iter()
            .map(|r| match r.first() {
                Some(Cell::Json(v)) if docs => v.clone(),
                _ => serde_json::Value::Object(cols.iter().zip(&r).map(|(c, v)| (c.name.clone(), v.to_json(c.kind))).collect()),
            })
            .collect())
    }

    /// Parcourt tout le résultat par paquets, sans le charger en entier.
    pub fn for_each(&self, f: &mut dyn FnMut(&[Row]) -> Result<()>) -> Result<()> {
        let n = self.len();
        let mut k = 0;
        while k < n {
            let r = self.rows(k..k + 1024)?;
            f(&r)?;
            k += 1024;
        }
        Ok(())
    }

    /// Ordre des lignes trié sur une colonne.
    pub fn order_by(&self, col: usize, desc: bool) -> Result<Vec<u32>> {
        let mut keys: Vec<(Cell, u32)> = vec![];
        self.for_each(&mut |rows| {
            for r in rows {
                keys.push((r.get(col).cloned().unwrap_or_default(), keys.len() as u32));
            }
            Ok(())
        })?;
        let numeric = self.columns().get(col).is_some_and(|c| c.kind.numeric());
        keys.sort_by(|a, b| {
            let o = compare(&a.0, &b.0, numeric);
            if desc { o.reverse() } else { o }
        });
        Ok(keys.into_iter().map(|k| k.1).collect())
    }

    /// Cherche un texte à partir d'une cellule (DON-10).
    pub fn find(&self, text: &str, from: (usize, usize), case: bool) -> Result<Option<(usize, usize)>> {
        let needle = if case { text.to_string() } else { text.to_lowercase() };
        let n = self.len();
        let mut k = from.0;
        while k < n {
            for (d, r) in self.rows(k..k + 512)?.iter().enumerate() {
                for (c, v) in r.iter().enumerate() {
                    if (k + d, c) < from {
                        continue;
                    }
                    if let Some(s) = v.display() {
                        if if case { s.contains(&needle) } else { s.to_lowercase().contains(&needle) } {
                            return Ok(Some((k + d, c)));
                        }
                    }
                }
            }
            k += 512;
        }
        Ok(None)
    }
}

pub fn compare(a: &Cell, b: &Cell, numeric: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match (a, b) {
        (Cell::Null, Cell::Null) => Equal,
        (Cell::Null, _) => Less,
        (_, Cell::Null) => Greater,
        (Cell::Int(a), Cell::Int(b)) => a.cmp(b),
        _ => {
            if numeric {
                if let (Some(x), Some(y)) = (a.f64(), b.f64()) {
                    return x.partial_cmp(&y).unwrap_or(Equal);
                }
            }
            a.str().cmp(&b.str())
        }
    }
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::ObjectId => "objectId",
        Kind::DateTime => "date",
        Kind::Text => "string",
        Kind::Int => "int",
        Kind::Float => "double",
        Kind::Decimal => "decimal",
        Kind::Bool => "bool",
        Kind::Array => "array",
        Kind::Document => "object",
        Kind::Binary => "binData",
        Kind::Uuid => "uuid",
        _ => "",
    }
}

fn expand(doc: Option<Cell>, cols: &[Column]) -> Row {
    let Some(Cell::Json(serde_json::Value::Object(mut o))) = doc else { return vec![Cell::Null; cols.len()] };
    cols.iter()
        .map(|c| match o.remove(&c.name) {
            None | Some(serde_json::Value::Null) => Cell::Null,
            Some(serde_json::Value::Bool(b)) => Cell::Bool(b),
            Some(serde_json::Value::String(s)) => Cell::Text(s),
            Some(serde_json::Value::Number(n)) if n.is_i64() => Cell::Int(n.as_i64().unwrap()),
            Some(v) => Cell::Json(v),
        })
        .collect()
}

/// Différences entre deux résultats, ligne à ligne sur une clé (REQ-11).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Compared {
    pub added: Vec<usize>,
    pub removed: Vec<usize>,
    /// Ligne avant, ligne après, colonnes différentes.
    pub changed: Vec<(usize, usize, Vec<usize>)>,
    pub same: usize,
}

/// Compare un résultat épinglé au suivant ; la première colonne sert de clé si elle est unique, sinon le rang.
pub fn compare_sets(before: &ResultSet, after: &ResultSet) -> Result<Compared> {
    const MAX: usize = 100_000;
    let a = before.rows(0..MAX)?;
    let b = after.rows(0..MAX)?;
    let uniq = |r: &[Row]| {
        let mut s = std::collections::HashSet::new();
        r.iter().all(|r| r.first().is_some_and(|c| s.insert(c.str())))
    };
    let keyed = uniq(&a) && uniq(&b);
    let key = |i: usize, r: &Row| if keyed { r[0].str() } else { i.to_string() };
    let mut idx: std::collections::HashMap<String, usize> = a.iter().enumerate().map(|(i, r)| (key(i, r), i)).collect();
    let mut out = Compared::default();
    for (j, r) in b.iter().enumerate() {
        match idx.remove(&key(j, r)) {
            None => out.added.push(j),
            Some(i) => {
                let n = a[i].len().max(r.len());
                let d: Vec<usize> = (0..n).filter(|k| a[i].get(*k) != r.get(*k)).collect();
                if d.is_empty() {
                    out.same += 1;
                } else {
                    out.changed.push((i, j, d));
                }
            }
        }
    }
    out.removed = idx.into_values().collect();
    out.removed.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disque_et_relecture() {
        let r = ResultSet::new("", vec![Column::new("i", "int", Kind::Int), Column::new("t", "text", Kind::Text)]);
        for b in 0..200 {
            r.push(&(0..500).map(|k| vec![Cell::Int(b * 500 + k), Cell::text("x".repeat(100))]).collect::<Vec<_>>()).unwrap();
        }
        r.finish(None);
        assert!(r.on_disk());
        assert_eq!(r.len(), 100_000);
        let w = r.rows(77_777..77_780).unwrap();
        assert_eq!(w[0][0], Cell::Int(77_777));
        assert_eq!(w.len(), 3);
        assert_eq!(r.order_by(0, true).unwrap()[0], 99_999);
        assert_eq!(r.find("99998", (0, 0), false).unwrap(), Some((99_998, 0)));
    }
    #[test]
    fn documents() {
        let r = ResultSet::new("", vec![driver::mongo::doc_column()]);
        r.push(&[vec![Cell::Json(serde_json::json!({"a":1}))], vec![Cell::Json(serde_json::json!({"b":{"$oid":"x"}}))]]).unwrap();
        assert_eq!(r.columns().len(), 2);
        assert_eq!(r.rows(0..2).unwrap()[1][0], Cell::Null);
        assert_eq!(r.docs(0..1).unwrap()[0]["a"], 1);
    }
    #[test]
    fn comparaison() {
        let c = vec![Column::new("i", "int", Kind::Int), Column::new("v", "int", Kind::Int)];
        let m = |v: &[(i64, i64)]| ResultSet::from_rows("", c.clone(), &v.iter().map(|x| vec![Cell::Int(x.0), Cell::Int(x.1)]).collect::<Vec<_>>());
        let d = compare_sets(&m(&[(1, 1), (2, 2), (3, 3)]), &m(&[(1, 1), (3, 9), (4, 4)])).unwrap();
        assert_eq!((d.added, d.removed, d.changed, d.same), (vec![2], vec![1], vec![(2, 1, vec![1])], 1));
    }
}
