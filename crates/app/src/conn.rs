//! Fenêtre de connexion (CNX-01 à CNX-09), demande de mot de passe, Entra ID.

use crate::prelude::*;
use crate::state::save_connection;
use rustquery_core::config::{Auth, Env, SshAuth, TlsMode};
use rustquery_core::entra;

type Open = fn(Connection, Option<Secrets>, &mut Window, &mut App);
type GiveUp = fn(&str, &mut App);

pub fn engine_choice(id: &'static str, e: Engine, f: impl Fn(Engine, &mut Window, &mut App) + 'static) -> impl IntoElement {
    choice(id, e.label(), Engine::ALL.iter().map(|e| (e.label().into(), *e)).collect(), f)
}

fn env_label(e: Env) -> &'static str {
    match e {
        Env::None => tr("Aucun", "None"),
        Env::Production => "Production",
        Env::Test => "Test",
        Env::Dev => tr("Développement", "Development"),
    }
}

const COLORS: &[(&str, &str, &str)] = &[("", "Selon l'environnement", "From environment"), ("#d64545", "Rouge", "Red"), ("#e08a1e", "Orange", "Orange"), ("#c9a400", "Jaune", "Yellow"), ("#3a9d5d", "Vert", "Green"), ("#1f8fa6", "Turquoise", "Teal"), ("#3f6fd8", "Bleu", "Blue"), ("#8a55c9", "Violet", "Purple"), ("#7a7f87", "Gris", "Grey")];

struct Form {
    cfg: Connection,
    new: bool,
    tab: usize,
    /// L'utilisateur a choisi lui-même la lecture seule.
    ro_touched: bool,
    f: HashMap<&'static str, Entity<InputState>>,
    test: Option<std::result::Result<String, Error>>,
    testing: Option<CancellationToken>,
    _subs: Vec<Subscription>,
}

/// Crée ou modifie une connexion.
pub fn edit(cfg: Option<Connection>, window: &mut Window, cx: &mut App) {
    let new = cfg.as_ref().is_none_or(|c| core(cx).conn(&c.id).is_none());
    let cfg = cfg.unwrap_or_else(|| Connection::new(Engine::Postgres));
    let form = cx.new(|cx| Form::new(cfg, new, window, cx));
    let title = if new { tr("Nouvelle connexion", "New connection") } else { tr("Modifier la connexion", "Edit connection") };
    dialog(window, cx, move |d, _, _| d.title(title).w(px(680.)).overlay_closable(false).child(form.clone()));
}

impl Form {
    fn new(cfg: Connection, new: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut t = Form { ro_touched: !new, cfg, new, tab: 0, f: HashMap::new(), test: None, testing: None, _subs: vec![] };
        let v = &core(cx).vault;
        let sec = Secrets { password: v.get(&format!("{}/password", t.cfg.id)).unwrap_or_default(), ssh: v.get(&format!("{}/ssh", t.cfg.id)).unwrap_or_default() };
        let uri = text("", "postgresql://user:password@server:5432/base", window, cx);
        t._subs.push(cx.subscribe_in(&uri, window, |t, i, e: &InputEvent, window, cx| {
            if matches!(e, InputEvent::Change) {
                // Une adresse collée remplit la fiche.
                let s = val(i, cx);
                if let Ok((c, sec)) = Connection::from_uri(&s) {
                    t.read(cx);
                    t.cfg = Connection { id: t.cfg.id.clone(), name: t.cfg.name.clone(), group: t.cfg.group.clone(), color: t.cfg.color.clone(), env: t.cfg.env, read_only: t.cfg.read_only, ssh: t.cfg.ssh.clone(), ..c };
                    t.fill(&sec, window, cx);
                    cx.notify();
                }
            }
        }));
        t.f.insert("uri", uri);
        t.fill(&sec, window, cx);
        t
    }

    fn fill(&mut self, sec: &Secrets, window: &mut Window, cx: &mut Context<Self>) {
        let c = self.cfg.clone();
        let plain: Vec<(&'static str, String, &str)> = vec![
            ("name", c.name, tr("Production ventes", "Sales production")),
            ("group", c.group, tr("Aucun groupe", "No group")),
            ("host", c.host, "localhost"),
            ("port", c.port.to_string(), ""),
            ("user", c.user, ""),
            ("database", c.database, tr("Base par défaut", "Default database")),
            ("instance", c.instance, "SQLEXPRESS"),
            ("auth_source", c.auth_source, "admin"),
            ("replica_set", c.replica_set, "rs0"),
            ("sample", c.sample_size.to_string(), "200"),
            ("tenant", c.entra_tenant, "organizations"),
            ("client", c.entra_client, tr("Application publique", "Public application")),
            ("ca", c.tls.ca, "ca.pem"),
            ("cert", c.tls.cert, "client.pem"),
            ("key", c.tls.key, "client.key"),
            ("ssh_host", c.ssh.host, "bastion"),
            ("ssh_port", c.ssh.port.to_string(), "22"),
            ("ssh_user", c.ssh.user, ""),
            ("ssh_key", c.ssh.key_path, "~/.ssh/id_ed25519"),
        ];
        for (k, v, p) in plain {
            match self.f.get(k) {
                Some(i) => set_val(i, v, window, cx),
                None => drop(self.f.insert(k, text(v, p, window, cx))),
            }
        }
        for (k, v) in [("password", &sec.password), ("ssh_secret", &sec.ssh)] {
            match self.f.get(k) {
                Some(i) => set_val(i, v.clone(), window, cx),
                None => drop(self.f.insert(k, secret(v.clone(), window, cx))),
            }
        }
    }

    fn v(&self, k: &str, cx: &App) -> String {
        val(&self.f[k], cx).trim().to_string()
    }

    fn read(&mut self, cx: &App) -> Secrets {
        let mut c = self.cfg.clone();
        c.name = self.v("name", cx);
        c.group = self.v("group", cx);
        c.host = self.v("host", cx);
        c.port = self.v("port", cx).parse().unwrap_or(c.engine.default_port());
        c.user = self.v("user", cx);
        c.database = self.v("database", cx);
        c.instance = self.v("instance", cx);
        c.auth_source = self.v("auth_source", cx);
        c.replica_set = self.v("replica_set", cx);
        c.sample_size = self.v("sample", cx).parse().unwrap_or(200).clamp(1, 100_000);
        c.entra_tenant = self.v("tenant", cx);
        c.entra_client = self.v("client", cx);
        c.tls.ca = self.v("ca", cx);
        c.tls.cert = self.v("cert", cx);
        c.tls.key = self.v("key", cx);
        c.ssh.host = self.v("ssh_host", cx);
        c.ssh.port = self.v("ssh_port", cx).parse().unwrap_or(22);
        c.ssh.user = self.v("ssh_user", cx);
        c.ssh.key_path = self.v("ssh_key", cx);
        self.cfg = c;
        Secrets { password: val(&self.f["password"], cx), ssh: val(&self.f["ssh_secret"], cx) }
    }

    fn run_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut sec = self.read(cx);
        let c = self.cfg.clone();
        let vault = core(cx).vault.clone();
        let stop = CancellationToken::new();
        self.testing = Some(stop.clone());
        self.test = None;
        bg(
            window,
            cx,
            async move {
                let go = async {
                    if c.auth == Auth::Entra {
                        sec.password = entra::secrets(&vault, &c).await?.password;
                    }
                    Session::test(c, sec).await
                };
                tokio::select! { r = go => r, _ = stop.cancelled() => Err(Error::cancelled()) }
            },
            |t: &mut Self, r, window, cx| {
                t.testing = None;
                match r {
                    Err(e) if e.kind == ErrKind::SshHostKey => {
                        // La première visite d'un serveur SSH demande d'accepter son empreinte.
                        let this = cx.entity();
                        let fp = e.message.clone();
                        confirm(tr("Nouveau serveur SSH", "New SSH server"), format!("{}\n\n{}", e.explain(), e.message), tr("Accepter", "Accept"), false, window, cx, move |w, cx| {
                            this.update(cx, |t, cx| {
                                t.cfg.ssh.fingerprint = fp.clone();
                                t.run_test(w, cx);
                            })
                        }, |_, _| {});
                    }
                    r => t.test = Some(r),
                }
            },
        );
        cx.notify();
    }

    fn save(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let sec = self.read(cx);
        let ws_id = self.cfg.id.clone();
        if let Err(e) = save_connection(&self.cfg, Some(&sec), cx) {
            return show_error(tr("Enregistrement", "Save"), &e, window, cx);
        }
        window.close_dialog(cx);
        if open {
            window.defer(cx, move |w, cx| crate::tools::connect(&ws_id, w, cx));
        }
    }

    fn input(&self, k: &'static str) -> Input {
        Input::new(&self.f[k]).small()
    }

    fn pick<T: Clone + 'static>(&self, id: &'static str, cur: &str, opts: Vec<(&'static str, T)>, cx: &Context<Self>, set: impl Fn(&mut Self, T) + 'static) -> AnyElement {
        let this = cx.entity();
        let set = std::rc::Rc::new(set);
        choice(id, cur.to_string(), opts.into_iter().map(|(l, v)| (l.into(), v)).collect(), move |v: T, _, cx| {
            this.update(cx, |t, cx| {
                set(t, v);
                cx.notify();
            })
        })
        .into_any_element()
    }

    fn general(&self, cx: &Context<Self>) -> gpui::Div {
        let c = &self.cfg;
        let e = c.engine;
        let this = cx.entity();
        let mut auths = vec![(tr("Identifiant et mot de passe", "User and password"), Auth::Password)];
        match e {
            Engine::SqlServer => auths.extend([(tr("Compte Windows ou Kerberos", "Windows account or Kerberos"), Auth::Integrated), ("Microsoft Entra ID", Auth::Entra)]),
            Engine::Postgres => auths.extend([("Kerberos (GSSAPI)", Auth::Integrated), ("LDAP", Auth::Ldap), ("Microsoft Entra ID", Auth::Entra)]),
            Engine::MySql => auths.extend([("LDAP", Auth::Ldap), ("Microsoft Entra ID", Auth::Entra)]),
            Engine::Mongo => auths.extend([("Kerberos (GSSAPI)", Auth::Integrated), ("LDAP", Auth::Ldap), (tr("Aucune", "None"), Auth::None)]),
        }
        let cur = auths.iter().find(|a| a.1 == c.auth).map(|a| a.0).unwrap_or(auths[0].0);
        let pw = matches!(c.auth, Auth::Password | Auth::Ldap);
        let groups: Vec<(Str, String)> = {
            let mut g: Vec<String> = core(cx).conns.iter().map(|c| c.group.clone()).filter(|g| !g.is_empty()).collect();
            g.sort();
            g.dedup();
            g.into_iter().map(|g| (g.clone().into(), g)).collect()
        };
        let gi = self.f["group"].clone();
        v_flex()
            .gap_2()
            .child(field(tr("Adresse à coller", "Paste an address"), self.input("uri")))
            .child(field(tr("Moteur", "Engine"), engine_choice("engine", e, move |e, w, cx| {
                this.update(cx, |t, cx| {
                    let sec = t.read(cx);
                    if t.cfg.port == t.cfg.engine.default_port() {
                        t.cfg.port = e.default_port();
                    }
                    t.cfg.engine = e;
                    t.cfg.auth = Auth::Password;
                    t.fill(&sec, w, cx);
                    cx.notify();
                })
            })))
            .child(field(tr("Nom", "Name"), self.input("name")))
            .child(field(tr("Serveur", "Host"), h_flex().gap_2().child(div().flex_1().child(self.input("host"))).child(div().w(px(90.)).child(self.input("port")))))
            .when(e == Engine::SqlServer, |d| d.child(field(tr("Instance nommée", "Named instance"), self.input("instance"))))
            .child(field(tr("Authentification", "Authentication"), self.pick("auth", cur, auths, cx, |t, a| {
                t.cfg.auth = a;
                // Un jeton Entra ne part que vers un serveur dont le certificat est vérifié, sauf choix contraire.
                if a == Auth::Entra && matches!(t.cfg.tls.mode, TlsMode::Disable | TlsMode::Prefer) {
                    t.cfg.tls.mode = TlsMode::VerifyFull;
                }
            })))
            .when(c.auth != Auth::None && !(c.auth == Auth::Integrated && e == Engine::SqlServer), |d| d.child(field(tr("Utilisateur", "User"), self.input("user"))))
            .when(pw, |d| {
                d.child(field(tr("Mot de passe", "Password"), Input::new(&self.f["password"]).small().mask_toggle())).child(field(
                    "",
                    Checkbox::new("save").label(if core(cx).vault.persistent() { tr("Garder dans le coffre de Windows", "Keep in the Windows vault") } else { tr("Garder jusqu'à la fermeture (aucun coffre disponible)", "Keep until closing (no vault available)") }).checked(c.save_password).on_click(cx.listener(|t, v: &bool, _, cx| {
                        t.cfg.save_password = *v;
                        cx.notify();
                    })),
                ))
            })
            .when(c.auth == Auth::Entra, |d| d.child(field(tr("Locataire Entra", "Entra tenant"), self.input("tenant"))).child(field(tr("Identifiant d'application", "Client ID"), self.input("client"))))
            .child(field(tr("Base", "Database"), self.input("database")))
            .when(e == Engine::Mongo, |d| {
                d.child(field(tr("Base d'authentification", "Auth database"), self.input("auth_source"))).child(field(tr("Jeu de réplicas", "Replica set"), self.input("replica_set"))).child(field(tr("Documents analysés", "Sampled documents"), self.input("sample"))).child(field(
                    "",
                    Checkbox::new("srv").label("mongodb+srv (DNS)").checked(c.srv).on_click(cx.listener(|t, v: &bool, _, cx| {
                        t.cfg.srv = *v;
                        cx.notify();
                    })),
                ))
            })
            .child(section(tr("Classement", "Organisation"), cx))
            .child(field(tr("Groupe", "Group"), h_flex().gap_2().child(div().flex_1().child(self.input("group"))).when(!groups.is_empty(), |d| d.child(choice("groups", tr("Existants", "Existing"), groups, move |g: String, w, cx| set_val(&gi, g, w, cx))))))
            .child(field(tr("Environnement", "Environment"), self.pick("env", env_label(c.env), [Env::None, Env::Dev, Env::Test, Env::Production].map(|e| (env_label(e), e)).to_vec(), cx, |t, e| {
                t.cfg.env = e;
                // En production, la lecture seule est la règle (CNX-06).
                if !t.ro_touched || e == Env::Production {
                    t.cfg.read_only = e == Env::Production;
                }
            })))
            .child(field(tr("Couleur", "Colour"), h_flex().gap_2().child(div().size(px(14.)).rounded_full().bg(conn_color(c, cx))).child({
                let cur = COLORS.iter().find(|x| x.0 == c.color).map(|x| tr(x.1, x.2)).unwrap_or("…");
                self.pick("color", cur, COLORS.iter().map(|x| (tr(x.1, x.2), x.0)).collect(), cx, |t, c| t.cfg.color = c.into())
            })))
            .child(field(
                "",
                Checkbox::new("ro").label(tr("Lecture seule", "Read-only")).checked(c.read_only).on_click(cx.listener(|t, v: &bool, _, cx| {
                    t.cfg.read_only = *v;
                    t.ro_touched = true;
                    cx.notify();
                })),
            ))
    }

    fn tls(&self, cx: &Context<Self>) -> gpui::Div {
        let modes = [
            (tr("Désactivé", "Disabled"), TlsMode::Disable),
            (tr("Si possible", "Prefer"), TlsMode::Prefer),
            (tr("Obligatoire, sans vérifier", "Require, no check"), TlsMode::Require),
            (tr("Vérifier l'autorité", "Verify authority"), TlsMode::VerifyCa),
            (tr("Vérifier l'autorité et le nom", "Verify authority and name"), TlsMode::VerifyFull),
        ];
        let cur = modes.iter().find(|m| m.1 == self.cfg.tls.mode).unwrap().0;
        v_flex()
            .gap_2()
            .child(field(tr("Mode TLS", "TLS mode"), self.pick("tls", cur, modes.to_vec(), cx, |t, m| t.cfg.tls.mode = m)))
            .child(field(tr("Certificat de l'autorité", "CA certificate"), path_field("ca", &self.f["ca"], false, false)))
            .child(field(tr("Certificat du client", "Client certificate"), path_field("cert", &self.f["cert"], false, false)))
            .child(field(tr("Clé du client", "Client key"), path_field("key", &self.f["key"], false, false)))
    }

    fn ssh(&self, cx: &Context<Self>) -> gpui::Div {
        let s = &self.cfg.ssh;
        let modes = [(tr("Mot de passe", "Password"), SshAuth::Password), (tr("Clé privée", "Private key"), SshAuth::Key), (tr("Agent SSH", "SSH agent"), SshAuth::Agent)];
        let cur = modes.iter().find(|m| m.1 == s.auth).unwrap().0;
        v_flex()
            .gap_2()
            .child(Checkbox::new("ssh").label(tr("Passer par un tunnel SSH", "Use an SSH tunnel")).checked(s.enabled).on_click(cx.listener(|t, v: &bool, _, cx| {
                t.cfg.ssh.enabled = *v;
                cx.notify();
            })))
            .when(s.enabled, |d| {
                d.child(field(tr("Serveur SSH", "SSH host"), h_flex().gap_2().child(div().flex_1().child(self.input("ssh_host"))).child(div().w(px(90.)).child(self.input("ssh_port")))))
                    .child(field(tr("Utilisateur", "User"), self.input("ssh_user")))
                    .child(field(tr("Authentification", "Authentication"), self.pick("ssh_auth", cur, modes.to_vec(), cx, |t, a| t.cfg.ssh.auth = a)))
                    .when(s.auth == SshAuth::Key, |d| d.child(field(tr("Fichier de clé", "Key file"), path_field("ssh_key", &self.f["ssh_key"], false, false))))
                    .when(s.auth != SshAuth::Agent, |d| d.child(field(if s.auth == SshAuth::Key { tr("Phrase secrète", "Passphrase") } else { tr("Mot de passe", "Password") }, Input::new(&self.f["ssh_secret"]).small().mask_toggle())))
                    .when(!s.fingerprint.is_empty(), |d| {
                        d.child(field(tr("Empreinte acceptée", "Accepted fingerprint"), h_flex().gap_2().child(div().text_xs().truncate().child(s.fingerprint.clone())).child(Button::new("forget").xsmall().label(tr("Oublier", "Forget")).on_click(cx.listener(|t, _, _, cx| {
                            t.cfg.ssh.fingerprint.clear();
                            cx.notify();
                        })))))
                    })
            })
    }
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = [tr("Général", "General"), tr("Chiffrement TLS", "TLS encryption"), tr("Tunnel SSH", "SSH tunnel")];
        let body = match self.tab {
            0 => self.general(cx),
            1 => self.tls(cx),
            _ => self.ssh(cx),
        };
        let _ = self.new;
        v_flex()
            .gap_3()
            .child(h_flex().gap_1().children(tabs.into_iter().enumerate().map(|(i, l)| {
                Button::new(("tab", i)).small().ghost().label(l).selected(self.tab == i).on_click(cx.listener(move |t, _, _, cx| {
                    t.read(cx);
                    t.tab = i;
                    cx.notify();
                }))
            })))
            .child(div().id("form").h(px(430.)).overflow_y_scroll().pr_2().child(body))
            .when_some(self.test.as_ref(), |d, r| match r {
                Ok(v) => d.child(banner(format!("{} {v}", tr("Connexion réussie :", "Connected:")), false, cx)),
                Err(e) => d.child(div().id("test").max_h(px(110.)).overflow_y_scroll().child(banner(format!("{}\n{}", e.explain(), e.message), true, cx))),
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(Button::new("test").small().outline().label(tr("Tester", "Test")).loading(self.testing.is_some()).on_click(cx.listener(|t, _, w, cx| t.run_test(w, cx))))
                    .when_some(self.testing.clone(), |d, c| d.child(Button::new("stop").small().ghost().label(tr("Annuler", "Cancel")).on_click(move |_, _, _| c.cancel())))
                    .child(div().flex_1())
                    .child(Button::new("cancel").small().label(tr("Fermer", "Close")).on_click(|_, w, cx| w.close_dialog(cx)))
                    .child(Button::new("save").small().label(tr("Enregistrer", "Save")).on_click(cx.listener(|t, _, w, cx| t.save(false, w, cx))))
                    .child(Button::new("open").small().primary().label(tr("Enregistrer et ouvrir", "Save and open")).on_click(cx.listener(|t, _, w, cx| t.save(true, w, cx)))),
            )
    }
}

/// Demande le mot de passe manquant ou refusé, puis rouvre.
pub fn ask_password(cfg: Connection, err: Option<Error>, window: &mut Window, cx: &mut App, open: Open, give_up: GiveUp) {
    let input = secret("", window, cx);
    let title: Str = cfg.label().into();
    let done = {
        let (i, cfg) = (input.clone(), cfg.clone());
        std::rc::Rc::new(move |window: &mut Window, cx: &mut App| {
            let password = val(&i, cx);
            window.close_dialog(cx);
            let ssh = core(cx).vault.get(&format!("{}/ssh", cfg.id)).unwrap_or_default();
            if !password.is_empty() {
                core(cx).vault.set(&format!("{}/password", cfg.id), &password, cfg.save_password).ok();
            }
            open(cfg.clone(), Some(Secrets { password, ssh }), window, cx);
        })
    };
    let d2 = done.clone();
    window.subscribe(&input, cx, move |_, e: &InputEvent, w, cx| if matches!(e, InputEvent::PressEnter { .. }) { d2(w, cx) }).detach();
    let once = std::cell::Cell::new(true);
    dialog(window, cx, move |d, window, cx| {
        if once.replace(false) {
            input.update(cx, |i, cx| i.focus(window, cx));
        }
        let (done, id, id2) = (done.clone(), cfg.id.clone(), cfg.id.clone());
        d.title(title.clone()).w(px(460.)).overlay_closable(false).on_cancel(move |_, _, cx| {
            give_up(&id2, cx);
            true
        })
        .child(
            v_flex()
                .gap_3()
                .when_some(err.as_ref(), |d, e| d.child(banner(format!("{}\n{}", e.explain(), e.message), true, cx)))
                .child(field(format!("{} {}", tr("Mot de passe de", "Password for"), cfg.user), Input::new(&input).mask_toggle()))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(Button::new("no").small().label(tr("Annuler", "Cancel")).on_click(move |_, w, cx| {
                            w.close_dialog(cx);
                            give_up(&id, cx);
                        }))
                        .child(Button::new("ok").small().primary().label(tr("Se connecter", "Connect")).on_click(move |_, w, cx| done(w, cx))),
                ),
        )
    });
}

/// Connexion Entra ID par code d'appareil (CNX-09).
pub fn entra_login(cfg: Connection, window: &mut Window, cx: &mut App, open: Open, give_up: GiveUp) {
    let c = cfg.clone();
    bg_app(window, cx, async move { entra::start(&c).await }, move |r, window, cx| {
        let code = match r {
            Ok(c) => c,
            Err(e) => {
                give_up(&cfg.id, cx);
                return show_error("Microsoft Entra ID", &e, window, cx);
            }
        };
        let stop = CancellationToken::new();
        let (url, user) = (code.url.clone(), code.user_code.clone());
        let (s2, id) = (stop.clone(), cfg.id.clone());
        dialog(window, cx, move |d, _, _| {
            let (url, user, u2, stop, s3, id, id2) = (url.clone(), user.clone(), user.clone(), s2.clone(), s2.clone(), id.clone(), id.clone());
            d.title("Microsoft Entra ID").w(px(480.)).overlay_closable(false).on_cancel(move |_, _, cx| {
                s3.cancel();
                give_up(&id2, cx);
                true
            })
            .child(
                v_flex().gap_3().child(tr("Ouvrez la page Microsoft et saisissez ce code :", "Open the Microsoft page and enter this code:")).child(div().text_2xl().font_semibold().child(user.clone())).child(
                    h_flex()
                        .gap_2()
                        .child(Button::new("copy").small().label(tr("Copier le code", "Copy code")).on_click(move |_, _, cx| copy_text(u2.clone(), cx)))
                        .child(Button::new("page").small().primary().label(tr("Ouvrir la page", "Open page")).on_click(move |_, _, cx| cx.open_url(&url)))
                        .child(div().flex_1())
                        .child(Button::new("no").small().label(tr("Annuler", "Cancel")).on_click(move |_, w, cx| {
                            stop.cancel();
                            w.close_dialog(cx);
                            give_up(&id, cx);
                        })),
                ),
            )
        });
        let c = cfg.clone();
        let vault = core(cx).vault.clone();
        let s = stop.clone();
        bg_app(
            window,
            cx,
            async move {
                let t = entra::wait(&c, &code, &s).await?;
                entra::remember(&vault, &c, &t)?;
                entra::secrets(&vault, &c).await
            },
            move |r, window, cx| {
                if stop.is_cancelled() {
                    return;
                }
                window.close_dialog(cx);
                match r {
                    Ok(s) => open(cfg, Some(s), window, cx),
                    Err(e) => {
                        give_up(&cfg.id, cx);
                        show_error("Microsoft Entra ID", &e, window, cx);
                    }
                }
            },
        );
    });
}
