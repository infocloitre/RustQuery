//! Plans d'exécution, ramenés à un même arbre pour les quatre moteurs (REQ-12).

use crate::driver::{Conn, Event};
use crate::*;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Node {
    pub op: String,
    /// Table ou index lu.
    pub target: String,
    pub detail: String,
    pub est_rows: Option<f64>,
    pub rows: Option<f64>,
    /// Coût ou temps cumulé, dans l'unité du moteur.
    pub total: f64,
    /// Part propre à cette étape, de 0 à 1.
    pub share: f64,
    pub ms: Option<f64>,
    pub warnings: Vec<String>,
    pub children: Vec<Node>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Plan {
    pub root: Node,
    /// Réponse brute du serveur.
    pub raw: String,
    pub real: bool,
    pub advice: Vec<String>,
}

impl Plan {
    /// Étapes à plat, avec leur profondeur.
    pub fn flat(&self) -> Vec<(usize, &Node)> {
        fn walk<'a>(n: &'a Node, d: usize, out: &mut Vec<(usize, &'a Node)>) {
            out.push((d, n));
            n.children.iter().for_each(|c| walk(c, d + 1, out));
        }
        let mut v = vec![];
        walk(&self.root, 0, &mut v);
        v
    }
}

/// Remplace les `:param` par des valeurs écrites : un plan ne se demande pas toujours avec des paramètres liés.
pub fn inline(e: Engine, sql: &str, params: &HashMap<String, Option<String>>) -> String {
    lexer::replace_params(sql, e, |n| match params.get(n).cloned().flatten() {
        None => "NULL".into(),
        Some(v) if v.parse::<f64>().is_ok() && !(v.len() > 1 && v.starts_with('0') && !v.starts_with("0.")) => v,
        Some(v) => e.string(&v),
    })
}

/// Demande le plan. Avec `real`, la requête est exécutée ; une écriture est ensuite annulée.
pub async fn explain(c: &mut dyn Conn, e: Engine, sql: &str, params: &HashMap<String, Option<String>>, real: bool, cancel: &CancellationToken) -> Result<Plan> {
    let sql = sql.trim().trim_end_matches(';');
    if e == Engine::Mongo {
        return mongo(c, sql, params, real, cancel).await;
    }
    let sql = inline(e, sql, params);
    let undo = real && safety::classify(&sql, e).write;
    if undo {
        c.begin().await?;
    }
    let r = match e {
        Engine::Postgres => pg(c, &sql, real, cancel).await,
        Engine::MySql => mysql(c, &sql, real, cancel).await,
        _ => mssql(c, &sql, real, cancel).await,
    };
    if undo {
        c.rollback().await?;
    }
    let mut p = r?;
    p.real = real;
    shares(&mut p.root);
    Ok(p)
}

/// Calcule la part propre de chaque étape et signale les écarts d'estimation.
fn shares(root: &mut Node) {
    let total = root.total.max(1e-9);
    fn walk(n: &mut Node, total: f64) {
        let kids: f64 = n.children.iter().map(|c| c.total).sum();
        n.share = ((n.total - kids).max(0.0) / total).min(1.0);
        if let (Some(a), Some(b)) = (n.est_rows, n.rows) {
            if (a.max(1.0) / b.max(1.0)).max(b.max(1.0) / a.max(1.0)) >= 10.0 && a.max(b) > 100.0 {
                n.warnings.push(format!("{} : {a:.0} {} {b:.0}", tr("Estimation fausse", "Wrong estimate"), tr("lignes prévues, réel", "rows expected, actual")));
            }
        }
        n.children.iter_mut().for_each(|c| walk(c, total));
    }
    walk(root, total);
}

async fn text(c: &mut dyn Conn, q: String, cancel: &CancellationToken) -> Result<String> {
    let mut s = String::new();
    c.run(&q.into(), &mut |e| {
        if let Event::Rows(r) = e {
            for r in r {
                s.push_str(&r.first().map(|c| c.str()).unwrap_or_default());
                s.push('\n');
            }
        }
        Ok(())
    }, cancel).await?;
    Ok(s)
}

async fn pg(c: &mut dyn Conn, sql: &str, real: bool, cancel: &CancellationToken) -> Result<Plan> {
    let raw = text(c, format!("EXPLAIN (FORMAT JSON{}) {sql}", if real { ", ANALYZE, BUFFERS" } else { "" }), cancel).await.map_err(|mut e| {
        e.position = None;
        e
    })?;
    let v: Value = serde_json::from_str(&raw)?;
    fn node(v: &Value) -> Node {
        let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let f = |k: &str| v[k].as_f64();
        let loops = f("Actual Loops").unwrap_or(1.0);
        let mut detail = vec![];
        for k in ["Join Type", "Index Cond", "Hash Cond", "Merge Cond", "Join Filter", "Filter", "Recheck Cond", "Sort Method", "Strategy"] {
            if let Some(x) = v[k].as_str() {
                detail.push(format!("{k}: {x}"));
            }
        }
        for k in ["Sort Key", "Group Key"] {
            if let Some(a) = v[k].as_array() {
                detail.push(format!("{k}: {}", a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")));
            }
        }
        let mut warnings = vec![];
        let removed = f("Rows Removed by Filter").unwrap_or(0.0) * loops;
        let rows = f("Actual Rows").map(|r| r * loops);
        if s("Node Type") == "Seq Scan" && (removed > 1000.0 && removed > 9.0 * rows.unwrap_or(0.0) || (rows.is_none() && f("Plan Rows").unwrap_or(0.0) > 10_000.0 && v["Filter"].is_string())) {
            warnings.push(tr("Lecture de toute la table pour peu de lignes utiles : un index aiderait", "Reads the whole table for few useful rows: an index would help").into());
        }
        if s("Sort Space Type") == "Disk" {
            warnings.push(tr("Tri fait sur disque : work_mem trop petit", "Sort done on disk: work_mem too small").into());
        }
        let mut target = s("Relation Name");
        let ix = s("Index Name");
        if !ix.is_empty() {
            target = if target.is_empty() { ix } else { format!("{target} ({ix})") };
        }
        let ms = f("Actual Total Time").map(|t| t * loops);
        Node { op: s("Node Type"), target, detail: detail.join("\n"), est_rows: f("Plan Rows").map(|r| r * loops), rows, total: ms.unwrap_or(f("Total Cost").unwrap_or(0.0)), ms, warnings, children: v["Plans"].as_array().into_iter().flatten().map(node).collect(), ..Default::default() }
    }
    Ok(Plan { root: node(&v[0]["Plan"]), raw: serde_json::to_string_pretty(&v)?, ..Default::default() })
}

async fn mysql(c: &mut dyn Conn, sql: &str, real: bool, cancel: &CancellationToken) -> Result<Plan> {
    let raw = text(c, format!("EXPLAIN {} {sql}", if real { "ANALYZE" } else { "FORMAT=TREE" }), cancel).await?;
    Ok(Plan { root: tree(&raw), raw, ..Default::default() })
}

/// Lit l'arbre texte de MySQL : `-> étape (cost=… rows=…) (actual time=a..b rows=… loops=…)`.
fn tree(raw: &str) -> Node {
    let num = |s: &str, k: &str| -> Option<f64> {
        let i = s.find(k)? + k.len();
        s[i..].split(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | 'e' | '+' | '-'))).next()?.parse().ok()
    };
    let mut stack: Vec<(usize, Node)> = vec![];
    let mut roots: Vec<Node> = vec![];
    let mut close = |stack: &mut Vec<(usize, Node)>, depth: usize| {
        while stack.last().is_some_and(|x| x.0 >= depth) {
            let (_, n) = stack.pop().unwrap();
            match stack.last_mut() {
                Some(p) => p.1.children.push(n),
                None => roots.push(n),
            }
        }
    };
    for l in raw.lines() {
        let Some(at) = l.find("-> ") else { continue };
        close(&mut stack, at);
        let body = &l[at + 3..];
        let cut = body.find("  (").unwrap_or(body.len());
        let (head, stats) = body.split_at(cut);
        let (est, act) = match stats.find("(actual") {
            Some(i) => stats.split_at(i),
            None => (stats, ""),
        };
        let loops = num(act, "loops=").unwrap_or(1.0);
        let end = act.find("..").and_then(|i| num(&act[i..], "..")).map(|t| t * loops);
        let (op, detail) = head.split_once(": ").unwrap_or((head, ""));
        let mut n = Node { op: op.into(), detail: detail.into(), est_rows: num(est, "rows=").map(|r| r * loops), rows: num(act, "rows=").map(|r| r * loops), total: end.or(num(est, "cost=")).unwrap_or(0.0), ms: end, ..Default::default() };
        if let Some(i) = op.find(" on ") {
            n.target = op[i + 4..].split(" using ").map(|s| s.split_whitespace().next().unwrap_or("")).collect::<Vec<_>>().join(" / ");
        }
        if op.starts_with("Table scan") && !op.contains('<') && n.rows.or(n.est_rows).unwrap_or(0.0) > 10_000.0 {
            n.warnings.push(tr("Toute la table est lue", "The whole table is read").into());
        }
        stack.push((at, n));
    }
    close(&mut stack, 0);
    if roots.len() == 1 {
        return roots.remove(0);
    }
    Node { op: tr("Requête", "Query").into(), total: roots.iter().map(|r| r.total).sum(), children: roots, ..Default::default() }
}

// ------------------------------------------------ SQL Server : plan XML

#[derive(Default, Debug)]
pub(crate) struct Xml {
    pub name: String,
    pub attrs: HashMap<String, String>,
    pub children: Vec<Xml>,
}

impl Xml {
    pub fn parse(s: &str) -> Xml {
        use quick_xml::events::Event as X;
        let mut r = quick_xml::Reader::from_str(s);
        let mut stack = vec![Xml::default()];
        let elt = |e: &quick_xml::events::BytesStart| Xml { name: e.local_name().as_ref().to_string(), attrs: e.attributes().flatten().map(|a| (a.key.as_ref().to_string(), quick_xml::escape::unescape(&a.value).map(|v| v.into_owned()).unwrap_or_default())).collect(), children: vec![] };
        loop {
            match r.read_event() {
                Ok(X::Start(e)) => stack.push(elt(&e)),
                Ok(X::Empty(e)) => stack.last_mut().unwrap().children.push(elt(&e)),
                Ok(X::End(_)) if stack.len() > 1 => {
                    let n = stack.pop().unwrap();
                    stack.last_mut().unwrap().children.push(n);
                }
                Ok(X::Eof) | Err(_) => break,
                _ => {}
            }
        }
        while stack.len() > 1 {
            let n = stack.pop().unwrap();
            stack.last_mut().unwrap().children.push(n);
        }
        stack.pop().unwrap()
    }
    pub fn a(&self, k: &str) -> &str {
        self.attrs.get(k).map(|s| s.as_str()).unwrap_or("")
    }
    /// Descendants les plus proches portant ce nom.
    pub fn find<'a>(&'a self, name: &str, out: &mut Vec<&'a Xml>) {
        for c in &self.children {
            if c.name == name {
                out.push(c);
            } else {
                c.find(name, out);
            }
        }
    }
    fn all<'a>(&'a self, name: &str) -> Vec<&'a Xml> {
        let mut v = vec![];
        self.find(name, &mut v);
        v
    }
}

async fn mssql(c: &mut dyn Conn, sql: &str, real: bool, cancel: &CancellationToken) -> Result<Plan> {
    let set = if real { "STATISTICS XML" } else { "SHOWPLAN_XML" };
    c.exec(format!("SET {set} ON").into()).await?;
    let mut raws = vec![];
    let mut showplan = false;
    let r = c
        .run(&sql.into(), &mut |e| {
            match e {
                Event::Columns(c) => showplan = c.first().is_some_and(|c| c.name.contains("XML Showplan")),
                Event::Rows(r) if showplan => raws.extend(r.first().and_then(|r| r.first()).map(|c| c.str())),
                _ => {}
            }
            Ok(())
        }, cancel)
        .await;
    c.exec(format!("SET {set} OFF").into()).await?;
    r?;
    let mut roots = vec![];
    let mut advice = vec![];
    for raw in &raws {
        let x = Xml::parse(raw);
        for g in x.all("MissingIndexGroup") {
            for m in g.all("MissingIndex") {
                let cols = |u: &str| m.children.iter().filter(|c| c.a("Usage") == u).flat_map(|c| c.children.iter().map(|c| c.a("Name").to_string())).collect::<Vec<_>>();
                let mut key = cols("EQUALITY");
                key.extend(cols("INEQUALITY"));
                let inc = cols("INCLUDE");
                advice.push(format!("CREATE INDEX ix_{} ON {}.{} ({}){};", m.a("Table").trim_matches(['[', ']']), m.a("Schema"), m.a("Table"), key.join(", "), if inc.is_empty() { String::new() } else { format!(" INCLUDE ({})", inc.join(", ")) }));
            }
        }
        for r in x.all("RelOp") {
            roots.push(relop(r));
        }
    }
    let root = if roots.len() == 1 { roots.remove(0) } else { Node { op: tr("Lot", "Batch").into(), total: roots.iter().map(|r| r.total).sum(), children: roots, ..Default::default() } };
    Ok(Plan { root, raw: raws.iter().map(|r| grid::pretty_xml(r)).collect::<Vec<_>>().join("\n"), advice, ..Default::default() })
}

fn relop(x: &Xml) -> Node {
    let f = |k: &str| x.a(k).parse::<f64>().ok();
    let info = x.children.iter().find(|c| c.name == "RunTimeInformation");
    let sum = |k: &str| info.map(|i| i.children.iter().filter_map(|t| t.a(k).parse::<f64>().ok()).sum::<f64>());
    // Les objets cités par l'étape elle-même, sans ceux de ses enfants.
    fn own<'a>(x: &'a Xml, out: &mut Vec<&'a Xml>) {
        for c in &x.children {
            if c.name == "RelOp" {
                continue;
            }
            if c.name == "Object" {
                out.push(c);
            }
            own(c, out);
        }
    }
    let mut objs = vec![];
    own(x, &mut objs);
    let clean = |s: &str| s.trim_matches(['[', ']']).to_string();
    let target = objs.first().map(|o| if o.a("Index").is_empty() { clean(o.a("Table")) } else { format!("{} ({})", clean(o.a("Table")), clean(o.a("Index"))) }).unwrap_or_default();
    let mut warnings: Vec<String> = x.children.iter().filter(|c| c.name == "Warnings").flat_map(|w| w.children.iter().map(|c| c.name.clone())).collect();
    let op = x.a("PhysicalOp").to_string();
    if matches!(op.as_str(), "Table Scan" | "Clustered Index Scan") && sum("ActualRowsRead").or(f("EstimatedRowsRead")).unwrap_or(0.0) > 10_000.0 {
        warnings.push(tr("Toute la table est lue", "The whole table is read").into());
    }
    let mut kids = vec![];
    x.find("RelOp", &mut kids);
    let detail = if x.a("LogicalOp") != op { x.a("LogicalOp").to_string() } else { String::new() };
    Node { op, target, detail, est_rows: f("EstimateRows"), rows: sum("ActualRows"), total: f("EstimatedTotalSubtreeCost").unwrap_or(0.0), ms: info.map(|i| i.children.iter().filter_map(|t| t.a("ActualElapsedms").parse::<f64>().ok()).fold(0.0, f64::max)), warnings, children: kids.into_iter().map(relop).collect(), ..Default::default() }
}

// ------------------------------------------------ MongoDB

async fn mongo(c: &mut dyn Conn, src: &str, params: &HashMap<String, Option<String>>, real: bool, cancel: &CancellationToken) -> Result<Plan> {
    let p = params.iter().map(|(k, v)| (k.clone(), v.as_ref().map_or(bson::Bson::Null, |v| mongo_lang::parse_value(v)))).collect();
    let mut cmd = match mongo_lang::parse(src, &p)? {
        mongo_lang::Op::Command { cmd, .. } if cmd.contains_key("explain") => cmd.get_document("explain").cloned().unwrap_or_default(),
        mongo_lang::Op::Cursor { cmd, .. } | mongo_lang::Op::Distinct { cmd } | mongo_lang::Op::Write { cmd } if ["find", "aggregate", "distinct", "update", "delete", "count"].contains(&cmd.keys().next().map(|s| s.as_str()).unwrap_or("")) => cmd,
        _ => return Err(Error::unsupported(tr("Cette commande n'a pas de plan d'exécution", "This command has no execution plan"))),
    };
    cmd.remove("comment");
    let q = bson::doc! { "explain": cmd, "verbosity": if real { "executionStats" } else { "queryPlanner" } };
    let raw = text(c, bson::Bson::Document(q).into_canonical_extjson().to_string(), cancel).await?;
    let v: Value = serde_json::from_str(raw.trim())?;
    let root = mongo_root(&v);
    let mut p = Plan { root, raw: serde_json::to_string_pretty(&v)?, real, ..Default::default() };
    shares(&mut p.root);
    Ok(p)
}

fn mongo_root(v: &Value) -> Node {
    if let Some(st) = v["stages"].as_array() {
        // Agrégation : les étapes s'enchaînent, la dernière contient les précédentes.
        let mut cur: Option<Node> = None;
        for s in st {
            let Some((k, b)) = s.as_object().and_then(|o| o.iter().find(|x| x.0.starts_with('$'))) else { continue };
            let mut n = if k == "$cursor" { mongo_root(b) } else { Node { op: k.clone(), detail: b.to_string().chars().take(300).collect(), ..Default::default() } };
            let num = |x: &Value| x.as_f64().or(x["$numberLong"].as_str().and_then(|s| s.parse().ok()));
            n.rows = n.rows.or(num(&s["nReturned"]));
            n.ms = n.ms.or(num(&s["executionTimeMillisEstimate"]));
            n.total = n.ms.unwrap_or(0.0).max(cur.as_ref().map_or(0.0, |c| c.total));
            n.children.extend(cur.take());
            cur = Some(n);
        }
        return cur.unwrap_or_default();
    }
    if let Some(sh) = v["shards"].as_object() {
        return Node { op: "shards".into(), children: sh.iter().map(|(k, v)| Node { target: k.clone(), ..mongo_root(v) }).collect(), ..Default::default() };
    }
    let stats = &v["executionStats"]["executionStages"];
    let win = &v["queryPlanner"]["winningPlan"];
    let ns = v["queryPlanner"]["namespace"].as_str().and_then(|s| s.split_once('.')).map(|x| x.1).unwrap_or("");
    let mut n = mongo_stage(if stats.is_object() { stats } else if win["queryPlan"].is_object() { &win["queryPlan"] } else { win }, ns);
    if let Some(t) = v["executionStats"]["executionTimeMillis"].as_f64() {
        n.total = n.total.max(t);
    }
    n
}

fn mongo_stage(v: &Value, ns: &str) -> Node {
    let f = |k: &str| v[k].as_f64().or(v[k]["$numberLong"].as_str().and_then(|s| s.parse().ok()));
    let op = v["stage"].as_str().unwrap_or("?").to_string();
    let mut d = vec![];
    for k in ["filter", "indexBounds", "sortPattern", "transformBy", "limitAmount"] {
        if !v[k].is_null() {
            d.push(format!("{k}: {}", v[k]));
        }
    }
    for k in ["docsExamined", "keysExamined"] {
        if let Some(x) = f(k) {
            d.push(format!("{k}: {x}"));
        }
    }
    let mut warnings = vec![];
    if op == "COLLSCAN" && (f("docsExamined").unwrap_or(0.0) > 1000.0 || f("docsExamined").is_none() && v["filter"].as_object().is_some_and(|o| !o.is_empty())) {
        warnings.push(tr("Toute la collection est lue : un index sur les champs filtrés aiderait", "The whole collection is read: an index on the filtered fields would help").into());
    }
    let mut children: Vec<Node> = v["inputStage"].as_object().map(|_| mongo_stage(&v["inputStage"], ns)).into_iter().collect();
    children.extend(v["inputStages"].as_array().into_iter().flatten().map(|x| mongo_stage(x, ns)));
    let target = match (op.as_str(), v["indexName"].as_str()) {
        (_, Some(i)) => format!("{ns} ({i})"),
        ("COLLSCAN" | "FETCH", _) => ns.into(),
        _ => String::new(),
    };
    let ms = f("executionTimeMillisEstimate");
    Node { op, target, detail: d.join("\n"), rows: f("nReturned"), ms, total: ms.unwrap_or(0.0), warnings, children, ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arbre_mysql() {
        let mut n = tree("-> Limit: 10 row(s)  (cost=5 rows=10) (actual time=0.1..9.0 rows=10 loops=1)\n    -> Nested loop inner join  (cost=4 rows=2000) (actual time=0.1..8.0 rows=10 loops=1)\n        -> Table scan on a  (cost=1 rows=20000) (actual time=0.1..6.0 rows=20000 loops=1)\n        -> Single-row index lookup on b using PRIMARY (id=a.b)  (cost=1 rows=1) (actual time=0.01..0.01 rows=1 loops=100)\n");
        shares(&mut n);
        assert_eq!(n.op, "Limit");
        let j = &n.children[0];
        assert_eq!(j.children.len(), 2);
        assert_eq!(j.children[1].target, "b / PRIMARY");
        assert_eq!(j.children[1].rows, Some(100.0));
        assert!((j.children[0].share - 6.0 / 9.0).abs() < 0.01);
        assert_eq!(j.children[0].warnings.len(), 1);
    }
}
