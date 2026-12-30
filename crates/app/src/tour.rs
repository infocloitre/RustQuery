//! Parcours automatique des écrans, dans la vraie fenêtre et contre un vrai serveur.
//!
//! `rustquery --tour <adresse> [dossier]` crée la base `rustquery_parcours`, ouvre chaque écran, puis
//! enregistre et rouvre un fichier par les fenêtres du système. Code de sortie 1 au premier échec.
//! - `RQ_SHOT` : commande de capture, appelée avec le fichier à écrire ;
//! - `RQ_CLICK` : commande qui clique une fois à `x,y` dans la fenêtre. Sans elle, les boutons du haut ne sont pas essayés ;
//! - `RQ_KEYS` : commande qui tape un texte puis Entrée. Sans elle, les fenêtres de fichiers ne sont pas essayées.

use crate::prelude::*;
use crate::{builder, data, query, structure, tools};
use gpui::AsyncWindowContext;
use rustquery_core::export::Format;
use std::time::{Duration, Instant};

const ID: &str = "parcours";
const DB: &str = "rustquery_parcours";

pub fn requested() -> bool {
    std::env::args().any(|a| a == "--tour")
}

fn arg(n: usize) -> Option<String> {
    std::env::args().skip_while(|a| a != "--tour").nth(n)
}

fn fail(what: &str) -> ! {
    println!("ÉCHEC : {what}");
    std::process::exit(1)
}

/// Lance la commande d'une variable d'environnement, avec un argument de plus.
fn call(var: &str, last: &str) -> Option<std::process::Child> {
    let v = std::env::var(var).ok()?;
    let mut w = v.split_whitespace();
    let mut c = std::process::Command::new(w.next()?);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, rustquery_core::NO_CONSOLE);
    match c.args(w).arg(last).spawn() {
        Ok(c) => Some(c),
        Err(e) => fail(&format!("{var} : {e}")),
    }
}

async fn pause(cx: &AsyncWindowContext, ms: u64) {
    cx.background_executor().timer(Duration::from_millis(ms)).await;
}

async fn until(cx: &mut AsyncWindowContext, what: &str, mut f: impl FnMut(&mut Window, &mut App) -> bool) {
    let t = Instant::now();
    while !cx.update(|w, cx| f(w, cx)).unwrap_or(false) {
        if t.elapsed() > Duration::from_secs(60) {
            shot(cx, "echec").await;
            fail(what);
        }
        pause(cx, 20).await;
    }
}

async fn shot(cx: &AsyncWindowContext, name: &str) {
    let p = PathBuf::from(arg(2).unwrap_or(".".into())).join(format!("{name}.png"));
    let Some(mut c) = call("RQ_SHOT", &p.to_string_lossy()) else { return };
    while matches!(c.try_wait(), Ok(None)) {
        pause(cx, 50).await;
    }
}

async fn prepare(c: Connection, s: Secrets) -> Result<String> {
    let ses = Session::open(c, s).await?;
    let e = ses.engine();
    let mut k = ses.connect("").await?;
    if ses.databases().await?.iter().any(|d| d == DB) {
        k.exec(format!("DROP DATABASE {DB}").into()).await?;
    }
    k.exec(format!("CREATE DATABASE {DB}").into()).await?;
    let mut k = ses.connect(DB).await?;
    for q in [
        "CREATE TABLE clients (id int PRIMARY KEY, nom varchar(80) NOT NULL, ville varchar(80))",
        "CREATE TABLE commandes (id int PRIMARY KEY, client_id int NOT NULL REFERENCES clients(id), montant decimal(10,2) NOT NULL)",
        "INSERT INTO clients VALUES (1, 'Client A', 'Quimper'), (2, 'Client B', 'Brest')",
        "INSERT INTO commandes VALUES (1, 1, 12.50), (2, 1, 40), (3, 2, 7.25)",
    ] {
        k.exec(q.into()).await?;
    }
    Ok(e.default_schema().into())
}

pub fn start(window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            walk(cx).await;
            println!("Parcours réussi");
            std::process::exit(0);
        })
        .detach();
}

async fn walk(cx: &mut AsyncWindowContext) {
    let (mut c, s) = arg(1).and_then(|u| Connection::from_uri(&u).ok()).unwrap_or_else(|| fail("adresse"));
    c.id = ID.into();
    c.name = "Parcours".into();
    let sc = runtime().spawn(prepare(c.clone(), s.clone())).await.unwrap().unwrap_or_else(|e| fail(&e.full()));
    c.database = DB.into();
    let _ = cx.update(|w, cx| {
        let v = core(cx).vault.clone();
        let _ = v.set(&format!("{ID}/password"), &s.password, false);
        let _ = core(cx).store.save_connection(&c);
        cx.update_global::<Core, _>(|c, _| c.reload());
        ws(cx).read(cx).tree.clone().update(cx, |t, cx| t.expand(ID, w, cx));
    });
    until(cx, "arborescence", |_, cx| ws(cx).read(cx).tree.read(cx).len() > 3).await;

    let t = TableRef::new(DB, &sc, "clients");
    let page = cx.update(|w, cx| data::open(ID, t.clone(), ObjectKind::Table, vec![], w, cx)).unwrap().unwrap_or_else(|| fail("table"));
    until(cx, "table", |_, cx| page.read(cx).rows == 2).await;
    look(cx, "table").await;

    // Un seul clic doit suffire sur les boutons posés dans la barre de titre.
    if std::env::var_os("RQ_CLICK").is_some() {
        call("RQ_CLICK", "150,18");
        until(cx, "clic simple sur + Connexion", |w, cx| w.has_active_dialog(cx)).await;
        look(cx, "clic_connexion").await;
        let title = |cx: &App| ws(cx).read(cx).active().map(|t| t.page.title(cx)).unwrap_or_default();
        let before = cx.update(|_, cx| title(cx)).unwrap_or_default();
        call("RQ_CLICK", "245,18");
        until(cx, "clic simple sur + Requête", |_, cx| title(cx) != before).await;
        look(cx, "clic_requete").await;
    }

    // Un onglet ouvert depuis une clé étrangère : le filtre de colonne se lit dans la condition libre.
    let o = TableRef::new(DB, &sc, "commandes");
    let page = cx.update(|w, cx| data::open(ID, o, ObjectKind::Table, vec![("client_id".into(), "=1".into())], w, cx)).unwrap().unwrap_or_else(|| fail("table filtrée"));
    until(cx, "table filtrée", |_, cx| page.read(cx).rows == 2 && page.read(cx).title(cx).ends_with("client_id = 1")).await;
    look(cx, "table_filtree").await;
    let _ = cx.update(|w, cx| tools::model::from_db(ID, DB, &sc, w, cx));
    look(cx, "diagramme").await;

    let sql = "SELECT c.nom, sum(o.montant) AS total FROM clients c JOIN commandes o ON o.client_id = c.id GROUP BY c.nom ORDER BY c.nom";
    let q = cx.update(|w, cx| query::open(ID, DB, &sc, sql, true, w, cx)).unwrap().unwrap_or_else(|| fail("requête"));
    until(cx, "résultat", |_, cx| q.read(cx).exec.is_none() && q.read(cx).grid().is_some_and(|g| g.read(cx).data(cx).count() == 2)).await;
    look(cx, "requete").await;

    let _ = cx.update(|w, cx| builder::open_on(ID, DB, &sc, "commandes", w, cx));
    look(cx, "assistant").await;
    let _ = cx.update(|w, cx| structure::open(ID, &t, ObjectKind::Table, w, cx));
    look(cx, "structure").await;
    for id in ["console", "history", "snippets", "search_db", "import", "run_file", "transfer", "compare", "compare_data", "backup", "tasks", "datagen", "mask", "monitor", "users", "models", "dictionary", "connections_file", "project", "ai", "settings", "palette", "new_connection"] {
        let _ = cx.update(|w, cx| crate::cmd::run(id, w, cx));
        look(cx, id).await;
    }

    if std::env::var_os("RQ_KEYS").is_none() {
        println!("RQ_KEYS absent : fenêtres de fichiers non essayées");
        return;
    }
    let file = std::path::absolute(PathBuf::from(arg(2).unwrap_or(".".into())).join("parcours.csv")).unwrap();
    let _ = std::fs::remove_file(&file);
    let _ = cx.update(|w, cx| {
        let set = q.read(cx).grid().unwrap().read(cx).data(cx).set.clone();
        let e = core(cx).conn(ID).unwrap().engine;
        tools::export_result(set, e, Format::Csv, w, cx);
    });
    keys(cx, &file, "enregistrer").await;
    until(cx, "fichier non enregistré par la fenêtre du système", |_, _| std::fs::read_to_string(&file).is_ok_and(|t| t.contains("Client B"))).await;
    println!("ok  enregistrer sous : {}", file.display());

    let got = Arc::new(std::sync::Mutex::new(None));
    let g = got.clone();
    let _ = cx.update(|w, cx| pick_file(w, cx, false, move |p, _, _| *g.lock().unwrap() = Some(p)));
    keys(cx, &file, "ouvrir").await;
    until(cx, "fichier non choisi par la fenêtre du système", |_, _| got.lock().unwrap().is_some()).await;
    let p = got.lock().unwrap().clone().unwrap();
    if std::fs::canonicalize(&p).ok() != std::fs::canonicalize(&file).ok() {
        fail(&format!("mauvais fichier : {}", p.display()));
    }
    println!("ok  ouvrir");
}

async fn keys(cx: &AsyncWindowContext, file: &Path, name: &str) {
    pause(cx, 3000).await;
    shot(cx, name).await;
    call("RQ_KEYS", &file.to_string_lossy());
}

/// Laisse l'écran se remplir, le capture, puis ferme ses boîtes de dialogue.
async fn look(cx: &mut AsyncWindowContext, name: &str) {
    pause(cx, 1200).await;
    shot(cx, name).await;
    let (title, dialog) = cx
        .update(|w, cx| {
            let d = w.has_active_dialog(cx);
            w.close_all_dialogs(cx);
            (ws(cx).read(cx).active().map(|t| t.page.title(cx)).unwrap_or_default(), d)
        })
        .unwrap_or_else(|_| fail(name));
    println!("ok  {name} : {}", if dialog { "boîte de dialogue".into() } else { title });
    pause(cx, 300).await;
}
