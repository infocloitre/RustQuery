//! Langage MongoDB : syntaxe de `mongosh` pour les commandes courantes et
//! commandes JSON. Tout est traduit en commandes du serveur.

use crate::lexer::{lex, Tok};
use crate::{tr, Engine, ErrKind, Error, Result};
use bson::{doc, oid::ObjectId, Bson, Document};
use std::collections::HashMap;

pub type Params = HashMap<String, Bson>;

/// Commande prête à partir.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// Renvoie des documents par curseur.
    Cursor { db: Option<String>, cmd: Document },
    /// Renvoie un seul document de réponse.
    Command { db: Option<String>, cmd: Document },
    /// Écriture : on ne montre que le nombre de documents touchés.
    Write { cmd: Document },
    /// Valeurs distinctes, une par ligne.
    Distinct { cmd: Document },
    Use(String),
    ShowDbs,
    ShowCollections,
}

struct P<'a> {
    s: &'a str,
    i: usize,
    params: &'a Params,
}

type R<T> = Result<T>;

impl<'a> P<'a> {
    fn err<T>(&self, m: &str) -> R<T> {
        Err(Error { position: Some(self.i.min(self.s.len())), ..Error::new(ErrKind::Syntax, m) })
    }
    fn rest(&self) -> &'a str {
        &self.s[self.i..]
    }
    fn ws(&mut self) {
        loop {
            let r = self.rest();
            let t = r.trim_start();
            self.i += r.len() - t.len();
            if t.starts_with("//") {
                self.i += t.find('\n').unwrap_or(t.len());
            } else if t.starts_with("/*") {
                self.i += t.find("*/").map_or(t.len(), |p| p + 2);
            } else {
                return;
            }
        }
    }
    fn peek(&mut self) -> Option<char> {
        self.ws();
        self.rest().chars().next()
    }
    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.i += c.len_utf8();
            true
        } else {
            false
        }
    }
    fn need(&mut self, c: char) -> R<()> {
        if self.eat(c) {
            Ok(())
        } else {
            let found = self.peek().map_or(tr("fin du texte", "end of text").into(), |c| format!("« {c} »"));
            self.err(&format!("{} « {c} », {} {found}", tr("Attendu :", "Expected:"), tr("trouvé :", "found:")))
        }
    }
    fn word(&mut self) -> Option<&'a str> {
        self.ws();
        let r = self.rest();
        let n = r.char_indices().find(|(_, c)| !(c.is_alphanumeric() || matches!(c, '_' | '$'))).map_or(r.len(), |x| x.0);
        if n == 0 || r.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        self.i += n;
        Some(&r[..n])
    }
    fn string(&mut self) -> R<String> {
        let q = self.peek().unwrap_or('"');
        self.i += q.len_utf8();
        let mut out = String::new();
        let mut it = self.rest().char_indices();
        while let Some((k, c)) = it.next() {
            if c == q {
                self.i += k + c.len_utf8();
                return Ok(out);
            }
            if c != '\\' {
                out.push(c);
                continue;
            }
            match it.next().map(|x| x.1) {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('b') => out.push('\u{8}'),
                Some('f') => out.push('\u{c}'),
                Some('u') => {
                    let h: String = (0..4).filter_map(|_| it.next().map(|x| x.1)).collect();
                    let mut u = u32::from_str_radix(&h, 16).unwrap_or(0xfffd);
                    if (0xd800..0xdc00).contains(&u) {
                        let low: String = (0..6).filter_map(|_| it.next().map(|x| x.1)).collect();
                        if let Ok(l) = u32::from_str_radix(low.trim_start_matches("\\u"), 16) {
                            u = 0x10000 + ((u - 0xd800) << 10) + (l.wrapping_sub(0xdc00) & 0x3ff);
                        }
                    }
                    out.push(char::from_u32(u).unwrap_or('\u{fffd}'));
                }
                Some(c) => out.push(c),
                None => break,
            }
        }
        self.err(tr("Chaîne non fermée", "Unclosed string"))
    }
    fn args(&mut self) -> R<Vec<Bson>> {
        self.need('(')?;
        let mut v = vec![];
        while !self.eat(')') {
            v.push(self.value()?);
            if !self.eat(',') {
                self.need(')')?;
                break;
            }
        }
        Ok(v)
    }
    fn number(&mut self) -> R<Bson> {
        let r = self.rest();
        let n = r.char_indices().find(|(k, c)| !(c.is_ascii_alphanumeric() || *c == '.' || ((*c == '-' || *c == '+') && (*k == 0 || r[..*k].ends_with(['e', 'E']))))).map_or(r.len(), |x| x.0);
        let t = &r[..n];
        let v = if let Ok(i) = t.parse::<i64>() {
            i32::try_from(i).map(Bson::Int32).unwrap_or(Bson::Int64(i))
        } else if let Ok(f) = t.parse::<f64>() {
            Bson::Double(f)
        } else {
            return self.err(&format!("{} « {t} »", tr("Nombre invalide", "Invalid number")));
        };
        self.i += n;
        Ok(v)
    }
    fn value(&mut self) -> R<Bson> {
        let Some(c) = self.peek() else { return self.err(tr("Valeur attendue", "Value expected")) };
        match c {
            '{' => {
                self.i += 1;
                let mut d = Document::new();
                while !self.eat('}') {
                    let k = match self.peek() {
                        Some('"' | '\'' | '`') => self.string()?,
                        Some(c) if c.is_ascii_digit() => {
                            let r = self.rest();
                            let n = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
                            self.i += n;
                            r[..n].into()
                        }
                        _ => match self.word() {
                            Some(w) => w.to_string(),
                            None => return self.err(tr("Nom de champ attendu", "Field name expected")),
                        },
                    };
                    self.need(':')?;
                    let v = self.value()?;
                    d.insert(k, v);
                    if !self.eat(',') {
                        self.need('}')?;
                        break;
                    }
                }
                Ok(extended(d))
            }
            '[' => {
                self.i += 1;
                let mut v = vec![];
                while !self.eat(']') {
                    v.push(self.value()?);
                    if !self.eat(',') {
                        self.need(']')?;
                        break;
                    }
                }
                Ok(Bson::Array(v))
            }
            '"' | '\'' | '`' => Ok(Bson::String(self.string()?)),
            '/' => {
                let r = &self.rest()[1..];
                let mut esc = false;
                let Some(end) = r.char_indices().find(|(_, c)| {
                    let hit = *c == '/' && !esc;
                    esc = *c == '\\' && !esc;
                    hit
                }) else {
                    return self.err(tr("Expression régulière non fermée", "Unclosed regular expression"));
                };
                let pattern = r[..end.0].to_string();
                self.i += end.0 + 2;
                let r = self.rest();
                let n = r.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(r.len());
                self.i += n;
                regex(pattern, r[..n].to_string())
            }
            ':' => {
                self.i += 1;
                let name = self.word().unwrap_or("");
                match self.params.get(name) {
                    Some(v) => Ok(v.clone()),
                    None => self.err(&format!("{} :{name}", tr("Valeur manquante pour", "Missing value for"))),
                }
            }
            c if c.is_ascii_digit() || c == '-' || c == '.' || c == '+' => self.number(),
            _ => {
                let at = self.i;
                let Some(mut w) = self.word() else { return self.err(&format!("{} « {c} »", tr("Caractère inattendu", "Unexpected character"))) };
                if w == "new" {
                    w = self.word().unwrap_or("");
                }
                let v = match w {
                    "true" => return Ok(Bson::Boolean(true)),
                    "false" => return Ok(Bson::Boolean(false)),
                    "null" => return Ok(Bson::Null),
                    "undefined" => return Ok(Bson::Undefined),
                    "NaN" => return Ok(Bson::Double(f64::NAN)),
                    "Infinity" => return Ok(Bson::Double(f64::INFINITY)),
                    "MinKey" | "MaxKey" => {
                        if self.peek() == Some('(') {
                            self.args()?;
                        }
                        return Ok(if w == "MinKey" { Bson::MinKey } else { Bson::MaxKey });
                    }
                    _ => {
                        if self.peek() != Some('(') {
                            self.i = at;
                            return self.err(&format!("{} « {w} »", tr("Mot inconnu", "Unknown word")));
                        }
                        let a = self.args()?;
                        constructor(w, &a)
                    }
                };
                match v {
                    Some(v) => Ok(v),
                    None => {
                        self.i = at;
                        self.err(&format!("{} {w}(…)", tr("Valeur invalide :", "Invalid value:")))
                    }
                }
            }
        }
    }
}

fn regex(pattern: String, options: String) -> R<Bson> {
    let c = |s: String| bson::raw::CString::try_from(s).map_err(|e| Error::invalid(e.to_string()));
    Ok(Bson::RegularExpression(bson::Regex { pattern: c(pattern)?, options: c(options)? }))
}

fn date(s: &str) -> Option<bson::DateTime> {
    let s = s.trim();
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(bson::DateTime::from_millis(d.timestamp_millis()));
    }
    for f in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"] {
        if let Ok(d) = chrono::NaiveDateTime::parse_from_str(s, f) {
            return Some(bson::DateTime::from_millis(d.and_utc().timestamp_millis()));
        }
    }
    let d = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?;
    Some(bson::DateTime::from_millis(d.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis()))
}

fn constructor(name: &str, a: &[Bson]) -> Option<Bson> {
    let txt = || match a.first() {
        Some(Bson::String(s)) => Some(s.clone()),
        Some(Bson::Int32(i)) => Some(i.to_string()),
        Some(Bson::Int64(i)) => Some(i.to_string()),
        Some(Bson::Double(f)) => Some(f.to_string()),
        _ => None,
    };
    Some(match name {
        "ObjectId" => Bson::ObjectId(if a.is_empty() { ObjectId::new() } else { ObjectId::parse_str(txt()?).ok()? }),
        "ISODate" | "Date" => Bson::DateTime(match a.first() {
            None => bson::DateTime::now(),
            Some(Bson::Int64(i)) => bson::DateTime::from_millis(*i),
            Some(Bson::Int32(i)) => bson::DateTime::from_millis(*i as i64),
            _ => date(&txt()?)?,
        }),
        "NumberLong" | "Long" => Bson::Int64(txt()?.parse().ok()?),
        "NumberInt" | "Int32" => Bson::Int32(txt()?.parse().ok()?),
        "Double" => Bson::Double(txt()?.parse().ok()?),
        "NumberDecimal" | "Decimal128" => Bson::Decimal128(txt()?.parse().ok()?),
        "UUID" => Bson::Binary(bson::Binary { subtype: bson::spec::BinarySubtype::Uuid, bytes: uuid::Uuid::parse_str(&txt()?).ok()?.as_bytes().to_vec() }),
        "BinData" => {
            use base64::Engine as _;
            let Bson::Int32(t) = a.first()? else { return None };
            let Bson::String(s) = a.get(1)? else { return None };
            Bson::Binary(bson::Binary { subtype: (*t as u8).into(), bytes: base64::engine::general_purpose::STANDARD.decode(s).ok()? })
        }
        "Timestamp" => {
            let n = |b: Option<&Bson>| match b {
                Some(Bson::Int32(i)) => Some(*i as u32),
                Some(Bson::Int64(i)) => Some(*i as u32),
                _ => None,
            };
            Bson::Timestamp(bson::Timestamp { time: n(a.first())?, increment: n(a.get(1)).unwrap_or(0) })
        }
        "RegExp" => regex(txt()?, a.get(1).and_then(|b| b.as_str()).unwrap_or("").into()).ok()?,
        _ => return None,
    })
}

/// Reconnaît le JSON étendu : `{"$oid": …}`, `{"$date": …}`…
fn extended(d: Document) -> Bson {
    let ext = matches!(d.keys().next().map(|s| s.as_str()), Some("$oid" | "$date" | "$numberLong" | "$numberInt" | "$numberDouble" | "$numberDecimal" | "$binary" | "$uuid" | "$timestamp" | "$regularExpression" | "$minKey" | "$maxKey" | "$undefined"));
    if ext && d.len() <= 2 {
        if let Some(Bson::DateTime(x)) = d.get("$date") {
            return Bson::DateTime(*x);
        }
        let j = Bson::Document(d.clone()).into_relaxed_extjson();
        if let Ok(b) = Bson::try_from(j) {
            return b;
        }
    }
    Bson::Document(d)
}

/// Lit une valeur saisie dans la grille ou l'assistant ; un texte libre reste une chaîne.
pub fn parse_value(s: &str) -> Bson {
    let t = s.trim();
    let mut p = P { s: t, i: 0, params: &Params::new() };
    if let Ok(v) = p.value() {
        if p.peek().is_none() {
            return v;
        }
    }
    Bson::String(s.to_string())
}

pub fn parse_document(s: &str) -> Result<Document> {
    if s.trim().is_empty() {
        return Ok(Document::new());
    }
    let mut p = P { s, i: 0, params: &Params::new() };
    match p.value()? {
        Bson::Document(d) if p.peek().is_none() => Ok(d),
        _ => Err(Error::invalid(tr("Un document { … } est attendu", "A { … } document is expected"))),
    }
}

pub fn parse_pipeline(s: &str) -> Result<Vec<Document>> {
    if s.trim().is_empty() {
        return Ok(vec![]);
    }
    let mut p = P { s, i: 0, params: &Params::new() };
    match p.value()? {
        Bson::Array(a) => pipeline(&Bson::Array(a)),
        Bson::Document(d) => Ok(vec![d]),
        _ => Err(Error::invalid(tr("Un tableau d'étapes est attendu", "An array of stages is expected"))),
    }
}

fn pipeline(b: &Bson) -> Result<Vec<Document>> {
    match b {
        Bson::Array(a) => a.iter().map(|b| b.as_document().cloned().ok_or_else(|| Error::invalid(tr("Chaque étape est un document", "Each stage is a document")))).collect(),
        Bson::Document(d) => Ok(vec![d.clone()]),
        _ => Err(Error::invalid(tr("Un tableau d'étapes est attendu", "An array of stages is expected"))),
    }
}

/// Paramètres `:nom` placés à la position d'une valeur.
pub fn params(src: &str) -> Vec<String> {
    let t: Vec<_> = lex(src, Engine::Mongo).into_iter().filter(|t| !matches!(t.kind, Tok::Space | Tok::Comment)).collect();
    let mut v: Vec<String> = vec![];
    for k in 1..t.len().saturating_sub(1) {
        if t[k].text(src) == ":" && matches!(t[k - 1].text(src), ":" | "[" | "," | "(") && t[k + 1].kind == Tok::Word && t[k + 1].start == t[k].end {
            let n = t[k + 1].text(src).to_string();
            if !v.contains(&n) {
                v.push(n);
            }
        }
    }
    v
}

fn index_name(keys: &Document) -> String {
    keys.iter().map(|(k, v)| format!("{k}_{}", crate::value::json_display(&v.clone().into_relaxed_extjson()))).collect::<Vec<_>>().join("_")
}

/// Traduit une instruction en commande du serveur.
pub fn parse(src: &str, params: &Params) -> Result<Op> {
    let mut p = P { s: src, i: 0, params };
    if p.peek() == Some('{') {
        let Bson::Document(cmd) = p.value()? else { return p.err(tr("Commande attendue", "Command expected")) };
        end(&mut p)?;
        return Ok(command(None, cmd));
    }
    let head = p.word().unwrap_or("").to_string();
    match head.as_str() {
        "show" => {
            return match p.word().unwrap_or("") {
                "dbs" | "databases" => Ok(Op::ShowDbs),
                "collections" | "tables" => Ok(Op::ShowCollections),
                _ => p.err("show dbs | show collections"),
            }
        }
        "use" => return Ok(Op::Use(p.rest().trim().trim_end_matches(';').to_string())),
        "db" => {}
        _ => {
            p.i = 0;
            return p.err(tr("Une commande commence par « db. », « show », « use » ou « { »", "A command starts with \"db.\", \"show\", \"use\" or \"{\""));
        }
    }
    // Chaîne : db.collection.methode(args).methode(args)…
    let mut path: Vec<String> = vec![];
    let mut calls: Vec<(String, Vec<Bson>, usize)> = vec![];
    loop {
        if p.eat('[') {
            path.push(p.string()?);
            p.need(']')?;
            continue;
        }
        if !p.eat('.') {
            break;
        }
        // Un nom de collection peut contenir des tirets hors de portée du langage : on les accepte.
        p.ws();
        let at = p.i;
        let Some(w) = p.word() else { return p.err(tr("Nom attendu après « . »", "Name expected after \".\"")) };
        if p.peek() == Some('(') {
            calls.push((w.to_string(), p.args()?, at));
        } else {
            path.push(w.to_string());
        }
    }
    end(&mut p)?;
    if calls.is_empty() {
        return p.err(tr("Il manque l'appel, par exemple .find({})", "The call is missing, for example .find({})"));
    }
    let mut db = None;
    if calls[0].0 == "getSiblingDB" {
        db = calls.remove(0).1.first().and_then(|b| b.as_str()).map(String::from);
    }
    if calls.first().is_some_and(|c| c.0 == "getCollection") {
        path.push(calls.remove(0).1.first().and_then(|b| b.as_str()).unwrap_or("").to_string());
    }
    if calls.is_empty() {
        return p.err(tr("Il manque l'appel, par exemple .find({})", "The call is missing, for example .find({})"));
    }
    let (name, args, at) = calls.remove(0);
    let coll = path.join(".");
    let bad = |m: String| Error { position: Some(at), ..Error::new(ErrKind::Syntax, m) };
    let arg = |i: usize| match args.get(i) {
        Some(Bson::Document(d)) => Ok(d.clone()),
        None | Some(Bson::Null) => Ok(Document::new()),
        _ => Err(bad(tr("Un document { … } est attendu", "A { … } document is expected").into())),
    };
    if coll.is_empty() {
        let first = args.first().cloned();
        return Ok(match (name.as_str(), first) {
            ("runCommand", Some(Bson::Document(d))) => command(db, d),
            ("runCommand", Some(Bson::String(s))) => command(db, doc! { s: 1 }),
            ("adminCommand", Some(Bson::Document(d))) => command(Some("admin".into()), d),
            ("adminCommand", Some(Bson::String(s))) => command(Some("admin".into()), doc! { s: 1 }),
            ("getCollectionNames", _) => Op::ShowCollections,
            ("createCollection", Some(Bson::String(s))) => {
                let mut c = doc! { "create": s };
                c.extend(arg(1)?);
                Op::Write { cmd: c }
            }
            ("createView", Some(Bson::String(s))) => Op::Write { cmd: doc! { "create": s, "viewOn": args.get(1).cloned().unwrap_or(Bson::Null), "pipeline": args.get(2).cloned().unwrap_or(Bson::Array(vec![])) } },
            ("dropDatabase", _) => Op::Write { cmd: doc! { "dropDatabase": 1 } },
            ("stats", _) => Op::Command { db, cmd: doc! { "dbStats": 1 } },
            ("version", _) => Op::Command { db, cmd: doc! { "buildInfo": 1 } },
            ("serverStatus", _) => Op::Command { db, cmd: doc! { "serverStatus": 1 } },
            ("currentOp", _) => Op::Command { db: Some("admin".into()), cmd: doc! { "currentOp": 1 } },
            ("aggregate", Some(b)) => Op::Cursor { db, cmd: doc! { "aggregate": 1, "pipeline": pipeline(&b)?, "cursor": {} } },
            _ => return Err(bad(format!("{} db.{name}()", tr("Commande non reconnue :", "Unknown command:")))),
        });
    }
    let c = coll.as_str();
    let mut explain = false;
    let mut cmd;
    match name.as_str() {
        "find" | "findOne" => {
            cmd = doc! { "find": c, "filter": arg(0)? };
            let proj = arg(1)?;
            if !proj.is_empty() {
                cmd.insert("projection", proj);
            }
            for (m, a, at) in &calls {
                let v = a.first().cloned();
                match (m.as_str(), v) {
                    ("sort", Some(v)) => drop(cmd.insert("sort", v)),
                    ("limit", Some(v)) => drop(cmd.insert("limit", v)),
                    ("skip", Some(v)) => drop(cmd.insert("skip", v)),
                    ("projection" | "project", Some(v)) => drop(cmd.insert("projection", v)),
                    ("hint", Some(v)) => drop(cmd.insert("hint", v)),
                    ("collation", Some(v)) => drop(cmd.insert("collation", v)),
                    ("maxTimeMS", Some(v)) => drop(cmd.insert("maxTimeMS", v)),
                    ("batchSize", Some(v)) => drop(cmd.insert("batchSize", v)),
                    ("allowDiskUse", _) => drop(cmd.insert("allowDiskUse", true)),
                    ("explain", _) => explain = true,
                    ("count" | "size", _) => {
                        let f = cmd.get_document("filter").cloned().unwrap_or_default();
                        return Ok(count(db, c, f));
                    }
                    ("toArray" | "pretty", _) => {}
                    _ => return Err(Error { position: Some(*at), ..Error::new(ErrKind::Syntax, format!("{} .{m}()", tr("Suite non reconnue :", "Unknown call:"))) }),
                }
            }
            if name == "findOne" {
                cmd.insert("limit", 1);
            }
        }
        "aggregate" => {
            cmd = doc! { "aggregate": c, "pipeline": pipeline(args.first().unwrap_or(&Bson::Array(vec![])))?, "cursor": {} };
            for (k, v) in arg(1)? {
                cmd.insert(k, v);
            }
            explain = calls.iter().any(|c| c.0 == "explain");
        }
        "countDocuments" | "count" => return Ok(count(db, c, arg(0)?)),
        "estimatedDocumentCount" => return Ok(Op::Command { db, cmd: doc! { "count": c } }),
        "distinct" => return Ok(Op::Distinct { cmd: doc! { "distinct": c, "key": args.first().cloned().unwrap_or(Bson::Null), "query": arg(1)? } }),
        "insertOne" | "insertMany" | "insert" => {
            let docs = match args.first() {
                Some(Bson::Array(a)) => a.clone(),
                Some(d @ Bson::Document(_)) => vec![d.clone()],
                _ => return Err(bad(tr("Un document { … } est attendu", "A { … } document is expected").into())),
            };
            return Ok(Op::Write { cmd: doc! { "insert": c, "documents": docs.into_iter().map(with_id).collect::<Vec<_>>() } });
        }
        "updateOne" | "updateMany" | "replaceOne" => {
            let mut u = doc! { "q": arg(0)?, "u": args.get(1).cloned().unwrap_or(Bson::Null), "multi": name == "updateMany" };
            u.extend(arg(2)?);
            return Ok(Op::Write { cmd: doc! { "update": c, "updates": [u] } });
        }
        "deleteOne" | "deleteMany" | "remove" => return Ok(Op::Write { cmd: doc! { "delete": c, "deletes": [{ "q": arg(0)?, "limit": if name == "deleteOne" { 1 } else { 0 } }] } }),
        "drop" => return Ok(Op::Write { cmd: doc! { "drop": c } }),
        "renameCollection" => {
            // La base est complétée par le pilote.
            return Ok(Op::Write { cmd: doc! { "renameCollection": c, "to": args.first().cloned().unwrap_or(Bson::Null) } });
        }
        "createIndex" | "ensureIndex" => {
            let keys = arg(0)?;
            let mut i = doc! { "key": keys.clone(), "name": index_name(&keys) };
            i.extend(arg(1)?);
            return Ok(Op::Write { cmd: doc! { "createIndexes": c, "indexes": [i] } });
        }
        "dropIndex" | "dropIndexes" => return Ok(Op::Write { cmd: doc! { "dropIndexes": c, "index": args.first().cloned().unwrap_or("*".into()) } }),
        "getIndexes" => return Ok(Op::Cursor { db, cmd: doc! { "listIndexes": c } }),
        "stats" => return Ok(Op::Command { db, cmd: doc! { "collStats": c } }),
        "validate" => return Ok(Op::Command { db, cmd: doc! { "validate": c } }),
        "explain" => {
            // db.c.explain().find(…)
            let tail = &src[src.find(".explain").map_or(0, |p| p + 1)..];
            let after = tail.find(')').map_or("", |p| &tail[p + 1..]);
            let inner = parse(&format!("db[{}]{after}", serde_json::Value::String(coll)), params)?;
            return match inner {
                Op::Cursor { db, cmd } => Ok(Op::Command { db, cmd: explained(cmd) }),
                o => Ok(o),
            };
        }
        _ => return Err(bad(format!("{} .{name}()", tr("Méthode non reconnue :", "Unknown method:")))),
    }
    Ok(if explain { Op::Command { db, cmd: explained(cmd) } } else { Op::Cursor { db, cmd } })
}

pub fn explained(cmd: Document) -> Document {
    doc! { "explain": cmd, "verbosity": "executionStats" }
}

fn count(db: Option<String>, c: &str, filter: Document) -> Op {
    Op::Cursor { db, cmd: doc! { "aggregate": c, "pipeline": [{ "$match": filter }, { "$count": "count" }], "cursor": {} } }
}

fn with_id(b: Bson) -> Bson {
    match b {
        Bson::Document(d) if !d.contains_key("_id") => {
            let mut n = doc! { "_id": ObjectId::new() };
            n.extend(d);
            Bson::Document(n)
        }
        b => b,
    }
}

fn end(p: &mut P) -> Result<()> {
    p.eat(';');
    match p.peek() {
        None => Ok(()),
        Some(c) => p.err(&format!("{} « {c} »", tr("Texte inattendu :", "Unexpected text:"))),
    }
}

fn command(db: Option<String>, cmd: Document) -> Op {
    let first = cmd.keys().next().map(|s| s.as_str()).unwrap_or("");
    match first {
        "find" | "aggregate" | "listIndexes" | "listCollections" => Op::Cursor { db, cmd },
        "distinct" if db.is_none() => Op::Distinct { cmd },
        "insert" | "update" | "delete" | "create" | "createIndexes" | "drop" | "dropIndexes" | "collMod" if db.is_none() => Op::Write { cmd },
        _ => Op::Command { db, cmd },
    }
}

/// Commandes qui ne modifient rien.
const READS: &[&str] = &["find", "aggregate", "listindexes", "listcollections", "listdatabases", "count", "distinct", "explain", "ping", "buildinfo", "serverstatus", "dbstats", "collstats", "connectionstatus", "currentop", "hello", "ismaster", "getparameter", "hostinfo", "usersinfo", "rolesinfo", "validate", "getlog", "replsetgetstatus", "top", "getcmdlineopts", "listcommands", "datasize", "dbhash", "getmore"];

/// L'opération modifie des données ou la structure.
pub fn is_write(op: &Op) -> bool {
    match op {
        Op::Write { .. } => true,
        Op::Cursor { cmd, .. } | Op::Command { cmd, .. } => {
            let first = cmd.keys().next().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            let inner = if first == "explain" { cmd.get_document("explain").ok() } else { None };
            let c = inner.unwrap_or(cmd);
            let out = c.get_array("pipeline").is_ok_and(|p| p.iter().any(|s| s.as_document().is_some_and(|d| d.contains_key("$out") || d.contains_key("$merge"))));
            out || !READS.contains(&first.as_str())
        }
        _ => false,
    }
}

/// Mise en forme : les groupes courts restent sur une ligne.
pub fn format(src: &str) -> String {
    let parts = crate::lexer::split(src, Engine::Mongo);
    parts.iter().map(|r| format_one(&src[r.clone()])).collect::<Vec<_>>().join("\n\n")
}

fn format_one(src: &str) -> String {
    enum N {
        T(String),
        G(char, Vec<N>, char),
    }
    fn build(t: &mut std::iter::Peekable<std::vec::IntoIter<(Tok, String)>>) -> Vec<N> {
        let mut v = vec![];
        while let Some((_, x)) = t.peek() {
            match x.as_str() {
                "}" | "]" | ")" => break,
                "{" | "[" | "(" => {
                    let o = x.chars().next().unwrap();
                    t.next();
                    let inner = build(t);
                    t.next();
                    v.push(N::G(o, inner, match o { '{' => '}', '[' => ']', _ => ')' }));
                }
                _ => v.push(N::T(t.next().unwrap().1)),
            }
        }
        v
    }
    fn flat(v: &[N]) -> String {
        let mut o = String::new();
        for n in v {
            match n {
                N::T(s) if s == "," => o.push_str(", "),
                N::T(s) if s == ":" => o.push_str(": "),
                N::T(s) if s == "new" => o.push_str("new "),
                N::T(s) => o.push_str(s),
                N::G('{', i, _) if !i.is_empty() => o += &format!("{{ {} }}", flat(i)),
                N::G(a, i, b) => o += &format!("{a}{}{b}", flat(i)),
            }
        }
        o
    }
    fn wide(v: &[N], ind: usize) -> String {
        let mut o = String::new();
        for n in v {
            match n {
                N::T(s) if s == ":" => o.push_str(": "),
                N::T(s) if s == "new" => o.push_str("new "),
                N::T(s) if s == "," => o.push_str(", "),
                N::T(s) => o.push_str(s),
                N::G(a, i, b) => {
                    let f = flat(std::slice::from_ref(n));
                    let single = *a == '(' && !i.iter().any(|n| matches!(n, N::T(s) if s == ","));
                    if f.len() + ind <= 72 {
                        o += &f;
                    } else if single {
                        o += &format!("({})", wide(i, ind));
                    } else {
                        let pad = "  ".repeat(ind / 2 + 1);
                        let mut items = vec![];
                        let mut cur = 0;
                        for k in 0..=i.len() {
                            if k == i.len() || matches!(&i[k], N::T(s) if s == ",") {
                                if k > cur {
                                    items.push(format!("{pad}{}", wide(&i[cur..k], ind + 2)));
                                }
                                cur = k + 1;
                            }
                        }
                        o += &format!("{a}\n{}\n{}{b}", items.join(",\n"), "  ".repeat(ind / 2));
                    }
                }
            }
        }
        o
    }
    let toks: Vec<(Tok, String)> = lex(src, Engine::Mongo).into_iter().filter(|t| t.kind != Tok::Space).map(|t| (t.kind, t.text(src).to_string())).collect();
    if toks.iter().any(|t| t.0 == Tok::Comment) || src.starts_with("use ") || src.starts_with("show ") || src.contains('/') {
        return src.trim().to_string(); // commentaires et expressions régulières : on ne touche à rien
    }
    wide(&build(&mut toks.into_iter().peekable()), 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p(s: &str) -> Op {
        parse(s, &Params::new()).unwrap()
    }
    #[test]
    fn find() {
        assert_eq!(
            p("db.clients.find({ville: 'Quimper', n: {$gt: 5}}, {nom: 1}).sort({nom: -1}).limit(10);"),
            Op::Cursor { db: None, cmd: doc! {"find":"clients","filter":{"ville":"Quimper","n":{"$gt":5}},"projection":{"nom":1},"sort":{"nom":-1},"limit":10} }
        );
        assert!(matches!(p("db['mes-logs'].find()"), Op::Cursor { cmd, .. } if cmd.get_str("find").ok() == Some("mes-logs")));
        assert!(matches!(p("db.getSiblingDB('x').a.b.findOne({_id: ObjectId('507f1f77bcf86cd799439011')})"), Op::Cursor { db: Some(d), cmd } if d == "x" && cmd.get_str("find").ok() == Some("a.b") && cmd.get_document("filter").unwrap().get_object_id("_id").is_ok()));
    }
    #[test]
    fn types() {
        assert!(matches!(parse_value("NumberDecimal('1.50')"), Bson::Decimal128(_)));
        assert!(matches!(parse_value("{\"$date\":\"2024-01-02T00:00:00Z\"}"), Bson::DateTime(_)));
        assert!(matches!(parse_value("ISODate('2024-01-02')"), Bson::DateTime(_)));
        assert!(matches!(parse_value("/^a\\/b/i"), Bson::RegularExpression(_)));
        assert_eq!(parse_value("bonjour toi"), Bson::String("bonjour toi".into()));
        assert_eq!(parse_value("12"), Bson::Int32(12));
    }
    #[test]
    fn ecritures() {
        assert!(is_write(&p("db.a.deleteMany({})")));
        assert!(is_write(&p("db.a.aggregate([{$match:{}},{$out:'b'}])")));
        assert!(!is_write(&p("db.a.aggregate([{$match:{}}])")));
        assert!(is_write(&p("{dropDatabase: 1}")));
        assert!(is_write(&p("db.runCommand({insert:'a',documents:[{}]})")));
        assert!(!is_write(&p("db.a.explain().find({x:1})")));
    }
    #[test]
    fn erreurs_et_parametres() {
        let e = parse("db.a.find({x: })", &Params::new()).unwrap_err();
        assert_eq!(e.position, Some(14));
        assert_eq!(params("db.a.find({ville: :ville, n: {$in: [:x, 2]}})"), ["ville", "x"]);
        let m = Params::from([("ville".to_string(), Bson::String("Brest".into()))]);
        assert!(matches!(parse("db.a.find({ville: :ville})", &m).unwrap(), Op::Cursor { cmd, .. } if cmd.get_document("filter").unwrap().get_str("ville").ok() == Some("Brest")));
    }
    #[test]
    fn mise_en_forme() {
        let f = format("db.a.aggregate([{$match:{ville:'Quimper',actif:true}},{$group:{_id:'$ville',total:{$sum:'$montant'}}}])");
        assert!(f.lines().count() >= 4, "{f}");
        assert_eq!(parse(&f, &Params::new()).unwrap(), p("db.a.aggregate([{$match:{ville:'Quimper',actif:true}},{$group:{_id:'$ville',total:{$sum:'$montant'}}}])"));
    }
}
