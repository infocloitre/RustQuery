//! Valeurs et colonnes, communes aux quatre moteurs.

use base64::Engine as _;
use serde::{Deserialize, Serialize};

/// Une cellule. Les décimaux, dates, uuid… restent en texte pour ne rien perdre ;
/// leur nature est portée par la colonne.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Cell {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
    /// Valeur MongoDB en JSON étendu.
    Json(serde_json::Value),
}

pub type Row = Vec<Cell>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Int,
    Float,
    Decimal,
    Bool,
    #[default]
    Text,
    Date,
    Time,
    DateTime,
    Json,
    Xml,
    Binary,
    Uuid,
    Array,
    Enum,
    Bit,
    ObjectId,
    Document,
    Other,
}

impl Kind {
    pub fn numeric(self) -> bool {
        matches!(self, Kind::Int | Kind::Float | Kind::Decimal)
    }
    pub fn temporal(self) -> bool {
        matches!(self, Kind::Date | Kind::Time | Kind::DateTime)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Column {
    pub name: String,
    pub type_name: String,
    pub kind: Kind,
}

impl Column {
    pub fn new(name: impl Into<String>, type_name: impl Into<String>, kind: Kind) -> Self {
        Column { name: name.into(), type_name: type_name.into(), kind }
    }
}

impl Cell {
    pub fn is_null(&self) -> bool {
        matches!(self, Cell::Null)
    }
    pub fn text(s: impl Into<String>) -> Self {
        Cell::Text(s.into())
    }
    /// Texte affiché et exporté ; `None` pour NULL.
    pub fn display(&self) -> Option<String> {
        Some(match self {
            Cell::Null => return None,
            Cell::Bool(b) => b.to_string(),
            Cell::Int(i) => i.to_string(),
            Cell::Float(f) => fmt_float(*f),
            Cell::Text(s) => s.clone(),
            Cell::Bytes(b) => format!("0x{}", hex::encode_upper(b)),
            Cell::Json(v) => json_display(v),
        })
    }
    /// Texte court, sur une ligne, pour la grille.
    pub fn preview(&self, max: usize) -> String {
        match self {
            Cell::Bytes(b) if b.len() > 24 => format!("0x{}… ({} o)", hex::encode_upper(&b[..16]), b.len()),
            Cell::Text(s) => {
                let mut o: String = s.chars().take(max).map(|c| if c.is_control() { ' ' } else { c }).collect();
                if s.len() > max && s.chars().nth(max).is_some() {
                    o.push('…');
                }
                o
            }
            Cell::Json(_) => Cell::Text(self.display().unwrap_or_default()).preview(max),
            c => c.display().unwrap_or_default(),
        }
    }
    pub fn str(&self) -> String {
        self.display().unwrap_or_default()
    }
    pub fn i64(&self) -> Option<i64> {
        match self {
            Cell::Int(i) => Some(*i),
            Cell::Bool(b) => Some(*b as i64),
            Cell::Float(f) => Some(*f as i64),
            Cell::Text(s) => s.trim().parse().ok().or_else(|| s.trim().parse::<f64>().ok().map(|f| f as i64)),
            Cell::Json(v) => v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).or_else(|| v.get("$numberLong")?.as_str()?.parse().ok()),
            _ => None,
        }
    }
    pub fn f64(&self) -> Option<f64> {
        match self {
            Cell::Int(i) => Some(*i as f64),
            Cell::Float(f) => Some(*f),
            Cell::Text(s) => s.trim().parse().ok(),
            Cell::Json(v) => v.as_f64().or_else(|| {
                let o = v.as_object()?;
                o.values().next()?.as_str()?.parse().ok()
            }),
            _ => None,
        }
    }
    pub fn bool(&self) -> bool {
        match self {
            Cell::Bool(b) => *b,
            Cell::Int(i) => *i != 0,
            Cell::Text(s) => matches!(s.to_ascii_lowercase().as_str(), "t" | "true" | "1" | "yes" | "y" | "on" | "oui"),
            Cell::Json(v) => v.as_bool().unwrap_or(false),
            _ => false,
        }
    }
    pub fn opt(&self) -> Option<String> {
        self.display()
    }

    /// Valeur JSON pour les exports : les nombres restent des nombres.
    pub fn to_json(&self, kind: Kind) -> serde_json::Value {
        use serde_json::Value as V;
        match self {
            Cell::Null => V::Null,
            Cell::Bool(b) => V::Bool(*b),
            Cell::Int(i) => V::from(*i),
            Cell::Float(f) => serde_json::Number::from_f64(*f).map_or_else(|| V::String(f.to_string()), V::Number),
            Cell::Text(s) if kind == Kind::Json => serde_json::from_str(s).unwrap_or_else(|_| V::String(s.clone())),
            Cell::Text(s) => V::String(s.clone()),
            Cell::Bytes(b) => V::String(base64::engine::general_purpose::STANDARD.encode(b)),
            Cell::Json(v) => v.clone(),
        }
    }

    pub fn from_json(v: &serde_json::Value) -> Cell {
        use serde_json::Value as V;
        match v {
            V::Null => Cell::Null,
            V::Bool(b) => Cell::Bool(*b),
            V::Number(n) => n.as_i64().map(Cell::Int).or(n.as_f64().map(Cell::Float)).unwrap_or(Cell::Text(n.to_string())),
            V::String(s) => Cell::Text(s.clone()),
            v => Cell::Text(v.to_string()),
        }
    }

    /// Taille approximative en mémoire.
    pub fn size(&self) -> usize {
        24 + match self {
            Cell::Text(s) => s.len(),
            Cell::Bytes(b) => b.len(),
            Cell::Json(v) => v.to_string().len(),
            _ => 0,
        }
    }
}

pub fn fmt_float(f: f64) -> String {
    if f.is_finite() && (f.abs() >= 1e17 || (f != 0.0 && f.abs() < 1e-7)) {
        format!("{f:e}")
    } else {
        f.to_string()
    }
}

/// Affichage lisible des types étendus de MongoDB.
pub fn json_display(v: &serde_json::Value) -> String {
    if let serde_json::Value::String(s) = v {
        return s.clone();
    }
    if let Some(o) = v.as_object() {
        if o.len() == 1 {
            let (k, x) = o.iter().next().unwrap();
            match (k.as_str(), x) {
                ("$oid" | "$numberDecimal" | "$numberLong" | "$numberInt" | "$numberDouble" | "$uuid", serde_json::Value::String(s)) => return s.clone(),
                ("$date", serde_json::Value::String(s)) => return s.clone(),
                ("$date", x) => {
                    let ms = x.get("$numberLong").and_then(|s| s.as_str()).and_then(|s| s.parse().ok()).or(x.as_i64());
                    if let Some(d) = ms.and_then(chrono::DateTime::from_timestamp_millis) {
                        return d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                    }
                }
                _ => {}
            }
        }
    }
    v.to_string()
}

/// Nature d'une valeur JSON étendue.
pub fn json_kind(v: &serde_json::Value) -> Kind {
    use serde_json::Value as V;
    match v {
        V::Null => Kind::Other,
        V::Bool(_) => Kind::Bool,
        V::Number(n) if n.is_f64() => Kind::Float,
        V::Number(_) => Kind::Int,
        V::String(_) => Kind::Text,
        V::Array(_) => Kind::Array,
        V::Object(o) if o.len() <= 2 => match o.keys().next().map(|s| s.as_str()) {
            Some("$oid") => Kind::ObjectId,
            Some("$date") => Kind::DateTime,
            Some("$numberDecimal") => Kind::Decimal,
            Some("$numberLong" | "$numberInt") => Kind::Int,
            Some("$numberDouble") => Kind::Float,
            Some("$binary") => Kind::Binary,
            Some("$uuid") => Kind::Uuid,
            _ => Kind::Document,
        },
        V::Object(_) => Kind::Document,
    }
}

// ---------------------------------------------------------------- encodage binaire compact (résultats sur disque)

pub fn encode_row(row: &[Cell], out: &mut Vec<u8>) {
    let put = |out: &mut Vec<u8>, tag: u8, b: &[u8]| {
        out.push(tag);
        out.extend((b.len() as u32).to_le_bytes());
        out.extend(b);
    };
    out.extend((row.len() as u32).to_le_bytes());
    for c in row {
        match c {
            Cell::Null => out.push(0),
            Cell::Bool(b) => out.push(1 + *b as u8),
            Cell::Int(i) => {
                out.push(3);
                out.extend(i.to_le_bytes());
            }
            Cell::Float(f) => {
                out.push(4);
                out.extend(f.to_le_bytes());
            }
            Cell::Text(s) => put(out, 5, s.as_bytes()),
            Cell::Bytes(b) => put(out, 6, b),
            Cell::Json(v) => put(out, 7, v.to_string().as_bytes()),
        }
    }
}

pub fn decode_row(b: &mut &[u8]) -> Row {
    fn take<'a>(b: &mut &'a [u8], n: usize) -> &'a [u8] {
        let (a, r) = b.split_at(n);
        *b = r;
        a
    }
    let u32 = |b: &mut &[u8]| u32::from_le_bytes(take(b, 4).try_into().unwrap()) as usize;
    let n = u32(b);
    (0..n)
        .map(|_| match take(b, 1)[0] {
            1 => Cell::Bool(false),
            2 => Cell::Bool(true),
            3 => Cell::Int(i64::from_le_bytes(take(b, 8).try_into().unwrap())),
            4 => Cell::Float(f64::from_le_bytes(take(b, 8).try_into().unwrap())),
            t @ 5..=7 => {
                let l = u32(b);
                let s = take(b, l);
                match t {
                    5 => Cell::Text(String::from_utf8_lossy(s).into_owned()),
                    6 => Cell::Bytes(s.to_vec()),
                    _ => Cell::Json(serde_json::from_slice(s).unwrap_or_default()),
                }
            }
            _ => Cell::Null,
        })
        .collect()
}

#[test]
fn aller_retour() {
    let r = vec![Cell::Null, Cell::Bool(true), Cell::Int(-5), Cell::Float(1.5), Cell::text("é"), Cell::Bytes(vec![0, 255]), Cell::Json(serde_json::json!({"a":1}))];
    let mut b = vec![];
    encode_row(&r, &mut b);
    assert_eq!(decode_row(&mut &b[..]), r);
}
