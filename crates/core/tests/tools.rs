//! Transfert, comparaison, sauvegarde, données de test sur les quatre moteurs.
mod common;
use common::*;
use rustquery_core::*;

fn never() -> CancellationToken {
    CancellationToken::new()
}

async fn count(s: &Session, db: &str, sc: &str, t: &str) -> u64 {
    grid::count_value(&s.rows(db, grid::count(s.engine(), &Default::default(), &grid::View { table: TableRef::new(db, sc, t), ..Default::default() }).unwrap()).await.unwrap().1)
}

/// Les seize couples de moteurs.
#[tokio::test(flavor = "multi_thread")]
async fn transfert_entre_moteurs() {
    for from in Engine::ALL {
        let a = open(from).await;
        let (da, sa) = seed(&a, "source").await;
        let defs: Vec<TableDef> = a.tables(&da, &sa).await.unwrap().iter().filter(|t| !t.view).cloned().collect();
        for to in Engine::ALL {
            let b = open(to).await;
            let (dbb, sb) = fresh(&b, &format!("cible_{}", format!("{from:?}").to_lowercase())).await;
            for round in 0..2 {
                let o = transfer::Options { drop: round == 1, ..Default::default() };
                let r = transfer::run(&a, &da, &b, &dbb, &sb, &defs, &o, &|_| {}, &never()).await.unwrap_or_else(|x| panic!("{from:?}→{to:?} {}", x.full()));
                assert!(r.tables.iter().all(|t| t.1.failed == 0 && t.1.written == 4), "{from:?}→{to:?} {:?}", r.tables);
                if round == 0 {
                    eprintln!("{from:?}→{to:?} {:?}", r.notes);
                }
            }
            assert_eq!(count(&b, &dbb, &sb, "clients").await, 4);
            if to.is_sql() && from.is_sql() {
                let t = b.table(&TableRef::new(&dbb, &sb, "commandes")).await.unwrap();
                assert_eq!(t.foreign_keys.len(), 1, "{from:?}→{to:?}");
                assert_eq!(t.column("montant").unwrap().kind, Kind::Decimal);
                // Aligné : plus aucune différence de structure ni de données
                let d = sync::compare(&sync::snapshot(&a, &da, &sa).await.unwrap(), &sync::snapshot(&b, &dbb, &sb).await.unwrap());
                assert!(d.is_empty(), "{from:?}→{to:?} {:#?}", d.iter().map(|d| (&d.name, d.state, &d.script)).collect::<Vec<_>>());
                for t in ["clients", "commandes"] {
                    let d = sync::compare_data(&a, &TableRef::new(&da, &sa, t), &b, &TableRef::new(&dbb, &sb, t), 100, &|_| {}, &never()).await.unwrap();
                    assert!(d.rows.is_empty() && d.same == 4, "{from:?}→{to:?} {:?}", d.rows);
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn aligner_une_base() {
    for e in Engine::ALL {
        let s = open(e).await;
        let (da, sc) = seed(&s, "ref").await;
        let (dbb, _) = seed(&s, "test_a_aligner").await;
        if e.is_sql() {
            let go = |v: &[&str]| v.join(if e == Engine::SqlServer { "\nGO\n" } else { ";" });
            let body = match e {
                Engine::Postgres => "CREATE FUNCTION f(a int) RETURNS int LANGUAGE sql AS 'SELECT a + 1'",
                Engine::MySql => "CREATE PROCEDURE f() SELECT 1",
                _ => "CREATE PROCEDURE f AS SELECT 1",
            };
            let add = if e == Engine::SqlServer { "ALTER TABLE clients ADD" } else { "ALTER TABLE clients ADD COLUMN" };
            exec(&s, &da, &go(&[&format!("{add} pays varchar(40) DEFAULT 'France'"), "CREATE TABLE neuve (id int PRIMARY KEY, client_id int, CONSTRAINT fk_neuve FOREIGN KEY (client_id) REFERENCES clients(id))", "CREATE INDEX ix_ville ON clients (ville)", "CREATE VIEW v AS SELECT id, nom FROM clients", body, "UPDATE clients SET nom = 'Changé' WHERE id = 2", "DELETE FROM commandes WHERE id = 4"])).await;
            exec(&s, &dbb, &go(&["CREATE TABLE vieille (id int PRIMARY KEY)", "CREATE VIEW v AS SELECT id FROM clients", &format!("{add} inutile int")])).await;
        } else {
            exec(&s, &da, "db.neuve.insertOne({a: 1}); db.clients.updateOne({_id: 2}, {$set: {nom: 'Changé'}}); db.clients.deleteOne({_id: 4})").await;
        }
        let (a, b) = (sync::snapshot(&s, &da, &sc).await.unwrap(), sync::snapshot(&s, &dbb, &sc).await.unwrap());
        let d = sync::compare(&a, &b);
        assert!(!d.is_empty());
        let st = sync::script(e, &d.iter().collect::<Vec<_>>());
        s.apply(&dbb, &st).await.unwrap_or_else(|x| panic!("{e:?} {}\n{}", x.full(), sync::text(e, &st)));
        let d = sync::compare(&a, &sync::snapshot(&s, &dbb, &sc).await.unwrap());
        assert!(d.is_empty(), "{e:?} {:#?}", d.iter().map(|d| (&d.name, d.state, &d.script, &d.source, &d.target)).collect::<Vec<_>>());
        let t = |db: &str| TableRef::new(db, &sc, "clients");
        let d = sync::compare_data(&s, &t(&da), &s, &t(&dbb), 100, &|_| {}, &never()).await.unwrap();
        assert!(d.rows.iter().any(|r| r.state == sync::State::Changed), "{e:?} {:?}", d.rows);
        sync::sync_table(&s, &t(&da), &s, &t(&dbb), true, &never()).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full()));
        let d = sync::compare_data(&s, &t(&da), &s, &t(&dbb), 100, &|_| {}, &never()).await.unwrap();
        assert!(d.rows.is_empty(), "{e:?} {:?}", d.rows);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sauvegarde_et_restauration() {
    let dir = tempfile::tempdir().unwrap();
    for e in Engine::ALL {
        let s = open(e).await;
        let (db, sc) = seed(&s, "sauve").await;
        if e.is_sql() {
            let trig = match e {
                Engine::Postgres => "CREATE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.nom := trim(NEW.nom); RETURN NEW; END $$; CREATE TRIGGER tr BEFORE INSERT ON clients FOR EACH ROW EXECUTE FUNCTION tf()",
                Engine::MySql => "DELIMITER $$\nCREATE TRIGGER tr BEFORE INSERT ON clients FOR EACH ROW BEGIN SET NEW.nom = TRIM(NEW.nom); END$$\nDELIMITER ;",
                _ => "SELECT 1\nGO\nCREATE TRIGGER tr ON clients AFTER INSERT AS BEGIN SET NOCOUNT ON; END",
            };
            exec(&s, &db, trig).await;
            exec(&s, &db, &format!("{}CREATE VIEW vq AS SELECT id FROM clients", if e == Engine::SqlServer { "SELECT 1\nGO\n" } else { "" })).await;
        }
        let (c, sec) = config(e);
        for m in [backup::Method::Native, backup::Method::Script] {
            let tools = std::env::var("RQ_TOOLS").unwrap_or_default();
            if m == backup::Method::Native && e != Engine::SqlServer && backup::find_tool(backup::tool_name(e, true), &tools).is_none() {
                assert!(std::env::var("CI").is_err(), "outil absent : {}", backup::tool_name(e, true));
                eprintln!("{e:?} : outil absent, sauvegarde native non testée");
                continue;
            }
            let mut p = dir.path().join(format!("{e:?}.{}", backup::extension(e, m))).to_string_lossy().into_owned();
            if e == Engine::SqlServer && m == backup::Method::Native {
                p = "/var/opt/mssql/data/rq_test.bak".into();
            }
            let o = backup::Options { method: m, tools, ..Default::default() };
            backup::backup(&c, &sec, &db, &p, &o, &|_| {}, &never()).await.unwrap_or_else(|x| panic!("{e:?} {m:?} {}", x.full()));
            let (cible, _) = fresh(&s, "restauree").await;
            backup::restore(&c, &sec, &cible, &p, &o, &|_| {}, &never()).await.unwrap_or_else(|x| panic!("{e:?} {m:?} {}", x.full()));
            s.refresh("");
            assert_eq!((count(&s, &cible, &sc, "clients").await, count(&s, &cible, &sc, "commandes").await), (4, 4), "{e:?} {m:?}");
            let d = sync::compare(&sync::snapshot(&s, &db, &sc).await.unwrap(), &sync::snapshot(&s, &cible, &sc).await.unwrap());
            assert!(d.is_empty(), "{e:?} {m:?} {:#?}", d.iter().map(|d| (&d.name, d.state, &d.source, &d.target)).collect::<Vec<_>>());
            let d = sync::compare_data(&s, &TableRef::new(&db, &sc, "clients"), &s, &TableRef::new(&cible, &sc, "clients"), 10, &|_| {}, &never()).await.unwrap();
            assert!(d.rows.is_empty(), "{e:?} {m:?} {:?}", d.rows);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn donnees_de_test_et_masquage() {
    for e in Engine::ALL {
        let s = open(e).await;
        let (db, sc) = seed(&s, "generer").await;
        for t in ["clients", "commandes"] {
            let tr = TableRef::new(&db, &sc, t);
            let def = s.table(&tr).await.unwrap();
            let g: Vec<_> = def.columns.iter().filter(|c| !c.name.contains('.') && c.name != "_id").map(|c| (c.name.clone(), datagen::guess(&def, c))).collect();
            let r = datagen::run(&s, &tr, &g, 1500, 1, &|_| {}, &never()).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full()));
            assert_eq!((r.written, r.failed), (1500, 0), "{e:?} {t} {:?}", r.errors.first());
        }
        let tr = TableRef::new(&db, &sc, "clients");
        let n = datagen::mask_table(&s, &tr, &[("nom".into(), datagen::Mask::Fake { gen: datagen::Gen::FullName }), ("ville".into(), datagen::Mask::Partial { keep: 1 })], "clé", &|_| {}, &never()).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full()));
        assert!(n > 1400, "{e:?} {n}");
        let p = profile::column(&s, &tr, s.table(&tr).await.unwrap().column("ville").unwrap()).await.unwrap();
        assert!(p.top.iter().all(|t| t.0.as_ref().is_none_or(|v| v.contains('*'))), "{e:?} {:?}", p.top);
    }
}
