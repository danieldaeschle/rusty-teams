use std::collections::HashSet;

use app_ui_kit::spoken::{SpokenControl as _, read_news};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::channel_email::{ChannelEmailFailure, named_address};
use teams_core::{ChannelEmail, ChannelEmailSenders};

use super::widgets::icon;
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::team_admin::ChannelKind;
use crate::theme;

const DIALOG_WIDTH: f32 = 480.;
const MAX_DOMAINS: usize = 4000;
const MAX_DOMAIN_LENGTH: usize = 255;
const SENDERS: [ChannelEmailSenders; 3] = [
    ChannelEmailSenders::Anyone,
    ChannelEmailSenders::Members,
    ChannelEmailSenders::Domains,
];

fn domains_of(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    text.split(',')
        .map(str::trim)
        .filter(|domain| !domain.is_empty() && seen.insert(domain.to_owned()))
        .map(str::to_owned)
        .collect()
}

fn is_domain(text: &str) -> bool {
    let label = |label: &str| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|letter| letter.is_ascii_alphanumeric() || letter == '-')
    };
    let Some((name, top)) = text.rsplit_once('.') else {
        return false;
    };
    let host = name.split('.').all(label)
        && (2..=13).contains(&top.len())
        && top.chars().all(|letter| letter.is_ascii_alphabetic());
    text.len() <= MAX_DOMAIN_LENGTH && (host || text.parse::<std::net::Ipv4Addr>().is_ok())
}

struct ChannelEmailForm {
    state: Entity<AppState>,
    channel_id: String,
    standard: bool,
    may_change: bool,
    address: Entity<InputState>,
    domains: Entity<InputState>,
    senders: ChannelEmailSenders,
    advanced: bool,
    _typed: Subscription,
}

impl ChannelEmailForm {
    fn new(
        state: Entity<AppState>,
        channel_id: String,
        email: ChannelEmail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let app = state.read(cx);
        let team = app
            .channel_team_id(&channel_id)
            .and_then(|team_id| app.team_name(&team_id));
        let channel = app.channel_name(&channel_id).unwrap_or_default();
        let address = named_address(&channel, &team.unwrap_or_default(), &email.address);
        let (standard, may_change) = (
            matches!(
                app.channel_kind(&channel_id),
                ChannelKind::General | ChannelKind::Standard
            ),
            app.can_change_channel_email(&channel_id),
        );
        let address = cx.new(|cx| InputState::new(window, cx).default_value(address));
        let domains = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("channel_email.domains_example"))
                .default_value(email.domains.join(", "))
        });
        let typed = cx.subscribe_in(&domains, window, |_, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::Change) {
                window.refresh();
                cx.notify();
            }
        });
        ChannelEmailForm {
            state,
            channel_id,
            standard,
            may_change,
            address,
            domains,
            senders: email.senders,
            advanced: false,
            _typed: typed,
        }
    }

    fn problem(&self, cx: &App) -> Option<String> {
        if self.senders != ChannelEmailSenders::Domains {
            return None;
        }
        let domains = domains_of(&self.domains.read(cx).value());
        if domains.len() > MAX_DOMAINS {
            let count = MAX_DOMAINS.to_string();
            Some(tr_with(
                "channel_email.too_many_domains",
                &[("count", &count)],
            ))
        } else if domains.is_empty() || !domains.iter().all(|domain| is_domain(domain)) {
            Some(tr("channel_email.bad_domain"))
        } else {
            None
        }
    }

    /// Copies the address, or saves who can write to it.
    fn confirm(&self, cx: &mut App) {
        let address = self.address.read(cx).value().to_string();
        let domains = domains_of(&self.domains.read(cx).value());
        self.state.update(cx, |state, cx| {
            if self.advanced {
                state.set_channel_email_senders(&self.channel_id, self.senders, domains, cx);
            } else {
                state.copy_channel_email(address, cx);
            }
        });
    }

    fn sender_label(&self, senders: ChannelEmailSenders) -> String {
        tr(match senders {
            ChannelEmailSenders::Anyone => "channel_email.anyone",
            ChannelEmailSenders::Members if self.standard => "channel_email.team_members",
            ChannelEmailSenders::Members => "channel_email.channel_members",
            ChannelEmailSenders::Domains => "channel_email.domains",
        })
    }

    fn advanced_row(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let form = cx.entity();
        let arrow = match self.advanced {
            true => IconName::ChevronDown,
            false => IconName::ChevronRight,
        };
        h_flex()
            .id("channel-email-advanced")
            .debug_selector(|| "channel-email-advanced".into())
            .h(px(32.))
            .px(px(8.))
            .gap(px(8.))
            .rounded(px(6.))
            .cursor_pointer()
            .text_size(px(14.))
            .hover(|row| row.bg(theme::popup_hover()))
            .child(icon(arrow, 14., theme::text_muted()))
            .child(tr("channel_email.advanced"))
            .button_named(tr("channel_email.advanced"))
            .on_fold(
                self.advanced,
                move |cx| form.read(cx).advanced,
                cx.listener(|form, _, window, cx| {
                    form.advanced = !form.advanced;
                    window.refresh();
                    cx.notify();
                }),
            )
    }

    fn sender_choices(&self, cx: &mut Context<Self>) -> Div {
        let selected = SENDERS.iter().position(|senders| *senders == self.senders);
        let problem = self.problem(cx);
        let choices = SENDERS.iter().enumerate().fold(
            RadioGroup::vertical("channel-email-senders").selected_index(selected),
            |group, (index, senders)| {
                group.child(
                    Radio::new(("channel-email-sender", index))
                        .debug_selector(move || format!("channel-email-sender-{index}"))
                        .label(self.sender_label(*senders)),
                )
            },
        );
        v_flex()
            .pl(px(8.))
            .gap(px(8.))
            .child(
                choices.on_change(cx.listener(|form, index: &usize, window, cx| {
                    form.senders = SENDERS[*index];
                    window.refresh();
                    cx.notify();
                })),
            )
            .child(
                Input::new(&self.domains)
                    .disabled(self.senders != ChannelEmailSenders::Domains)
                    .aria_label(tr("channel_email.domains")),
            )
            .children(problem.map(|problem| {
                div()
                    .debug_selector(|| "channel-email-problem".into())
                    .text_size(px(12.))
                    .text_color(theme::red_soft())
                    .child(read_news("channel-email-problem", problem))
            }))
    }
}

impl Render for ChannelEmailForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .debug_selector(|| "channel-email-form".into())
            .gap(px(8.))
            .pb(px(4.))
            .child(
                Input::new(&self.address)
                    .readonly(true)
                    .aria_label(tr("channel_email.get")),
            )
            .when(self.may_change, |form| {
                let (state, channel_id) = (self.state.clone(), self.channel_id.clone());
                form.child(
                    h_flex().child(
                        Button::new("channel-email-remove")
                            .debug_selector(|| "channel-email-remove".into())
                            .ghost()
                            .icon(IconName::Trash)
                            .label(tr("channel_email.remove"))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                confirm_remove(state.clone(), channel_id.clone(), window, cx);
                            }),
                    ),
                )
                .child(self.advanced_row(cx))
            })
            .when(self.advanced, |form| form.child(self.sender_choices(cx)))
    }
}

/// Teams gets the address first and then shows it, or says why it cannot.
pub fn open_channel_email(
    state: &Entity<AppState>,
    channel_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let loading = state.read(cx).load_channel_email(channel_id, cx);
    let (state, channel_id) = (state.clone(), channel_id.to_owned());
    window
        .spawn(cx, async move |cx| {
            let loaded = loading.await;
            cx.update(|window, cx| match loaded {
                Ok(email) => show_email(state, channel_id, email, window, cx),
                Err(failure) => show_failure(failure, window, cx),
            })
            .ok();
        })
        .detach();
}

fn show_email(
    state: Entity<AppState>,
    channel_id: String,
    email: ChannelEmail,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|cx| ChannelEmailForm::new(state, channel_id, email, window, cx));
    let address = form.read(cx).address.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let (advanced, blocked) = {
            let form = form.read(cx);
            (form.advanced, form.advanced && form.problem(cx).is_some())
        };
        let confirmed = form.clone();
        let confirm = Button::new("channel-email-confirm")
            .debug_selector(|| "channel-email-confirm".into())
            .primary()
            .label(match advanced {
                true => tr("common.save"),
                false => tr("common.copy"),
            })
            .disabled(blocked)
            .on_click(move |_, window, cx| {
                confirmed.update(cx, |form, cx| form.confirm(cx));
                window.close_dialog(cx);
            });
        let close = Button::new("channel-email-close")
            .label(tr("common.close"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        dialog
            .title(tr("channel_email.get"))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(|_, _, _| false)
            .footer(DialogFooter::new().child(close).child(confirm))
    });
    window.defer(cx, move |window, cx| {
        address.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    });
}

fn show_failure(failure: ChannelEmailFailure, window: &mut Window, cx: &mut App) {
    let (title, text) = failure.message();
    window.open_alert_dialog(cx, move |alert, _, _| {
        let ok = Button::new("channel-email-failure-ok")
            .label(tr("common.ok"))
            .primary()
            .on_click(|_, window, cx| window.close_dialog(cx));
        alert
            .title(title.clone())
            .description(text.clone())
            .footer(DialogFooter::new().child(ok))
    });
}

fn confirm_remove(state: Entity<AppState>, channel_id: String, window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (state, channel_id) = (state.clone(), channel_id.clone());
        let (back_state, back_id) = (state.clone(), channel_id.clone());
        let back = Button::new("remove-channel-email-back")
            .debug_selector(|| "remove-channel-email-back".into())
            .label(tr("title_bar.back"))
            .on_click(move |_, window, cx| {
                window.close_dialog(cx);
                open_channel_email(&back_state, &back_id, window, cx);
            });
        let remove = Button::new("remove-channel-email-confirm")
            .debug_selector(|| "remove-channel-email-confirm".into())
            .label(tr("common.remove"))
            .primary()
            .on_click(move |_, window, cx| {
                state.update(cx, |state, cx| state.remove_channel_email(&channel_id, cx));
                window.close_dialog(cx);
            });
        alert
            .title(tr("channel_email.remove_title"))
            .footer(DialogFooter::new().child(back).child(remove))
            .on_ok(|_, _, _| false)
    });
}

#[cfg(test)]
mod tests {
    use super::{domains_of, is_domain};

    #[test]
    fn domains_are_separated_by_commas_and_named_once() {
        assert_eq!(
            domains_of(" contoso.com, ,fabrikam.com,contoso.com "),
            ["contoso.com", "fabrikam.com"]
        );
        assert!(domains_of(" , ").is_empty());
    }

    #[test]
    fn only_real_domains_are_taken() {
        for good in ["contoso.com", "mail.north-wind.co.uk", "10.0.0.1"] {
            assert!(is_domain(good), "{good}");
        }
        for bad in [
            "contoso",
            "contoso.",
            "a b.com",
            "-a.com",
            "me@contoso.com",
            "a..com",
        ] {
            assert!(!is_domain(bad), "{bad}");
        }
    }
}
