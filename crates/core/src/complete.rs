//! Aide à la frappe : complétion, condition de jointure, erreurs en direct,
//! description au survol et définition (REQ-02, REQ-03, REQ-13).
//! Tout part d'une copie du catalogue en mémoire : aucun accès réseau ici.

use crate::lexer::{lex, significant, statement_at, Tok, Token};
use crate::store::Snippet;
use crate::*;
use std::ops::Range;
use std::sync::Arc;

/// Catalogue en cache pour un onglet.
#[derive(Clone, Default)]
pub struct Catalog {
    pub engine: Engine,
    pub db: String,
    pub schema: String,
    pub schemas: Arc<Vec<String>>,
    /// Tables des schémas chargés, le schéma courant en premier.
    pub tables: Vec<Arc<Vec<TableDef>>>,
    pub routines: Vec<Arc<Vec<DbObject>>>,
}

impl Catalog {
    /// Charge ou relit le cache du schéma courant.
    pub async fn load(s: &Session, db: &str, schema: &str) -> Result<Catalog> {
        let mut c = Catalog { engine: s.engine(), db: db.into(), schema: schema.into(), ..Default::default() };
        if db.is_empty() && s.engine() == Engine::MySql {
            return Ok(c);
        }
        if s.engine().has_schemas() {
            c.schemas = s.schemas(db).await?;
        }
        c.tables.push(s.tables(db, schema).await?);
        for k in [ObjectKind::Function, ObjectKind::Procedure] {
            if s.driver.caps().kinds.contains(&k) {
                c.routines.push(s.objects(db, schema, k).await.unwrap_or_default());
            }
        }
        // Les autres schémas, s'ils ont déjà été ouverts.
        for x in c.schemas.iter().filter(|x| x.as_str() != schema) {
            c.tables.extend(s.cached_tables(db, x));
        }
        Ok(c)
    }
    pub fn all_tables(&self) -> impl Iterator<Item = &TableDef> {
        self.tables.iter().flat_map(|t| t.iter())
    }
    pub fn table(&self, schema: &str, name: &str) -> Option<&TableDef> {
        let hit = |t: &&TableDef| t.name.eq_ignore_ascii_case(name) && (schema.is_empty() || t.schema.is_empty() || t.schema.eq_ignore_ascii_case(schema));
        self.all_tables().find(hit)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SugKind {
    Keyword,
    Schema,
    Table,
    View,
    Column,
    Function,
    Alias,
    Join,
    Snippet,
    Operator,
}

impl SugKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Keyword => tr("mot-clé", "keyword"),
            Self::Schema => tr("schéma", "schema"),
            Self::Table => "table",
            Self::View => tr("vue", "view"),
            Self::Column => tr("colonne", "column"),
            Self::Function => tr("fonction", "function"),
            Self::Alias => "alias",
            Self::Join => tr("jointure", "join"),
            Self::Snippet => tr("extrait", "snippet"),
            Self::Operator => tr("opérateur", "operator"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub label: String,
    pub insert: String,
    pub kind: SugKind,
    pub detail: String,
    /// Texte à remplacer.
    pub range: Range<usize>,
}

/// Table citée dans une requête, avec son alias.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub schema: String,
    pub name: String,
    pub alias: String,
    /// Position du nom.
    pub range: Range<usize>,
}

impl Source {
    pub fn label(&self) -> &str {
        if self.alias.is_empty() {
            &self.name
        } else {
            &self.alias
        }
    }
}

const STOP: &[&str] = &[
    "WHERE", "JOIN", "INNER", "LEFT", "RIGHT", "FULL", "CROSS", "NATURAL", "ON", "USING", "GROUP", "ORDER", "HAVING", "LIMIT", "OFFSET", "FETCH", "UNION", "EXCEPT", "INTERSECT", "SET", "VALUES", "SELECT", "RETURNING", "WINDOW", "FOR", "WITH", "WHEN", "OUTER", "APPLY", "STRAIGHT_JOIN", "OPTION", "OUTPUT", "TABLESAMPLE", "LATERAL", "DEFAULT", "GO",
    "USE", "FORCE", "IGNORE", "PARTITION", "AND", "OR",
];

/// Tables et noms de CTE ou de sous-requêtes cités dans une instruction.
pub fn sources(src: &str, t: &[Token]) -> (Vec<Source>, Vec<String>) {
    let mut out = vec![];
    let mut virt = vec![];
    let mut k = 0;
    // `depth` où une liste FROM est en cours : la virgule y introduit une table.
    let mut lists: Vec<i32> = vec![];
    let mut depth = 0;
    let mut expect = false;
    while k < t.len() {
        let x = t[k].text(src);
        match x {
            "(" => {
                depth += 1;
                expect = false;
            }
            ")" => {
                lists.retain(|d| *d < depth);
                depth -= 1;
                // Alias d'une sous-requête.
                let mut j = k + 1;
                if t.get(j).is_some_and(|n| n.is(src, "AS")) {
                    j += 1;
                }
                if lists.contains(&depth) {
                    if let Some(a) = t.get(j).filter(|n| !STOP.iter().any(|s| n.is(src, s))).and_then(|n| n.ident(src)) {
                        virt.push(a);
                        k = j;
                    }
                }
            }
            "," if lists.last() == Some(&depth) => expect = true,
            ";" => {
                lists.clear();
                expect = false;
            }
            _ => {}
        }
        let w = t[k];
        if w.kind == Tok::Word && ["FROM", "JOIN", "UPDATE", "INTO", "APPLY", "STRAIGHT_JOIN"].iter().any(|s| w.is(src, s)) {
            // EXTRACT(x FROM y), SUBSTRING(a FROM b)… : pas une table.
            let func = w.is(src, "FROM") && depth > 0 && !select_at(src, &t[..k]);
            if !func && !t.get(k + 1).is_some_and(|n| n.is(src, "SET")) {
                expect = true;
                if w.is(src, "FROM") {
                    lists.push(depth);
                }
            }
            k += 1;
            continue;
        }
        if ["WHERE", "GROUP", "ORDER", "HAVING", "LIMIT", "SET", "SELECT", "VALUES"].iter().any(|s| w.is(src, s)) {
            lists.retain(|d| *d != depth);
            expect = false;
        }
        if w.is(src, "WITH") || (w.text(src) == "," && t.get(k + 2).is_some_and(|n| n.is(src, "AS")) && t.get(k + 3).is_some_and(|n| n.text(src) == "(")) {
            let j = if t.get(k + 1).is_some_and(|n| n.is(src, "RECURSIVE")) { k + 2 } else { k + 1 };
            if let Some(n) = t.get(j).and_then(|n| n.ident(src)) {
                virt.push(n);
            }
        }
        if expect && !["ONLY", "LATERAL", "IGNORE"].iter().any(|s| w.is(src, s)) {
            if let Some(mut name) = w.ident(src).filter(|_| !STOP.iter().any(|s| w.is(src, s))) {
                let mut schema = String::new();
                let mut range = w.start..w.end;
                while t.get(k + 1).is_some_and(|n| n.text(src) == ".") {
                    let Some(n) = t.get(k + 2).and_then(|n| n.ident(src)) else { break };
                    schema = std::mem::replace(&mut name, n);
                    k += 2;
                    range = t[k].start..t[k].end;
                }
                let mut j = k + 1;
                if t.get(j).is_some_and(|n| n.is(src, "AS")) {
                    j += 1;
                }
                let alias = t.get(j).filter(|n| !STOP.iter().any(|s| n.is(src, s))).and_then(|n| n.ident(src));
                if t.get(k + 1).is_some_and(|n| n.text(src) == "(") && alias.is_none() && !w.is(src, "INTO") {
                    // Fonction table, ou liste de colonnes d'un INSERT.
                    if t[..k].iter().rev().take(4).any(|n| n.is(src, "INTO")) {
                        out.push(Source { schema, name, alias: String::new(), range });
                    } else {
                        virt.push(name);
                    }
                } else {
                    if alias.is_some() {
                        k = j;
                    }
                    out.push(Source { schema, name, alias: alias.unwrap_or_default(), range });
                }
                expect = false;
            }
        }
        k += 1;
    }
    (out, virt)
}

/// La parenthèse ouverte la plus proche contient un SELECT ou un DELETE.
fn select_at(src: &str, t: &[Token]) -> bool {
    let mut d = 0;
    for x in t.iter().rev() {
        match x.text(src) {
            ")" => d += 1,
            "(" if d == 0 => return false,
            "(" => d -= 1,
            _ if d == 0 && (x.is(src, "SELECT") || x.is(src, "DELETE")) => return true,
            _ => {}
        }
    }
    true
}

/// Alias court pour une table : initiales des mots.
pub fn short_alias(name: &str, used: &[String]) -> String {
    let words: Vec<&str> = name.split(|c: char| c == '_' || c == '-' || c == ' ').filter(|w| !w.is_empty()).collect();
    let mut a: String = if words.len() > 1 { words.iter().filter_map(|w| w.chars().next()).collect() } else { name.chars().take(1).collect() };
    a = a.to_lowercase();
    if !a.starts_with(|c: char| c.is_alphabetic()) || matches!(a.as_str(), "as" | "on" | "or" | "in" | "is" | "to" | "by" | "if") {
        a = "t".into();
    }
    if used.iter().any(|u| u.eq_ignore_ascii_case(&a)) {
        let base = a.clone();
        for n in 3..=name.chars().count().min(6) {
            let x: String = name.chars().take(n).collect::<String>().to_lowercase();
            if x.chars().all(|c| c.is_ascii_alphanumeric()) && !used.contains(&x) && words.len() == 1 && n >= 3 {
                return x;
            }
        }
        for i in 2.. {
            a = format!("{base}{i}");
            if !used.contains(&a) {
                break;
            }
        }
    }
    a
}

/// Condition de jointure entre deux tables d'après les clés étrangères.
pub fn join_condition(e: Engine, a: &TableDef, la: &str, b: &TableDef, lb: &str) -> Vec<String> {
    let mut v = vec![];
    let mut push = |from: &TableDef, lf: &str, to: &TableDef, lt: &str| {
        for f in &from.foreign_keys {
            if f.ref_table == to.name && (f.ref_schema.is_empty() || to.schema.is_empty() || f.ref_schema == to.schema) {
                v.push(f.columns.iter().zip(&f.ref_columns).map(|(x, y)| format!("{}.{} = {}.{}", e.ident(lf), e.ident(x), e.ident(lt), e.ident(y))).collect::<Vec<_>>().join(" AND "));
            }
        }
    };
    push(a, la, b, lb);
    if a.name != b.name || la != lb {
        push(b, lb, a, la);
    }
    v
}

fn score(label: &str, prefix: &str) -> Option<u8> {
    if prefix.is_empty() {
        return Some(1);
    }
    let l = label.to_lowercase();
    if l.starts_with(prefix) {
        Some(0)
    } else if l.split('_').any(|w| w.starts_with(prefix)) {
        Some(1)
    } else if prefix.len() > 1 && l.contains(prefix) {
        Some(2)
    } else {
        None
    }
}

const MAX: usize = 200;

/// Propositions à la position du curseur.
pub fn complete(cat: &Catalog, src: &str, cursor: usize, snippets: &[Snippet]) -> Vec<Suggestion> {
    let cursor = cursor.min(src.len());
    if cat.engine == Engine::Mongo {
        return complete_mongo(cat, src, cursor, snippets);
    }
    let e = cat.engine;
    let st = statement_at(src, e, cursor).unwrap_or(0..src.len());
    // Une instruction en cours de frappe après la dernière commence là où l'autre finit.
    let st = if cursor > st.end && src[st.end..cursor].contains(';') { cursor..src.len() } else { st.start.min(cursor)..st.end.max(cursor) };
    let stmt = &src[st.clone()];
    let cur = cursor - st.start;
    let all = lex(stmt, e);
    if all.iter().any(|t| t.start < cur && cur <= t.end && (matches!(t.kind, Tok::Str | Tok::Comment) && !(cur == t.end && ends_closed(t.text(stmt))))) {
        return vec![];
    }
    let toks: Vec<Token> = all.into_iter().filter(|t| !matches!(t.kind, Tok::Space | Tok::Comment)).collect();
    let mut before: Vec<Token> = toks.iter().copied().take_while(|t| t.start < cur).collect();
    let mut prefix = String::new();
    let mut from = cur;
    if let Some(l) = before.last().copied() {
        if l.end >= cur && matches!(l.kind, Tok::Word | Tok::Quoted) {
            prefix = stmt[l.start..cur].trim_start_matches(['"', '`', '[']).to_lowercase();
            from = l.start;
            before.pop();
        }
    }
    let range = st.start + from..cursor;
    let mut out: Vec<(u8, u8, Suggestion)> = vec![];
    let mut add = |rank: u8, label: &str, insert: String, kind: SugKind, detail: String| {
        if let Some(s) = score(label, &prefix) {
            out.push((s, rank, Suggestion { label: label.into(), insert, kind, detail, range: range.clone() }));
        }
    };
    let (srcs, virt) = sources(stmt, &toks);
    let last = before.last().map(|t| t.text(stmt)).unwrap_or("").to_string();

    // Après un point : colonnes d'un alias, ou tables d'un schéma.
    if last == "." {
        let owner = before.len().checked_sub(2).and_then(|i| before[i].ident(stmt)).unwrap_or_default();
        let mut found = false;
        for s in srcs.iter().filter(|s| s.label().eq_ignore_ascii_case(&owner) || s.name.eq_ignore_ascii_case(&owner)) {
            if let Some(t) = cat.table(&s.schema, &s.name) {
                found = true;
                for c in &t.columns {
                    add(0, &c.name, e.ident(&c.name), SugKind::Column, c.type_name.clone());
                }
                break;
            }
        }
        if !found {
            for t in cat.all_tables().filter(|t| t.schema.eq_ignore_ascii_case(&owner)) {
                add(0, &t.name, e.ident(&t.name), if t.view { SugKind::View } else { SugKind::Table }, t.comment.clone());
            }
            for r in cat.routines.iter().flat_map(|r| r.iter()).filter(|r| r.schema.eq_ignore_ascii_case(&owner)) {
                add(1, &r.name, format!("{}(", e.ident(&r.name)), SugKind::Function, r.detail.clone());
            }
            if let Some(t) = cat.table("", &owner) {
                for c in &t.columns {
                    add(0, &c.name, e.ident(&c.name), SugKind::Column, c.type_name.clone());
                }
            }
        }
        return finish(out);
    }

    let up = last.to_ascii_uppercase();
    let clause = before.iter().rev().find(|t| ["SELECT", "FROM", "JOIN", "ON", "WHERE", "SET", "INTO", "UPDATE", "BY", "HAVING", "VALUES", "TABLE", "LIMIT", "USING", "RETURNING", "EXEC", "EXECUTE", "CALL"].iter().any(|w| t.is(stmt, w))).map(|t| t.text(stmt).to_ascii_uppercase()).unwrap_or_default();
    let wants_table = matches!(up.as_str(), "FROM" | "JOIN" | "INTO" | "UPDATE" | "TABLE" | "APPLY" | "DESCRIBE" | "TRUNCATE") || (up == "," && clause == "FROM");

    // Après JOIN : la table et sa condition d'un seul coup.
    let used: Vec<String> = srcs.iter().filter(|s| !(s.range.start < cur && cur <= s.range.end)).map(|s| s.label().to_string()).collect();
    let known: Vec<(&Source, &TableDef)> = srcs.iter().filter(|s| !(s.range.start < cur && cur <= s.range.end)).filter_map(|s| cat.table(&s.schema, &s.name).map(|t| (s, t))).collect();
    if up == "JOIN" {
        let mut n = 0;
        for t in cat.all_tables().filter(|t| !t.view) {
            for (s, o) in &known {
                let a = short_alias(&t.name, &used);
                for c in join_condition(e, t, &a, o, s.label()) {
                    let name = if t.schema == cat.schema { e.ident(&t.name) } else { e.table(&t.schema, &t.name) };
                    add(0, &format!("{} {a} ON {c}", t.name), format!("{name} {a} ON {c}"), SugKind::Join, tr("clé étrangère", "foreign key").into());
                    n += 1;
                }
            }
            if n > 60 {
                break;
            }
        }
    }
    // Après ON : la condition entre la table jointe et les précédentes.
    if up == "ON" {
        let prev = srcs.iter().filter(|s| s.range.end <= cur).max_by_key(|s| s.range.start);
        if let Some((s, t)) = prev.and_then(|s| cat.table(&s.schema, &s.name).map(|t| (s, t))) {
            for (o, u) in known.iter().filter(|(o, _)| o.range != s.range) {
                for c in join_condition(e, t, s.label(), u, o.label()) {
                    add(0, &c, c.clone(), SugKind::Join, tr("clé étrangère", "foreign key").into());
                }
            }
        }
    }
    if wants_table {
        for t in cat.all_tables() {
            let own = t.schema == cat.schema || t.schema.is_empty();
            let name = if own { e.ident(&t.name) } else { e.table(&t.schema, &t.name) };
            add(if own { 1 } else { 2 }, &t.name, name, if t.view { SugKind::View } else { SugKind::Table }, if own { t.comment.clone() } else { t.schema.clone() });
        }
        for s in cat.schemas.iter() {
            add(3, s, e.ident(s), SugKind::Schema, String::new());
        }
        for v in &virt {
            add(0, v, e.ident(v), SugKind::Table, "WITH".into());
        }
        if matches!(up.as_str(), "FROM" | "INTO" | "TABLE") {
            for k in ["SELECT", "ONLY", "IF EXISTS", "LATERAL"] {
                add(5, k, k.into(), SugKind::Keyword, String::new());
            }
        }
        return finish(out);
    }

    let columns = !matches!(clause.as_str(), "" | "LIMIT" | "TABLE") && !(clause == "FROM" || clause == "JOIN") || matches!(up.as_str(), "SELECT" | "WHERE" | "AND" | "OR" | "BY" | "ON" | "SET");
    if columns {
        // Une même colonne dans deux tables doit être préfixée.
        let mut seen = std::collections::HashMap::<&str, usize>::new();
        for (_, t) in &known {
            for c in &t.columns {
                *seen.entry(&c.name).or_default() += 1;
            }
        }
        let qualify = known.len() > 1;
        for (s, t) in &known {
            for c in &t.columns {
                let insert = if qualify && seen[c.name.as_str()] > 1 { format!("{}.{}", e.ident(s.label()), e.ident(&c.name)) } else { e.ident(&c.name) };
                add(0, &c.name, insert, SugKind::Column, if qualify { format!("{} · {}", s.label(), c.type_name) } else { c.type_name.clone() });
            }
        }
        for s in &srcs {
            if !s.label().is_empty() && s.range.start != from {
                add(1, s.label(), e.ident(s.label()), SugKind::Alias, s.name.clone());
            }
        }
        for v in &virt {
            add(1, v, e.ident(v), SugKind::Alias, String::new());
        }
        for f in e.functions() {
            add(3, f, format!("{f}("), SugKind::Function, String::new());
        }
        for r in cat.routines.iter().flat_map(|r| r.iter()) {
            add(2, &r.name, format!("{}(", e.table(if r.schema == cat.schema && e != Engine::SqlServer { "" } else { &r.schema }, &r.name)), SugKind::Function, r.detail.clone());
        }
    }
    if matches!(clause.as_str(), "EXEC" | "EXECUTE" | "CALL") {
        for r in cat.routines.iter().flat_map(|r| r.iter()).filter(|r| r.kind == ObjectKind::Procedure) {
            add(0, &r.name, e.table(if r.schema == cat.schema { "" } else { &r.schema }, &r.name), SugKind::Function, r.detail.clone());
        }
    }
    if known.is_empty() && !prefix.is_empty() {
        // SELECT écrit avant FROM : les tables restent utiles.
        for t in cat.all_tables().take(2000) {
            add(4, &t.name, e.ident(&t.name), SugKind::Table, String::new());
        }
    }
    for k in e.keywords() {
        add(if columns { 4 } else { 1 }, k, k.to_string(), SugKind::Keyword, String::new());
    }
    if !prefix.is_empty() {
        for s in snippets {
            add(5, &s.name, s.body.clone(), SugKind::Snippet, s.body.lines().next().unwrap_or("").into());
        }
    }
    finish(out)
}

fn ends_closed(s: &str) -> bool {
    s.len() > 1 && (s.ends_with('\'') || s.ends_with("*/"))
}

fn finish(mut v: Vec<(u8, u8, Suggestion)>) -> Vec<Suggestion> {
    v.sort_by(|a, b| (a.2.kind != SugKind::Join, a.0.min(1), a.1, a.0, &a.2.label).cmp(&(b.2.kind != SugKind::Join, b.0.min(1), b.1, b.0, &b.2.label)));
    let mut seen = std::collections::HashSet::new();
    v.into_iter().map(|x| x.2).filter(|s| seen.insert((s.label.clone(), s.insert.clone()))).take(MAX).collect()
}

// ------------------------------------------------ MongoDB

pub const MONGO_METHODS: &[(&str, &str)] = &[
    ("find", "find({ $1 })"),
    ("findOne", "findOne({ $1 })"),
    ("aggregate", "aggregate([\n  { $match: { $1 } }\n])"),
    ("countDocuments", "countDocuments({ $1 })"),
    ("distinct", "distinct(\"$1\")"),
    ("insertOne", "insertOne({ $1 })"),
    ("insertMany", "insertMany([{ $1 }])"),
    ("updateOne", "updateOne({ $1 }, { $set: { } })"),
    ("updateMany", "updateMany({ $1 }, { $set: { } })"),
    ("replaceOne", "replaceOne({ $1 }, { })"),
    ("deleteOne", "deleteOne({ $1 })"),
    ("deleteMany", "deleteMany({ $1 })"),
    ("createIndex", "createIndex({ $1: 1 })"),
    ("getIndexes", "getIndexes()"),
    ("dropIndex", "dropIndex(\"$1\")"),
    ("drop", "drop()"),
    ("stats", "stats()"),
];

pub const MONGO_OPS: &[&str] = &[
    "$eq", "$ne", "$gt", "$gte", "$lt", "$lte", "$in", "$nin", "$and", "$or", "$nor", "$not", "$exists", "$type", "$regex", "$options", "$expr", "$elemMatch", "$size", "$all", "$mod", "$text", "$set", "$unset", "$inc", "$push", "$pull", "$addToSet", "$rename", "$match", "$project", "$group", "$sort", "$limit", "$skip", "$unwind", "$lookup", "$addFields", "$count",
    "$facet", "$bucket", "$bucketAuto", "$sortByCount", "$replaceRoot", "$sample", "$unionWith", "$graphLookup", "$merge", "$out", "$sum", "$avg", "$min", "$max", "$first", "$last", "$cond", "$ifNull", "$switch", "$dateToString", "$dateTrunc", "$year", "$month", "$dayOfMonth", "$concat", "$toUpper", "$toLower", "$toString", "$toInt", "$toDouble", "$toDate", "$toObjectId",
    "$multiply", "$divide", "$subtract", "$add", "$round", "$arrayElemAt", "$filter", "$map", "$reduce", "$setWindowFields", "$densify", "$fill",
];

fn mongo_collection(src: &str, t: &[Token]) -> Option<String> {
    let i = t.iter().rposition(|x| x.is(src, "db"))?;
    let mut name = vec![];
    let mut k = i + 1;
    while k + 1 < t.len() {
        match t[k].text(src) {
            "." => {
                let id = t[k + 1].text(src);
                if t.get(k + 2).is_some_and(|x| x.text(src) == "(") {
                    if id == "getCollection" {
                        return Some(t.get(k + 3)?.text(src).trim_matches(['"', '\'']).into());
                    }
                    break;
                }
                name.push(id.to_string());
                k += 2;
            }
            "[" => {
                name.push(t[k + 1].text(src).trim_matches(['"', '\'']).into());
                k += 3;
            }
            _ => break,
        }
    }
    (!name.is_empty()).then(|| name.join("."))
}

fn complete_mongo(cat: &Catalog, src: &str, cursor: usize, snippets: &[Snippet]) -> Vec<Suggestion> {
    let head = &src[..cursor];
    // Préfixe : lettres, chiffres, `$`, `_` et points d'un chemin de champ.
    let word = head.char_indices().rev().take_while(|(_, c)| c.is_alphanumeric() || matches!(c, '_' | '$')).last().map_or(cursor, |x| x.0);
    let prefix = head[word..].to_lowercase();
    let mut out: Vec<(u8, u8, Suggestion)> = vec![];
    let mut add = |rank: u8, label: &str, insert: String, kind: SugKind, detail: &str| {
        if let Some(s) = score(label, &prefix) {
            out.push((s, rank, Suggestion { label: label.into(), insert, kind, detail: detail.into(), range: word..cursor }));
        }
    };
    let t = significant(&head[..word], Engine::Mongo);
    let txt = |i: usize| t.len().checked_sub(i).map(|k| t[k].text(head)).unwrap_or("");
    let last = txt(1);
    let depth: i32 = t.iter().map(|x| match x.text(head) { "(" | "{" | "[" => 1, ")" | "}" | "]" => -1, _ => 0 }).sum();
    if last == "." && depth <= 0 {
        if txt(2) == "db" {
            for t in cat.all_tables() {
                let plain = t.name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.');
                add(0, &t.name, if plain { t.name.clone() } else { format!("getCollection({})", serde_json::Value::String(t.name.clone())) }, SugKind::Table, "");
            }
            for f in ["getCollection(", "runCommand({ ", "adminCommand({ ", "createCollection(", "createView(", "stats()", "getSiblingDB("] {
                add(1, f, f.into(), SugKind::Function, "");
            }
        } else if txt(2) == ")" {
            for f in ["sort({ ", "limit(", "skip(", "projection({ ", "count()", "explain()", "toArray()"] {
                add(0, f, f.into(), SugKind::Function, "");
            }
        } else {
            for (n, body) in MONGO_METHODS {
                add(0, n, body.replace("$1", ""), SugKind::Function, "");
            }
        }
        return finish(out);
    }
    if depth <= 0 {
        for k in ["db.", "show dbs", "show collections", "use "] {
            add(0, k, k.into(), SugKind::Keyword, "");
        }
        for s in snippets {
            add(1, &s.name, s.body.clone(), SugKind::Snippet, "");
        }
        return finish(out);
    }
    if prefix.starts_with('$') && !head[..word].ends_with(['"', '\'']) {
        // Les 19 premiers servent aux filtres ; un pipeline les emploie tous.
        let agg = head.contains(".aggregate");
        for (i, o) in MONGO_OPS.iter().enumerate() {
            add((!agg && i >= 19) as u8, o, o.to_string(), SugKind::Operator, "");
        }
        return finish(out);
    }
    let coll = mongo_collection(head, &t);
    let quoted = head[..word].ends_with(['"', '\'']);
    if let Some(t) = coll.and_then(|c| cat.table("", &c)) {
        for c in &t.columns {
            // Un chemin `a.b` doit être entre guillemets.
            let ins = if c.name.contains('.') && !quoted && !prefix.starts_with('$') { format!("\"{}\"", c.name) } else if prefix.starts_with('$') { format!("${}", c.name) } else { c.name.clone() };
            add(0, &if prefix.starts_with('$') { format!("${}", c.name) } else { c.name.clone() }, ins, SugKind::Column, &c.type_name);
        }
    }
    if !quoted {
        for o in MONGO_OPS {
            add(2, o, o.to_string(), SugKind::Operator, "");
        }
        for f in ["ObjectId(\"\")", "ISODate(\"\")", "NumberDecimal(\"\")", "NumberLong(\"\")", "UUID(\"\")", "true", "false", "null"] {
            add(3, f, f.into(), SugKind::Function, "");
        }
    }
    finish(out)
}

// ------------------------------------------------ erreurs pendant la frappe

#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub range: Range<usize>,
    pub message: String,
    pub error: bool,
}

/// Premiers mots possibles d'une instruction, tous moteurs confondus.
const STARTS: &[&str] = &[
    "ABORT", "ALTER", "ANALYZE", "BACKUP", "BEGIN", "BINLOG", "BREAK", "BULK", "CACHE", "CALL", "CASE", "CHANGE", "CHECK", "CHECKPOINT", "CHECKSUM", "CLONE", "CLOSE", "CLUSTER", "COMMENT", "COMMIT", "CONTINUE", "COPY", "CREATE", "DBCC", "DEALLOCATE", "DECLARE", "DELIMITER",
    "DENY", "DESC", "DESCRIBE", "DISABLE", "DISCARD", "DO", "DROP", "ELSE", "ENABLE", "END", "EXEC", "EXECUTE", "EXPLAIN", "FETCH", "FLUSH", "GET", "GO", "GOTO", "GRANT", "HANDLER", "HELP", "IF", "IMPORT", "INSTALL", "KILL", "LISTEN", "LOAD", "LOCK", "MERGE", "MOVE", "NOTIFY",
    "OPEN", "OPTIMIZE", "PREPARE", "PRINT", "PURGE", "RAISERROR", "READTEXT", "REASSIGN", "RECONFIGURE", "REFRESH", "REINDEX", "RELEASE", "RENAME", "REPAIR", "REPLACE", "RESET", "RESIGNAL", "RESTART", "RESTORE", "RETURN", "REVERT", "REVOKE", "ROLLBACK", "SAVE", "SAVEPOINT",
    "SECURITY", "SET", "SHOW", "SHUTDOWN", "SIGNAL", "SOURCE", "START", "STOP", "TABLE", "THROW", "TRUNCATE", "UNINSTALL", "UNLISTEN", "UNLOCK", "USE", "VACUUM", "VALUES", "WAITFOR", "WHILE", "XA",
];

pub fn diagnose(cat: &Catalog, src: &str) -> Vec<Diagnostic> {
    let e = cat.engine;
    let mut out = vec![];
    for r in lexer::split(src, e) {
        let stmt = &src[r.clone()];
        let mut push = |a: usize, b: usize, message: String, error: bool| out.push(Diagnostic { range: r.start + a..r.start + b.max(a), message, error });
        let toks = lex(stmt, e);
        // Parenthèses et chaînes.
        let mut stack: Vec<Token> = vec![];
        let mut broken = false;
        for t in &toks {
            let x = t.text(stmt);
            match x {
                "(" | "[" | "{" => stack.push(*t),
                ")" | "]" | "}" => {
                    let want = match x { ")" => "(", "]" => "[", _ => "{" };
                    if stack.pop().is_none_or(|o| o.text(stmt) != want) {
                        push(t.start, t.end, format!("« {x} » {}", tr("sans ouverture", "without an opening")), true);
                        broken = true;
                        stack.clear();
                    }
                }
                _ if t.kind == Tok::Str && x.len() < 2 || (t.kind == Tok::Str && x.starts_with('\'') && !x.ends_with('\'')) => {
                    push(t.start, t.end, tr("Chaîne non fermée", "Unclosed string").into(), true);
                    broken = true;
                }
                _ => {}
            }
        }
        if let Some(t) = stack.first() {
            push(t.start, t.end, format!("« {} » {}", t.text(stmt), tr("non fermé", "not closed")), true);
            broken = true;
        }
        if broken {
            continue;
        }
        if e == Engine::Mongo {
            let p = mongo_lang::params(stmt).into_iter().map(|p| (p, bson::Bson::Null)).collect();
            match mongo_lang::parse(stmt, &p) {
                Err(x) => {
                    let at = floor(stmt, x.position.unwrap_or(0));
                    push(at, word_end(stmt, at), x.message, true);
                }
                Ok(_) => {
                    let sig = significant(stmt, e);
                    if let Some(c) = mongo_collection(stmt, &sig) {
                        let reads = [".find", ".aggregate", ".count", ".distinct", ".update", ".delete", ".drop"].iter().any(|m| stmt.contains(m));
                        if !cat.tables.is_empty() && reads && cat.table("", &c).is_none() {
                            let at = stmt.find(&c).unwrap_or(0);
                            push(at, at + c.len(), format!("{} « {c} »", tr("Collection inconnue :", "Unknown collection:")), false);
                        }
                    }
                }
            }
            continue;
        }
        let sig: Vec<Token> = toks.into_iter().filter(|t| !matches!(t.kind, Tok::Space | Tok::Comment)).collect();
        let first = sig.first().map(|t| t.text(stmt).to_ascii_uppercase()).unwrap_or_default();
        if !matches!(first.as_str(), "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "WITH") {
            if let Some(t) = sig.first().filter(|t| t.kind == Tok::Word && !STARTS.contains(&first.as_str())) {
                // SQL Server accepte un nom de procédure seul, d'où un simple avertissement.
                if e != Engine::SqlServer || sig.len() > 1 {
                    push(t.start, t.end, format!("{} « {} »", tr("Instruction inconnue :", "Unknown statement:"), t.text(stmt)), false);
                }
            }
            continue;
        }
        if let Some((at, m)) = parse_error(e, stmt) {
            push(at, word_end(stmt, at), m, true);
            continue;
        }
        if cat.tables.is_empty() {
            continue;
        }
        let (srcs, virt) = sources(stmt, &sig);
        let is_virt = |n: &str| virt.iter().any(|v| v.eq_ignore_ascii_case(n));
        for s in &srcs {
            let other = !s.schema.is_empty() && !s.schema.eq_ignore_ascii_case(&cat.schema);
            if !other && !is_virt(&s.name) && !s.name.starts_with(['#', '@']) && cat.table(&s.schema, &s.name).is_none() && !(e == Engine::Postgres && s.name.starts_with("pg_")) {
                push(s.range.start, s.range.end, format!("{} « {} »", tr("Table inconnue :", "Unknown table:"), s.name), false);
            }
        }
        for w in sig.windows(3) {
            if w[1].text(stmt) != "." || w[2].text(stmt) == "*" {
                continue;
            }
            let (Some(o), Some(c)) = (w[0].ident(stmt), w[2].ident(stmt)) else { continue };
            if let Some(t) = srcs.iter().find(|s| s.label().eq_ignore_ascii_case(&o) && s.range.start != w[2].start).and_then(|s| cat.table(&s.schema, &s.name)) {
                if t.column(&c).is_none() && !(e == Engine::Postgres && matches!(c.as_str(), "ctid" | "xmin" | "tableoid")) {
                    push(w[2].start, w[2].end, format!("{} « {c} » ({})", tr("Colonne inconnue :", "Unknown column:"), t.name), false);
                }
            }
        }
    }
    out
}

pub fn dialect(e: Engine) -> Box<dyn sqlparser::dialect::Dialect> {
    use sqlparser::dialect::*;
    match e {
        Engine::MySql => Box::new(MySqlDialect {}),
        Engine::SqlServer => Box::new(MsSqlDialect {}),
        _ => Box::new(PostgreSqlDialect {}),
    }
}

/// Position et message d'une erreur de syntaxe.
fn parse_error(e: Engine, stmt: &str) -> Option<(usize, String)> {
    // Même longueur : les positions restent justes.
    let sql = lexer::replace_params(stmt, e, |n| format!("_{n}"));
    let m = match sqlparser::parser::Parser::parse_sql(&*dialect(e), &sql) {
        Ok(_) => return None,
        Err(m) => m.to_string(),
    };
    let m = m.trim_start_matches("sql parser error: ").to_string();
    let (text, at) = match m.rfind(" at Line: ") {
        Some(i) => {
            let nums: Vec<usize> = m[i..].split(|c: char| !c.is_ascii_digit()).filter_map(|x| x.parse().ok()).collect();
            let (l, c) = (*nums.first()?, *nums.get(1)?);
            let start: usize = stmt.split_inclusive('\n').take(l.saturating_sub(1)).map(|x| x.len()).sum();
            let col = stmt[start..].char_indices().nth(c.saturating_sub(1)).map_or(stmt.len() - start, |x| x.0);
            (m[..i].to_string(), start + col)
        }
        None => (m, stmt.len()),
    };
    let text = match text.strip_prefix("Expected: ").and_then(|x| x.split_once(", found: ")) {
        Some((a, b)) => format!("{} {a} — {} {b}", tr("Attendu :", "Expected:"), tr("trouvé :", "found:")),
        None => text,
    };
    Some((at.min(stmt.len()), text))
}

fn floor(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}
fn word_end(s: &str, at: usize) -> usize {
    let n = s[at..].find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(s.len() - at);
    at + n.max(s[at..].chars().next().map_or(0, |c| c.len_utf8()))
}

// ------------------------------------------------ survol et définition

#[derive(Clone, Debug, PartialEq)]
pub struct Hover {
    pub range: Range<usize>,
    /// Markdown court.
    pub text: String,
    /// Objet à ouvrir par « aller à la définition ».
    pub target: Option<DbObject>,
}

pub fn hover(cat: &Catalog, src: &str, at: usize) -> Option<Hover> {
    let e = cat.engine;
    let st = statement_at(src, e, at)?;
    let stmt = &src[st.clone()];
    let pos = at.checked_sub(st.start)?;
    let toks = significant(stmt, e);
    let k = toks.iter().position(|t| t.start <= pos && pos <= t.end && matches!(t.kind, Tok::Word | Tok::Quoted))?;
    let name = toks[k].ident(stmt)?;
    let range = st.start + toks[k].start..st.start + toks[k].end;
    let owner = (k >= 2 && toks[k - 1].text(stmt) == ".").then(|| toks[k - 2].ident(stmt)).flatten();
    let obj = |t: &TableDef| DbObject::new(if e == Engine::Mongo { ObjectKind::Collection } else if t.view { ObjectKind::View } else { ObjectKind::Table }, &t.schema, &t.name);
    let table = |t: &TableDef| {
        let mut s = format!("**{}** — {}", e.table(&t.schema, &t.name), if t.view { tr("vue", "view") } else { "table" });
        if !t.comment.is_empty() {
            s += &format!("\n\n{}", t.comment);
        }
        for c in t.columns.iter().take(25) {
            s += &format!("\n- `{}` {}{}{}", c.name, c.type_name, if t.primary_key.contains(&c.name) { " 🔑" } else { "" }, if c.nullable { "" } else { " NOT NULL" });
        }
        if t.columns.len() > 25 {
            s += "\n- …";
        }
        s
    };
    let column = |t: &TableDef, c: &ColumnDef| {
        let mut s = format!("**{}.{}** — `{}`{}", t.name, c.name, c.type_name, if c.nullable { "" } else { " NOT NULL" });
        if t.primary_key.contains(&c.name) {
            s += &format!("\n\n{}", tr("Clé primaire", "Primary key"));
        }
        if let Some(f) = t.foreign_keys.iter().find(|f| f.columns.contains(&c.name)) {
            s += &format!("\n\n→ {}.{}", f.ref_table, f.ref_columns.join(", "));
        }
        if let Some(d) = &c.default {
            s += &format!("\n\nDEFAULT `{d}`");
        }
        if !c.comment.is_empty() {
            s += &format!("\n\n{}", c.comment);
        }
        s
    };
    if e == Engine::Mongo {
        if let Some(t) = cat.table("", &name) {
            return Some(Hover { range, text: table(t), target: Some(obj(t)) });
        }
        let t = cat.table("", &mongo_collection(stmt, &toks)?)?;
        return Some(Hover { range, text: column(t, t.column(&name)?), target: Some(obj(t)) });
    }
    let (srcs, _) = sources(stmt, &toks);
    if let Some(o) = &owner {
        if let Some(s) = srcs.iter().find(|s| s.label().eq_ignore_ascii_case(o) && s.range.start != toks[k].start) {
            let t = cat.table(&s.schema, &s.name)?;
            return Some(Hover { range, text: column(t, t.column(&name)?), target: Some(obj(t)) });
        }
        if let Some(t) = cat.table(o, &name) {
            return Some(Hover { range, text: table(t), target: Some(obj(t)) });
        }
    }
    if let Some(s) = srcs.iter().find(|s| s.label().eq_ignore_ascii_case(&name) || s.name.eq_ignore_ascii_case(&name)) {
        if let Some(t) = cat.table(&s.schema, &s.name) {
            return Some(Hover { range, text: table(t), target: Some(obj(t)) });
        }
    }
    for s in &srcs {
        if let Some((t, c)) = cat.table(&s.schema, &s.name).and_then(|t| t.column(&name).map(|c| (t, c))) {
            return Some(Hover { range, text: column(t, c), target: Some(obj(t)) });
        }
    }
    if let Some(r) = cat.routines.iter().flat_map(|r| r.iter()).find(|r| r.name.eq_ignore_ascii_case(&name)) {
        return Some(Hover { range, text: format!("**{}**({}) — {}\n\n{}", e.table(&r.schema, &r.name), r.detail, r.kind.sql().to_lowercase(), r.comment), target: Some(r.clone()) });
    }
    cat.table("", &name).map(|t| Hover { range, text: table(t), target: Some(obj(t)) })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub fn cat(e: Engine) -> Catalog {
        let s = e.default_schema();
        let col = |n: &str, t: &str| ColumnDef { name: n.into(), type_name: t.into(), kind: e.kind_of(t), nullable: n != "id", ..Default::default() };
        let clients = TableDef { schema: s.into(), name: "clients".into(), columns: vec![col("id", "int"), col("nom", "varchar(80)"), col("ville", "varchar(80)"), col("visible", "boolean"), col("date_visite", "date")], primary_key: vec!["id".into()], ..Default::default() };
        let commandes = TableDef {
            schema: s.into(),
            name: "commandes".into(),
            columns: vec![col("id", "int"), col("client_id", "int"), col("montant", "decimal(10,2)"), col("date", "date")],
            primary_key: vec!["id".into()],
            foreign_keys: vec![ForeignKey { name: "fk".into(), columns: vec!["client_id".into()], ref_schema: s.into(), ref_table: "clients".into(), ref_columns: vec!["id".into()], ..Default::default() }],
            ..Default::default()
        };
        Catalog { engine: e, db: "ventes".into(), schema: s.into(), schemas: Arc::new(vec!["public".into(), "archive".into()]), tables: vec![Arc::new(vec![clients, commandes])], routines: vec![] }
    }
    fn c(sql: &str) -> Vec<Suggestion> {
        let at = sql.find('|').unwrap();
        complete(&cat(Engine::Postgres), &sql.replace('|', ""), at, &[])
    }
    #[test]
    fn colonnes_d_un_alias() {
        let v = c("SELECT c.nom FROM clients c JOIN commandes cmd ON cmd.client_id = c.id WHERE c.vi|");
        assert_eq!(v.iter().take(3).map(|s| s.label.as_str()).collect::<Vec<_>>(), ["ville", "visible", "date_visite"]);
        assert_eq!(&"SELECT c.nom FROM clients c JOIN commandes cmd ON cmd.client_id = c.id WHERE c.vi"[v[0].range.clone()], "vi");
    }
    #[test]
    fn jointures() {
        assert_eq!(c("SELECT * FROM clients c JOIN |")[0].insert, "commandes co ON co.client_id = c.id".replace("co", &short_alias("commandes", &["c".into()])).replace(&format!("{}mmandes", short_alias("commandes", &["c".into()])), "commandes"));
        assert_eq!(c("SELECT * FROM clients c JOIN commandes cmd ON |")[0].insert, "cmd.client_id = c.id");
        assert_eq!(c("SELECT * FROM clients c JOIN commandes cmd ON | WHERE 1=1")[0].insert, "cmd.client_id = c.id");
    }
    #[test]
    fn contextes() {
        assert_eq!(c("SELECT * FROM cl|")[0].label, "clients");
        assert_eq!(c("SELECT * FROM public.|").len(), 2);
        assert!(c("SELECT mon| FROM commandes")[0].label == "montant");
        assert!(c("SEL|").iter().any(|s| s.label == "SELECT"));
        assert!(c("SELECT 'cl|'").is_empty());
        assert!(c("SELECT 1; SELECT * FROM comm|").iter().any(|s| s.label == "commandes"));
        assert_eq!(c("INSERT INTO clients (no|").first().unwrap().label, "nom");
        assert!(c("WITH x AS (SELECT 1) SELECT * FROM |").iter().any(|s| s.label == "x"));
        assert!(c("SELECT s.* FROM (SELECT nom FROM clients) s, comm|").iter().any(|s| s.label == "commandes"));
    }
    #[test]
    fn mongo() {
        let k = cat(Engine::Mongo);
        let m = |s: &str| complete(&k, &s.replace('|', ""), s.find('|').unwrap(), &[]);
        assert_eq!(m("db.cl|")[0].label, "clients");
        assert_eq!(m("db.clients.fi|")[0].label, "find");
        assert_eq!(m("db.clients.find({ vi|")[0].label, "ville");
        assert_eq!(m("db.clients.find({ n: { $g|")[0].label, "$gt");
        assert!(m("db.clients.find({}).so|")[0].label.starts_with("sort"));
    }
    #[test]
    fn erreurs() {
        let k = cat(Engine::Postgres);
        assert!(diagnose(&k, "SELECT c.nom, count(*) FROM clients c WHERE c.ville = :ville GROUP BY c.nom ORDER BY 2 DESC LIMIT 10").is_empty());
        assert!(diagnose(&k, "SELECT data->>'a', x::text[] FROM (SELECT 1) t(x)").is_empty());
        assert_eq!(diagnose(&k, "SELECT nomm.x FROM client")[0].message.contains("client"), true);
        let s = "SELECT c.nmo FROM clients c";
        assert_eq!(&s[diagnose(&k, s)[0].range.clone()], "nmo");
        let s = "SELECT nom FRM clients WHERE";
        assert!(diagnose(&k, s)[0].error, "{:?}", diagnose(&k, s));
        assert!(diagnose(&k, "SELECT (1")[0].error);
        assert!(diagnose(&cat(Engine::SqlServer), "SELECT TOP 10 c.nom FROM dbo.clients c WITH (NOLOCK)").is_empty());
        assert!(diagnose(&cat(Engine::Mongo), "db.clients.find({a: })")[0].error);
    }
    #[test]
    fn survol() {
        let k = cat(Engine::Postgres);
        let s = "SELECT cmd.client_id FROM commandes cmd";
        let h = hover(&k, s, 13).unwrap();
        assert!(h.text.contains("→ clients.id"), "{}", h.text);
        assert_eq!(hover(&k, s, 28).unwrap().target.unwrap().name, "commandes");
    }
    #[test]
    fn rapide() {
        // PER-04 : 5 000 tables de 20 colonnes, moins de 50 ms (même en version de mise au point).
        let mut k = cat(Engine::Postgres);
        let t: Vec<TableDef> = (0..5000).map(|i| TableDef { schema: "public".into(), name: format!("table_{i}"), columns: (0..20).map(|j| ColumnDef { name: format!("c{j}"), ..Default::default() }).collect(), ..Default::default() }).collect();
        k.tables.push(Arc::new(t));
        let t = std::time::Instant::now();
        let v = complete(&k, "SELECT * FROM table_4", 21, &[]);
        assert!(!v.is_empty());
        assert!(t.elapsed().as_millis() < 50, "{:?}", t.elapsed());
    }
}
