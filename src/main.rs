use adw::prelude::*;
use std::cell::RefCell;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::rc::Rc;

const VERSION: &str = "27.6.0";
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

fn backend_mirror_test_async<F>(callback: F)
where
    F: FnOnce(Result<String, String>) + 'static,
{
    let backend = backend_path();
    let argv = [backend.as_os_str(), OsStr::new("mirror-test")];
    let child = match gio::Subprocess::newv(
        &argv,
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE,
    ) {
        Ok(child) => child,
        Err(error) => {
            callback(Err(format!("Could not start mirror discovery: {error}")));
            return;
        }
    };

    let completed_child = child.clone();
    child.communicate_utf8_async(None, None::<&gio::Cancellable>, move |result| {
        let outcome = match result {
            Ok((stdout, _stderr)) if completed_child.is_successful() => stdout
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "Mirror discovery returned no results.".to_string()),
            Ok((stdout, stderr)) => {
                let message = stderr
                    .or(stdout)
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "Mirror discovery failed.".to_string());
                Err(message)
            }
            Err(error) => Err(error.to_string()),
        };
        callback(outcome);
    });
}

fn parse_best_mirror(output: &str) -> Result<(String, f64, f64, Vec<String>, bool), String> {
    let current_line = output
        .lines()
        .find(|line| line.starts_with("CURRENT\t") || *line == "CURRENT")
        .ok_or_else(|| "The backend did not report the currently configured mirror.".to_string())?;
    let current = current_line
        .split('\t')
        .skip(1)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    let already_best = output
        .lines()
        .find_map(|line| line.strip_prefix("SAME\t"))
        .map(|value| value == "true")
        .ok_or_else(|| {
            "The backend did not report whether the current mirror is already best.".to_string()
        })?;

    let first = output
        .lines()
        .find(|line| {
            !line.trim().is_empty()
                && !line.starts_with("CURRENT\t")
                && *line != "CURRENT"
                && !line.starts_with("SAME\t")
        })
        .ok_or_else(|| "No Debian mirror passed the tests.".to_string())?;
    let mut fields = first.split('\t');
    let url = fields
        .next()
        .filter(|value| value.starts_with("http://") || value.starts_with("https://"))
        .ok_or_else(|| "The mirror result has an invalid URL.".to_string())?
        .to_string();
    let speed = fields
        .next()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| "The mirror result has an invalid speed.".to_string())?;
    let latency = fields
        .next()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .ok_or_else(|| "The mirror result has invalid latency.".to_string())?;
    Ok((url, speed, latency, current, already_best))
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
    for (button, channel) in [(testing, "testing"), (sid, "sid")] {
        button.set_label(if state == channel {
            tr("Em uso", "In use")
        } else {
            tr("Usar", "Use")
        });
    }
    testing.set_sensitive(state == "sid" || state == "mixed");
    sid.set_sensitive(state == "testing" || state == "mixed");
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
        .default_width(720)
        .default_height(760)
        .width_request(360)
        .height_request(400)
        .build();

    let header = adw::HeaderBar::new();
    let refresh = gtk::Button::from_icon_name("view-refresh-symbolic");
    refresh.set_tooltip_text(Some(tr(
        "Atualizar estado dos repositórios",
        "Refresh repository status",
    )));
    header.pack_start(&refresh);
    let about = gtk::Button::from_icon_name("help-about-symbolic");
    about.set_tooltip_text(Some(tr("Sobre", "About")));
    let about_parent = window.clone();
    about.connect_clicked(move |_| {
        adw::AboutDialog::builder()
            .application_name("Debian Channel Switcher")
            .application_icon("debian-channel-switcher")
            .developer_name("Rigo")
            .version(VERSION)
            .website("https://github.com/rigo-br/debian-channel-switcher")
            .license_type(gtk::License::Gpl30)
            .build()
            .present(Some(&about_parent));
    });
    header.pack_end(&about);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 24);
    content.set_margin_top(24);
    content.set_margin_bottom(24);
    content.set_margin_start(12);
    content.set_margin_end(12);

    // Current channel, shown as the focal point of the page.
    let hero = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let marker = gtk::Label::new(Some("●"));
    marker.add_css_class("title-1");
    marker.add_css_class("dim-label");
    let status_title = gtk::Label::new(Some(tr("Consultando…", "Checking…")));
    status_title.add_css_class("title-1");
    status_title.set_wrap(true);
    status_title.set_justify(gtk::Justification::Center);
    let status_badge = gtk::Label::new(Some(tr("VERIFICANDO", "CHECKING")));
    status_badge.add_css_class("caption-heading");
    status_badge.add_css_class("dim-label");
    let status_subtitle = gtk::Label::new(Some(tr("Lendo as fontes APT…", "Reading APT sources…")));
    status_subtitle.set_wrap(true);
    status_subtitle.set_justify(gtk::Justification::Center);
    status_subtitle.set_selectable(true);
    status_subtitle.set_focusable(false);
    status_subtitle.set_max_width_chars(60);
    status_subtitle.add_css_class("dim-label");
    hero.append(&marker);
    hero.append(&status_title);
    hero.append(&status_badge);
    hero.append(&status_subtitle);
    content.append(&hero);

    // Channel selection.
    let channels = adw::PreferencesGroup::new();
    channels.set_title(tr("Canal de atualização", "Update channel"));
    let channel_row = |title: &str, subtitle: &str| {
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(subtitle)
            .build();
        let button = gtk::Button::with_label(tr("Usar", "Use"));
        button.set_valign(gtk::Align::Center);
        button.set_width_request(92);
        row.add_suffix(&button);
        row.set_activatable_widget(Some(&button));
        channels.add(&row);
        button
    };
    let testing_button = channel_row(
        "Testing",
        tr(
            "Próxima versão estável do Debian",
            "Future stable Debian release",
        ),
    );
    let sid_button = channel_row(
        "Sid (unstable)",
        tr(
            "Ramo de desenvolvimento contínuo",
            "Continuously changing development branch",
        ),
    );
    let action_detail = gtk::Label::new(Some(tr(
        "A troca pede senha de administrador e altera só as fontes APT. Não instala, remove nem rebaixa pacotes.",
        "Switching asks for administrator authentication and changes APT sources only. No packages are installed, removed or downgraded.",
    )));
    action_detail.set_xalign(0.0);
    action_detail.set_wrap(true);
    action_detail.set_margin_top(10);
    action_detail.add_css_class("caption");
    action_detail.add_css_class("dim-label");
    channels.add(&action_detail);
    content.append(&channels);

    // Mirror discovery.
    let mirrors = adw::PreferencesGroup::new();
    mirrors.set_title(tr("Mirror Debian", "Debian mirror"));
    mirrors.set_description(Some(tr(
        "Testa servidores oficiais e verifica as assinaturas Debian.",
        "Tests official servers and verifies Debian signatures.",
    )));
    let mirror_card = gtk::Box::new(gtk::Orientation::Vertical, 0);
    mirror_card.add_css_class("card");
    let mirror_content = gtk::Box::new(gtk::Orientation::Vertical, 14);
    mirror_content.set_margin_top(16);
    mirror_content.set_margin_bottom(16);
    mirror_content.set_margin_start(16);
    mirror_content.set_margin_end(16);
    let mirror_status =
        gtk::Label::new(Some(tr("Nenhum teste executado.", "No test has run yet.")));
    mirror_status.set_xalign(0.0);
    mirror_status.set_wrap(true);
    mirror_status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    mirror_status.set_selectable(true);
    let mirror_controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    mirror_controls.set_halign(gtk::Align::End);
    let spinner = gtk::Spinner::new();
    let mirror_search = gtk::Button::with_label(tr("Procurar melhor mirror", "Find best mirror"));
    let mirror_apply = gtk::Button::with_label(tr("Aplicar mirror", "Apply mirror"));
    mirror_apply.add_css_class("suggested-action");
    mirror_apply.set_sensitive(false);
    // The search button is disabled only while a test or change is running.
    let busy = spinner.clone();
    mirror_search.connect_sensitive_notify(move |button| busy.set_spinning(!button.is_sensitive()));
    mirror_controls.append(&spinner);
    mirror_controls.append(&mirror_search);
    mirror_controls.append(&mirror_apply);
    mirror_content.append(&mirror_status);
    mirror_content.append(&mirror_controls);
    mirror_card.append(&mirror_content);
    mirrors.add(&mirror_card);
    content.append(&mirrors);

    let best_mirror: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let search_status = mirror_status.clone();
    let search_apply = mirror_apply.clone();
    let search_button = mirror_search.clone();
    let search_best = Rc::clone(&best_mirror);
    mirror_search.connect_clicked(move |button| {
        button.set_sensitive(false);
        search_apply.set_sensitive(false);
        search_best.borrow_mut().take();
        search_status.set_text(tr(
            "Testando mirrors oficiais e verificando assinaturas Debian…",
            "Testing official mirrors and verifying Debian signatures…",
        ));

        let status_after_test = search_status.clone();
        let apply_after_test = search_apply.clone();
        let button_after_test = search_button.clone();
        let best_after_test = Rc::clone(&search_best);
        backend_mirror_test_async(move |result| {
            button_after_test.set_sensitive(true);
            match result.and_then(|output| parse_best_mirror(&output)) {
                Ok((url, speed, latency, current, already_best)) => {
                    if current.is_empty() {
                        best_after_test.borrow_mut().take();
                        status_after_test.set_text(&format!(
                            "{}\n{}: {}",
                            tr(
                                "Não foi possível identificar uma fonte oficial atual nas configurações APT. A aplicação foi desabilitada por segurança.",
                                "Could not identify a current official archive source in APT configuration. Apply has been disabled for safety."
                            ),
                            tr("Melhor mirror medido", "Best measured mirror"),
                            url
                        ));
                        apply_after_test.set_sensitive(false);
                    } else if already_best {
                        best_after_test.borrow_mut().take();
                        status_after_test.set_text(&format!(
                            "{}: {}\n{} · {:.2} MiB/s · {:.0} ms",
                            tr(
                                "Você já está usando este mirror",
                                "You are already using this mirror"
                            ),
                            current.join(", "),
                            tr("Melhor resultado medido", "Best measured result"),
                            speed,
                            latency
                        ));
                        apply_after_test.set_sensitive(false);
                    } else {
                        *best_after_test.borrow_mut() = Some(url.clone());
                        status_after_test.set_text(&format!(
                            "{}: {}\n{}: {} · {:.2} MiB/s · {:.0} ms",
                            tr("Mirror atual", "Current mirror"),
                            current.join(", "),
                            tr("Melhor mirror verificado", "Best verified mirror"),
                            url,
                            speed,
                            latency
                        ));
                        apply_after_test.set_sensitive(true);
                    }
                }
                Err(error) => {
                    status_after_test.set_text(&format!(
                        "{}: {error}",
                        tr(
                            "Não foi possível encontrar um mirror",
                            "Could not find a mirror"
                        )
                    ));
                    apply_after_test.set_sensitive(false);
                }
            }
        });
    });

    let apply_window = window.clone();
    let apply_status = mirror_status.clone();
    let apply_best = Rc::clone(&best_mirror);
    let apply_search = mirror_search.clone();
    mirror_apply.connect_clicked(move |button| {
        let Some(mirror) = apply_best.borrow().clone() else {
            return;
        };
        let dialog = gtk::MessageDialog::builder()
            .transient_for(&apply_window)
            .modal(true)
            .message_type(gtk::MessageType::Warning)
            .buttons(gtk::ButtonsType::OkCancel)
            .text(tr("Aplicar o melhor mirror encontrado?", "Apply the best mirror found?"))
            .secondary_text(format!(
                "{}\n\n{}",
                mirror,
                tr(
                    "Somente URIs oficiais do arquivo Debian serão alteradas. Repositórios de segurança e de terceiros serão preservados. Depois da alteração, execute sudo apt update.",
                    "Only official Debian archive URIs will be changed. Security and third-party repositories will be preserved. After the change, run sudo apt update."
                )
            ))
            .build();

        let button_after_confirm = button.clone();
        let status_after_confirm = apply_status.clone();
        let search_after_confirm = apply_search.clone();
        let mirror_for_command = mirror.clone();
        dialog.connect_response(move |dialog, response| {
            dialog.close();
            if response != gtk::ResponseType::Ok {
                return;
            }
            button_after_confirm.set_sensitive(false);
            search_after_confirm.set_sensitive(false);
            status_after_confirm.set_text(tr(
                "Solicitando autorização e aplicando o mirror…",
                "Requesting authorization and applying the mirror…",
            ));

            let backend = backend_path();
            let argv = [
                OsStr::new("/usr/bin/pkexec"),
                backend.as_os_str(),
                OsStr::new("set-mirror"),
                OsStr::new(&mirror_for_command),
            ];
            let child = match gio::Subprocess::newv(
                &argv,
                gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE,
            ) {
                Ok(child) => child,
                Err(error) => {
                    button_after_confirm.set_sensitive(true);
                    search_after_confirm.set_sensitive(true);
                    status_after_confirm.set_text(&format!(
                        "{}: {error}",
                        tr("Falha ao iniciar pkexec", "Could not start pkexec")
                    ));
                    return;
                }
            };

            let completed_child = child.clone();
            let status_for_result = status_after_confirm.clone();
            let button_for_result = button_after_confirm.clone();
            let search_for_result = search_after_confirm.clone();
            let mirror_for_result = mirror_for_command.clone();
            child.communicate_utf8_async(None, None::<&gio::Cancellable>, move |result| {
                match result {
                    Ok((stdout, stderr)) if completed_child.is_successful() => {
                        let message = stdout
                            .or(stderr)
                            .unwrap_or_default()
                            .trim()
                            .to_string();
                        let already_configured = message.contains("already configured");
                        let detail = if already_configured {
                            tr(
                                "Este mirror já está configurado. Nenhum arquivo foi alterado.",
                                "This mirror is already configured. No files were changed.",
                            )
                        } else {
                            tr(
                                "Execute sudo apt update e atualize o estado do aplicativo.",
                                "Run sudo apt update and refresh the application status.",
                            )
                        };
                        status_for_result.set_text(&format!(
                            "{}: {}. {}",
                            if already_configured {
                                tr("Mirror já configurado", "Mirror already configured")
                            } else {
                                tr("Mirror aplicado", "Mirror applied")
                            },
                            mirror_for_result,
                            detail
                        ));
                        if !message.is_empty() {
                            status_for_result.set_tooltip_text(Some(&message));
                        }
                        button_for_result.set_sensitive(false);
                    }
                    Ok((stdout, stderr)) => {
                        let message = stderr
                            .or(stdout)
                            .map(|value| value.trim().to_string())
                            .filter(|value| !value.is_empty())
                            .unwrap_or_else(|| {
                                tr(
                                    "Operação cancelada ou recusada.",
                                    "Operation cancelled or denied.",
                                )
                                .to_string()
                            });
                        let message = if message.contains("apt update' first") {
                            tr(
                                "Execute sudo apt update primeiro e tente novamente. O mirror atual ainda não foi verificado localmente.",
                                "Run sudo apt update first, then try again. The current mirror has not been verified locally yet.",
                            )
                            .to_string()
                        } else {
                            message
                        };
                        status_for_result.set_text(&format!(
                            "{}: {message}",
                            tr("Não foi possível aplicar o mirror", "Could not apply the mirror")
                        ));
                        button_for_result.set_sensitive(true);
                    }
                    Err(error) => {
                        status_for_result.set_text(&format!(
                            "{}: {error}",
                            tr("Falha ao aplicar o mirror", "Failed to apply the mirror")
                        ));
                        button_for_result.set_sensitive(true);
                    }
                }
                search_for_result.set_sensitive(true);
            });
        });
        dialog.present();
    });

    let safety = adw::PreferencesGroup::new();
    let safeguards = adw::ExpanderRow::builder()
        .title(tr("Proteções", "Safety safeguards"))
        .build();
    safeguards.add_prefix(&gtk::Image::from_icon_name("security-high-symbolic"));
    for text in [
        tr(
            "Repositórios de terceiros são preservados",
            "Third-party repositories are preserved",
        ),
        tr(
            "Assinaturas APT continuam verificadas",
            "APT signatures remain verified",
        ),
        tr(
            "Um backup é criado antes de cada alteração",
            "A backup is created before every change",
        ),
        tr(
            "Depois de alterar, execute sudo apt update",
            "After a change, run sudo apt update",
        ),
    ] {
        safeguards.add_row(&adw::ActionRow::builder().title(text).build());
    }
    safety.add(&safeguards);
    content.append(&safety);

    let footer = gtk::Label::new(Some(&format!(
        "{} · v{VERSION}",
        tr("Feito por Rigo", "Made by Rigo")
    )));
    footer.add_css_class("caption");
    footer.add_css_class("dim-label");
    content.append(&footer);

    // Initial status check.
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

    // Channel switching actions.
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

    // Refresh action is in the header bar to keep the footer uncluttered.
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

    let clamp = adw::Clamp::builder()
        .maximum_size(600)
        .child(&content)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&clamp)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&scroll));
    window.set_content(Some(&toolbar));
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
    fn parse_best_mirror_reports_current_mirror_and_noop_state() {
        let output = concat!(
            "CURRENT\thttp://ftp.br.debian.org/debian/\n",
            "SAME\ttrue\n",
            "http://ftp.br.debian.org/debian\t12.500\t18.0\t1048576\n",
        );
        let parsed = parse_best_mirror(output).unwrap();
        assert_eq!(parsed.0, "http://ftp.br.debian.org/debian");
        assert_eq!(parsed.1, 12.5);
        assert_eq!(parsed.2, 18.0);
        assert_eq!(
            parsed.3,
            vec!["http://ftp.br.debian.org/debian/".to_string()]
        );
        assert!(parsed.4);
    }

    #[test]
    fn parse_best_mirror_rejects_missing_current_mirror_metadata() {
        let output = "http://ftp.br.debian.org/debian\t12.500\t18.0\t1048576\n";
        assert!(parse_best_mirror(output).is_err());
    }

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
