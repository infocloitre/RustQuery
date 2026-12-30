//! Réglages : apparence, éditeur, raccourcis, IA, courriel, planificateur (ERG-01 à ERG-03).

use crate::cmd::{self, COMMANDS};
use crate::colors::{set_family, FAMILIES};
use crate::prelude::*;
use crate::state::save_settings;
use gpui_component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use rustquery_core::ai::{self, Config, Provider};
use rustquery_core::search::fold;
use rustquery_core::scheduler::{self, Smtp};

struct Settings {
    tab: usize,
    size: Entity<InputState>,
    page: Entity<InputState>,
    max: Entity<InputState>,
    tools: Entity<InputState>,
    /// Commande dont on attend le nouveau raccourci.
    wait: Option<&'static str>,
    focus: FocusHandle,
    keys_filter: Entity<InputState>,
    ai: Config,
    url: Entity<InputState>,
    model: Entity<InputState>,
    key: Entity<InputState>,
    models: Vec<String>,
    smtp: Smtp,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    from: Entity<InputState>,
    pass: Entity<InputState>,
    msg: Option<(String, bool)>,
    /// Une couleur par famille de types.
    colors: Vec<Entity<ColorPickerState>>,
    _subs: Vec<Subscription>,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let s = cx.new(|cx| {
        let set = core(cx).set.clone();
        let st = core(cx).store.clone();
        let ai: Config = st.get("ai").unwrap_or_default();
        let smtp: Smtp = st.get("smtp").unwrap_or_default();
        let has = |k: &str| core(cx).vault.get(k).is_some();
        // Un secret enregistré n'est jamais réaffiché.
        let (h1, h2) = (has("ai"), has("smtp"));
        let kept = |on: bool| if on { tr("(déjà enregistré)", "(already saved)") } else { "" };
        let sec = |on: bool, w: &mut Window, cx: &mut App| cx.new(|cx| InputState::new(w, cx).masked(true).placeholder(kept(on)));
        let colors: Vec<_> = FAMILIES.iter().map(|f| cx.new(|cx| ColorPickerState::new(window, cx).default_value(f.color(cx)))).collect();
        let _subs = colors.iter().zip(&FAMILIES).map(|(c, f)| cx.subscribe_in(c, window, move |_: &mut Settings, _, e: &ColorPickerEvent, w, cx| {
            let ColorPickerEvent::Change(c) = e;
            let c = *c;
            save_settings(cx, |s| set_family(f.id, c, s));
            w.refresh();
        })).collect();
        Settings {
            colors,
            _subs,
            tab: 0,
            size: text(set.editor_size.to_string(), "", window, cx),
            page: text(set.page_size.to_string(), "", window, cx),
            max: text(set.max_rows.to_string(), "", window, cx),
            tools: text(st.get::<String>("tools").unwrap_or_default(), tr("trouvé automatiquement", "found automatically"), window, cx),
            wait: None,
            focus: cx.focus_handle(),
            keys_filter: text("", tr("Filtrer…", "Filter…"), window, cx),
            url: text(ai.url.clone(), "", window, cx),
            model: text(ai.model.clone(), tr("nom du modèle", "model name"), window, cx),
            key: sec(h1, window, cx),
            models: vec![],
            host: text(smtp.host.clone(), "smtp.exemple.fr", window, cx),
            port: text(smtp.port.to_string(), "", window, cx),
            user: text(smtp.user.clone(), "", window, cx),
            from: text(smtp.from.clone(), "rustquery@exemple.fr", window, cx),
            pass: sec(h2, window, cx),
            ai,
            smtp,
            msg: None,
        }
    });
    dialog(window, cx, move |d, _, cx| {
        let s2 = s.clone();
        let _ = cx;
        d.title(tr("Réglages", "Settings")).w(px(760.)).on_close(move |_, w, cx| s2.update(cx, |s, cx| s.save(w, cx))).child(s.clone())
    });
}

impl Settings {
    fn ai_now(&self, cx: &App) -> Config {
        Config { url: val(&self.url, cx).trim().into(), model: val(&self.model, cx).trim().into(), ..self.ai.clone() }
    }
    fn smtp_now(&self, cx: &App) -> Smtp {
        Smtp { host: val(&self.host, cx).trim().into(), port: val(&self.port, cx).trim().parse().unwrap_or(587), user: val(&self.user, cx), from: val(&self.from, cx), ..self.smtp.clone() }
    }
    fn save(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let (a, b, c) = (val(&self.size, cx).replace(',', ".").parse().unwrap_or(13f32), val(&self.page, cx).parse().unwrap_or(500u64), val(&self.max, cx).parse().unwrap_or(1_000_000usize));
        save_settings(cx, |s| (s.editor_size, s.page_size, s.max_rows) = (a.clamp(8., 32.), b.clamp(10, 100_000), c.max(1000)));
        let k = core(cx);
        k.store.set("tools", &val(&self.tools, cx)).ok();
        k.store.set("ai", &self.ai_now(cx)).ok();
        k.store.set("smtp", &self.smtp_now(cx)).ok();
        for (n, i) in [("ai", &self.key), ("smtp", &self.pass)] {
            let v = val(i, cx);
            if !v.is_empty() {
                k.vault.set(n, &v, true).ok();
            }
        }
    }

    fn general(&self, cx: &Context<Self>) -> gpui::Div {
        let set = core(cx).set.clone();
        let themes = vec![(Str::from(tr("Comme Windows", "Same as Windows")), "system"), (tr("Clair", "Light").into(), "light"), (tr("Sombre", "Dark").into(), "dark")];
        let now = themes.iter().find(|t| t.1 == set.theme).map(|t| t.0.clone()).unwrap_or_default();
        v_flex()
            .gap_3()
            .child(field(tr("Langue", "Language"), choice("lang", if set.lang == "en" { "English" } else { "Français" }, vec![("Français".into(), "fr"), ("English".into(), "en")], |l: &'static str, w, cx| {
                crate::set_lang(l);
                save_settings(cx, |s| s.lang = l.into());
                cx.refresh_windows();
                let _ = w;
            })))
            .child(div().text_xs().text_color(cx.theme().muted_foreground).child(tr("Les champs déjà affichés changent de langue au prochain démarrage.", "Fields already on screen switch language at the next start.")))
            .child(field(tr("Thème", "Theme"), choice("theme", now, themes, |t: &'static str, w, cx| crate::set_theme(t, w, cx))))
            .child(field(tr("Taille du texte de l'éditeur", "Editor text size"), div().w(px(90.)).child(Input::new(&self.size).small())))
            .child(field(tr("Lignes par page dans une table", "Rows per page in a table"), div().w(px(120.)).child(Input::new(&self.page).small())))
            .child(field(tr("Lignes au plus par résultat", "Maximum rows per result"), div().w(px(120.)).child(Input::new(&self.max).small())))
            .child(Checkbox::new("stop").label(tr("S'arrêter à la première erreur d'un script", "Stop a script at its first error")).checked(set.stop_on_error).on_click(|v: &bool, w, cx| {
                let v = *v;
                save_settings(cx, |s| s.stop_on_error = v);
                w.refresh();
            }))
            .child(field(tr("Dossier de pg_dump, mysqldump…", "Folder of pg_dump, mysqldump…"), path_field("tools", &self.tools, false, true)))
            .child(note(tr("RustQuery n'envoie aucune mesure d'usage. Les mots de passe sont gardés dans le coffre de Windows.", "RustQuery sends no usage data. Passwords are kept in the Windows vault."), cx))
    }

    /// Couleurs des en-têtes de champ, par famille de types.
    fn tints(&self, cx: &Context<Self>) -> gpui::Div {
        let set = core(cx).set.clone();
        let reset = |i: usize, t: &mut Self, w: &mut Window, cx: &mut Context<Self>| {
            let f = &FAMILIES[i];
            save_settings(cx, |s| set_family(f.id, None, s));
            let c = f.default(cx);
            t.colors[i].update(cx, |p, cx| p.set_value(c, w, cx));
        };
        v_flex()
            .gap_3()
            .child(Checkbox::new("tc").label(tr("Colorer les en-têtes de champ selon leur type", "Colour column headers by type")).checked(set.color_types).on_click(|v: &bool, w, cx| {
                let v = *v;
                save_settings(cx, |s| s.color_types = v);
                w.refresh();
            }))
            .children(FAMILIES.iter().enumerate().map(|(i, f)| {
                h_flex()
                    .h(px(30.))
                    .gap_3()
                    .child(ColorPicker::new(&self.colors[i]).small())
                    .child(div().w(px(280.)).text_sm().font_semibold().text_color(f.color(cx)).child(f.label()))
                    .when(set.type_colors.contains_key(f.id), |d| d.child(icon_btn(("rc", i), I::RotateCcw, tr("Rétablir", "Reset")).on_click(cx.listener(move |t, _, w, cx| {
                        reset(i, t, w, cx);
                        w.refresh();
                    }))))
            }))
            .when(!set.type_colors.is_empty(), |d| d.child(h_flex().child(Button::new("rca").small().outline().label(tr("Rétablir toutes les couleurs", "Reset all colours")).on_click(cx.listener(move |t, _, w, cx| {
                (0..FAMILIES.len()).for_each(|i| reset(i, t, w, cx));
                w.refresh();
            })))))
    }

    fn shortcuts(&self, cx: &Context<Self>) -> gpui::Div {
        let q = fold(&val(&self.keys_filter, cx));
        v_flex().gap_2().child(Input::new(&self.keys_filter).small()).child(note(tr("Cliquez sur un raccourci puis tapez les nouvelles touches. Échap annule, Retour arrière l'efface.", "Click a shortcut then press the new keys. Escape cancels, Backspace clears it."), cx)).child(
            div().id("keys").h(px(380.)).overflow_y_scroll().track_focus(&self.focus).on_key_down(cx.listener(|t, e: &gpui::KeyDownEvent, w, cx| {
                let Some(id) = t.wait else { return };
                cx.stop_propagation();
                let k = &e.keystroke;
                if matches!(k.key.as_str(), "control" | "shift" | "alt" | "platform" | "function") {
                    return;
                }
                t.wait = None;
                let m = k.modifiers;
                let plain = !m.control && !m.alt && !m.platform;
                let new = match k.key.as_str() {
                    "escape" if plain => return cx.notify(),
                    "backspace" if plain => String::new(),
                    key => format!("{}{}{}{key}", if m.control { "ctrl-" } else { "" }, if m.alt { "alt-" } else { "" }, if m.shift { "shift-" } else { "" }),
                };
                // Une lettre seule empêcherait d'écrire.
                if plain && !new.is_empty() && !k.key.starts_with('f') || plain && k.key == "f" {
                    warn(tr("Ajoutez Ctrl ou Alt, ou choisissez une touche de fonction", "Add Ctrl or Alt, or choose a function key"), w, cx);
                    return cx.notify();
                }
                if let Some(o) = COMMANDS.iter().find(|c| c.id != id && !new.is_empty() && cmd::key_of(c.id, cx) == new) {
                    warn(format!("{} « {} »", tr("Déjà utilisé par", "Already used by"), o.label()), w, cx);
                    return cx.notify();
                }
                cmd::rebind(id, new, cx);
                cx.notify();
            })).children(COMMANDS.iter().enumerate().filter(|(_, c)| fold(c.label()).contains(&q)).map(|(i, c)| {
                let k = cmd::key_of(c.id, cx);
                let changed = k != c.key;
                let id = c.id;
                h_flex()
                    .h(px(32.))
                    .gap_2()
                    .text_sm()
                    .child(div().flex_1().truncate().child(c.label()))
                    .child(Button::new(("k", i)).small().outline().label(if self.wait == Some(id) { tr("Tapez les touches…", "Press keys…").to_string() } else if k.is_empty() { "—".into() } else { cmd::pretty(&k) }).on_click(cx.listener(move |t, _, w, cx| {
                        t.wait = Some(id);
                        t.focus.focus(w, cx);
                        cx.notify();
                    })))
                    .child(div().w(px(30.)).when(changed, |d| d.child(Button::new(("r", i)).xsmall().ghost().icon(Icon::new(I::RotateCcw)).tooltip(tr("Rétablir", "Reset")).on_click(cx.listener(move |_, _, _, cx| {
                        cmd::rebind(id, COMMANDS.iter().find(|c| c.id == id).unwrap().key.into(), cx);
                        cx.notify();
                    })))))
            })),
        )
    }

    fn ai(&self, cx: &Context<Self>) -> gpui::Div {
        let kinds = vec![(Str::from(tr("Coupée", "Off")), Provider::Off), (tr("Ollama (local)", "Ollama (local)").into(), Provider::Ollama), (tr("Service au format OpenAI", "OpenAI-compatible service").into(), Provider::OpenAi)];
        let now = kinds.iter().find(|k| k.1 == self.ai.provider).map(|k| k.0.clone()).unwrap_or_default();
        let this = cx.entity();
        let on = self.ai.provider != Provider::Off;
        let m = self.model.clone();
        v_flex()
            .gap_3()
            .child(note(tr("L'IA est facultative. Elle reçoit la structure de la base (noms de tables et de colonnes), jamais les données.", "AI is optional. It receives the database structure (table and column names), never the data."), cx))
            .child(field(tr("Assistance", "Assistance"), choice("prov", now, kinds, move |p, w, cx| {
                this.update(cx, |t, cx| {
                    t.ai.provider = p;
                    if p == Provider::OpenAi && val(&t.url, cx).contains("11434") {
                        set_val(&t.url, "https://", w, cx);
                    } else if p == Provider::Ollama && !val(&t.url, cx).contains("11434") {
                        set_val(&t.url, Config::default().url, w, cx);
                    }
                    t.msg = None;
                    cx.notify();
                })
            })))
            .when(on, |d| {
                d.child(field(tr("Adresse", "Address"), Input::new(&self.url).small()))
                    .when(self.ai.provider == Provider::OpenAi, |d| d.child(field(tr("Clé d'accès", "Access key"), Input::new(&self.key).small())))
                    .child(field(tr("Modèle", "Model"), h_flex().gap_2().child(div().flex_1().child(Input::new(&self.model).small())).when(!self.models.is_empty(), |d| d.child(choice("ml", tr("Choisir", "Choose"), self.models.iter().map(|m| (Str::from(m.clone()), m.clone())).collect(), move |v: String, w, cx| set_val(&m, v, w, cx)))).child(Button::new("lm").small().label(tr("Lister les modèles", "List models")).on_click(cx.listener(|t, _, w, cx| {
                        let cfg = t.ai_now(cx);
                        let k = Some(val(&t.key, cx)).filter(|k| !k.is_empty()).or(core(cx).vault.get("ai")).unwrap_or_default();
                        bg(w, cx, async move { ai::models(&cfg, &k).await }, |t: &mut Self, r, _, _| match r {
                            Ok(v) => {
                                t.msg = Some((format!("{} {}", v.len(), tr("modèle(s) disponible(s)", "model(s) available")), false));
                                t.models = v;
                            }
                            Err(e) => t.msg = Some((e.full(), true)),
                        });
                    })))))
                    .child(Checkbox::new("val").label(tr("J'accepte d'envoyer aussi les valeurs écrites dans mes requêtes et les messages d'erreur", "I agree to also send values written in my queries and error messages")).checked(self.ai.allow_values).on_click(cx.listener(|t, v: &bool, _, cx| {
                        t.ai.allow_values = *v;
                        cx.notify();
                    })))
                    .child(banner(if self.ai_now(cx).local() { tr("Adresse locale : rien ne quitte ce poste.", "Local address: nothing leaves this computer.") } else { tr("Adresse distante : la structure de vos bases sera envoyée à ce service.", "Remote address: the structure of your databases will be sent to this service.") }, !self.ai_now(cx).local(), cx))
            })
    }

    fn sched(&self, cx: &Context<Self>) -> gpui::Div {
        let on = core(cx).set.scheduler;
        let sec = vec![(Str::from("STARTTLS"), "starttls"), ("TLS".into(), "tls"), (tr("Aucune", "None").into(), "none")];
        let now = sec.iter().find(|s| s.1 == self.smtp.security).map(|s| s.0.clone()).unwrap_or_default();
        let this = cx.entity();
        v_flex()
            .gap_3()
            .child(Checkbox::new("sc").label(tr("Lancer les tâches planifiées quand RustQuery est ouvert (au prochain démarrage)", "Run scheduled tasks while RustQuery is open (from next start)")).checked(on).on_click(|v: &bool, w, cx| {
                let v = *v;
                save_settings(cx, |s| s.scheduler = v);
                w.refresh();
            }))
            .child(h_flex().gap_2().child(div().text_sm().child(tr("Aussi fenêtre fermée, dès l'ouverture de session Windows :", "Also with the window closed, from Windows sign-in:"))).children([true, false].map(|v| Button::new(if v { "a1" } else { "a0" }).small().label(if v { tr("Activer", "Enable") } else { tr("Désactiver", "Disable") }).disabled(!cfg!(windows)).on_click(cx.listener(move |_, _, w, cx| {
                let exe = std::env::current_exe().unwrap_or_default();
                bg(w, cx, async move { tokio::task::spawn_blocking(move || scheduler::windows_autostart(&exe, v).output()).await }, |t: &mut Self, r, _, _| {
                    t.msg = Some(match r {
                        Ok(Ok(o)) if o.status.success() => (tr("Fait", "Done").into(), false),
                        Ok(Ok(o)) => (String::from_utf8_lossy(&o.stderr).into_owned(), true),
                        Ok(Err(e)) => (e.to_string(), true),
                        Err(e) => (e.to_string(), true),
                    })
                });
            })))))
            .child(section(tr("Courriel envoyé en cas d'échec", "E-mail sent on failure"), cx))
            .child(field(tr("Serveur SMTP", "SMTP server"), h_flex().gap_2().child(div().flex_1().child(Input::new(&self.host).small())).child(div().w(px(80.)).child(Input::new(&self.port).small())).child(choice("sec", now, sec, move |s: &'static str, _, cx| {
                this.update(cx, |t, cx| {
                    t.smtp.security = s.into();
                    cx.notify();
                })
            }))))
            .child(field(tr("Utilisateur", "User"), Input::new(&self.user).small()))
            .child(field(tr("Mot de passe", "Password"), Input::new(&self.pass).small()))
            .child(field(tr("Expéditeur", "Sender"), Input::new(&self.from).small()))
            .child(h_flex().child(Button::new("tm").small().label(tr("Envoyer un essai à l'expéditeur", "Send a test to the sender")).on_click(cx.listener(|t, _, w, cx| {
                let c = t.smtp_now(cx);
                let p = Some(val(&t.pass, cx)).filter(|p| !p.is_empty()).or(core(cx).vault.get("smtp")).unwrap_or_default();
                bg(w, cx, async move { scheduler::send_mail(&c, &p, &c.from, tr("Essai RustQuery", "RustQuery test"), tr("La configuration fonctionne.", "The configuration works.")).await }, |t: &mut Self, r, _, _| {
                    t.msg = Some(match r {
                        Ok(()) => (tr("Courriel envoyé", "E-mail sent").into(), false),
                        Err(e) => (e.full(), true),
                    })
                });
            }))))
    }
}

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = [tr("Général", "General"), tr("Couleurs", "Colours"), tr("Raccourcis", "Shortcuts"), tr("IA", "AI"), tr("Planificateur", "Scheduler")];
        let body = match self.tab {
            0 => self.general(cx),
            1 => self.tints(cx),
            2 => self.shortcuts(cx),
            3 => self.ai(cx),
            _ => self.sched(cx),
        };
        v_flex()
            .gap_3()
            .min_h(px(460.))
            .child(h_flex().gap_1().children(tabs.into_iter().enumerate().map(|(i, l)| Button::new(("t", i)).small().ghost().label(l).selected(self.tab == i).on_click(cx.listener(move |t, _, _, cx| {
                t.tab = i;
                t.wait = None;
                t.msg = None;
                cx.notify();
            })))))
            .child(body)
            .when_some(self.msg.clone(), |d, (m, e)| d.child(banner(m, e, cx)))
            .child(h_flex().justify_end().child(Button::new("ok").small().primary().label(tr("Fermer", "Close")).on_click(cx.listener(|t, _, w, cx| {
                t.save(w, cx);
                w.close_dialog(cx);
            }))))
    }
}
