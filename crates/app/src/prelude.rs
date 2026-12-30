//! Imports et petites briques communes à tous les écrans.

pub use crate::state::{core, with_session, Core};
pub use crate::workspace::{ws, Page, Saved};
pub use gpui::prelude::*;
pub use gpui::{div, px, relative, AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, Global, Hsla, IntoElement, ParentElement, Pixels, Render, SharedString, Styled, Subscription, Task, WeakEntity, Window};
pub use gpui_component::button::{Button, ButtonVariants as _};
pub use gpui_component::checkbox::Checkbox;
pub use gpui_component::input::{Editor, EditorState, Input, InputEvent, InputState};
pub use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
pub use gpui_component::notification::Notification;
pub use gpui_component::spinner::Spinner;
pub use gpui_component::switch::Switch;
pub use gpui_component::{h_flex, h_resizable, resizable_panel, v_flex, v_resizable, ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _, WindowExt as _};
pub use gpui_kit_assets::IconName as I;
pub use rustquery_core::*;
pub use std::collections::{HashMap, HashSet};
pub use std::future::Future;
pub use std::path::{Path, PathBuf};
pub use std::sync::Arc;

pub type Str = SharedString;

/// Fait le travail dans le moteur de fond, puis rend le résultat à la vue (jamais de réseau sur le fil d'affichage).
pub fn bg<T: 'static, R: Send + 'static>(window: &Window, cx: &mut Context<T>, work: impl Future<Output = R> + Send + 'static, done: impl FnOnce(&mut T, R, &mut Window, &mut Context<T>) + 'static) {
    let h = runtime().spawn(work);
    cx.spawn_in(window, async move |this, cx| {
        if let Ok(r) = h.await {
            let _ = this.update_in(cx, |t, w, cx| {
                done(t, r, w, cx);
                cx.notify();
            });
        }
    })
    .detach();
}

pub fn bg_app<R: Send + 'static>(window: &Window, cx: &mut App, work: impl Future<Output = R> + Send + 'static, done: impl FnOnce(R, &mut Window, &mut App) + 'static) {
    let h = runtime().spawn(work);
    window
        .spawn(cx, async move |cx| {
            if let Ok(r) = h.await {
                let _ = cx.update(|w, cx| done(r, w, cx));
            }
        })
        .detach();
}

/// Suit un compteur partagé pendant une tâche longue.
pub fn poll<T: 'static>(window: &Window, cx: &mut Context<T>, ms: u64, f: impl FnMut(&mut T, &mut Window, &mut Context<T>) -> bool + 'static) {
    poll_or(window, cx, ms, std::future::pending, f)
}

/// Date gardée par le stockage (heure locale, `2026-01-31 08:05:00`), écrite pour être lue.
pub fn when(s: &str) -> String {
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").map(|d| d.format(tr("%d/%m/%Y %H:%M:%S", "%Y-%m-%d %H:%M:%S")).to_string()).unwrap_or(s.into())
}

/// Comme `poll`, mais sans attendre l'échéance quand `wake` se termine.
pub fn poll_or<T: 'static, W: Future<Output = ()> + 'static>(window: &Window, cx: &mut Context<T>, ms: u64, wake: impl Fn() -> W + 'static, mut f: impl FnMut(&mut T, &mut Window, &mut Context<T>) -> bool + 'static) {
    cx.spawn_in(window, async move |this, cx| loop {
        let tick = cx.background_executor().timer(std::time::Duration::from_millis(ms));
        futures::future::select(tick, std::pin::pin!(wake())).await;
        match this.update_in(cx, |t, w, cx| {
            cx.notify();
            f(t, w, cx)
        }) {
            Ok(true) => {}
            _ => break,
        }
    })
    .detach();
}

// ------------------------------------------------ messages et confirmations

pub fn show_error(title: &str, e: &Error, window: &mut Window, cx: &mut App) {
    if e.kind == ErrKind::Cancelled {
        return;
    }
    let (title, a, b): (Str, Str, Str) = (title.to_string().into(), e.explain().into(), format!("{}{}", e.message, e.code.as_deref().map(|c| format!(" [{c}]")).unwrap_or_default()).into());
    dialog(window, cx, move |d, _, cx| {
        let copy = format!("{a}\n{b}");
        d.title(title.clone()).w(px(560.)).child(
            v_flex()
                .gap_3()
                .child(div().child(a.clone()))
                .when(!b.is_empty(), |v| v.child(div().id("err").max_h(px(260.)).overflow_y_scroll().p_2().rounded(cx.theme().radius).bg(cx.theme().muted).text_sm().font_family(cx.theme().mono_font_family.clone()).child(b.clone())))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(Button::new("copy").small().ghost().label(tr("Copier", "Copy")).on_click(move |_, _, cx| copy_text(copy.clone(), cx)))
                        .child(Button::new("ok").small().primary().label("OK").on_click(|_, window, cx| window.close_dialog(cx))),
                ),
        )
    });
}

pub fn toast(text: impl Into<Str>, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::success(text.into()), cx);
}
pub fn warn(text: impl Into<Str>, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::warning(text.into()), cx);
}

pub fn copy_text(s: String, cx: &mut App) {
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(s));
}

/// Boîte de dialogue. Le composant la ferme sur Entrée sans rien faire : une saisie serait perdue.
/// Ici, Entrée n'agit que si le contenu le demande avec `on_ok`.
pub fn dialog(window: &mut Window, cx: &mut App, build: impl Fn(gpui_component::dialog::Dialog, &mut Window, &mut App) -> gpui_component::dialog::Dialog + 'static) {
    window.open_dialog(cx, move |d, w, cx| build(d.on_ok(|_, _, _| false), w, cx));
}

#[allow(clippy::too_many_arguments)]
pub fn confirm(title: &str, text: String, ok: &str, danger: bool, window: &mut Window, cx: &mut App, yes: impl Fn(&mut Window, &mut App) + 'static, no: impl Fn(&mut Window, &mut App) + 'static) {
    let (title, text, ok): (Str, Str, Str) = (title.to_string().into(), text.into(), ok.to_string().into());
    let (yes, no) = (std::rc::Rc::new(yes), std::rc::Rc::new(no));
    dialog(window, cx, move |d, _, _| {
        let (yes, yes2, no, no2) = (yes.clone(), yes.clone(), no.clone(), no.clone());
        d.title(title.clone()).w(px(520.)).overlay_closable(false).on_ok(move |_, w, cx| {
            // Une action dangereuse demande un clic.
            if !danger {
                w.close_dialog(cx);
                yes2(w, cx);
            }
            false
        })
        .on_cancel(move |_, w, cx| {
            no2(w, cx);
            true
        })
        .child(
            v_flex().gap_4().child(div().id("text").max_h(px(320.)).overflow_y_scroll().whitespace_normal().child(text.clone())).child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("no").small().label(tr("Annuler", "Cancel")).on_click(move |_, w, cx| {
                        w.close_dialog(cx);
                        no(w, cx);
                    }))
                    .child(
                        Button::new("yes").small().label(ok.clone()).map(|b| if danger { b.danger() } else { b.primary() }).on_click(move |_, w, cx| {
                            w.close_dialog(cx);
                            yes(w, cx);
                        }),
                    ),
            ),
        )
    });
}

/// Confirmation qui demande de retaper un nom (SEC-02).
pub fn confirm_typed(title: &str, text: String, word: String, window: &mut Window, cx: &mut App, yes: impl Fn(&mut Window, &mut App) + 'static) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(word.clone()));
    input.update(cx, |i, cx| i.focus(window, cx));
    let (title, text): (Str, Str) = (title.to_string().into(), text.into());
    let yes = std::rc::Rc::new(yes);
    let once = std::cell::Cell::new(true);
    dialog(window, cx, move |d, window, cx| {
        if once.replace(false) {
            input.update(cx, |i, cx| i.focus(window, cx));
        }
        let go = {
            let (yes, i, w) = (yes.clone(), input.clone(), word.clone());
            std::rc::Rc::new(move |window: &mut Window, cx: &mut App| {
                if i.read(cx).value().trim() == w {
                    window.close_dialog(cx);
                    yes(window, cx);
                } else {
                    warn(tr("Le nom tapé ne correspond pas", "The name does not match"), window, cx);
                }
            })
        };
        let go2 = go.clone();
        let hint = if english() { format!("Type {word} to confirm") } else { format!("Tapez {word} pour confirmer") };
        d.title(title.clone()).w(px(520.)).overlay_closable(false).on_ok(move |_, w, cx| {
            go2(w, cx);
            false
        })
        .child(
            v_flex().gap_3().child(div().whitespace_normal().child(text.clone())).child(div().text_sm().child(hint)).child(Input::new(&input)).child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("no").small().label(tr("Annuler", "Cancel")).on_click(|_, w, cx| w.close_dialog(cx)))
                    .child(Button::new("yes").small().danger().label(tr("Exécuter", "Run")).on_click(move |_, w, cx| go(w, cx))),
            ),
        )
    });
}

/// Demande un texte court.
pub fn ask_text(title: &str, label: &str, value: String, window: &mut Window, cx: &mut App, ok: impl Fn(String, &mut Window, &mut App) + 'static) {
    let input = text(value, label, window, cx);
    let title: Str = title.to_string().into();
    let ok = std::rc::Rc::new(ok);
    let done = {
        let i = input.clone();
        std::rc::Rc::new(move |window: &mut Window, cx: &mut App| {
            let v = i.read(cx).value().trim().to_string();
            if !v.is_empty() {
                window.close_dialog(cx);
                ok(v, window, cx);
            }
        })
    };
    let d2 = done.clone();
    window.subscribe(&input, cx, move |_, e: &InputEvent, window, cx| {
        if matches!(e, InputEvent::PressEnter { .. }) {
            d2(window, cx);
        }
    })
    .detach();
    let once = std::cell::Cell::new(true);
    dialog(window, cx, move |d, window, cx| {
        if once.replace(false) {
            input.update(cx, |i, cx| i.focus(window, cx));
        }
        let done = done.clone();
        d.title(title.clone()).w(px(440.)).child(v_flex().gap_3().child(Input::new(&input)).child(
            h_flex().justify_end().gap_2().child(Button::new("no").small().label(tr("Annuler", "Cancel")).on_click(|_, w, cx| w.close_dialog(cx))).child(Button::new("ok").small().primary().label("OK").on_click(move |_, window, cx| done(window, cx))),
        ))
    });
}

// ------------------------------------------------ briques de formulaire

pub fn text(value: impl Into<Str>, placeholder: &str, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    let (v, p): (Str, String) = (value.into(), placeholder.into());
    cx.new(|cx| InputState::new(window, cx).placeholder(p).default_value(v))
}
pub fn secret(value: impl Into<Str>, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    let v: Str = value.into();
    cx.new(|cx| InputState::new(window, cx).masked(true).default_value(v))
}
pub fn val(i: &Entity<InputState>, cx: &App) -> String {
    i.read(cx).value().to_string()
}
pub fn set_val(i: &Entity<InputState>, v: impl Into<Str>, window: &mut Window, cx: &mut App) {
    let v: Str = v.into();
    i.update(cx, |i, cx| i.set_value(v, window, cx));
}

pub fn field(label: impl Into<Str>, el: impl IntoElement) -> gpui::Div {
    h_flex().gap_3().items_center().child(div().w(px(170.)).flex_shrink_0().text_sm().child(label.into())).child(div().flex_1().min_w_0().child(el))
}

/// Liste déroulante légère : le libellé courant et les choix.
pub fn choice<T: Clone + 'static>(id: impl Into<gpui::ElementId>, current: impl Into<Str>, options: Vec<(Str, T)>, pick: impl Fn(T, &mut Window, &mut App) + 'static) -> impl IntoElement {
    let pick = std::rc::Rc::new(pick);
    let current: Str = current.into();
    let shown = if current.is_empty() { "—".into() } else { current.clone() };
    Button::new(id).small().outline().label(shown).dropdown_caret(true).dropdown_menu(move |m, _, _| {
        options.iter().fold(m.scrollable(true).max_h(px(360.)), |m, (l, v)| {
            let (v, pick) = (v.clone(), pick.clone());
            m.item(PopupMenuItem::new(l.clone()).checked(*l == current).on_click(move |_, w, cx| pick(v.clone(), w, cx)))
        })
    })
}

/// Élément de menu avec icône.
pub fn item(icon: I, label: impl Into<Str>, f: impl Fn(&mut Window, &mut App) + 'static) -> PopupMenuItem {
    PopupMenuItem::new(label).icon(Icon::new(icon)).on_click(move |_, w, cx| f(w, cx))
}

pub fn tool(id: impl Into<gpui::ElementId>, icon: I, label: impl Into<Str>) -> Button {
    Button::new(id).small().ghost().icon(Icon::new(icon)).label(label)
}
pub fn icon_btn(id: impl Into<gpui::ElementId>, icon: I, tip: impl Into<Str>) -> Button {
    Button::new(id).small().ghost().icon(Icon::new(icon)).tooltip(tip)
}

pub fn section(title: impl Into<Str>, cx: &App) -> gpui::Div {
    div().pt_2().text_sm().font_semibold().text_color(cx.theme().muted_foreground).child(title.into())
}

pub fn note(text: impl Into<Str>, cx: &App) -> gpui::Div {
    div().text_sm().whitespace_normal().text_color(cx.theme().muted_foreground).child(text.into())
}

/// Bandeau d'information ou d'erreur.
pub fn banner(text: impl Into<Str>, error: bool, cx: &App) -> gpui::Div {
    let c = if error { cx.theme().danger } else { cx.theme().info };
    div().px_3().py_1p5().text_sm().whitespace_normal().bg(c.opacity(0.12)).border_l_2().border_color(c).child(text.into())
}

/// Barre d'outils d'un onglet.
pub fn bar(cx: &App) -> gpui::Div {
    h_flex().flex_shrink_0().w_full().px_2().py_1().gap_1().flex_wrap().border_b_1().border_color(cx.theme().border)
}

pub fn hex(s: &str) -> Option<Hsla> {
    let n = u32::from_str_radix(s.trim_start_matches('#'), 16).ok()?;
    (s.len() == 7).then(|| gpui::rgb(n).into())
}

/// Couleur d'une connexion : la sienne, sinon celle de son environnement.
pub fn conn_color(c: &Connection, cx: &App) -> Hsla {
    use rustquery_core::config::Env;
    hex(&c.color).unwrap_or(match c.env {
        Env::Production => cx.theme().danger,
        Env::Test => cx.theme().warning,
        Env::Dev => cx.theme().success,
        Env::None => cx.theme().muted_foreground,
    })
}

/// Attend la réponse d'une fenêtre de fichiers. Un refus du système s'affiche, une annulation ne dit rien.
fn picked<T: 'static>(r: futures::channel::oneshot::Receiver<gpui::Result<Option<T>>>, window: &mut Window, cx: &mut App, f: impl FnOnce(T, &mut Window, &mut App) + 'static) {
    window
        .spawn(cx, async move |cx| {
            let r = r.await;
            let _ = cx.update(|w, cx| match r {
                Ok(Ok(Some(p))) => f(p, w, cx),
                Ok(Err(e)) => show_error(tr("Fenêtre de fichiers indisponible : tapez le chemin à la main", "File dialog unavailable: type the path by hand"), &Error::new(ErrKind::Io, format!("{e:#}")), w, cx),
                _ => {}
            });
        })
        .detach();
}

/// Choisit un fichier à lire avec la fenêtre du système.
pub fn pick_file(window: &mut Window, cx: &mut App, dir: bool, f: impl FnOnce(PathBuf, &mut Window, &mut App) + 'static) {
    let r = cx.prompt_for_paths(gpui::PathPromptOptions { files: !dir, directories: dir, multiple: false, prompt: None });
    picked(r, window, cx, move |p: Vec<PathBuf>, w, cx| {
        if let Some(p) = p.into_iter().next() {
            f(p, w, cx)
        }
    });
}
pub fn pick_save(name: &str, window: &mut Window, cx: &mut App, f: impl FnOnce(PathBuf, &mut Window, &mut App) + 'static) {
    let dir = std::env::var_os("USERPROFILE").or(std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default();
    let r = cx.prompt_for_new_path(&dir, Some(name));
    let ext = Path::new(name).extension().map(|e| e.to_os_string());
    picked(r, window, cx, move |p: PathBuf, w, cx| {
        // Un nom tapé sans extension reçoit celle du format, sauf si cela écrasait un fichier sans prévenir.
        let full = ext.filter(|_| p.extension().is_none()).map(|e| p.with_extension(e)).filter(|x| !x.exists());
        f(full.unwrap_or(p), w, cx)
    });
}

/// Champ de fichier : chemin à la main ou bouton « Parcourir ».
pub fn path_field(id: &'static str, input: &Entity<InputState>, save: bool, dir: bool) -> gpui::Div {
    let i = input.clone();
    h_flex().gap_2().child(div().flex_1().child(Input::new(input).small())).child(Button::new(id).small().label(tr("Parcourir…", "Browse…")).on_click(move |_, window, cx| {
        let i2 = i.clone();
        let set = move |p: PathBuf, w: &mut Window, cx: &mut App| set_val(&i2, p.to_string_lossy().into_owned(), w, cx);
        if save {
            let v = val(&i, cx);
            let name = Path::new(&v).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or("export.csv".into());
            pick_save(&name, window, cx, set)
        } else {
            pick_file(window, cx, dir, set)
        }
    }))
}

pub fn ms(n: u128) -> String {
    if n < 1000 { format!("{n} ms") } else { format!("{:.1} s", n as f64 / 1000.0).replace('.', if english() { "." } else { "," }) }
}
pub fn count(n: u64) -> String {
    let s = n.to_string();
    let mut o = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            o.push(if english() { ',' } else { '\u{202f}' });
        }
        o.push(c);
    }
    o
}
