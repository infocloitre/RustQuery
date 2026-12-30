//! Passage des filtres de colonne à la condition libre, et retour (DON-01).
//! Une partie de la condition qu'aucun filtre ne sait dire à l'identique reste telle quelle.

use crate::builder::{js_key, shell, Op};
use crate::grid::{like, mongo_clause, parse_filter, Filter, View};
use crate::lexer::{lex, significant, Tok, Token};
use crate::*;
use bson::Bson;

/// Condition libre découpée.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Split {
    /// Colonne et saisie de son filtre.
    pub filters: Vec<(String, String)>,
    /// Ce qui ne tient pas dans un filtre de colonne.
    pub rest: String,
}

/// Découpe une condition ; `names` : colonnes qui ont un champ de filtre.
pub fn split(e: Engine, def: &TableDef, names: &[String], cond: &str) -> Split {
    let mut out = Split::default();
    let mut take = |f: Option<Filter>| -> bool {
        let Some(f) = f.filter(|f| names.contains(&f.column) && !out.filters.iter().any(|x| x.0 == f.column)) else { return false };
        let kind = def.column(&f.column).map(|c| c.kind).unwrap_or_default();
        let Some(t) = filter_text(&f, kind) else { return false };
        out.filters.push((f.column, t));
        true
    };
    if e == Engine::Mongo {
        let Ok(d) = mongo_lang::parse_document(cond) else { return Split { rest: cond.trim().into(), ..Default::default() } };
        let rest: Vec<_> = pairs(d).into_iter().filter(|(k, v)| !take(mongo_read(def, k, v))).map(|(k, v)| (k, shell(&v))).collect();
        out.rest = document(rest);
    } else {
        let rest: Vec<String> = conjuncts(e, cond).into_iter().filter(|c| !take(sql_read(e, def, c))).collect();
        out.rest = rest.join(" AND ");
    }
    out
}

/// Condition libre équivalente aux filtres et au reste.
pub fn join(e: Engine, def: &TableDef, filters: &[Filter], rest: &str) -> String {
    let rest = rest.trim();
    let mut f: Vec<&Filter> = filters.iter().collect();
    f.sort_by_key(|f| def.columns.iter().position(|c| c.name == f.column).unwrap_or(usize::MAX));
    if e == Engine::Mongo {
        let mut v: Vec<(String, String)> = f.iter().map(|f| (f.column.clone(), mongo_text(def, f))).collect();
        match mongo_lang::parse_document(rest) {
            Ok(d) => v.extend(pairs(d).into_iter().map(|(k, v)| (k, shell(&v)))),
            // Un reste illisible est gardé pour être corrigé.
            Err(_) => return rest.into(),
        }
        return document(v);
    }
    let mut v: Vec<String> = f.iter().map(|f| clause(e, def, f)).collect();
    if !rest.is_empty() {
        v.push(if !v.is_empty() && loose(e, rest) { format!("({rest})") } else { rest.into() });
    }
    v.join(" AND ")
}

/// Requête complète, à enregistrer : la table, la condition affichée et le tri.
pub fn query(e: Engine, v: &View, cond: &str) -> String {
    let cond = cond.trim();
    if e == Engine::Mongo {
        let mut s = format!("db.getCollection({}).find({})", serde_json::Value::String(v.table.name.clone()), if cond.is_empty() { "{}" } else { cond });
        if !v.sort.is_empty() {
            s += &format!(".sort({})", document(v.sort.iter().map(|(c, d)| (c.clone(), if *d { "-1" } else { "1" }.into())).collect()));
        }
        return s;
    }
    let mut s = format!("SELECT *\nFROM {}", e.full(&v.table));
    if !cond.is_empty() {
        s += &format!("\nWHERE {cond}");
    }
    if !v.sort.is_empty() {
        s += &format!("\nORDER BY {}", v.sort.iter().map(|(c, d)| format!("{}{}", e.ident(c), if *d { " DESC" } else { "" })).collect::<Vec<_>>().join(", "));
    }
    s + ";"
}

/// Saisie qui redonne exactement ce filtre, s'il y en a une.
fn filter_text(f: &Filter, kind: Kind) -> Option<String> {
    let v = f.values.first().map(|s| s.as_str()).unwrap_or("");
    let t = match f.op {
        Op::Null => vec!["null".into()],
        Op::NotNull => vec!["!null".into()],
        Op::Contains => vec![v.to_string()],
        Op::NotContains => vec![format!("!{v}")],
        Op::Starts => vec![format!("{v}*")],
        Op::Ends => vec![format!("*{v}")],
        Op::Between => vec![f.values.join("..")],
        Op::In => vec![f.values.join("|")],
        Op::NotIn => vec![],
        Op::Eq => vec![v.to_string(), format!("={v}")],
        Op::Ne => vec![format!("<>{v}")],
        Op::Lt => vec![format!("<{v}")],
        Op::Le => vec![format!("<={v}")],
        Op::Gt => vec![format!(">{v}")],
        Op::Ge => vec![format!(">={v}")],
    };
    t.into_iter().find(|t| parse_filter(&f.column, t, kind).as_ref() == Some(f))
}

// ------------------------------------------------ SQL

fn base(t: &str) -> String {
    t.split('(').next().unwrap_or("").trim().to_ascii_lowercase()
}

/// Date dont SQL Server lirait le texte selon la langue du compte.
fn dated(e: Engine, c: &ColumnDef) -> Option<String> {
    Some(base(&c.type_name)).filter(|b| e == Engine::SqlServer && matches!(b.as_str(), "datetime" | "smalldatetime"))
}

fn literal(e: Engine, c: Option<&ColumnDef>, v: &str) -> String {
    let kind = c.map(|c| c.kind).unwrap_or_default();
    let cell = Cell::text(v);
    if let Some(b) = c.and_then(|c| dated(e, c)) {
        return format!("CONVERT({b}, {}, 121)", e.string(v));
    }
    if kind == Kind::Bool && e != Engine::Postgres {
        return e.literal(&Cell::Bool(cell.bool()), kind);
    }
    e.literal(&cell, kind)
}

/// La colonne se compare à un motif sans conversion.
fn plain_text(e: Engine, c: Option<&ColumnDef>) -> bool {
    c.is_some_and(|c| c.kind == Kind::Text && !(e == Engine::Postgres && matches!(base(&c.type_name).as_str(), "character" | "char" | "bpchar")))
}

fn clause(e: Engine, def: &TableDef, f: &Filter) -> String {
    let d = def.column(&f.column);
    let c = e.ident(&f.column);
    let v = |i: usize| f.values.get(i).map(|s| s.as_str()).unwrap_or("");
    let lit = |s: &str| literal(e, d, s);
    let pattern = |a: &str, b: &str| {
        let c = match e {
            _ if plain_text(e, d) => c.clone(),
            Engine::Postgres => format!("{c}::text"),
            Engine::MySql => format!("CAST({c} AS CHAR)"),
            _ => format!("CAST({c} AS nvarchar(max))"),
        };
        let p = like(v(0));
        // Sans caractère spécial, la condition se passe d'ESCAPE.
        let esc = if p == v(0) && !p.contains(['\\', '[']) { "" } else { " ESCAPE '!'" };
        format!("{c} {}{} {}{esc}", if f.op == Op::NotContains { "NOT " } else { "" }, if e == Engine::Postgres { "ILIKE" } else { "LIKE" }, e.string(&format!("{a}{p}{b}")))
    };
    let list = || f.values.iter().map(|x| lit(x)).collect::<Vec<_>>().join(", ");
    match f.op {
        Op::Null => format!("{c} IS NULL"),
        Op::NotNull => format!("{c} IS NOT NULL"),
        Op::Contains | Op::NotContains => pattern("%", "%"),
        Op::Starts => pattern("", "%"),
        Op::Ends => pattern("%", ""),
        Op::Between => format!("{c} BETWEEN {} AND {}", lit(v(0)), lit(v(1))),
        Op::In => format!("{c} IN ({})", list()),
        Op::NotIn => format!("{c} NOT IN ({})", list()),
        Op::Eq => format!("{c} = {}", lit(v(0))),
        Op::Ne => format!("{c} <> {}", lit(v(0))),
        Op::Lt => format!("{c} < {}", lit(v(0))),
        Op::Le => format!("{c} <= {}", lit(v(0))),
        Op::Gt => format!("{c} > {}", lit(v(0))),
        Op::Ge => format!("{c} >= {}", lit(v(0))),
    }
}

/// Positions des AND de premier niveau ; `None` si la condition ne se découpe pas.
fn ands(e: Engine, src: &str, t: &[Token]) -> Option<Vec<usize>> {
    let (mut depth, mut between, mut out) = (0i32, false, vec![]);
    for (i, k) in t.iter().enumerate() {
        let is = |w: &str| k.is(src, w);
        if is("(") || is("CASE") {
            depth += 1;
        } else if is(")") || is("END") {
            depth -= 1;
            if depth < 0 {
                return None;
            }
        } else if is(";") {
            return None;
        } else if depth == 0 {
            if is("OR") || is("XOR") || (e == Engine::MySql && (is("||") || is("&&"))) {
                return None;
            } else if is("BETWEEN") {
                between = true;
            } else if is("AND") && !std::mem::take(&mut between) {
                out.push(i);
            }
        }
    }
    (depth == 0).then_some(out)
}

/// Une condition à entourer de parenthèses avant d'en ajouter une autre.
fn loose(e: Engine, src: &str) -> bool {
    ands(e, src, &significant(src, e)).is_none()
}

fn conjuncts(e: Engine, cond: &str) -> Vec<String> {
    // Un commentaire de fin de ligne avalerait la suite une fois les parties réunies.
    let src: String = lex(cond, e).iter().map(|t| if t.kind == Tok::Comment && !t.text(cond).starts_with("/*!") { " " } else { t.text(cond) }).collect();
    let t = significant(&src, e);
    let mut out = vec![];
    let mut from = 0;
    for i in ands(e, &src, &t).unwrap_or_default() {
        out.push(src[from..t[i].start].trim().to_string());
        from = t[i].end;
    }
    out.push(src[from..].trim().to_string());
    out.retain(|s| !s.is_empty());
    out
}

/// Lecteur d'une comparaison simple.
struct Read<'a> {
    e: Engine,
    src: &'a str,
    t: &'a [Token],
    i: usize,
}

impl Read<'_> {
    fn eat(&mut self, w: &str) -> bool {
        let ok = self.t.get(self.i).is_some_and(|t| t.is(self.src, w));
        self.i += ok as usize;
        ok
    }
    fn all(&mut self, w: &[&str]) -> bool {
        let at = self.i;
        let ok = w.iter().all(|w| self.eat(w));
        if !ok {
            self.i = at;
        }
        ok
    }
    fn column<'d>(&mut self, def: &'d TableDef) -> Option<&'d ColumnDef> {
        let t = self.t.get(self.i)?;
        let n = t.ident(self.src)?;
        let c = match (self.e, t.kind) {
            (Engine::Postgres, Tok::Word) => def.columns.iter().find(|c| c.name == n.to_lowercase()),
            (Engine::Postgres, _) => def.columns.iter().find(|c| c.name == n),
            _ => def.column(&n),
        }?;
        self.i += 1;
        Some(c)
    }
    fn string(&mut self) -> Option<String> {
        let mut t = self.t.get(self.i)?;
        // N'…' de SQL Server, B'…' de PostgreSQL.
        let prefix = match self.e {
            Engine::SqlServer => "N",
            Engine::Postgres => "B",
            _ => "",
        };
        if t.is(self.src, prefix) && self.t.get(self.i + 1).is_some_and(|n| n.start == t.end) {
            self.i += 1;
            t = self.t.get(self.i)?;
        }
        let s = t.text(self.src);
        let q = s.chars().next().filter(|c| t.kind == Tok::Str && matches!(c, '\'' | '"'))?;
        let s = s[1..].strip_suffix(q)?;
        let mut out = String::new();
        let mut it = s.chars();
        while let Some(c) = it.next() {
            match c {
                c if c == q => out.push(it.next()?),
                // Seuls « \\ » et « \' » gardent le même sens partout.
                '\\' if self.e == Engine::MySql => out.push(it.next().filter(|c| matches!(c, '\\' | '\'' | '"'))?),
                c => out.push(c),
            }
        }
        self.i += 1;
        Some(out)
    }
    fn value(&mut self, c: &ColumnDef) -> Option<String> {
        let t = *self.t.get(self.i)?;
        if let Some(b) = dated(self.e, c) {
            // Sans CONVERT, le texte dépend de la langue du compte : il reste dans la condition libre.
            let ok = self.all(&["CONVERT", "(", &b, ","]);
            let v = if ok { self.string()? } else { return None };
            self.i += 1;
            let style = self.t.get(self.i)?.text(self.src) == "121";
            self.i += 1;
            return (style && self.t[self.i - 2].is(self.src, ",") && self.eat(")")).then_some(v);
        }
        if t.kind == Tok::Str || t.kind == Tok::Word {
            for (w, v) in [("TRUE", "true"), ("FALSE", "false")] {
                if c.kind == Kind::Bool && self.eat(w) {
                    return Some(v.into());
                }
            }
            return self.string();
        }
        let sign = if self.eat("-") { "-" } else { "" };
        let n = self.t.get(self.i).filter(|t| t.kind == Tok::Num)?.text(self.src);
        self.i += 1;
        match c.kind {
            Kind::Bool if self.e != Engine::Postgres && matches!(n, "0" | "1") && sign.is_empty() => Some(if n == "1" { "true" } else { "false" }.into()),
            k if k.numeric() && n.parse::<f64>().is_ok() => Some(format!("{sign}{n}")),
            _ => None,
        }
    }
}

fn sql_read(e: Engine, def: &TableDef, src: &str) -> Option<Filter> {
    let t = significant(src, e);
    let mut t = &t[..];
    // Parenthèses autour de toute la comparaison.
    while t.len() > 2 && t[0].is(src, "(") && t[t.len() - 1].is(src, ")") && ands(e, src, &t[1..t.len() - 1]).is_some_and(|a| a.is_empty()) {
        t = &t[1..t.len() - 1];
    }
    let mut r = Read { e, src, t, i: 0 };
    let cast = e != Engine::Postgres && r.all(&["CAST", "("]);
    let c = r.column(def)?;
    let cast = match e {
        Engine::Postgres => r.all(&["::", "text"]),
        Engine::MySql => cast && (r.all(&["AS", "CHAR", ")"]) || return None),
        _ => cast && (r.all(&["AS", "nvarchar", "(", "max", ")", ")"]) || return None),
    };
    let done = |r: &Read, op: Op, values: Vec<String>| (r.i == r.t.len()).then(|| Filter { column: c.name.clone(), op, values });
    let neg = r.eat("NOT");
    if r.eat(if e == Engine::Postgres { "ILIKE" } else { "LIKE" }) {
        if !cast && !plain_text(e, Some(c)) {
            return None;
        }
        let p = r.string()?;
        let esc = r.eat("ESCAPE") && (r.string()? == "!" || return None);
        let (a, inner) = p.strip_prefix('%').map_or((false, p.as_str()), |x| (true, x));
        let (b, inner) = inner.strip_suffix('%').map_or((false, inner), |x| (true, x));
        // « !% » final : un signe pour cent cherché, pas un joker.
        let v = if esc { inner.replace("!%", "%").replace("!_", "_").replace("!!", "!") } else { inner.to_string() };
        if like(&v) != inner || (!esc && v.contains('\\')) {
            return None;
        }
        let op = match (a, b, neg) {
            (true, true, false) => Op::Contains,
            (true, true, true) => Op::NotContains,
            (false, true, false) => Op::Starts,
            (true, false, false) => Op::Ends,
            _ => return None,
        };
        return done(&r, op, vec![v]);
    }
    if cast {
        return None;
    }
    if r.eat("BETWEEN") {
        let a = r.value(c)?;
        let b = if r.eat("AND") { r.value(c)? } else { return None };
        return if neg { None } else { done(&r, Op::Between, vec![a, b]) };
    }
    if r.all(&["IN", "("]) {
        let mut v = vec![r.value(c)?];
        while r.eat(",") {
            v.push(r.value(c)?);
        }
        return if neg || !r.eat(")") { None } else { done(&r, Op::In, v) };
    }
    if neg {
        return None;
    }
    if r.eat("IS") {
        let op = if r.eat("NOT") { Op::NotNull } else { Op::Null };
        return if r.eat("NULL") { done(&r, op, vec![]) } else { None };
    }
    let op = [("=", Op::Eq), ("<>", Op::Ne), ("!=", Op::Ne), ("<=", Op::Le), (">=", Op::Ge), ("<", Op::Lt), (">", Op::Gt)].into_iter().find(|(w, _)| r.eat(w))?.1;
    let v = r.value(c)?;
    done(&r, op, vec![v])
}

// ------------------------------------------------ MongoDB

/// Champs d'un filtre ; un `$and` de documents est mis à plat.
fn pairs(d: bson::Document) -> Vec<(String, Bson)> {
    d.into_iter()
        .flat_map(|(k, v)| match v {
            Bson::Array(a) if k == "$and" && a.iter().all(|x| x.as_document().is_some()) => a.into_iter().filter_map(|x| if let Bson::Document(d) = x { Some(pairs(d)) } else { None }).flatten().collect(),
            v => vec![(k, v)],
        })
        .collect()
}

fn document(v: Vec<(String, String)>) -> String {
    let one = |(k, v): &(String, String)| format!("{}: {v}", js_key(k));
    let twice = v.iter().enumerate().any(|(i, x)| v[..i].iter().any(|y| y.0 == x.0));
    if v.is_empty() {
        String::new()
    } else if twice {
        // Deux conditions sur un champ : la seconde effacerait la première dans un même document.
        format!("{{ $and: [{}] }}", v.iter().map(|x| format!("{{ {} }}", one(x))).collect::<Vec<_>>().join(", "))
    } else {
        format!("{{ {} }}", v.iter().map(one).collect::<Vec<_>>().join(", "))
    }
}

/// Valeur d'un champ, sans le `$eq` inutile.
fn mongo_text(def: &TableDef, f: &Filter) -> String {
    let s = mongo_clause(def, f);
    match mongo_lang::parse_document(&s) {
        Ok(d) => shell(&simple(Bson::Document(d))),
        Err(_) => s,
    }
}

fn simple(b: Bson) -> Bson {
    match &b {
        Bson::Document(d) if d.len() == 1 => match d.get("$eq") {
            Some(Bson::Document(_) | Bson::RegularExpression(_)) | None => b,
            Some(v) => v.clone(),
        },
        _ => b,
    }
}

fn mongo_read(def: &TableDef, k: &str, v: &Bson) -> Option<Filter> {
    let text = |b: &Bson| {
        Some(match b {
            Bson::String(s) => s.clone(),
            Bson::ObjectId(o) => o.to_string(),
            Bson::DateTime(d) => d.try_to_rfc3339_string().ok()?,
            Bson::Decimal128(d) => d.to_string(),
            Bson::Int32(n) => n.to_string(),
            Bson::Int64(n) => n.to_string(),
            Bson::Double(n) => n.to_string(),
            Bson::Boolean(b) => b.to_string(),
            _ => return None,
        })
    };
    let regex = |b: &Bson| {
        let s = b.as_document()?.get_str("$regex").ok()?;
        let (a, s) = s.strip_prefix('^').map_or((false, s), |s| (true, s));
        let (b, s) = s.strip_suffix('$').filter(|s| !s.ends_with('\\')).map_or((false, s), |s| (true, s));
        let mut it = s.chars();
        let mut out = String::new();
        while let Some(c) = it.next() {
            out.push(if c == '\\' { it.next()? } else { c });
        }
        Some((if a { Op::Starts } else if b { Op::Ends } else { Op::Contains }, vec![out]))
    };
    let want = simple(v.clone());
    let (op, values) = match &want {
        Bson::Null => (Op::Null, vec![]),
        Bson::Document(d) if d.contains_key("$regex") => regex(&want)?,
        Bson::Document(d) if d.len() == 2 => (Op::Between, vec![text(d.get("$gte")?)?, text(d.get("$lte")?)?]),
        Bson::Document(d) if d.len() == 1 => {
            let (o, x) = d.iter().next()?;
            match o.as_str() {
                "$ne" if *x == Bson::Null => (Op::NotNull, vec![]),
                "$not" => (Op::NotContains, regex(x)?.1),
                "$in" => (Op::In, x.as_array()?.iter().map(text).collect::<Option<_>>()?),
                o => {
                    let op = [("$ne", Op::Ne), ("$lt", Op::Lt), ("$lte", Op::Le), ("$gt", Op::Gt), ("$gte", Op::Ge)].into_iter().find(|x| x.0 == o)?.1;
                    (op, vec![text(x)?])
                }
            }
        }
        b => (Op::Eq, vec![text(b)?]),
    };
    let f = Filter { column: k.into(), op, values };
    // Le filtre ne remplace la condition que s'il redonne exactement la même.
    let same = match mongo_lang::parse_value(&mongo_text(def, &f)) {
        Bson::String(s) => want == Bson::String(s),
        b => b == want,
    };
    same.then_some(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::complete::tests::cat;

    fn def(e: Engine) -> TableDef {
        let mut d = cat(e).table("", "clients").unwrap().clone();
        for (n, t) in [("total", "decimal(10,2)"), ("Code", "char(4)"), ("vu", "datetime")] {
            d.columns.push(ColumnDef { name: n.into(), type_name: t.into(), kind: e.kind_of(t), ..Default::default() });
        }
        d
    }
    fn cut(e: Engine, c: &str) -> (Vec<(String, String)>, String) {
        let d = def(e);
        let n: Vec<String> = d.columns.iter().map(|c| c.name.clone()).collect();
        let s = split(e, &d, &n, c);
        (s.filters, s.rest)
    }
    fn s(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn saisies_vers_condition_et_retour() {
        for e in [Engine::Postgres, Engine::MySql, Engine::SqlServer] {
            let d = def(e);
            for (c, t) in [
                ("ville", "Lyon"), ("ville", "=L'été"), ("ville", "a\\b"), ("ville", "50%_!"), ("ville", "%"), ("ville", "!x"), ("ville", "a*"), ("ville", "*!"), ("ville", "a|b"), ("ville", "a..b"),
                ("ville", "null"), ("ville", "!null"), ("ville", "<>"), ("ville", "=b*"), ("ville", "a[b"), ("ville", "N'x"), ("id", "5"), ("id", "-5"), ("id", ">=5"), ("id", "1..9"), ("id", "1|2"), ("id", "abc"),
                ("total", "<1.5"), ("visible", "true"), ("visible", "<>false"), ("date_visite", ">2024-01-31"), ("Code", "ab"), ("vu", ">2024-03-04"), ("vu", "2024-03"),
            ] {
                let f = parse_filter(c, t, d.column(c).unwrap().kind).unwrap();
                let q = join(e, &d, &[f.clone()], "");
                let (v, rest) = cut(e, &q);
                assert_eq!(rest, "", "{e:?} {t} → {q}");
                assert_eq!(parse_filter(c, &v[0].1, d.column(c).unwrap().kind), Some(f), "{e:?} {t} → {q}");
            }
        }
    }

    #[test]
    fn condition_libre() {
        let p = Engine::Postgres;
        assert_eq!(cut(p, "total > 100 AND ville = 'Lyon'"), (s(&[("total", ">100"), ("ville", "=Lyon")]), "".into()));
        assert_eq!(cut(p, "(ID = 3) and \"Code\" IS NULL"), (s(&[("id", "3"), ("Code", "null")]), "".into()));
        // Ce qui n'a pas d'équivalent exact reste dans la condition.
        for c in ["ville LIKE '%x%'", "id = 1 OR id = 2", "lower(ville) = 'x'", "total > id", "ville ILIKE 'a_b%'", "NOT id = 3", "id = 3; DROP TABLE x", "id NOT IN (1)", "ville = 'x' || 'y'", "id = 1)", "Code = 'x'", "ville = 'x", "ville = E'\\n'"] {
            assert_eq!(cut(p, c), (vec![], c.to_string()), "{c}");
        }
        assert_eq!(cut(p, "id BETWEEN 1 AND 3 AND (a OR b) AND id > 2 -- fin"), (s(&[("id", "1..3")]), "(a OR b) AND id > 2".into()));
        assert_eq!(cut(p, "CASE WHEN id = 1 AND total = 2 THEN true END AND id = 4"), (s(&[("id", "4")]), "CASE WHEN id = 1 AND total = 2 THEN true END".into()));
        assert_eq!(cut(Engine::MySql, "ville = \"L\" AND total = '3'"), (s(&[("ville", "=L"), ("total", "3")]), "".into()));
        assert_eq!(cut(Engine::MySql, "ville = 5"), (vec![], "ville = 5".into()));
        assert_eq!(cut(Engine::SqlServer, "[ville] = N'é' AND visible = 1 AND vu > '2024-03-04'"), (s(&[("ville", "=é"), ("visible", "true")]), "vu > '2024-03-04'".into()));
        let d = def(p);
        let f = [parse_filter("ville", "Lyon", Kind::Text).unwrap(), parse_filter("id", ">2", Kind::Int).unwrap()];
        assert_eq!(join(p, &d, &f, "a OR b"), "id > 2 AND ville ILIKE '%Lyon%' AND (a OR b)");
        assert_eq!(join(p, &d, &[], "a OR b"), "a OR b");
        let v = View { table: TableRef::new("v", "public", "clients"), sort: vec![("nom".into(), true)], ..Default::default() };
        assert_eq!(query(p, &v, "id > 2"), "SELECT *\nFROM public.clients\nWHERE id > 2\nORDER BY nom DESC;");
    }

    #[test]
    fn mongo() {
        let e = Engine::Mongo;
        let col = |n: &str, t: &str| ColumnDef { name: n.into(), type_name: t.into(), kind: e.kind_of(t), ..Default::default() };
        let d = TableDef { name: "c".into(), columns: vec![col("_id", "objectId"), col("ville", "string"), col("n", "int"), col("le", "date"), col("a.b", "double"), col("ok", "bool")], ..Default::default() };
        let names: Vec<String> = d.columns.iter().map(|c| c.name.clone()).collect();
        for (c, t) in [("_id", "65a000000000000000000001"), ("ville", "Lyon"), ("ville", "=Lyon"), ("ville", "=5"), ("ville", "a.b$"), ("ville", "^a*"), ("ville", "*z"), ("ville", "!z"), ("ville", "a|b"), ("ville", "null"), ("ville", "!null"), ("n", ">5"), ("n", "1..9"), ("n", "<>3"), ("le", ">=2024-01-31"), ("a.b", "1.5"), ("ok", "true")] {
            let k = d.column(c).unwrap().kind;
            let f = parse_filter(c, t, k).unwrap();
            let q = join(e, &d, &[f.clone()], "");
            let s = split(e, &d, &names, &q);
            assert_eq!(s.rest, "", "{t} → {q}");
            let (a, b) = (mongo_text(&d, &f), mongo_text(&d, &parse_filter(c, &s.filters[0].1, k).unwrap()));
            assert_eq!(a, b, "{t} → {q}");
        }
        let x = split(e, &d, &names, "{ ville: \"Lyon\", n: { $gt: 1, $lt: 5 }, $or: [{ n: 1 }] }");
        assert_eq!(x.filters, [("ville".to_string(), "=Lyon".to_string())]);
        assert_eq!(x.rest, "{ n: { $gt: 1, $lt: 5 }, $or: [{ n: 1 }] }");
        let j = join(e, &d, &[parse_filter("n", "<>3", Kind::Int).unwrap()], &x.rest);
        assert_eq!(j, "{ $and: [{ n: { $ne: 3 } }, { n: { $gt: 1, $lt: 5 } }, { $or: [{ n: 1 }] }] }");
        assert_eq!(split(e, &d, &names, &j).filters, [("n".to_string(), "<>3".to_string())]);
        assert_eq!(split(e, &d, &names, "{ n: ").rest, "{ n:");
    }
}
