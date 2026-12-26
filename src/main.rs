use adw::prelude::*;
use std::ffi::OsStr;
use std::path::PathBuf;

const VERSION: &str = "27.4.3";
const INSTALLED_BACKEND: &str = "/usr/lib/debian-channel-switcher/dcs-backend";

fn backend_status_argv(backend: &std::path::Path) -> [&OsStr; 2] {
    [backend.as_os_str(), OsStr::new("status")]
}

fn backend_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("dcs-backend");
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    PathBuf::from(INSTALLED_BACKEND)
}

fn locale_is_pt_br(lc_all: Option<&str>, lc_messages: Option<&str>, lang: Option<&str>) -> bool {
    let selected = [lc_all, lc_messages, lang]
        .into_iter()
        .flatten()
        .find(|value| !value.is_empty())
        .unwrap_or("");
    let normalized = selected.to_ascii_lowercase();
    normalized == "pt_br" || normalized.starts_with("pt_br.") || normalized.starts_with("pt_br@")
}

fn pt_br() -> bool {
    let lc_all = std::env::var("LC_ALL").ok();
    let lc_messages = std::env::var("LC_MESSAGES").ok();
    let lang = std::env::var("LANG").ok();
    locale_is_pt_br(lc_all.as_deref(), lc_messages.as_deref(), lang.as_deref())
}
fn tr<'a>(pt: &'a str, en: &'a str) -> &'a str {
    if pt_br() {
        pt
    } else {
        en
    }
}

fn backend_status_async<F>(callback: F)
where
    F: FnOnce(String) + 'static,
{
    let backend = backend_path();
    let argv = backend_status_argv(&backend);
    let child = match gio::Subprocess::newv(
        &argv,
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE,
    ) {
        Ok(child) => child,
        Err(error) => {
            callback(format!("error: {} ({})", error, backend.display()));
            return;
        }
    };

    let completed_child = child.clone();
    child.communicate_utf8_async(None, None::<&gio::Cancellable>, move |result| {
        let state = match result {
            Ok((stdout, _stderr)) if completed_child.is_successful() => stdout
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "error: empty response from backend".to_string()),
            Ok((_, stderr)) => {
                let message = stderr
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| {
                        tr("backend retornou um erro", "backend returned an error").to_string()
                    });
                format!("error: {message}")
            }
            Err(error) => format!("error: {error}"),
        };
        callback(state);
    });
}

fn status_text(state: &str) -> (&'static str, &'static str, &'static str) {
    match state {
        "testing" => (
            tr("Debian Testing", "Debian Testing"),
            tr("Canal ativo", "Active channel"),
            "emblem-ok-symbolic",
        ),
        "sid" => (
            tr("Debian Sid", "Debian Sid"),
            tr("Canal ativo", "Active channel"),
            "emblem-ok-symbolic",
        ),
        "mixed" => (
            tr("Repositórios misturados", "Mixed repositories"),
            tr("Requer atenção", "Needs attention"),
            "dialog-warning-symbolic",
        ),
        "unknown" => (
            tr("Canal não identificado", "Unknown channel"),
            tr("Verifique as fontes APT", "Check APT sources"),
            "dialog-question-symbolic",
        ),
        "unsupported" => (
            tr("Fontes não suportadas", "Unsupported APT sources"),
            tr(
                "Resolva as fontes oficiais antes de trocar",
                "Resolve official sources before switching",
            ),
            "dialog-warning-symbolic",
        ),
        "not-debian" => (
            tr("Distribuição não suportada", "Unsupported distribution"),
            tr(
                "Este app é exclusivo para Debian",
                "This app supports Debian only",
            ),
            "dialog-error-symbolic",
        ),
        _ => (
            tr("Backend indisponível", "Backend unavailable"),
            tr(
                "Não foi possível consultar o sistema",
                "Could not query the system",
            ),
            "dialog-error-symbolic",
        ),
    }
}

fn detail_for_state(state: &str) -> String {
    match state {
        "testing" => tr("Os repositórios oficiais ativos estão configurados para Testing. Fontes de instalação em CD-ROM serão desativadas ao aplicar a troca.", "Active official repositories are configured for Testing. Installation CD-ROM sources will be disabled when switching.").to_string(),
        "sid" => tr("Os repositórios oficiais ativos estão configurados para Sid (unstable). Fontes de instalação em CD-ROM serão desativadas ao aplicar a troca.", "Active official repositories are configured for Sid (unstable). Installation CD-ROM sources will be disabled when switching.").to_string(),
        "mixed" => tr("Há fontes oficiais de Testing e Sid ativas simultaneamente. Escolha o canal desejado; todas as fontes oficiais compatíveis serão ajustadas.", "Official Testing and Sid sources are active at the same time. Choose the target channel; all supported official sources will be aligned.").to_string(),
        "unknown" => tr("Nenhuma fonte oficial ativa corresponde aos canais reconhecidos. Confira /etc/apt/sources.list e /etc/apt/sources.list.d/.", "No active official source matches a recognized channel. Check /etc/apt/sources.list and /etc/apt/sources.list.d/.").to_string(),
        "unsupported" => tr("Há fontes oficiais com suites não reconhecidas ou misturadas com URIs de terceiros. Por segurança, a troca foi bloqueada.", "Official sources use unrecognized suites or mix Debian and third-party URIs. Switching is blocked for safety.").to_string(),
        "not-debian" => tr("O aplicativo não fará alterações nesta distribuição.", "The application will not modify this distribution.").to_string(),
        _ if state.starts_with("error: ") => state.trim_start_matches("error: ").to_string(),
        _ => tr("Confira a instalação do backend dcs-backend.", "Check the dcs-backend installation.").to_string(),
    }
}

fn update_status(
    title: &gtk::Label,
    subtitle: &gtk::Label,
    marker: &gtk::Label,
    badge: &gtk::Label,
    state: &str,
) {
    let (name, summary, _) = status_text(state);
    title.set_text(name);
    subtitle.set_text(&format!("{summary} · {}", detail_for_state(state)));

    // Text-based indicator avoids missing/broken emblem icons in icon themes.
    marker.set_text(match state {
        "testing" | "sid" => "●",
        "mixed" | "unsupported" | "unknown" => "!",
        "not-debian" => "×",
        _ => "•",
    });
    badge.set_text(match state {
        "testing" | "sid" => tr("ATIVO", "ACTIVE"),
        "mixed" | "unsupported" | "unknown" => tr("ATENÇÃO", "ATTENTION"),
        "not-debian" => tr("NÃO SUPORTADO", "UNSUPPORTED"),
        _ => tr("INDISPONÍVEL", "UNAVAILABLE"),
    });

    for class in ["success", "warning", "error", "dim-label"] {
        marker.remove_css_class(class);
        badge.remove_css_class(class);
    }
    match state {
        "testing" | "sid" => {
            marker.add_css_class("success");
            badge.add_css_class("success");
        }
        "mixed" | "unsupported" | "unknown" => {
            marker.add_css_class("warning");
            badge.add_css_class("warning");
        }
        "not-debian" => {
            marker.add_css_class("error");
            badge.add_css_class("error");
        }
        _ => {
            marker.add_css_class("dim-label");
            badge.add_css_class("dim-label");
        }
    }
}

fn update_channel_buttons(testing: &gtk::Button, sid: &gtk::Button, state: &str) {
    // A mixed configuration is recoverable: both destinations are offered.
    // Unknown or unsupported configurations remain blocked.
    testing.set_sensitive(state == "sid" || state == "mixed");
    sid.set_sensitive(state == "testing" || state == "mixed");

    // These buttons use a custom `card` child layout. Combining `card` with
    // Adwaita's `suggested-action` can make the child label/icon inherit a
    // foreground color with insufficient contrast in light themes. Sensitivity
    // already identifies the available action, so keep the card styling neutral.
    testing.remove_css_class("suggested-action");
    sid.remove_css_class("suggested-action");
}

fn switch_channel(
    window: &adw::ApplicationWindow,
    target: &'static str,
    status_title: &gtk::Label,
    status_subtitle: &gtk::Label,
    status_marker: &gtk::Label,
    status_badge: &gtk::Label,
    action_detail: &gtk::Label,
    testing_button: &gtk::Button,
    sid_button: &gtk::Button,
) {
    let (target_name, warning) = if target == "sid" {
        (tr("Debian Sid", "Debian Sid"), tr(
            "Sid é a distribuição instável do Debian. Atualizações podem exigir intervenções manuais. Faça um snapshot ou backup antes de continuar.",
            "Sid is Debian's unstable distribution. Updates may require manual intervention. Create a snapshot or backup before continuing."
        ))
    } else {
        (tr("Debian Testing", "Debian Testing"), tr(
            "Testing recebe pacotes que estão em transição para a próxima versão estável. Voltar de Sid para Testing não rebaixa pacotes já instalados.",
            "Testing receives packages transitioning toward the next stable release. Switching back from Sid does not downgrade already installed packages."
        ))
    };

    let dialog = gtk::MessageDialog::builder()
        .transient_for(window)
        .modal(true)
        .message_type(gtk::MessageType::Warning)
        .buttons(gtk::ButtonsType::OkCancel)
        .text(tr(
            "Confirmar alteração dos repositórios?",
            "Change repository configuration?",
        ))
        .secondary_text(format!("{}\n\n{}", target_name, warning))
        .build();

    let title = status_title.clone();
    let subtitle = status_subtitle.clone();
    let marker = status_marker.clone();
    let badge = status_badge.clone();
    let detail = action_detail.clone();
    let testing_control = testing_button.clone();
    let sid_control = sid_button.clone();
    dialog.connect_response(move |dialog, response| {
        dialog.close();
        if response != gtk::ResponseType::Ok {
            return;
        }

        testing_control.set_sensitive(false);
        sid_control.set_sensitive(false);
        detail.set_text(tr(
            "Solicitando autorização e aplicando a alteração…",
            "Requesting authorization and applying the change…",
        ));

        let backend = backend_path();
        let argv = [
            OsStr::new("/usr/bin/pkexec"),
            backend.as_os_str(),
            OsStr::new("switch"),
            OsStr::new(target),
        ];
        let child = match gio::Subprocess::newv(
            &argv,
            gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE,
        ) {
            Ok(child) => child,
            Err(error) => {
                let title = title.clone();
                let subtitle = subtitle.clone();
                let marker = marker.clone();
                let badge = badge.clone();
                let detail = detail.clone();
                let testing_control = testing_control.clone();
                let sid_control = sid_control.clone();
                backend_status_async(move |state| {
                    update_status(&title, &subtitle, &marker, &badge, &state);
                    update_channel_buttons(&testing_control, &sid_control, &state);
                    detail.set_text(&format!(
                        "{}: {error}",
                        tr("Falha ao iniciar pkexec", "Could not start pkexec")
                    ));
                });
                return;
            }
        };

        let completed_child = child.clone();
        // Clone the widgets while still inside the Fn response handler. The
        // communicate callback is move-captured and must not consume values
        // owned by the reusable GTK response closure.
        let title_after_switch = title.clone();
        let subtitle_after_switch = subtitle.clone();
        let marker_after_switch = marker.clone();
        let badge_after_switch = badge.clone();
        let detail_after_switch = detail.clone();
        let testing_after_switch = testing_control.clone();
        let sid_after_switch = sid_control.clone();

        child.communicate_utf8_async(None, None::<&gio::Cancellable>, move |result| {
            let (success, message) = match result {
                Ok((_stdout, _stderr)) if completed_child.is_successful() => (true, String::new()),
                Ok((stdout, stderr)) => {
                    let stderr = stderr.map(|value| value.to_string()).unwrap_or_default();
                    let stdout = stdout.map(|value| value.to_string()).unwrap_or_default();
                    let message = if !stderr.trim().is_empty() {
                        stderr.trim().to_string()
                    } else if !stdout.trim().is_empty() {
                        stdout.trim().to_string()
                    } else {
                        tr("Operação cancelada ou recusada.", "Operation cancelled or denied.").to_string()
                    };
                    (false, message)
                }
                Err(error) => (false, error.to_string()),
            };

            backend_status_async(move |state| {
                update_status(
                    &title_after_switch,
                    &subtitle_after_switch,
                    &marker_after_switch,
                    &badge_after_switch,
                    &state,
                );
                update_channel_buttons(&testing_after_switch, &sid_after_switch, &state);
                if success {
                    detail_after_switch.set_text(tr(
                        "Canais alterados. Execute «sudo apt update» para atualizar os índices. Revise as alterações propostas antes de atualizar pacotes.",
                        "Channel changed. Run “sudo apt update” to refresh indexes. Review proposed changes before upgrading packages."
                    ));
                } else {
                    detail_after_switch.set_text(&format!(
                        "{}: {message}",
                        tr("Não foi possível alterar os canais", "Could not change channels")
                    ));
                }
            });
        });
    });
    dialog.present();
}

fn build_ui(app: &adw::Application) {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Debian Channel Switcher")
        .default_width(820)
        .default_height(760)
        .width_request(520)
        .build();

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);

    // Native application header: keep the application name visible in the window.
    let header = adw::HeaderBar::new();
    let header_title = gtk::Label::new(Some("Debian Channel Switcher"));
    header_title.add_css_class("heading");
    header.set_title_widget(Some(&header_title));
    root.append(&header);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.set_halign(gtk::Align::Fill);
    content.set_valign(gtk::Align::Start);
    content.set_hexpand(true);
    content.set_margin_top(26);
    content.set_margin_bottom(28);
    content.set_margin_start(32);
    content.set_margin_end(32);

    // Page heading
    let hero = gtk::Box::new(gtk::Orientation::Vertical, 5);
    let heading = gtk::Label::new(Some(tr("Canais do Debian", "Debian channels")));
    heading.set_xalign(0.0);
    heading.add_css_class("title-1");
    let intro = gtk::Label::new(Some(tr(
        "Escolha entre Testing e Sid e gerencie a origem das atualizações do sistema.",
        "Choose between Testing and Sid to manage your system's update source.",
    )));
    intro.set_xalign(0.0);
    intro.set_wrap(true);
    intro.add_css_class("dim-label");
    hero.append(&heading);
    hero.append(&intro);
    content.append(&hero);

    // Current channel card. A text marker avoids broken icon-theme emblems.
    let status_card = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    status_card.add_css_class("card");
    status_card.set_margin_top(14);
    status_card.set_margin_bottom(8);
    status_card.set_hexpand(true);

    let marker = gtk::Label::new(Some("●"));
    marker.add_css_class("title-1");
    marker.add_css_class("success");
    marker.set_valign(gtk::Align::Center);
    marker.set_margin_start(20);

    let status_text_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    status_text_box.set_hexpand(true);
    status_text_box.set_valign(gtk::Align::Center);
    status_text_box.set_margin_top(20);
    status_text_box.set_margin_bottom(20);

    let caption = gtk::Label::new(Some(tr("CANAL DETECTADO", "DETECTED CHANNEL")));
    caption.set_xalign(0.0);
    caption.add_css_class("caption");
    caption.add_css_class("dim-label");

    let status_title = gtk::Label::new(Some(tr("Consultando…", "Checking…")));
    status_title.set_xalign(0.0);
    status_title.set_wrap(true);
    status_title.add_css_class("title-2");

    let status_subtitle = gtk::Label::new(Some(""));
    status_subtitle.set_xalign(0.0);
    status_subtitle.set_wrap(true);
    status_subtitle.set_selectable(true);
    status_subtitle.add_css_class("dim-label");

    status_text_box.append(&caption);
    status_text_box.append(&status_title);
    status_text_box.append(&status_subtitle);

    let status_badge = gtk::Label::new(Some(tr("ATIVO", "ACTIVE")));
    status_badge.add_css_class("success");
    status_badge.add_css_class("pill");
    status_badge.add_css_class("caption");
    status_badge.set_valign(gtk::Align::Start);
    status_badge.set_margin_top(22);
    status_badge.set_margin_end(20);

    status_card.append(&marker);
    status_card.append(&status_text_box);
    status_card.append(&status_badge);
    content.append(&status_card);

    // Channel selection
    let actions_heading = gtk::Label::new(Some(tr("Mudar canal", "Change channel")));
    actions_heading.set_xalign(0.0);
    actions_heading.add_css_class("title-2");
    content.append(&actions_heading);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    actions.set_homogeneous(true);

    let testing_button = gtk::Button::new();
    testing_button.add_css_class("card");
    testing_button.set_hexpand(true);
    testing_button.set_height_request(76);
    let testing_content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    testing_content.set_halign(gtk::Align::Center);
    let testing_icon = gtk::Image::from_icon_name("software-update-available-symbolic");
    testing_icon.set_pixel_size(22);
    let testing_label = gtk::Label::new(Some(tr("Usar Testing", "Switch to Testing")));
    testing_label.add_css_class("heading");
    testing_content.append(&testing_icon);
    testing_content.append(&testing_label);
    testing_button.set_child(Some(&testing_content));

    let sid_button = gtk::Button::new();
    sid_button.add_css_class("card");
    sid_button.set_hexpand(true);
    sid_button.set_height_request(76);
    let sid_content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    sid_content.set_halign(gtk::Align::Center);
    let sid_icon = gtk::Image::from_icon_name("applications-system-symbolic");
    sid_icon.set_pixel_size(22);
    let sid_label = gtk::Label::new(Some(tr("Usar Sid", "Switch to Sid")));
    sid_label.add_css_class("heading");
    sid_content.append(&sid_icon);
    sid_content.append(&sid_label);
    sid_button.set_child(Some(&sid_content));

    // The primary action is the alternative to the currently detected channel.
    actions.append(&testing_button);
    actions.append(&sid_button);
    content.append(&actions);

    let action_detail = gtk::Label::new(Some(tr(
        "A troca exige autenticação administrativa. Esta operação altera apenas as fontes APT; não instala, remove nem rebaixa pacotes.",
        "Switching requires administrator authentication. This operation changes APT sources only; it does not install, remove, or downgrade packages."
    )));
    action_detail.set_xalign(0.0);
    action_detail.set_wrap(true);
    action_detail.add_css_class("dim-label");
    content.append(&action_detail);

    // Safety information
    let safety = gtk::Box::new(gtk::Orientation::Vertical, 10);
    safety.add_css_class("card");
    safety.set_spacing(8);
    safety.set_margin_top(16);
    safety.set_margin_bottom(16);
    safety.set_margin_start(16);
    safety.set_margin_end(16);

    let safety_header = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let safety_icon = gtk::Image::from_icon_name("security-high-symbolic");
    safety_icon.set_pixel_size(18);
    let safety_title =
        gtk::Label::new(Some(tr("Informações importantes", "Important information")));
    safety_title.set_xalign(0.0);
    safety_title.add_css_class("heading");
    safety_header.append(&safety_icon);
    safety_header.append(&safety_title);

    let safety_text = gtk::Label::new(Some(tr(
        "• Fontes de terceiros são preservadas.\n• A verificação de assinaturas APT continua ativa.\n• A troca não faz downgrade de pacotes.\n• Depois da troca, execute: sudo apt update.",
        "• Third-party sources are preserved.\n• APT signature verification remains enabled.\n• Switching does not downgrade packages.\n• After switching, run: sudo apt update."
    )));
    safety_text.set_xalign(0.0);
    safety_text.set_wrap(true);
    safety_text.add_css_class("dim-label");
    safety.append(&safety_header);
    safety.append(&safety_text);
    content.append(&safety);

    // Footer
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    footer.add_css_class("toolbar");
    let refresh = gtk::Button::with_label(tr("Atualizar estado", "Refresh status"));
    refresh.set_icon_name("view-refresh-symbolic");
    refresh.add_css_class("flat");
    let credit = gtk::Label::new(Some(tr("Feito por Rigo", "Made by Rigo")));
    credit.add_css_class("dim-label");
    let version = gtk::Label::new(Some(&format!("v{VERSION}")));
    version.add_css_class("dim-label");
    version.set_hexpand(true);
    version.set_xalign(1.0);
    footer.append(&refresh);
    footer.append(&credit);
    footer.append(&version);
    content.append(&footer);

    status_title.set_text(tr("Consultando…", "Checking…"));
    status_subtitle.set_text(tr("Lendo as fontes APT…", "Reading APT sources…"));
    testing_button.set_sensitive(false);
    sid_button.set_sensitive(false);
    refresh.set_sensitive(false);

    let initial_title = status_title.clone();
    let initial_subtitle = status_subtitle.clone();
    let initial_marker = marker.clone();
    let initial_badge = status_badge.clone();
    let initial_testing = testing_button.clone();
    let initial_sid = sid_button.clone();
    let initial_refresh = refresh.clone();
    backend_status_async(move |state| {
        update_status(
            &initial_title,
            &initial_subtitle,
            &initial_marker,
            &initial_badge,
            &state,
        );
        update_channel_buttons(&initial_testing, &initial_sid, &state);
        initial_refresh.set_sensitive(true);
    });

    let t_title = status_title.clone();
    let t_subtitle = status_subtitle.clone();
    let t_marker = marker.clone();
    let t_badge = status_badge.clone();
    let t_detail = action_detail.clone();
    let t_window = window.clone();
    let t_testing = testing_button.clone();
    let t_sid = sid_button.clone();
    testing_button.connect_clicked(move |_| {
        switch_channel(
            &t_window,
            "testing",
            &t_title,
            &t_subtitle,
            &t_marker,
            &t_badge,
            &t_detail,
            &t_testing,
            &t_sid,
        )
    });

    let s_title = status_title.clone();
    let s_subtitle = status_subtitle.clone();
    let s_marker = marker.clone();
    let s_badge = status_badge.clone();
    let s_detail = action_detail.clone();
    let s_window = window.clone();
    let s_testing = testing_button.clone();
    let s_sid = sid_button.clone();
    sid_button.connect_clicked(move |_| {
        switch_channel(
            &s_window,
            "sid",
            &s_title,
            &s_subtitle,
            &s_marker,
            &s_badge,
            &s_detail,
            &s_testing,
            &s_sid,
        )
    });

    let r_title = status_title.clone();
    let r_subtitle = status_subtitle.clone();
    let r_marker = marker.clone();
    let r_badge = status_badge.clone();
    let r_testing = testing_button.clone();
    let r_sid = sid_button.clone();
    refresh.connect_clicked(move |button| {
        button.set_sensitive(false);
        r_testing.set_sensitive(false);
        r_sid.set_sensitive(false);

        let title = r_title.clone();
        let subtitle = r_subtitle.clone();
        let marker = r_marker.clone();
        let badge = r_badge.clone();
        let testing = r_testing.clone();
        let sid = r_sid.clone();
        let refresh_button = button.clone();
        backend_status_async(move |current| {
            update_status(&title, &subtitle, &marker, &badge, &current);
            update_channel_buttons(&testing, &sid, &current);
            refresh_button.set_sensitive(true);
        });
    });

    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .vexpand(true)
        .child(&content)
        .build();
    root.append(&scroll);
    window.set_content(Some(&root));
    window.present();
}
fn main() {
    let app = adw::Application::builder()
        .application_id("org.rigobr.DebianChannelSwitcher")
        .build();
    app.connect_activate(build_ui);
    app.run();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_status_argv_includes_status_subcommand() {
        let backend = PathBuf::from("/usr/lib/debian-channel-switcher/dcs-backend");
        let argv = backend_status_argv(&backend);

        assert_eq!(argv[0], backend.as_os_str());
        assert_eq!(argv[1], OsStr::new("status"));
    }

    #[test]
    fn locale_selection_respects_lc_all_precedence() {
        assert!(!locale_is_pt_br(
            Some("en_US.UTF-8"),
            Some("pt_BR.UTF-8"),
            Some("pt_BR.UTF-8")
        ));
        assert!(locale_is_pt_br(
            None,
            Some("pt_BR.UTF-8"),
            Some("en_US.UTF-8")
        ));
        assert!(locale_is_pt_br(None, None, Some("pt_BR.UTF-8")));
        assert!(!locale_is_pt_br(None, None, Some("pt_BRrazil.UTF-8")));
    }
}
