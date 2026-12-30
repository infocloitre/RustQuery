//! Commandes de l'application : une seule liste pour les raccourcis, la palette et les réglages.

use crate::prelude::*;
use gpui::{Action, KeyBinding};

/// Exécute la commande nommée.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = rustquery, no_json)]
pub struct Do(pub &'static str);

/// Commandes adressées à l'onglet actif.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    RunAll,
    RunCurrent,
    Cancel,
    Explain,
    Assistant,
    Save,
    Format,
    Compact,
    Commit,
    Rollback,
    Refresh,
    Apply,
    Find,
    Focus,
}

pub struct Command {
    pub id: &'static str,
    pub fr: &'static str,
    pub en: &'static str,
    pub key: &'static str,
}
impl Command {
    pub fn label(&self) -> &'static str {
        tr(self.fr, self.en)
    }
}

const fn c(id: &'static str, fr: &'static str, en: &'static str, key: &'static str) -> Command {
    Command { id, fr, en, key }
}

pub const COMMANDS: &[Command] = &[
    c("palette", "Recherche globale", "Global search", "ctrl-p"),
    c("new_connection", "Nouvelle connexion", "New connection", "ctrl-shift-n"),
    c("new_query", "Nouvelle requête", "New query", "ctrl-n"),
    c("run_all", "Exécuter tout", "Run all", "f5"),
    c("run_current", "Exécuter la sélection ou l'instruction sous le curseur", "Run selection or statement at cursor", "ctrl-enter"),
    c("cancel", "Annuler la requête", "Cancel query", "ctrl-shift-c"),
    c("explain", "Expliquer", "Explain", "ctrl-shift-e"),
    c("assistant", "Assistant de requête", "Query assistant", "ctrl-shift-a"),
    c("save", "Enregistrer la requête", "Save query", "ctrl-s"),
    c("format", "Mettre en forme", "Format", "ctrl-shift-f"),
    c("compact", "Compacter", "Compact", ""),
    c("commit", "Valider la transaction", "Commit transaction", ""),
    c("rollback", "Annuler la transaction", "Roll back transaction", ""),
    c("apply", "Appliquer les modifications", "Apply changes", "ctrl-shift-enter"),
    c("refresh", "Actualiser", "Refresh", "ctrl-r"),
    c("find", "Rechercher dans les données", "Find in data", "ctrl-g"),
    c("close_tab", "Fermer l'onglet", "Close tab", "ctrl-w"),
    c("reopen_tab", "Rouvrir l'onglet fermé", "Reopen closed tab", "ctrl-shift-t"),
    c("next_tab", "Onglet suivant", "Next tab", "ctrl-tab"),
    c("prev_tab", "Onglet précédent", "Previous tab", "ctrl-shift-tab"),
    c("split", "Deux onglets côte à côte", "Two tabs side by side", "ctrl-shift-d"),
    c("focus_mode", "Mode focus", "Focus mode", "f11"),
    c("search_db", "Rechercher dans la base", "Search in database", "ctrl-shift-g"),
    c("console", "Console", "Console", "ctrl-shift-k"),
    c("history", "Historique", "History", "ctrl-h"),
    c("snippets", "Extraits de code", "Snippets", ""),
    c("import", "Importer des données", "Import data", ""),
    c("run_file", "Exécuter un fichier SQL", "Run a SQL file", ""),
    c("transfer", "Transférer des tables", "Transfer tables", ""),
    c("compare", "Comparer deux structures", "Compare structures", ""),
    c("compare_data", "Comparer des données", "Compare data", ""),
    c("backup", "Sauvegarder ou restaurer", "Back up or restore", ""),
    c("tasks", "Tâches planifiées", "Scheduled tasks", ""),
    c("datagen", "Générer des données de test", "Generate test data", ""),
    c("mask", "Masquer des données", "Mask data", ""),
    c("monitor", "Surveiller le serveur", "Monitor server", ""),
    c("users", "Utilisateurs et droits", "Users and rights", ""),
    c("models", "Modèles et diagrammes", "Models and diagrams", ""),
    c("dictionary", "Dictionnaire de données", "Data dictionary", ""),
    c("ai", "Assistant par IA", "AI assistant", ""),
    c("connections_file", "Importer ou exporter des connexions", "Import or export connections", ""),
    c("project", "Projet à suivre dans Git", "Project to track in Git", ""),
    c("theme", "Thème clair ou sombre", "Light or dark theme", ""),
    c("settings", "Réglages", "Settings", "ctrl-,"),
];

pub fn key_of(id: &str, cx: &App) -> String {
    core(cx).set.keys.get(id).cloned().unwrap_or_else(|| COMMANDS.iter().find(|c| c.id == id).map(|c| c.key.to_string()).unwrap_or_default())
}

/// `ctrl-shift-n` devient `Ctrl+Maj+N`.
pub fn pretty(key: &str) -> String {
    key.split(' ')
        .map(|k| {
            let (mods, last) = match k.strip_suffix("--") {
                Some(m) => (m, "-"),
                None => k.rsplit_once('-').unwrap_or(("", k)),
            };
            let mut v: Vec<String> = mods.split('-').filter(|m| !m.is_empty()).map(|m| match m { "ctrl" => "Ctrl".into(), "shift" => tr("Maj", "Shift").into(), "alt" => "Alt".into(), m => m.to_string() }).collect();
            let mut l = last.to_string();
            if let Some(f) = l.get_mut(0..1) {
                f.make_ascii_uppercase();
            }
            let named = match last {
                "enter" => tr("Entrée", "Enter"),
                "escape" => tr("Échap", "Esc"),
                "space" => tr("Espace", "Space"),
                "delete" => tr("Suppr", "Delete"),
                "backspace" => tr("Retour arrière", "Backspace"),
                "tab" => "Tab",
                "up" => "↑",
                "down" => "↓",
                "left" => "←",
                "right" => "→",
                _ => &l,
            };
            v.push(named.to_string());
            v.join("+")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Une saisie de raccourci valide.
pub fn valid(key: &str) -> bool {
    key.is_empty() || key.split(' ').all(|k| gpui::Keystroke::parse_with_os(k, gpui::OperatingSystem::Windows).is_ok())
}

/// GPUI garde les raccourcis pour toute la durée du programme.
fn leak(k: &str) -> &'static str {
    Box::leak(k.to_string().into_boxed_str())
}

pub fn bind(cx: &mut App) {
    let mut v = vec![];
    for c in COMMANDS {
        let k = key_of(c.id, cx);
        if !k.is_empty() && valid(&k) {
            // Lié aussi dans les champs de saisie, qui ont priorité sur la fenêtre.
            for ctx in [None, Some("Input"), Some("DataTable"), Some("Table")] {
                v.push(KeyBinding::new(leak(&k), Do(c.id), ctx));
            }
        }
    }
    // Propositions à la demande dans l'éditeur.
    v.push(KeyBinding::new("ctrl-space", gpui_component::input::ShowCompletions, Some("Input && mode == editor")));
    cx.bind_keys(v);
}

/// Change un raccourci ; l'ancien ne fait plus rien.
pub fn rebind(id: &'static str, key: String, cx: &mut App) {
    let old = key_of(id, cx);
    if !old.is_empty() && old != key {
        for ctx in [None, Some("Input"), Some("DataTable"), Some("Table")] {
            cx.bind_keys([KeyBinding::new(leak(&old), gpui::NoAction {}, ctx)]);
        }
    }
    crate::state::save_settings(cx, |s| drop(s.keys.insert(id.into(), key)));
    bind(cx);
}

pub fn run(id: &str, window: &mut Window, cx: &mut App) {
    let id = COMMANDS.iter().find(|c| c.id == id).map(|c| c.id).unwrap_or("");
    let to = |c: Cmd, window: &mut Window, cx: &mut App| ws(cx).update(cx, |w, cx| w.send(c, window, cx));
    match id {
        "run_all" => to(Cmd::RunAll, window, cx),
        "run_current" => to(Cmd::RunCurrent, window, cx),
        "cancel" => to(Cmd::Cancel, window, cx),
        "explain" => to(Cmd::Explain, window, cx),
        "assistant" => {
            let w = ws(cx).read(cx);
            if w.active().and_then(|t| t.page.saved(cx)).is_some_and(|s| s.kind == "query") {
                return to(Cmd::Assistant, window, cx);
            }
            if let Some((c, d, s)) = w.target(cx).or_else(|| core(cx).conns.first().map(|c| (c.id.clone(), String::new(), String::new()))) {
                let table = w.tree.read(cx).table();
                match table.is_empty() {
                    true => crate::builder::open(&c, &d, &s, "", None, window, cx),
                    false => crate::builder::open_on(&c, &d, &s, &table, window, cx),
                }
            }
        }
        "save" => to(Cmd::Save, window, cx),
        "format" => to(Cmd::Format, window, cx),
        "compact" => to(Cmd::Compact, window, cx),
        "commit" => to(Cmd::Commit, window, cx),
        "rollback" => to(Cmd::Rollback, window, cx),
        "apply" => to(Cmd::Apply, window, cx),
        "refresh" => to(Cmd::Refresh, window, cx),
        "find" => to(Cmd::Find, window, cx),
        "close_tab" => ws(cx).update(cx, |w, cx| w.close_active(window, cx)),
        "reopen_tab" => ws(cx).update(cx, |w, cx| w.reopen(window, cx)),
        "next_tab" => ws(cx).update(cx, |w, cx| w.cycle(1, window, cx)),
        "prev_tab" => ws(cx).update(cx, |w, cx| w.cycle(-1, window, cx)),
        "split" => ws(cx).update(cx, |w, cx| w.split(window, cx)),
        "focus_mode" => ws(cx).update(cx, |w, cx| w.toggle_focus(cx)),
        "new_connection" => crate::conn::edit(None, window, cx),
        "palette" => crate::palette::open(window, cx),
        "theme" => {
            let dark = !cx.theme().is_dark();
            crate::set_theme(if dark { "dark" } else { "light" }, window, cx);
        }
        "settings" => crate::settings::open(window, cx),
        "" => {}
        _ => crate::tools::run(id, window, cx),
    }
}
