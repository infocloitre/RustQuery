//! Pilotes contre de vrais serveurs. Adresses : tests/docker/compose.yml.
mod common;
use common::*;
use rustquery_core::*;
use std::time::{Duration, Instant};

#[tokio::test(flavor = "multi_thread")]
async fn types_et_catalogue() {
    for e in Engine::ALL {
        let s = open(e).await;
        println!("{} {}", e.label(), s.version);
        let (db, schema) = seed(&s, "cat").await;
        let dbs = s.databases().await.unwrap();
        assert!(dbs.contains(&db), "{e:?} {dbs:?}");
        let kind = if e.is_sql() { ObjectKind::Table } else { ObjectKind::Collection };
        let names: Vec<_> = s.objects(&db, &schema, kind).await.unwrap().iter().map(|o| o.name.clone()).collect();
        assert!(names.contains(&"clients".to_string()) && names.contains(&"commandes".to_string()), "{e:?} {names:?}");
        let t = s.table(&TableRef::new(&db, &schema, "commandes")).await.unwrap();
        assert!(t.row_key().is_some());
        if e.is_sql() {
            assert_eq!(t.foreign_keys.len(), 1, "{e:?}");
            assert_eq!(t.foreign_keys[0].ref_table, "clients");
            assert_eq!(t.foreign_keys[0].columns, ["client_id"]);
            let c = s.table(&TableRef::new(&db, &schema, "clients")).await.unwrap();
            assert!(c.column("id").unwrap().auto_increment);
            assert!(!c.column("nom").unwrap().nullable);
            // Le DDL produit doit être rejouable.
            let ddl = s.ddl(&db, &DbObject::new(ObjectKind::Table, &schema, "clients")).await.unwrap();
            assert!(ddl.contains("CREATE TABLE"), "{ddl}");
        }
        let all = s.tables(&db, &schema).await.unwrap();
        assert!(all.len() >= 2);
        s.driver.activity(&mut *s.meta(&db).await.unwrap().conn).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn parametres_et_erreurs() {
    for e in Engine::ALL {
        let s = open(e).await;
        let (db, schema) = seed(&s, "par").await;
        let r = session::Runner::new(s.clone(), &db, &schema);
        let t = e.table(&schema, "clients");
        let sql = if e.is_sql() { format!("SELECT nom FROM {t} WHERE ville = :ville AND id >= :n") } else { "db.clients.find({ville: :ville, _id: {$gte: :n}}, {nom: 1})".into() };
        let p = [("ville".to_string(), Some("Quimper".to_string())), ("n".to_string(), Some("1".to_string()))].into();
        let x = r.execute(session::statements(&sql, e, 0), p).wait().await;
        assert!(x.error.is_none(), "{e:?} {:?}", x.error);
        assert_eq!(x.results[0].len(), 2, "{e:?}");
        // Position de l'erreur dans le texte.
        let bad = if e.is_sql() { format!("SELECT 1{}SELECT nom FRM {t}", if e == Engine::SqlServer { "\nGO\n" } else { ";\n" }) } else { "db.clients.find({});\ndb.clients.fnd({})".into() };
        let x = r.execute(session::statements(&bad, e, 0), Default::default()).wait().await;
        let err = x.error.expect("erreur attendue");
        println!("{e:?} {:?} {:?}", err.position, err.message);
        assert!(err.position.is_some_and(|p| p > 9), "{e:?} {err:?}");
        assert_eq!(x.results.len(), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn annulation() {
    for e in Engine::ALL {
        let s = open(e).await;
        let r = session::Runner::new(s.clone(), s.default_db(), "");
        let sql = match e {
            Engine::Postgres => "SELECT pg_sleep(30)",
            Engine::MySql => "SELECT SLEEP(30)",
            Engine::SqlServer => "WAITFOR DELAY '00:00:30'",
            Engine::Mongo => "db.getSiblingDB('admin').aggregate([{$currentOp: {}}, {$limit: 1}, {$addFields: {x: {$function: {body: 'function(){sleep(30000);return 1}', args: [], lang: 'js'}}}}])",
        };
        r.execute(session::statements(if e.is_sql() { "SELECT 1" } else { "show dbs" }, e, 0), Default::default()).wait().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let x = r.execute(session::statements(sql, e, 0), Default::default());
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert!(!x.snapshot().done, "{e:?} {:?}", x.snapshot().error);
        let t = Instant::now();
        x.cancel.cancel();
        let st = x.wait().await;
        println!("{e:?} annulé en {:?}", t.elapsed());
        let err = st.error.unwrap();
        assert_eq!(err.kind, ErrKind::Cancelled, "{e:?} {err:?}");
        assert!(t.elapsed() < Duration::from_secs(2), "{e:?}");
        // La connexion reste utilisable.
        let x = r.execute(session::statements(if e.is_sql() { "SELECT 1" } else { "show dbs" }, e, 0), Default::default()).wait().await;
        assert!(x.error.is_none(), "{e:?} {:?}", x.error);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn transactions_et_lecture_seule() {
    for e in [Engine::Postgres, Engine::MySql, Engine::SqlServer] {
        let s = open(e).await;
        let (db, schema) = seed(&s, "trx").await;
        let r = session::Runner::new(s.clone(), &db, &schema);
        let t = e.table(&schema, "clients");
        let run = |sql: String| r.execute(session::statements(&sql, e, 0), Default::default());
        r.set_manual(true);
        run(format!("UPDATE {t} SET nom = 'Z'")).wait().await;
        assert!(r.pending());
        r.rollback().await.unwrap();
        r.set_manual(false);
        let x = run(format!("SELECT count(*) FROM {t} WHERE nom = 'Z'")).wait().await;
        assert_eq!(x.results[0].rows(0..1).unwrap()[0][0].i64(), Some(0), "{e:?}");
        // Lecture seule : bloquée dans l'application, et côté serveur quand il le permet.
        let ro = open_with(e, |c| c.read_only = true).await;
        let rr = session::Runner::new(ro.clone(), &db, &schema);
        let x = rr.execute(session::statements(&format!("DELETE FROM {t}"), e, 0), Default::default()).wait().await;
        assert_eq!(x.error.unwrap().kind, ErrKind::ReadOnly);
        if ro.driver.caps().server_read_only {
            let err = ro.connect(&db).await.unwrap().exec(format!("DELETE FROM {t}").into()).await.unwrap_err();
            println!("{e:?} {:?} {}", err.kind, err.message);
            assert_eq!(err.kind, ErrKind::ReadOnly);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_et_resultats_multiples() {
    for (e, sql, sets, msg) in [
        (Engine::Postgres, "DO $$ BEGIN RAISE NOTICE 'bonjour'; END $$; SELECT 1; SELECT 2, 3", 2, "bonjour"),
        (Engine::SqlServer, "PRINT 'bonjour'; SELECT 1; SELECT 2\nGO\nSELECT 3", 3, "bonjour"),
        (Engine::MySql, "SELECT 1; SELECT 2; SELECT 3 WHERE 1=0", 3, ""),
    ] {
        let s = open(e).await;
        let r = session::Runner::new(s.clone(), s.default_db(), "");
        let x = r.execute(session::statements(sql, e, 0), Default::default()).wait().await;
        assert!(x.error.is_none(), "{e:?} {:?}", x.error);
        assert_eq!(x.results.len(), sets, "{e:?}");
        assert!(x.messages.iter().any(|m| m.text.contains(msg)) || msg.is_empty(), "{e:?} {:?}", x.messages);
        assert!(!x.results.last().unwrap().columns().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn grands_resultats() {
    for e in Engine::ALL {
        let s = open(e).await;
        let r = session::Runner::new(s.clone(), s.default_db(), "");
        let sql = match e {
            Engine::Postgres => "SELECT i, md5(i::text) h, now() + i * interval '1 s' d FROM generate_series(1, 100000) i",
            Engine::MySql => "WITH d AS (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) SELECT a.n, md5(b.n) h, now() d FROM d a, d b, d c, d e, d f",
            Engine::SqlServer => "SELECT TOP 100000 ROW_NUMBER() OVER (ORDER BY (SELECT 1)) i, NEWID() h, SYSDATETIME() d FROM sys.all_columns a, sys.all_columns b",
            Engine::Mongo => "db.getSiblingDB('admin').aggregate([{$currentOp:{}},{$limit:1},{$project:{i:{$range:[0,100000]}}},{$unwind:'$i'}])",
        };
        let t = Instant::now();
        let x = r.execute(session::statements(sql, e, 0), Default::default()).wait().await;
        assert!(x.error.is_none(), "{e:?} {:?}", x.error);
        assert_eq!(x.results[0].len(), 100_000, "{e:?}");
        println!("{e:?} 100 000 lignes en {:?}, disque : {}", t.elapsed(), x.results[0].on_disk());
    }
}
