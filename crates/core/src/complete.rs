//! Aide à la frappe : complétion, condition de jointure, erreurs en direct,
//! description au survol et définition (REQ-02, REQ-03, REQ-13).
//! Tout part d'une copie du catalogue en mémoire : aucun accès réseau ici.

use crate::functions::{self, Func, Ops};
use crate::lexer::{lex, significant, statement_at, Tok, Token};
use crate::store::Snippet;
use crate::*;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

/// Catalogue en cache pour un onglet.
#[derive(Clone, Default)]
pub struct Catalog {
    pub engine: Engine,
    pub db: String,
    pub schema: String,
    /// Schémas de la base ; pour MySQL, qui n'en a pas, les autres bases du serveur.
    pub schemas: Arc<Vec<String>>,
    /// Tables des schémas chargés, le schéma courant en premier.
    pub tables: Vec<Arc<Vec<TableDef>>>,
    pub routines: Vec<Arc<Vec<DbObject>>>,
    /// Colonnes de toute la base, regroupées par nom, calculées une fois.
    everywhere: OnceLock<Arc<Vec<Everywhere>>>,
}

/// Une colonne et les tables qui la portent.
struct Everywhere {
    name: String,
    detail: String,
}

/// Au-delà, lire tous les schémas coûterait trop au serveur ; ceux ouverts dans l'arbre restent proposés.
const SCHEMAS: usize = 40;

impl Catalog {
    /// Sans connexion : les mots-clés et les fonctions du moteur seulement.
    pub fn empty(engine: Engine) -> Catalog {
        Catalog { engine, ..Default::default() }
    }
    /// Charge ou relit le cache du schéma courant.
    pub async fn load(s: &Session, db: &str, schema: &str) -> Result<Catalog> {
        let mut c = Catalog { engine: s.engine(), db: db.into(), schema: schema.into(), ..Default::default() };
        if s.engine().has_schemas() {
            c.schemas = s.schemas(db).await?;
        }
        if s.engine() == Engine::MySql {
            let all = s.databases().await.unwrap_or_default();
            c.schemas = Arc::new(all.into_iter().filter(|x| x != db && !matches!(x.as_str(), "information_schema" | "mysql" | "performance_schema" | "sys")).collect());
            if db.is_empty() {
                return Ok(c);
            }
        }
        c.tables.push(s.tables(db, schema).await?);
        for k in [ObjectKind::Function, ObjectKind::Procedure] {
            if s.driver.caps().kinds.contains(&k) {
                c.routines.push(s.objects(db, schema, k).await.unwrap_or_default());
            }
        }
        // Les autres schémas, s'ils ont déjà été ouverts.
        for x in c.others() {
            c.tables.extend(if s.engine() == Engine::MySql { s.cached_tables(&x, "").map(|t| of_db(&t, &x)) } else { s.cached_tables(db, &x) });
        }
        Ok(c)
    }
    fn others(&self) -> Vec<String> {
        self.schemas.iter().filter(|x| **x != self.schema).cloned().collect()
    }
    /// Ajoute les tables et les routines du reste de la base. Un schéma illisible est passé.
    pub async fn load_rest(&self, s: &Session) -> Catalog {
        let my = self.engine == Engine::MySql;
        let mut c = Catalog { everywhere: OnceLock::new(), ..self.clone() };
        c.tables.truncate((!my || !self.db.is_empty()) as usize);
        for x in c.others().into_iter().take(SCHEMAS) {
            let (db, sc) = if my { (x.as_str(), "") } else { (self.db.as_str(), x.as_str()) };
            if let Ok(t) = s.tables(db, sc).await {
                c.tables.push(if my { of_db(&t, &x) } else { t });
            }
            for k in [ObjectKind::Function, ObjectKind::Procedure] {
                if !my && s.driver.caps().kinds.contains(&k) {
                    c.routines.extend(s.objects(db, sc, k).await.ok());
                }
            }
        }
        c.everywhere();
        c
    }
    /// Colonnes de toute la base, une entrée par nom.
    fn everywhere(&self) -> &[Everywhere] {
        self.everywhere.get_or_init(|| {
            let mut m = std::collections::BTreeMap::<&str, (Vec<&str>, usize, &str)>::new();
            for t in self.all_tables() {
                for c in &t.columns {
                    let x = m.entry(&c.name).or_insert((vec![], 0, &c.type_name));
                    if x.0.len() < 3 {
                        x.0.push(&t.name);
                    }
                    x.1 += 1;
                }
            }
            let one = |(name, (tables, n, ty)): (&str, (Vec<&str>, usize, &str))| Everywhere { name: name.into(), detail: if n == 1 { format!("{} · {ty}", tables[0]) } else { format!("{}{}", tables.join(", "), if n > 3 { format!(" +{}", n - 3) } else { String::new() }) } };
            Arc::new(m.into_iter().map(one).collect())
        })
    }
    /// Nom à écrire : le schéma n'apparaît que s'il n'est pas celui de l'onglet.
    fn write(&self, schema: &str, name: &str) -> String {
        let e = self.engine;
        if schema.is_empty() || schema == self.schema {
            e.ident(name)
        } else {
            format!("{}.{}", e.ident(schema), e.ident(name))
        }
    }
    pub fn all_tables(&self) -> impl Iterator<Item = &TableDef> {
        self.tables.iter().flat_map(|t| t.iter())
    }
    pub fn table(&self, schema: &str, name: &str) -> Option<&TableDef> {
        let hit = |t: &&TableDef| t.name.eq_ignore_ascii_case(name) && (schema.is_empty() || t.schema.is_empty() || t.schema.eq_ignore_ascii_case(schema));
        self.all_tables().find(hit)
    }
}

/// Tables d'une autre base MySQL, marquées de son nom.
fn of_db(t: &[TableDef], db: &str) -> Arc<Vec<TableDef>> {
    Arc::new(t.iter().cloned().map(|t| TableDef { schema: db.into(), ..t }).collect())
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

const MAX: usize = 1000;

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
            if e == Engine::Postgres && owner.eq_ignore_ascii_case("pg_catalog") {
                for f in functions::builtin(e) {
                    add(1, f.name, f.insert(), SugKind::Function, f.signature.into());
                }
            }
            if let Some(t) = cat.table("", &owner) {
                for c in &t.columns {
                    add(0, &c.name, e.ident(&c.name), SugKind::Column, c.type_name.clone());
                }
            } else if !owner.is_empty() && !owner.eq_ignore_ascii_case("pg_catalog") && !cat.all_tables().any(|t| t.schema.eq_ignore_ascii_case(&owner)) && !virt.iter().any(|v| v.eq_ignore_ascii_case(&owner)) && !srcs.iter().any(|s| s.label().eq_ignore_ascii_case(&owner)) && !cat.schemas.iter().any(|s| s.eq_ignore_ascii_case(&owner)) {
                // Alias pas encore déclaré (`SELECT c.` avant le FROM) : toutes les colonnes de la base.
                for c in cat.everywhere() {
                    add(1, &c.name, e.ident(&c.name), SugKind::Column, c.detail.clone());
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
                    let name = cat.write(&t.schema, &t.name);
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
            let name = cat.write(&t.schema, &t.name);
            add(if own { 1 } else { 2 }, &t.name, name, if t.view { SugKind::View } else { SugKind::Table }, if own { t.comment.clone() } else { t.schema.clone() });
        }
        for s in cat.schemas.iter() {
            add(3, s, e.ident(s), SugKind::Schema, String::new());
        }
        for v in &virt {
            add(0, v, e.ident(v), SugKind::Table, "WITH".into());
        }
        if matches!(up.as_str(), "FROM" | "JOIN" | "APPLY" | ",") {
            for r in cat.routines.iter().flat_map(|r| r.iter()).filter(|r| r.kind == ObjectKind::Function) {
                add(4, &r.name, format!("{}(", cat.write(&r.schema, &r.name)), SugKind::Function, r.detail.clone());
            }
            for f in functions::builtin(e).iter().filter(|f| functions::is_table(e, f.name)) {
                add(4, f.name, f.insert(), SugKind::Function, f.signature.into());
            }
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
        if known.is_empty() {
            // SELECT écrit avant son FROM : toutes les colonnes de la base.
            for c in cat.everywhere() {
                add(0, &c.name, e.ident(&c.name), SugKind::Column, c.detail.clone());
            }
        }
        for r in cat.routines.iter().flat_map(|r| r.iter()) {
            add(2, &r.name, format!("{}(", if e == Engine::SqlServer { e.table(&r.schema, &r.name) } else { cat.write(&r.schema, &r.name) }), SugKind::Function, r.detail.clone());
        }
    }
    if matches!(clause.as_str(), "EXEC" | "EXECUTE" | "CALL") {
        for r in cat.routines.iter().flat_map(|r| r.iter()).filter(|r| r.kind == ObjectKind::Procedure) {
            add(0, &r.name, cat.write(&r.schema, &r.name), SugKind::Function, r.detail.clone());
        }
    }
    if known.is_empty() && !prefix.is_empty() {
        // SELECT écrit avant FROM : les tables restent utiles.
        for t in cat.all_tables() {
            add(2, &t.name, cat.write(&t.schema, &t.name), if t.view { SugKind::View } else { SugKind::Table }, t.comment.clone());
        }
    }
    if columns || !prefix.is_empty() {
        // Hors PostgreSQL, une fonction qui rend des lignes n'est admise qu'après FROM.
        for f in functions::builtin(e).iter().filter(|f| e == Engine::Postgres || !functions::is_table(e, f.name)) {
            add(if f.common { 3 } else { 5 }, f.name, f.insert(), SugKind::Function, f.signature.into());
        }
    }
    for k in e.keywords() {
        add(if columns { 4 } else { 1 }, k, k.to_string(), SugKind::Keyword, String::new());
    }
    if !prefix.is_empty() {
        for s in snippets {
            add(6, &s.name, s.body.clone(), SugKind::Snippet, s.body.lines().next().unwrap_or("").into());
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
        // Le mot devant le point, ou devant l'appel qui le précède.
        let call = (txt(2) == ")").then(|| opened(head, &t[..t.len() - 1])).flatten().and_then(|k| k.checked_sub(1)).map(|k| t[k].text(head));
        if txt(2) == "db" || call == Some("getSiblingDB") {
            // Les collections connues sont celles de la base de l'onglet.
            for t in cat.all_tables().filter(|_| call.is_none()) {
                let plain = t.name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.');
                add(0, &t.name, if plain { t.name.clone() } else { format!("getCollection({})", serde_json::Value::String(t.name.clone())) }, SugKind::Table, "");
            }
            for (n, body, sig) in functions::MONGO_DB {
                add(1, n, body.to_string(), SugKind::Function, sig);
            }
        } else {
            let list = match call {
                None | Some("getCollection" | "explain") => functions::MONGO_METHODS,
                Some("find" | "findOne" | "sort" | "limit" | "skip" | "projection" | "project" | "hint" | "collation" | "maxTimeMS" | "batchSize" | "allowDiskUse" | "pretty" | "toArray") => functions::MONGO_CURSOR,
                Some("aggregate") => &functions::MONGO_CURSOR[6..8],
                _ => &[],
            };
            for (n, body, sig) in list {
                add(0, n, body.to_string(), SugKind::Function, sig);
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
    let quoted = head[..word].ends_with(['"', '\'']);
    // La clé dont on écrit la valeur : `from: "…`.
    let v = 1 + quoted as usize;
    let key = if txt(v) == ":" { txt(v + 1).trim_matches(['"', '\'']) } else { "" };
    if matches!(key, "from" | "coll" | "into" | "$out" | "$merge" | "$unionWith") || (quoted && txt(2) == "(" && txt(3) == "getCollection") {
        for t in cat.all_tables() {
            add(0, &t.name, if quoted { t.name.clone() } else { serde_json::Value::String(t.name.clone()).to_string() }, SugKind::Table, "");
        }
        return finish(out);
    }
    let dollar = prefix.starts_with('$');
    if dollar && quoted {
        for (n, d) in [("$$ROOT", tr("document entier", "whole document")), ("$$CURRENT", tr("document courant", "current document")), ("$$NOW", tr("date et heure", "date and time")), ("$$REMOVE", tr("retire le champ", "removes the field")), ("$$this", "$map, $filter, $reduce"), ("$$value", "$reduce")] {
            add(1, n, n.into(), SugKind::Keyword, d);
        }
    }
    if !quoted {
        // La famille attendue d'abord ; les autres restent accessibles.
        let here = mongo_place(head, &t);
        let mut ops: Vec<(u8, &Func)> = functions::operators(here).iter().map(|f| (if dollar || here == Ops::Stage { 0 } else { 2 } + !f.common as u8, f)).collect();
        for k in functions::OPS.into_iter().filter(|k| *k != here) {
            for f in functions::operators(k) {
                if !ops.iter().any(|o| o.1.name == f.name) {
                    ops.push((5, f));
                }
            }
        }
        for (r, f) in ops {
            add(r, f.name, f.name.into(), SugKind::Operator, f.signature);
        }
    }
    if !dollar || quoted {
        // Un champ cité en valeur s'écrit `"$champ"`.
        let field = |n: &str| if dollar { format!("${n}") } else { n.to_string() };
        let write = |n: &str| if n.contains('.') && !quoted { format!("\"{n}\"") } else { field(n) };
        let from = (key == "foreignField" || key == "connectToField").then(|| t.iter().rposition(|x| x.text(head).trim_matches(['"', '\'']) == "from")).flatten().and_then(|k| t.get(k + 2)).map(|x| x.text(head).trim_matches(['"', '\'']).to_string());
        match from.or_else(|| mongo_collection(head, &t)).and_then(|c| cat.table("", &c)) {
            Some(t) => {
                for c in &t.columns {
                    add(1, &field(&c.name), write(&c.name), SugKind::Column, &c.type_name);
                }
            }
            // Collection inconnue ou pas encore nommée : tous les champs de la base.
            None => {
                for c in cat.everywhere() {
                    add(1, &field(&c.name), write(&c.name), SugKind::Column, &c.detail);
                }
            }
        }
    }
    if !quoted && !dollar {
        for (n, body, sig) in functions::MONGO_VALUES {
            add(4, n, body.to_string(), SugKind::Function, sig);
        }
    }
    finish(out)
}

/// Rang de la parenthèse ouvrante qui répond à la dernière fermante.
fn opened(src: &str, t: &[Token]) -> Option<usize> {
    let mut d = 0;
    for (k, x) in t.iter().enumerate().rev() {
        match x.text(src) {
            ")" | "]" | "}" => d += 1,
            "(" | "[" | "{" => {
                d -= 1;
                if d == 0 {
                    return Some(k);
                }
            }
            _ => {}
        }
    }
    None
}

/// Famille d'opérateurs attendue à la fin du texte, d'après la méthode et les clés traversées.
fn mongo_place(src: &str, t: &[Token]) -> Ops {
    // Chaque niveau ouvert : son signe, le mot ou la clé devant lui, et le nombre de virgules déjà passées.
    let mut open: Vec<(&str, &str, usize)> = vec![];
    for (k, x) in t.iter().enumerate() {
        match x.text(src) {
            c @ ("(" | "[" | "{") => {
                let before = |i: usize| k.checked_sub(i).map_or("", |k| t[k].text(src)).trim_matches(['"', '\'']);
                open.push((c, if c == "(" { before(1) } else if before(1) == ":" { before(2) } else { "" }, 0));
            }
            ")" | "]" | "}" => drop(open.pop()),
            "," => {
                if let Some(o) = open.last_mut() {
                    o.2 += 1;
                }
            }
            _ => {}
        }
    }
    let Some(at) = open.iter().rposition(|o| o.0 == "(") else { return Ops::Query };
    let (_, method, arg) = open[at];
    let inner = &open[at + 1..];
    let update = method.starts_with("update") && arg == 1;
    // Un tableau d'étapes : l'argument lui-même, ou celui d'une sous-requête.
    let steps = inner.iter().rposition(|o| o.0 == "[" && o.1 == "pipeline").or_else(|| (inner.first().is_some_and(|o| o.0 == "[") && (update || matches!(method, "aggregate" | "createView"))).then_some(0));
    let facet = inner.iter().position(|o| o.1 == "$facet").and_then(|f| inner[f..].iter().position(|o| o.0 == "[").map(|i| f + i));
    let steps = steps.max(facet);
    let inside = |v: &[(&str, &str, usize)], k: &str| v.iter().any(|o| o.1 == k);
    if let Some(s) = steps {
        let rest = &inner[s + 1..];
        return match rest.get(1) {
            _ if rest.len() <= 1 => Ops::Stage,
            Some(o) if o.1 == "$match" && !inside(rest, "$expr") => Ops::Query,
            _ => Ops::Expression,
        };
    }
    if inside(inner, "$expr") {
        Ops::Expression
    } else if update {
        Ops::Update
    } else {
        Ops::Query
    }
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
    if let Some(f) = functions::find(e, &name).filter(|_| toks.get(k + 1).is_some_and(|n| n.text(stmt) == "(")) {
        return Some(Hover { range, text: format!("`{}`", f.signature), target: None });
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
        Catalog { engine: e, db: "ventes".into(), schema: s.into(), schemas: Arc::new(vec!["public".into(), "archive".into()]), tables: vec![Arc::new(vec![clients, commandes])], routines: vec![], ..Default::default() }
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
    fn toute_la_base() {
        // Avant le FROM : colonnes, tables et fonctions de toute la base.
        let v = c("SELECT no|");
        assert_eq!((v[0].label.as_str(), v[0].detail.as_str()), ("nom", "clients · varchar(80)"));
        assert!(v.iter().any(|s| s.insert == "now()"));
        assert_eq!(c("SELECT |").iter().find(|s| s.label == "id").unwrap().detail, "clients, commandes");
        assert_eq!(c("SELECT x.mon|")[0].label, "montant");
        assert!(c("SELECT mon| FROM clients").iter().all(|s| s.label != "montant"));
        assert_eq!(c("SELECT comm|")[0].insert, "commandes");
    }
    #[test]
    fn fonctions_du_moteur() {
        let f = |e: Engine, sql: &str| complete(&cat(e), sql, sql.len(), &[]);
        let has = |v: &[Suggestion], n: &str| v.iter().any(|s| s.label == n && s.kind == SugKind::Function);
        for (e, own, other) in [(Engine::Postgres, "date_trunc", "date_format"), (Engine::MySql, "date_format", "datefromparts"), (Engine::SqlServer, "datefromparts", "date_trunc")] {
            let v = f(e, "SELECT dat");
            assert!(has(&v, own) && !has(&v, other), "{e:?}");
            assert_eq!(f(e, "SELECT ").iter().filter(|s| s.kind == SugKind::Function).count(), functions::builtin(e).iter().filter(|x| e == Engine::Postgres || !functions::is_table(e, x.name)).count());
            assert!(has(&f(e, &format!("SELECT * FROM clients WHERE {}", &own[..6])), own));
        }
        assert!(has(&f(Engine::Postgres, "SELECT * FROM gen"), "generate_series"));
        assert!(!has(&f(Engine::Postgres, "SELECT * FROM low"), "lower"));
        assert!(has(&f(Engine::SqlServer, "SELECT * FROM openj"), "openjson") && !has(&f(Engine::SqlServer, "SELECT openj"), "openjson"));
        assert!(f(Engine::Postgres, "SELECT dat").iter().find(|s| s.label == "date_trunc").unwrap().detail.starts_with("date_trunc("));
        assert!(hover(&cat(Engine::MySql), "SELECT lpad(nom, 3, ' ') FROM clients", 9).unwrap().text.contains("padstr"));
    }
    #[test]
    fn mysql_sans_base() {
        let mut k = cat(Engine::MySql);
        k.tables = vec![of_db(&k.tables[0], "ventes")];
        (k.db, k.schemas) = (String::new(), Arc::new(vec!["ventes".into()]));
        let f = |s: &str| complete(&k, s, s.len(), &[]);
        assert_eq!(f("SELECT * FROM cl")[0].insert, "ventes.clients");
        assert_eq!(f("SELECT * FROM ventes.")[0].insert, "clients");
        assert_eq!(f("SELECT * FROM ventes.clients c WHERE c.vi")[0].label, "ville");
    }
    #[test]
    fn mongo_operateurs() {
        let k = cat(Engine::Mongo);
        let m = |s: &str| complete(&k, s, s.len(), &[]);
        let first = |s: &str| m(s)[0].label.clone();
        assert_eq!(first("db.clients.aggregate([{ $gr"), "$group");
        assert!(m("db.clients.aggregate([{ ")[0].label.starts_with('$'));
        assert_eq!(first("db.clients.aggregate([{ $group: { _id: 1, n: { $su"), "$sum");
        assert_eq!(first("db.clients.aggregate([{ $match: { nom: { $re"), "$regex");
        assert_eq!(first("db.clients.aggregate([{ $facet: { a: [{ $so"), "$sort");
        assert_eq!(first("db.clients.updateOne({ id: 1 }, { $set"), "$set");
        assert_eq!(first("db.clients.updateOne({ id: 1 }, { $pus"), "$push");
        assert_eq!(first("db.clients.aggregate([{ $group: { _id: \"$vi"), "$ville");
        assert_eq!(first("db.clients.aggregate([{ $lookup: { from: \"com"), "commandes");
        assert_eq!(first("db.clients.aggregate([{ $lookup: { from: \"commandes\", localField: \"id\", foreignField: \"cl"), "client_id");
        assert_eq!(first("db.getCollection(\"clients\").fi"), "find");
        assert_eq!(first("db.clients.find({}).sort({ nom: 1 }).li"), "limit");
        assert_eq!(first("db.clients.find({ _id: Obj"), "ObjectId");
        assert_eq!(first("db.inconnue.find({ mon"), "montant");
        assert_eq!(first("db.clients.find({ vi"), "ville");
        assert!(m("db.clients.find({ $").iter().any(|s| s.label == "$jsonSchema" && !s.detail.is_empty()));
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
        k.everywhere();
        let t = std::time::Instant::now();
        assert!(complete(&k, "SELECT ta", 9, &[]).len() > 100);
        assert!(t.elapsed().as_millis() < 50, "{:?}", t.elapsed());
    }
}
