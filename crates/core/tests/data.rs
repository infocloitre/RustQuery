//! Grille, assistant, exports, imports et outils de données sur les quatre moteurs.
mod common;
use common::*;
use rustquery_core::*;
use std::collections::HashMap;
use std::sync::Arc;

fn never() -> CancellationToken {
    CancellationToken::new()
}

#[tokio::test(flavor = "multi_thread")]
async fn grille_lire_corriger_annuler() {
    use grid::*;
    for e in Engine::ALL {
        let s = open(e).await;
        let (db, sc) = seed(&s, "grille").await;
        let t = TableRef::new(&db, &sc, "clients");
        let def = s.table(&t).await.unwrap();
        let mut v = View { table: t.clone(), filters: vec![parse_filter("ville", "quimp", Kind::Text).unwrap()], sort: vec![("nom".into(), true)], limit: 100, ..Default::default() };
        let read = |v: View| {
            let (s, def, db) = (s.clone(), def.clone(), db.clone());
            async move {
                let (c, r) = s.rows(&db, select(e, &def, &v).unwrap()).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full()));
                let r = result::ResultSet::from_rows("", c, &r);
                (r.columns(), r.rows(0..1000).unwrap())
            }
        };
        let (cols, rows) = read(v.clone()).await;
        assert_eq!(rows.len(), 2, "{e:?}");
        let nom = cols.iter().position(|c| c.name == "nom").unwrap();
        assert_eq!(rows[0][nom], Cell::text("Client C"));
        assert_eq!(count_value(&s.rows(&db, count(e, &def, &v).unwrap()).await.unwrap().1), 2, "{e:?}");
        // Pagination
        v.filters.clear();
        v.sort.clear();
        v.limit = 3;
        v.offset = 3;
        assert_eq!(read(v.clone()).await.1.len(), 1, "{e:?}");
        // Modifier, insérer, supprimer dans une même validation
        v.offset = 0;
        v.limit = 100;
        let (cols, rows) = read(v.clone()).await;
        let ids = |n: &str| rows.iter().find(|r| r[cols.iter().position(|c| c.name == "nom").unwrap()] == Cell::text(n)).unwrap().clone();
        let text = |c: &str, x: &str| Val::Set(parse_input(e, def.column(c).unwrap(), x));
        let mut ins = vec![("nom".to_string(), text("nom", "Neuf")), ("ville".to_string(), text("ville", "Morlaix"))];
        if e == Engine::Mongo {
            ins.push(("_id".into(), Val::Set(Cell::Int(10))));
        }
        let ch = [Change::Update { old: ids("Client A"), set: vec![("nom".into(), text("nom", "D'Arc \"é\"")), ("ville".into(), Val::Set(Cell::Null))] }, Change::Insert { values: ins }];
        let st = statements(e, &def, &t, &cols, &ch).unwrap();
        assert_eq!(apply(&s, &db, &st).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full())), 2);
        let (c2, r2) = read(v.clone()).await;
        let n = c2.iter().position(|c| c.name == "nom").unwrap();
        assert!(r2.iter().any(|r| r[n] == Cell::text("D'Arc \"é\"")) && r2.len() == 5, "{e:?}");
        // Ligne changée entre-temps : conflit, et rien n'est écrit
        let del = Change::Insert { values: vec![("nom".into(), text("nom", "Fantôme"))] };
        let bad = Change::Update { old: ids("Client A"), set: vec![("nom".into(), text("nom", "x"))] };
        if e.is_sql() {
            let st = statements(e, &def, &t, &cols, &[del, bad]).unwrap();
            let x = apply(&s, &db, &st).await.unwrap_err();
            assert_eq!(x.kind, ErrKind::Conflict, "{e:?} {}", x.full());
            assert_eq!(read(v.clone()).await.1.len(), 5, "{e:?}");
        }
        let st = statements(e, &def, &t, &c2, &[Change::Delete { old: r2.iter().find(|r| r[n] == Cell::text("Neuf")).unwrap().clone() }]).unwrap();
        apply(&s, &db, &st).await.unwrap();
        assert_eq!(read(v.clone()).await.1.len(), 4, "{e:?}");
        // Clé étrangère : valeurs proposées
        if e.is_sql() {
            let q = foreign_values(e, &def, &t, "id", "brest");
            assert_eq!(s.rows(&db, q).await.unwrap().1.len(), 0);
            assert_eq!(s.rows(&db, foreign_values(e, &def, &t, "id", "client b")).await.unwrap().1.len(), 1, "{e:?}");
        }
    }
}

/// Requête de l'assistant avec deux tables jointes, ou `find` sur MongoDB.
#[tokio::test(flavor = "multi_thread")]
async fn assistant_execute() {
    use builder::*;
    for e in Engine::ALL {
        let s = open(e).await;
        let (db, sc) = seed(&s, "assistant").await;
        let cat = complete::Catalog::load(&s, &db, &sc).await.unwrap();
        let mut sp = Spec::default();
        sp.add_table(&cat, &sc, "clients");
        if e.is_sql() {
            sp.add_table(&cat, &sc, "commandes");
            assert_eq!(sp.joins.len(), 1, "{e:?}");
            sp.fields.push(Field { table: 0, column: "nom".into(), ..Default::default() });
            sp.fields.push(Field { table: 1, column: "montant".into(), agg: Agg::Sum, alias: "total".into() });
        } else {
            sp.toggle_field(0, "nom");
        }
        if let Node::Group { items, .. } = &mut sp.filter {
            items.push(Node::Cond { table: 0, column: "ville".into(), op: Op::Eq, values: vec!["Quimper".into()] });
        }
        sp.sort.push(if e.is_sql() { Sort { field: Some(1), desc: true, ..Default::default() } } else { Sort { column: "nom".into(), desc: true, ..Default::default() } });
        sp.limit = Some(10);
        let b = sp.build(e, &cat).unwrap();
        let run = Runner::new(s.clone(), &db, &sc);
        let st = run.execute(session::statements(&b.sql, e, 0), b.values()).wait().await;
        assert!(st.error.is_none(), "{e:?} {} {:?}", b.sql, st.error);
        let r = st.results[0].rows(0..10).unwrap();
        assert_eq!(r.len(), 2, "{e:?}");
        assert_eq!(r[0].iter().find(|c| c.str().starts_with("Client")).unwrap().str(), if e.is_sql() { "Client A" } else { "Client C" });
        // Valeurs proposées
        let v = s.rows(&db, values_query(e, &sc, "clients", "ville", "")).await.unwrap().1;
        assert!(v.len() >= 2, "{e:?} {v:?}");
        // Et retour dans l'assistant
        let (back, _) = parse(e, &cat, &b.sql).unwrap();
        assert_eq!(back.tables.len(), sp.tables.len(), "{e:?}");
    }
}
use session::Runner;

#[tokio::test(flavor = "multi_thread")]
async fn export_puis_import() {
    let dir = tempfile::tempdir().unwrap();
    for e in Engine::ALL {
        let s = open(e).await;
        let (db, sc) = seed(&s, "exports").await;
        for f in export::Format::ALL {
            let p = dir.path().join(format!("{e:?}.{}", f.ext()));
            let o = export::Options { format: f, engine: e, table: if e == Engine::Mongo { "clients".into() } else { e.table(&sc, "clients") }, ..Default::default() };
            let n = export::table(&s, &TableRef::new(&db, &sc, "clients"), &p, &o, &|_| {}, &never()).await.unwrap_or_else(|x| panic!("{e:?} {f:?} {}", x.full()));
            assert_eq!(n, 4);
        }
        // Import Excel de 10 000 lignes, avec 3 lignes fautives
        let p = dir.path().join("gros.xlsx");
        let cols = vec![Column::new("ID", "", Kind::Int), Column::new("Nom", "", Kind::Text), Column::new("Montant", "", Kind::Decimal), Column::new("Le", "", Kind::Date)];
        let rows: Vec<Row> = (1..=10_000).map(|i| vec![Cell::Int(if i == 5000 { 4999 } else { i }), if i == 700 { Cell::Null } else { Cell::text(format!("Nom {i}")) }, if i == 42 { Cell::text("abc") } else { Cell::text(format!("{i}.25")) }, Cell::text("2026-03-04")]).collect();
        export::result(&Arc::new(result::ResultSet::from_rows("", cols, &rows)), &p, &export::Options { format: export::Format::Excel, ..Default::default() }, &|_| {}, &never()).unwrap();
        let r = import::open(&p, &Default::default()).unwrap();
        let sample: Vec<Row> = import::open(&p, &Default::default()).unwrap().take(200).map(|r| r.unwrap()).collect();
        let (def, bad) = if e.is_sql() {
            exec(&s, &db, &format!("CREATE TABLE gros (id int PRIMARY KEY, nom varchar(50) NOT NULL, montant decimal(12,2), le date)")).await;
            assert_eq!(import::guess_table(e, &sc, "x", &r.columns, &sample).columns[0].kind, Kind::Int);
            (s.table(&TableRef::new(&db, &sc, "gros")).await.unwrap(), 3)
        } else {
            exec(&s, &db, "db.createCollection('gros', {validator: {nom: {$type: 'string'}}}); db.gros.createIndex({id: 1}, {unique: true})").await;
            (TableDef { name: "gros".into(), columns: ["id", "nom", "montant"].iter().zip([Kind::Int, Kind::Text, Kind::Float]).map(|(n, k)| ColumnDef { name: n.to_string(), kind: k, ..Default::default() }).collect(), ..Default::default() }, 2)
        };
        let map = import::auto_map(&def, &r.columns);
        assert!(map.iter().all(|m| m.is_some()));
        let t = std::time::Instant::now();
        let rep = import::run(&s, &TableRef::new(&db, &sc, "gros"), &def, r, &map, true, &|_| {}, &never()).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full()));
        eprintln!("{e:?} import 10 000 lignes : {} ms", t.elapsed().as_millis());
        assert_eq!((rep.read, rep.written, rep.failed), (10_000, 10_000 - bad, bad), "{e:?} {:?}", rep.errors);
        assert!(rep.errors.iter().any(|x| x.line == 5001), "{:?}", rep.errors);
        rep.save(&dir.path().join("rapport.csv")).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn fichier_sql_volumineux() {
    let dir = tempfile::tempdir().unwrap();
    for e in Engine::ALL {
        let s = open(e).await;
        let (db, sc) = fresh(&s, "script").await;
        let p = dir.path().join("a.sql");
        let sep = if e == Engine::SqlServer { "\nGO\n" } else { ";\n" };
        let mut f = if e.is_sql() { format!("-- début\nCREATE TABLE t (id int PRIMARY KEY, v varchar(100)){sep}") } else { String::new() };
        for i in 0..3000 {
            f += &if e.is_sql() { format!("INSERT INTO t VALUES ({i}, 'a;b''{i}\n{}'){sep}", "é".repeat(40)) } else { format!("db.t.insertOne({{_id: {i}, v: 'a;b'}}){sep}") };
        }
        if e == Engine::Postgres {
            f += "\\restrict abc\nCOPY public.t (id, v) FROM stdin;\n5000\tx\\ty\n5001\t\\N\n\\.\n\nSELECT 1;\n";
        }
        std::fs::write(&p, &f).unwrap();
        let r = script::run(&s, &db, &p, &Default::default(), &|_| {}, &never()).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full()));
        assert!(r.errors.is_empty());
        let n = grid::count_value(&s.rows(&db, grid::count(e, &Default::default(), &grid::View { table: TableRef::new(&db, &sc, "t"), ..Default::default() }).unwrap()).await.unwrap().1);
        assert_eq!(n, if e == Engine::Postgres { 3002 } else { 3000 }, "{e:?}");
        // Erreurs relevées sans s'arrêter, avec leur ligne
        std::fs::write(&p, if e.is_sql() { format!("SELECT 1{sep}INSERT INTO t VALUES (1, 'x'){sep}INSERT INTO t VALUES (9001, 'x'){sep}") } else { "db.t.countDocuments({});\ndb.t.insertOne({_id: 1});\ndb.t.insertOne({_id: 9001});\n".into() }).unwrap();
        let r = script::run(&s, &db, &p, &script::Options { stop_on_error: false, transaction: false }, &|_| {}, &never()).await.unwrap();
        assert_eq!((r.done, r.errors.len(), r.errors[0].0), (2, 1, if e == Engine::SqlServer { 3 } else { 2 }), "{e:?} {:?}", r.errors);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn plans() {
    for e in Engine::ALL {
        let s = open(e).await;
        let (db, _) = seed(&s, "plans").await;
        let mut c = s.connect(&db).await.unwrap();
        let q = if e.is_sql() { "SELECT c.nom, SUM(o.montant) FROM clients c JOIN commandes o ON o.client_id = c.id WHERE c.ville = :v GROUP BY c.nom ORDER BY 2 DESC" } else { "db.clients.find({ville: :v}).sort({nom: 1})" };
        let p = HashMap::from([("v".to_string(), Some("Quimper".to_string()))]);
        for real in [false, true] {
            let r = plan::explain(&mut *c, e, q, &p, real, &never()).await.unwrap_or_else(|x| panic!("{e:?} {real} {}", x.full()));
            let f = r.flat();
            eprintln!("{e:?} {real} : {}", f.iter().map(|(d, n)| format!("{}{} {} {:?}/{:?} {:.0}%", "  ".repeat(*d), n.op, n.target, n.est_rows, n.rows, n.share * 100.0)).collect::<Vec<_>>().join("\n"));
            assert!(f.len() >= if e.is_sql() { 3 } else { 2 }, "{e:?} {}", r.raw);
            assert!(f.iter().any(|(_, n)| n.target.contains("clients") || n.target.contains('c')), "{e:?}");
            if real {
                assert!(f.iter().any(|(_, n)| n.rows.is_some()), "{e:?} {}", r.raw);
            }
        }
        // Une écriture expliquée réellement est annulée.
        if e.is_sql() {
            plan::explain(&mut *c, e, "DELETE FROM commandes", &Default::default(), e != Engine::MySql, &never()).await.unwrap();
            assert_eq!(c.rows("SELECT count(*) FROM commandes".into()).await.unwrap()[0][0].i64(), Some(4), "{e:?}");
        } else {
            let r = plan::explain(&mut *c, e, "db.clients.aggregate([{$match: {ville: 'Quimper'}}, {$group: {_id: '$nom', n: {$sum: 1}}}, {$sort: {n: -1}}])", &Default::default(), true, &never()).await.unwrap();
            assert!(r.flat().len() >= 2, "{}", r.raw);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn recherche_profil_suivi() {
    use std::sync::Mutex;
    for e in Engine::ALL {
        let s = open(e).await;
        let (db, sc) = seed(&s, "recherche").await;
        if e.is_sql() {
            exec(&s, &db, &format!("{}CREATE VIEW v_quimper AS SELECT id FROM clients WHERE ville = 'Quimper'", if e == Engine::SqlServer { "SELECT 1\nGO\n" } else { "" })).await;
            s.refresh("");
        }
        let hits = Mutex::new(vec![]);
        search::run(&s, &db, "quimper", &search::Options { structure: true, data: true, per_table: 50, schemas: vec![] }, &|h| hits.lock().unwrap().push(h), &|_, _| {}, &never()).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full()));
        let h = hits.into_inner().unwrap();
        assert_eq!(h.iter().filter(|h| h.kind == search::HitKind::Data).count(), 2, "{e:?} {h:?}");
        if e.is_sql() {
            assert!(h.iter().any(|h| h.kind == search::HitKind::Code), "{e:?} {h:?}");
        }
        let t = TableRef::new(&db, &sc, "clients");
        let def = s.table(&t).await.unwrap();
        for c in &def.columns {
            let p = profile::column(&s, &t, c).await.unwrap_or_else(|x| panic!("{e:?} {} {}", c.name, x.full()));
            if c.name == "ville" {
                assert_eq!((p.rows, p.nulls, p.distinct, p.top[0].clone()), (4, 1, 2, (Some("Quimper".into()), 2)), "{e:?} {p:?}");
            }
        }
        let o = monitor::overview(&s).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full()));
        assert!(o.metrics.len() > 7, "{e:?} {:?}", o.metrics);
        assert!(monitor::sizes(&s, &db).await.unwrap().iter().any(|x| x.0.ends_with("clients") && x.1 > 0), "{e:?}");
        // Arrêter une session
        let mut victim = s.connect(&db).await.unwrap();
        let q = match e {
            Engine::Postgres => "SELECT pg_sleep(20)",
            Engine::MySql => "SELECT SLEEP(20)",
            Engine::SqlServer => "WAITFOR DELAY '00:00:20'",
            Engine::Mongo => "db.clients.find({$where: 'sleep(5000); return true'})",
        };
        let h = tokio::spawn(async move { victim.exec(q.into()).await });
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;
        let o = monitor::overview(&s).await.unwrap();
        let v = o.sessions.iter().find(|x| (x.query.contains("20") && (x.query.to_lowercase().contains("sleep") || x.query.contains("WAITFOR"))) || x.query.contains("$where")).unwrap_or_else(|| panic!("{e:?} {:?}", o.sessions));
        monitor::kill(&s, &v.id).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full()));
        let t0 = std::time::Instant::now();
        let r = h.await.unwrap();
        assert!(t0.elapsed().as_secs() < 8 && (r.is_err() || e == Engine::MySql), "{e:?} {r:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn utilisateurs() {
    use users::*;
    for e in Engine::ALL {
        let s = open(e).await;
        let (db, sc) = seed(&s, "droits").await;
        let mut who = Principal { name: "rq_test_user".into(), login: true, ..Default::default() };
        match e {
            Engine::SqlServer => exec(&s, &db, "DROP USER IF EXISTS rq_test_user\nGO\nIF SUSER_ID('rq_test_user') IS NOT NULL DROP LOGIN rq_test_user").await,
            Engine::Postgres => exec(&s, &db, "DROP ROLE IF EXISTS rq_test_user").await,
            Engine::MySql => exec(&s, &db, "DROP USER IF EXISTS rq_test_user").await,
            Engine::Mongo => {
                let _ = apply(&s, &db, &[Change::Drop(who.clone())]).await;
                who.member_of = vec![format!("read@{db}")];
            }
        }
        let mut ch = vec![Change::Create { who: who.clone(), password: "Un'mot2passe!".into() }];
        if e.is_sql() {
            ch.push(Change::Grant { who: who.clone(), privileges: vec!["SELECT".into(), "INSERT".into()], on: if e == Engine::MySql { format!("{db}.clients") } else { e.table(&sc, "clients") } });
        } else {
            ch.push(Change::AddRole { who: who.clone(), role: format!("readWrite@{db}") });
        }
        apply(&s, &db, &ch).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full()));
        let p = principals(&s, &db).await.unwrap().into_iter().find(|p| p.name == "rq_test_user").unwrap_or_else(|| panic!("{e:?}"));
        let g = grants(&s, &db, &p).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full()));
        assert!(g.iter().any(|g| if e.is_sql() { g.object.contains("clients") && g.privileges.len() == 2 } else { g.privileges[0] == "readWrite" }), "{e:?} {g:?}");
        assert!(!roles(&s, &db).await.unwrap().is_empty() || e == Engine::MySql);
        let mut end = vec![];
        if e.is_sql() {
            end.push(Change::Revoke { who: p.clone(), privileges: vec!["SELECT".into(), "INSERT".into()], on: if e == Engine::MySql { format!("{db}.clients") } else { e.table(&sc, "clients") } });
        }
        end.push(Change::Password { who: p.clone(), password: "Autre3passe!".into() });
        end.push(Change::Drop(p));
        apply(&s, &db, &end).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full()));
    }
}

/// Complétion sur toute la base, et fonctions proposées vraiment connues du serveur (REQ-02).
#[tokio::test(flavor = "multi_thread")]
async fn completion_de_la_base() {
    use complete::{complete, Catalog};
    for e in Engine::ALL {
        let s = open(e).await;
        let (db, sc) = seed(&s, "completion").await;
        let labels = |c: &Catalog, q: &str| complete(c, q, q.len(), &[]).into_iter().map(|x| (x.label, x.insert)).collect::<Vec<_>>();
        let cat = Catalog::load(&s, &db, &sc).await.unwrap().load_rest(&s).await;
        if !e.is_sql() {
            assert_eq!(labels(&cat, "db.clients.find({ no")[0].0, "nom");
            continue;
        }
        assert_eq!(labels(&cat, "SELECT no")[0].0, "nom", "{e:?}");
        assert_eq!(labels(&cat, "SELECT * FROM clien")[0].0, "clients", "{e:?}");
        if e == Engine::MySql {
            // Sans base choisie : les tables de tout le serveur, avec leur base.
            let all = Catalog::load(&s, "", "").await.unwrap().load_rest(&s).await;
            assert!(labels(&all, "SELECT * FROM clien").contains(&("clients".into(), format!("{db}.clients"))));
            assert_eq!(labels(&all, &format!("SELECT * FROM {db}.clien"))[0].1, "clients");
        }
        if e == Engine::Postgres {
            exec(&s, &db, "CREATE SCHEMA autre; CREATE TABLE autre.lointaine (cle_rare int)").await;
            s.refresh(&db);
            let c = Catalog::load(&s, &db, &sc).await.unwrap().load_rest(&s).await;
            assert_eq!(labels(&c, "SELECT * FROM loint")[0].1, "autre.lointaine");
            assert_eq!(labels(&c, "SELECT cle_r")[0].0, "cle_rare");
            continue;
        }
        let mut unknown = vec![];
        for f in functions::builtin(e).iter().filter(|f| f.signature.contains('(')) {
            if let Err(x) = s.rows(&db, format!("SELECT {}{}()", if functions::is_table(e, f.name) { "* FROM " } else { "" }, f.name)).await {
                let m = x.message.to_lowercase();
                if (m.contains("function") && m.contains("does not exist")) || m.contains("not a recognized") || m.contains("invalid object name") {
                    unknown.push(f.name);
                }
            }
        }
        assert!(unknown.is_empty(), "{e:?} : {unknown:?}");
    }
}
