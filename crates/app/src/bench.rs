//! Mesure des cibles de performance PER-01 à PER-09, dans la vraie fenêtre.
//!
//! `rustquery --bench [adresse PostgreSQL]` : code de sortie 1 si une cible est dépassée.
//! Sans carte graphique, une image vide coûte déjà plus que la cible. Ce seul surcoût est retiré du jugement,
//! et la valeur brute reste affichée. Avec une carte graphique, rien n'est retiré.
//! Une version qui dépasse une cible n'est pas publiée (voir `.github/workflows/release.yml`).

use crate::prelude::*;
use crate::{data, query};
use gpui::AsyncWindowContext;
use std::time::{Duration, Instant};

const ID: &str = "bench";
const DB: &str = "rustquery_bench";

pub fn requested() -> bool {
    std::env::args().any(|a| a == "--bench")
}

fn uri() -> String {
    std::env::args().skip_while(|a| a != "--bench").nth(1).filter(|a| a.contains("://")).unwrap_or("postgres://postgres:Rustquery1!@127.0.0.1:55432/postgres".into())
}

struct Line {
    code: &'static str,
    what: &'static str,
    got: f64,
    max: f64,
    unit: &'static str,
    /// Surcoût du rendu logiciel compris dans la mesure.
    soft: f64,
}

/// Attend que l'image suivante soit dessinée : le rappel précède le dessin, fait dans le même tour de boucle.
async fn frame(cx: &mut AsyncWindowContext) {
    let (tx, rx) = futures::channel::oneshot::channel();
    let _ = cx.update(|w, _| {
        w.refresh();
        w.on_next_frame(move |_, _| {
            let _ = tx.send(());
        });
    });
    let _ = rx.await;
}

async fn pause(cx: &AsyncWindowContext, ms: u64) {
    cx.background_executor().timer(Duration::from_millis(ms)).await;
}

/// Attend une condition, au plus deux minutes.
async fn until(cx: &mut AsyncWindowContext, what: &str, mut f: impl FnMut(&mut Window, &mut App) -> bool) {
    let t = Instant::now();
    while !cx.update(|w, cx| f(w, cx)).unwrap_or(true) {
        if t.elapsed() > Duration::from_secs(120) {
            eprintln!("mesure abandonnée : {what}");
            std::process::exit(2);
        }
        pause(cx, 1).await;
    }
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.
}

/// Valeur sous laquelle se trouvent 95 % des mesures.
fn p95(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[(v.len() * 95 / 100).min(v.len() - 1)]
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// Temps de dessin de l'image suivante, sans l'attente de l'écran.
/// `all` redessine tout ; sinon, seulement ce qui a changé, comme pendant un vrai défilement.
async fn draw(all: bool, cx: &mut AsyncWindowContext) -> f64 {
    let (tx, rx) = futures::channel::oneshot::channel();
    let _ = cx.update(|w, _| {
        if all {
            w.refresh();
        }
        w.on_next_frame(move |_, _| {
            let _ = tx.send(Instant::now());
        });
    });
    rx.await.map(ms_since).unwrap_or(0.)
}

/// Mémoire propre au processus, en Mo.
#[cfg(windows)]
fn memory() -> f64 {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        faults: u32,
        v: [usize; 9],
    }
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(p: isize, c: *mut Counters, cb: u32) -> i32;
    }
    let mut c = Counters { cb: std::mem::size_of::<Counters>() as u32, ..Default::default() };
    // SAFETY : structure PROCESS_MEMORY_COUNTERS_EX, dont la taille est donnée au système.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    // Dernier champ : PrivateUsage.
    c.v[8] as f64 / 1048576.
}
#[cfg(not(windows))]
fn memory() -> f64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines().find_map(|l| l.strip_prefix("RssAnon:")).and_then(|l| l.split_whitespace().next()).and_then(|n| n.parse::<f64>().ok()).unwrap_or(0.) / 1024.
}

async fn prepare(c: Connection, s: Secrets) -> Result<()> {
    let ses = Session::open(c, s).await?;
    if !ses.databases().await?.iter().any(|d| d == DB) {
        eprintln!("préparation de la base {DB}…");
        ses.connect("").await?.exec(format!("CREATE DATABASE {DB}").into()).await?;
        let mut k = ses.connect(DB).await?;
        for q in [
            "CREATE TABLE million (id integer PRIMARY KEY, nom text NOT NULL, ville text, montant numeric(12,2), cree_le timestamp)",
            "INSERT INTO million SELECT i, 'Client ' || i, 'Ville ' || i % 100, i * 1.5, now() FROM generate_series(1, 1000000) i",
            // Une transaction par lot : une seule dépasserait les verrous permis par défaut.
            "DO $$ BEGIN FOR i IN 1..5000 LOOP EXECUTE format('CREATE TABLE t_%s (id integer PRIMARY KEY, client_id integer, libelle text)', lpad(i::text, 4, '0')); IF i % 500 = 0 THEN COMMIT; END IF; END LOOP; END $$",
            "ANALYZE",
        ] {
            k.exec(q.into()).await?;
        }
    }
    Ok(())
}

pub fn start(launched: Instant, window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            frame(cx).await;
            let first = ms_since(launched);
            let lines = measure(first, cx).await;
            println!("{:<8}{:<60}{:>12}{:>12}{:>12}", "", "", "brut", "jugé", "cible");
            let mut bad = false;
            for l in &lines {
                let real = l.got - l.soft;
                let over = real >= l.max;
                bad |= over;
                println!("{:<8}{:<60}{:>9.1} {u}{:>9.1} {u}{:>9.1} {u}{}", l.code, l.what, l.got, real, l.max, if over { "  DÉPASSÉE" } else { "" }, u = l.unit);
            }
            std::process::exit(bad as i32);
        })
        .detach();
}

async fn measure(first: f64, cx: &mut AsyncWindowContext) -> Vec<Line> {
    let mut out = vec![Line { code: "PER-01", what: "Démarrage jusqu'à la première image", got: first, max: 500., unit: "ms", soft: 0. }];
    let (mut c, s) = Connection::from_uri(&uri()).expect("adresse");
    c.id = ID.into();
    c.name = "Mesures".into();
    if let Err(e) = runtime().spawn(prepare(c.clone(), s.clone())).await.unwrap() {
        eprintln!("{}", e.full());
        std::process::exit(2);
    }
    c.database = DB.into();
    let tree = cx
        .update(|w, cx| {
            state_connect(&c, &s, cx);
            let t = ws(cx).read(cx).tree.clone();
            t.update(cx, |t, cx| t.expand(ID, w, cx));
            t
        })
        .unwrap();
    until(cx, "arborescence", |_, cx| tree.read(cx).len() > 5000).await;

    // Coût d'une image sans rien changer : attente comprise, puis dessin seul.
    let (mut v, mut d) = (vec![], vec![]);
    for _ in 0..40 {
        let t = Instant::now();
        frame(cx).await;
        v.push(ms_since(t));
        d.push(draw(true, cx).await);
    }
    // À 60 images par seconde, attendre une image prend au plus 16,7 ms ; la dessiner, au plus 5 ms.
    let (wait, paint) = ((median(&mut v) - 1000. / 60.).max(0.), (median(&mut d) - 5.).max(0.));
    if wait > 5. {
        println!("Pas de carte graphique : une image vide prend {:.1} ms, dont {wait:.1} ms de surcoût, retiré du jugement.", median(&mut v));
    }

    // PER-07 : saisie dans le filtre, jusqu'à l'image affichée.
    let mut v = vec![];
    for f in ["t", "t_", "t_4", "t_42", "4999", "mil", ""] {
        let t = Instant::now();
        let _ = cx.update(|w, cx| {
            let i = tree.read(cx).filter.clone();
            set_val(&i, f, w, cx);
            // `set_value` ne prévient pas comme une frappe : on refait le même travail.
            tree.update(cx, |t, cx| t.rebuild(cx));
        });
        frame(cx).await;
        v.push(ms_since(t));
    }
    out.push(Line { code: "PER-07", what: "Filtre de l'arborescence sur 5 000 tables", got: p95(&mut v), max: 50., unit: "ms", soft: wait });

    // PER-06 : ouverture de la table d'un million de lignes.
    let t = Instant::now();
    let page = cx.update(|w, cx| data::open(ID, TableRef::new(DB, "public", "million"), ObjectKind::Table, vec![], w, cx)).unwrap().expect("table");
    until(cx, "table", |_, cx| page.read(cx).rows > 0).await;
    frame(cx).await;
    out.push(Line { code: "PER-06", what: "Premières lignes d'une table d'un million de lignes", got: ms_since(t), max: 300., unit: "ms", soft: 0. });

    // PER-03 : 100 000 lignes, deux secondes de défilement.
    let big = cx.update(|w, cx| query::open(ID, DB, "public", "SELECT * FROM million LIMIT 100000", true, w, cx)).unwrap().expect("requête");
    until(cx, "100 000 lignes", |_, cx| big.read(cx).exec.is_none() && big.read(cx).grid().is_some_and(|g| g.read(cx).data(cx).count() == 100_000)).await;
    let table = cx.update(|_, cx| big.read(cx).grid().unwrap().read(cx).table.clone()).unwrap();
    pause(cx, 300).await;
    let mut v = vec![];
    for i in 0..120 {
        let _ = cx.update(|_, cx| table.update(cx, |t, cx| t.scroll_to_row(i * 800, cx)));
        v.push(draw(false, cx).await);
    }
    out.push(Line { code: "PER-03", what: "Dessin d'une image pendant le défilement de 100 000 lignes", got: p95(&mut v), max: 1000. / 60., unit: "ms", soft: paint });

    // PER-04 : complétion sur le catalogue de 5 000 tables.
    let slow = cx.update(|w, cx| query::open(ID, DB, "public", "SELECT * FROM million m WHERE m.", false, w, cx)).unwrap().expect("requête");
    until(cx, "catalogue", |_, cx| slow.read(cx).code.read(cx).aid.borrow().cat.as_ref().is_some_and(|c| c.tables.iter().map(|t| t.len()).sum::<usize>() > 5000)).await;
    let cat = cx.update(|_, cx| slow.read(cx).code.read(cx).aid.borrow().cat.clone().unwrap()).unwrap();
    let mut v = vec![];
    for src in ["SELECT * FROM t_4", "SELECT * FROM million m WHERE m.", "SELECT * FROM t_0001 a JOIN ", "SEL", "SELECT nom, vil FROM million"] {
        let t = Instant::now();
        let at = if src.ends_with("million") { 15 } else { src.len() };
        assert!(!complete::complete(&cat, src, at, &[]).is_empty(), "aucune proposition : {src}");
        v.push(ms_since(t));
    }
    out.push(Line { code: "PER-04", what: "Complétion, catalogue de 5 000 tables", got: p95(&mut v), max: 50., unit: "ms", soft: 0. });

    // PER-02 : frappes pendant une requête, puis PER-08 : annulation.
    let _ = cx.update(|w, cx| {
        slow.update(cx, |q, cx| {
            q.code.update(cx, |c, cx| c.set_text("SELECT pg_sleep(60);\n", w, cx));
            q.run(true, w, cx);
        })
    });
    until(cx, "requête longue", |_, cx| slow.read(cx).exec.is_some()).await;
    pause(cx, 300).await;
    let mut v = vec![];
    for ch in "select nom from million".chars() {
        let t = Instant::now();
        let _ = cx.update(|w, cx| slow.update(cx, |q, cx| q.code.update(cx, |c, cx| c.insert(&ch.to_string(), w, cx))));
        frame(cx).await;
        v.push(ms_since(t));
    }
    out.push(Line { code: "PER-02", what: "Réaction à une frappe pendant une requête", got: p95(&mut v), max: 50., unit: "ms", soft: wait });
    let t = Instant::now();
    let _ = cx.update(|_, cx| slow.update(cx, |q, cx| q.cancel(cx)));
    until(cx, "annulation", |_, cx| slow.read(cx).exec.is_none()).await;
    out.push(Line { code: "PER-08", what: "Annulation, jusqu'à l'arrêt confirmé par le serveur", got: ms_since(t), max: 100., unit: "ms", soft: 0. });

    // PER-05 et PER-09 : dix onglets, dont trois résultats de 100 000 lignes.
    let mut pages = vec![];
    for i in 0..7 {
        if i < 2 {
            let q = cx.update(|w, cx| query::open(ID, DB, "public", "SELECT * FROM million LIMIT 100000", true, w, cx)).unwrap().unwrap();
            until(cx, "résultat", |_, cx| q.read(cx).exec.is_none() && q.read(cx).grid().is_some()).await;
        } else {
            pages.push(cx.update(|w, cx| data::open(ID, TableRef::new(DB, "public", format!("t_{i:04}")), ObjectKind::Table, vec![], w, cx)).unwrap().unwrap());
        }
    }
    until(cx, "onglets", |_, cx| pages.iter().all(|p| p.read(cx).ready())).await;
    let mut v = vec![];
    for _ in 0..20 {
        let t = Instant::now();
        let _ = cx.update(|w, cx| ws(cx).update(cx, |x, cx| x.cycle(1, w, cx)));
        frame(cx).await;
        v.push(ms_since(t));
    }
    out.push(Line { code: "PER-05", what: "Changement d'onglet", got: p95(&mut v), max: 50., unit: "ms", soft: wait });
    out.push(Line { code: "PER-09", what: "Mémoire avec 10 onglets, dont 3 × 100 000 lignes", got: memory(), max: 400., unit: "Mo", soft: 0. });
    out.sort_by_key(|l| l.code);
    out
}

fn state_connect(c: &Connection, s: &Secrets, cx: &mut App) {
    let v = core(cx).vault.clone();
    let _ = v.set(&format!("{ID}/password"), &s.password, false);
    let _ = core(cx).store.save_connection(c);
    cx.update_global::<Core, _>(|c, _| c.reload());
}
