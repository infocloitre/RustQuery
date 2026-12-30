//! État partagé : connexions, sessions ouvertes, réglages.

use crate::prelude::*;
use rustquery_core::config::Auth;
use rustquery_core::secrets::Vault;
use rustquery_core::store::Store;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `fr` ou `en`.
    pub lang: String,
    /// `system`, `light` ou `dark`.
    pub theme: String,
    pub editor_size: f32,
    pub page_size: u64,
    pub max_rows: usize,
    pub stop_on_error: bool,
    /// Raccourcis modifiés : action, touches.
    pub keys: BTreeMap<String, String>,
    pub scheduler: bool,
    /// Entêtes de colonne colorés selon le type du champ.
    pub color_types: bool,
    /// Couleurs changées : famille de types, `#rrggbb`.
    pub type_colors: BTreeMap<String, String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { lang: "fr".into(), theme: "system".into(), editor_size: 13.0, page_size: 500, max_rows: 1_000_000, stop_on_error: true, keys: BTreeMap::new(), scheduler: true, color_types: true, type_colors: BTreeMap::new() }
    }
}

type Then = Box<dyn FnOnce(Arc<Session>, &mut Window, &mut App)>;

pub struct Core {
    pub store: Arc<Store>,
    pub vault: Arc<Vault>,
    pub set: Settings,
    pub conns: Vec<Connection>,
    pub sessions: HashMap<String, Arc<Session>>,
    /// Connexions en cours d'ouverture, et ce qui attend leur arrivée.
    pub opening: HashMap<String, Vec<Then>>,
    pub ws: Option<Entity<crate::workspace::Workspace>>,
}
impl Global for Core {}

pub fn core(cx: &App) -> &Core {
    cx.global::<Core>()
}

impl Core {
    pub fn conn(&self, id: &str) -> Option<&Connection> {
        self.conns.iter().find(|c| c.id == id)
    }
    pub fn reload(&mut self) {
        self.conns = self.store.connections().unwrap_or_default();
    }
}

pub fn save_settings(cx: &mut App, f: impl FnOnce(&mut Settings)) {
    cx.update_global::<Core, _>(|c, _| {
        f(&mut c.set);
        let (st, s) = (c.store.clone(), c.set.clone());
        runtime().spawn_blocking(move || st.set("settings", &s).ok());
    });
}

/// Enregistre une connexion et ses secrets.
pub fn save_connection(cfg: &Connection, sec: Option<&Secrets>, cx: &mut App) -> Result<()> {
    cx.update_global::<Core, _>(|c, _| {
        c.store.save_connection(cfg)?;
        if let Some(s) = sec {
            for (k, v) in [("password", &s.password), ("ssh", &s.ssh)] {
                let k = format!("{}/{k}", cfg.id);
                if v.is_empty() {
                    c.vault.delete(&k);
                } else {
                    c.vault.set(&k, v, cfg.save_password)?;
                }
            }
        }
        // Une session ouverte garde l'ancienne configuration : on la ferme.
        if c.conn(&cfg.id).is_none_or(|o| o != cfg) {
            c.sessions.remove(&cfg.id);
        }
        c.reload();
        Ok(())
    })
}

pub fn disconnect(id: &str, cx: &mut App) {
    cx.update_global::<Core, _>(|c, _| drop(c.sessions.remove(id)));
}

/// Donne la session d'une connexion, en l'ouvrant au besoin. Le réseau reste en tâche de fond.
pub fn with_session(id: &str, window: &mut Window, cx: &mut App, then: impl FnOnce(Arc<Session>, &mut Window, &mut App) + 'static) {
    if let Some(s) = core(cx).sessions.get(id).cloned() {
        return then(s, window, cx);
    }
    let Some(cfg) = core(cx).conn(id).cloned() else { return };
    let first = cx.update_global::<Core, _>(|c, _| {
        let q = c.opening.entry(id.to_string()).or_default();
        q.push(Box::new(then));
        q.len() == 1
    });
    if first {
        open(cfg, None, window, cx);
    }
}

/// Comme `with_session`, sans jamais rien demander ni afficher : pour une aide facultative.
pub fn try_session<T: 'static>(id: &str, window: &mut Window, cx: &mut Context<T>, then: impl FnOnce(&mut T, Arc<Session>, &mut Window, &mut Context<T>) + 'static) {
    let Some(c) = core(cx).conn(id).cloned() else { return };
    let (vault, id) = (core(cx).vault.clone(), id.to_string());
    let cfg = c.clone();
    bg(
        window,
        cx,
        async move {
            let s = entra::secrets(&vault, &c).await?;
            if c.auth == Auth::Password && s.password.is_empty() && !c.user.is_empty() {
                return Ok(None);
            }
            Session::open(c, s).await.map(Some)
        },
        move |t, r: Result<Option<Arc<Session>>>, window, cx| {
            let Ok(Some(s)) = r else { return };
            // Une session ouverte entre-temps garde sa place ; une connexion modifiée entre-temps annule celle-ci.
            if core(cx).conn(&id) != Some(&cfg) {
                return;
            }
            let s = cx.update_global::<Core, _>(|c, _| c.sessions.entry(id).or_insert(s).clone());
            then(t, s, window, cx);
        },
    );
}

fn give_up(id: &str, cx: &mut App) {
    cx.update_global::<Core, _>(|c, _| drop(c.opening.remove(id)));
}

fn open(cfg: Connection, given: Option<Secrets>, window: &mut Window, cx: &mut App) {
    let vault = core(cx).vault.clone();
    let c = cfg.clone();
    let asked = given.is_some();
    bg_app(
        window,
        cx,
        async move {
            let s = match given {
                Some(s) => s,
                None => entra::secrets(&vault, &c).await?,
            };
            if c.auth == Auth::Password && s.password.is_empty() && !c.user.is_empty() && !asked {
                return Ok(None);
            }
            Session::open(c, s).await.map(Some)
        },
        move |r, window, cx| match r {
            Ok(Some(s)) => {
                let then = cx.update_global::<Core, _>(|c, _| {
                    c.sessions.insert(cfg.id.clone(), s.clone());
                    c.opening.remove(&cfg.id).unwrap_or_default()
                });
                for t in then {
                    t(s.clone(), window, cx);
                }
            }
            Ok(None) => crate::conn::ask_password(cfg, None, window, cx, open, give_up),
            Err(e) if e.kind == ErrKind::SshHostKey => {
                let text = format!("{}\n\n{}\n{}", e.explain(), cfg.ssh.host, e.message);
                let id = cfg.id.clone();
                confirm(
                    tr("Nouveau serveur SSH", "New SSH server"),
                    text,
                    tr("Accepter", "Accept"),
                    false,
                    window,
                    cx,
                    move |window, cx| {
                        let mut cfg = cfg.clone();
                        cfg.ssh.fingerprint = e.message.clone();
                        save_connection(&cfg, None, cx).ok();
                        open(cfg, None, window, cx);
                    },
                    move |_, cx| give_up(&id, cx),
                );
            }
            Err(_) if cfg.auth == Auth::Entra => crate::conn::entra_login(cfg, window, cx, open, give_up),
            Err(e) if e.kind == ErrKind::Auth && cfg.auth != Auth::Integrated => crate::conn::ask_password(cfg, Some(e), window, cx, open, give_up),
            Err(e) => {
                give_up(&cfg.id, cx);
                show_error(&cfg.label(), &e, window, cx);
            }
        },
    );
}
