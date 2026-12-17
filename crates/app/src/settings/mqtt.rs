use gpui_kit::component::input::{Input, InputContentType, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use integrations::mqtt::{MqttSettings, MqttTopics};
use integrations::status::PublisherStatus;

use super::rows::{ROW_INSET, caption, control_row, stacked_field, toggle_row};
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::theme;

const FIELD_WIDTH: f32 = 120.;
const PLAIN_PORT: u16 = 1883;
const TLS_PORT: u16 = 8883;

/// The port field only accepts what a socket can bind: 1 to 65535.
fn parse_port(text: &str) -> Option<u16> {
    text.trim().parse::<u16>().ok().filter(|port| *port > 0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum MqttField {
    Host,
    Port,
    Username,
    Password,
    TopicPrefix,
}

/// The MQTT server, Home Assistant discovery and the live connection state.
pub struct MqttView {
    app: Entity<AppState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    topic_prefix: Entity<InputState>,
    port_invalid: bool,
    prefix_invalid: bool,
    /// Fields the user typed in since their last commit. The dialog can outlive an
    /// organization switch, so a field this view never touched must not resubmit a
    /// value that another view has saved since.
    edited: std::collections::HashSet<MqttField>,
    _subscriptions: [Subscription; 6],
}

impl MqttView {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = app.read(cx).mqtt_settings();
        let host = text_input(window, cx, &settings.host, "broker.example");
        let port = text_input(window, cx, &settings.port.to_string(), "");
        let username = text_input(window, cx, &settings.username, "");
        let password = cx.new(|cx| InputState::new(window, cx));
        password.update(cx, |input, cx| {
            input.toggle_masked(window, cx);
            input.set_value(settings.password.clone(), window, cx);
        });
        let topic_prefix = text_input(window, cx, &settings.topic_prefix, "rusty-teams");
        let subscriptions = [
            // The connection line and the status dot come from the app state, so the
            // page has to repaint when the bridge connects, drops or reports an error.
            cx.observe(&app, |_, _, cx| cx.notify()),
            cx.subscribe_in(&host, window, |view, input, event, window, cx| {
                view.commit(MqttField::Host, input, event, window, cx)
            }),
            cx.subscribe_in(&port, window, |view, input, event, window, cx| {
                view.commit(MqttField::Port, input, event, window, cx)
            }),
            cx.subscribe_in(&username, window, |view, input, event, window, cx| {
                view.commit(MqttField::Username, input, event, window, cx)
            }),
            cx.subscribe_in(&password, window, |view, input, event, window, cx| {
                view.commit(MqttField::Password, input, event, window, cx)
            }),
            cx.subscribe_in(&topic_prefix, window, |view, input, event, window, cx| {
                view.commit(MqttField::TopicPrefix, input, event, window, cx)
            }),
        ];
        MqttView {
            app,
            host,
            port,
            username,
            password,
            topic_prefix,
            port_invalid: false,
            prefix_invalid: false,
            edited: std::collections::HashSet::new(),
            _subscriptions: subscriptions,
        }
    }

    fn commit(
        &mut self,
        field: MqttField,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::Change) {
            self.edited.insert(field);
            return;
        }
        if !matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
            return;
        }
        // A field that was only focused still holds the value it was created with, and
        // another view may have saved a newer one since; only an edit commits. The
        // password is special: its intent is explicit even when the field looks empty.
        if !self.edited.remove(&field) {
            return;
        }
        let password_edited = field == MqttField::Password;
        let typed = input.read(cx).value().to_string();
        let current = self.app.read(cx).mqtt_settings();
        let mut settings = current.clone();
        match field {
            MqttField::Host => {
                // A host pasted as `mqtts://` must not end up on a plaintext connection
                // with the credentials in the clear: the scheme turns TLS on and moves
                // the usual port, exactly as the switch does.
                let secure = integrations::mqtt::secure_scheme(&typed);
                settings.host = integrations::mqtt::normalize_host(&typed);
                if secure {
                    settings.use_tls = true;
                    if settings.port == PLAIN_PORT {
                        settings.port = TLS_PORT;
                    }
                    let port = self.port.clone();
                    self.remember(&port, &settings.port.to_string(), window, cx);
                }
                self.remember(input, &settings.host, window, cx);
            }
            MqttField::Port => {
                let Some(port) = parse_port(&typed) else {
                    self.port_invalid = true;
                    cx.notify();
                    return;
                };
                self.port_invalid = false;
                settings.port = port;
                self.remember(input, &port.to_string(), window, cx);
            }
            MqttField::Username => {
                settings.username = typed.trim().to_owned();
                self.remember(input, &settings.username, window, cx);
            }
            MqttField::Password => settings.password = typed,
            MqttField::TopicPrefix => {
                settings.topic_prefix = typed.trim().trim_matches('/').to_owned();
                if !settings.has_valid_topic_prefix() {
                    self.prefix_invalid = true;
                    cx.notify();
                    return;
                }
                self.prefix_invalid = false;
                self.remember(input, &settings.topic_prefix, window, cx);
            }
        }
        // Clicking through the page must not write the store and restart the connection
        // for a value that did not change.
        if settings == current && !password_edited {
            return;
        }
        self.app.update(cx, |state, cx| {
            state.save_mqtt_settings(settings, password_edited, cx)
        });
        cx.notify();
    }

    fn remember(
        &self,
        input: &Entity<InputState>,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        input.update(cx, |input, cx| input.set_value(value, window, cx));
    }

    fn set(&mut self, settings: MqttSettings, cx: &mut Context<Self>) {
        self.app.update(cx, |state, cx| {
            state.save_mqtt_settings(settings, false, cx)
        });
        cx.notify();
    }

    fn status_detail(settings: &MqttSettings, status: &PublisherStatus) -> String {
        // A refusal (a switch topic the broker rejected) keeps the connection, and a
        // settings write that failed keeps the old document; both must stay visible, so
        // the error wins over every state line, including the off one.
        if let Some(error) = &status.last_error {
            return tr_with("settings.mqtt.last_error", &[("error", error.as_str())]);
        }
        if !settings.enabled {
            return tr("settings.mqtt.off");
        }
        if !settings.has_server() {
            return tr("settings.mqtt.no_server");
        }
        if status.connected {
            return tr_with(
                "settings.mqtt.connected",
                &[
                    ("host", settings.host.trim()),
                    ("port", &settings.port.to_string()),
                ],
            );
        }
        tr("settings.mqtt.connecting")
    }
}

/// Saves the field that still has focus before the dialog releases this view. Escape
/// closes the dialog without a blur, and by the time the blur arrives the released view
/// cannot be upgraded any more; without this, the typed value would be lost.
pub fn commit_pending(view: &mut MqttView, window: &mut Window, cx: &mut Context<MqttView>) {
    let fields = [
        (MqttField::Host, view.host.clone()),
        (MqttField::Port, view.port.clone()),
        (MqttField::Username, view.username.clone()),
        (MqttField::Password, view.password.clone()),
        (MqttField::TopicPrefix, view.topic_prefix.clone()),
    ];
    for (field, input) in fields {
        // Only a field edited in this view: a dialog that outlived an organization
        // switch must not resubmit a value another view has saved since.
        if !view.edited.contains(&field) {
            continue;
        }
        view.commit(field, &input, &InputEvent::Blur, window, cx);
    }
}

fn text_input(
    window: &mut Window,
    cx: &mut Context<MqttView>,
    value: &str,
    placeholder: &str,
) -> Entity<InputState> {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    input.update(cx, |input, cx| input.set_value(value, window, cx));
    input
}

fn topic_rows(topics: &MqttTopics, cx: &Context<MqttView>) -> impl IntoElement {
    let mono_font = cx.theme().mono_font_family.clone();
    let row = |topic: &str| {
        div()
            .max_w(px(360.))
            .text_size(px(11.))
            .font_family(mono_font.clone())
            .text_color(theme::text_faint())
            .child(topic.to_owned())
    };
    v_flex()
        .gap(px(2.))
        .child(row(&topics.state))
        .child(row(&topics.camera_set))
        .child(row(&topics.microphone_set))
        .child(row(&topics.raise_hand_set))
}

impl Render for MqttView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.app.read(cx);
        let settings = state.mqtt_settings();
        let status = state.mqtt_status();
        let account = state.account.name().map(str::to_owned);
        let topics = settings.topics(account.as_deref());
        let enabled = settings.enabled;
        let home_assistant = settings.home_assistant;
        let use_tls = settings.use_tls;
        let detail = Self::status_detail(&settings, &status);
        let toggle_detail = if enabled {
            tr("settings.mqtt.enabled_detail")
        } else {
            tr("settings.mqtt.off")
        };
        let status_color = if !settings.is_live() {
            theme::text_muted()
        } else if status.connected {
            theme::green()
        } else if status.last_error.is_some() {
            theme::red_soft()
        } else {
            theme::amber()
        };

        v_flex()
            .w_full()
            .child(caption(tr("settings.caption.server")))
            .child(
                toggle_row(
                    "mqtt-enabled",
                    tr("settings.mqtt.enabled"),
                    toggle_detail,
                    status_color,
                    enabled,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mut settings = this.app.read(cx).mqtt_settings();
                    settings.enabled = !enabled;
                    this.set(settings, cx);
                })),
            )
            .child(stacked_field(
                tr("settings.mqtt.host"),
                tr("settings.mqtt.host_detail"),
                Input::new(&self.host),
            ))
            .child(stacked_field(
                tr("settings.mqtt.port"),
                tr("settings.mqtt.port_detail"),
                div().w(px(FIELD_WIDTH)).child(Input::new(&self.port)),
            ))
            .when(self.port_invalid, |form| {
                form.child(
                    div()
                        .px(px(ROW_INSET))
                        .pb(px(4.))
                        .text_size(px(12.))
                        .text_color(theme::red_soft())
                        .child(tr("settings.mqtt.port_invalid")),
                )
            })
            .child(
                toggle_row(
                    "mqtt-tls",
                    tr("settings.mqtt.tls"),
                    tr("settings.mqtt.tls_detail"),
                    theme::text_muted(),
                    use_tls,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    let mut settings = this.app.read(cx).mqtt_settings();
                    settings.use_tls = !use_tls;
                    // The usual plain port and the usual TLS port are a pair; leaving
                    // 1883 selected under TLS only produces a failed handshake.
                    if settings.use_tls && settings.port == PLAIN_PORT {
                        settings.port = TLS_PORT;
                    } else if !settings.use_tls && settings.port == TLS_PORT {
                        settings.port = PLAIN_PORT;
                    }
                    let port = this.port.clone();
                    this.remember(&port, &settings.port.to_string(), window, cx);
                    this.set(settings, cx);
                })),
            )
            .child(stacked_field(
                tr("settings.mqtt.username"),
                tr("settings.mqtt.username_detail"),
                Input::new(&self.username),
            ))
            .child(stacked_field(
                tr("settings.mqtt.password"),
                tr("settings.mqtt.password_detail"),
                Input::new(&self.password)
                    .content_type(InputContentType::Password)
                    .mask_toggle(),
            ))
            .child(stacked_field(
                tr("settings.mqtt.topic_prefix"),
                tr("settings.mqtt.topic_prefix_detail"),
                Input::new(&self.topic_prefix),
            ))
            .when(self.prefix_invalid, |form| {
                form.child(
                    div()
                        .px(px(ROW_INSET))
                        .pb(px(4.))
                        .text_size(px(12.))
                        .text_color(theme::red_soft())
                        .child(tr("settings.mqtt.topic_prefix_invalid")),
                )
            })
            .child(caption(tr("settings.caption.home_assistant")))
            .child(
                toggle_row(
                    "mqtt-home-assistant",
                    tr("settings.mqtt.home_assistant"),
                    tr("settings.mqtt.home_assistant_detail"),
                    theme::text_muted(),
                    home_assistant,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mut settings = this.app.read(cx).mqtt_settings();
                    settings.home_assistant = !home_assistant;
                    this.set(settings, cx);
                })),
            )
            .child(caption(tr("settings.caption.status")))
            .child(control_row(
                tr("settings.mqtt.connection"),
                "",
                h_flex()
                    .gap(px(6.))
                    .items_center()
                    .child(div().size(px(8.)).rounded_full().bg(status_color))
                    .child(
                        div()
                            .max_w(px(360.))
                            .truncate()
                            .text_size(px(12.))
                            .text_color(theme::text_muted())
                            .child(detail),
                    ),
            ))
            .child(control_row(
                tr("settings.mqtt.topics"),
                "",
                topic_rows(&topics, cx),
            ))
            .child(
                div()
                    .px(px(ROW_INSET))
                    .py(px(8.))
                    .max_w(px(560.))
                    .text_size(px(11.))
                    .text_color(theme::text_faint())
                    .child(tr("settings.mqtt.control_warning")),
            )
    }
}

#[cfg(test)]
mod tests {
    // Not `use super::*`: the file glob-imports `gpui_kit`, whose `test` module would
    // shadow the `#[test]` attribute.
    use super::parse_port;

    #[test]
    fn the_port_field_refuses_what_a_socket_cannot_use() {
        assert_eq!(parse_port("1883"), Some(1883));
        assert_eq!(parse_port(" 8883 "), Some(8883));
        assert_eq!(parse_port("65535"), Some(65535));
        assert_eq!(parse_port("0"), None);
        assert_eq!(parse_port("65536"), None);
        assert_eq!(parse_port("-1"), None);
        assert_eq!(parse_port("mqtt"), None);
        assert_eq!(parse_port(""), None);
    }
}
