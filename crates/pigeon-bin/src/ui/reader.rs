use std::collections::HashSet;

use chrono::Timelike;
use dioxus::prelude::*;
use pigeon_core::compose::ReplyKind;
use pigeon_core::model::{MessageHeader, StoredBody};
use pigeon_engine::MailAction;
use pigeon_engine::service::{Cmd, ReaderView};

use super::mailframe;
use super::{Icon, act, reply, selected_item};
use crate::format;
use crate::send_cmd;
use crate::shortcuts::{Do, hint, tip};
use crate::state::AppState;

/// The reading pane: the open conversation, or a docked new message
/// (Settings › Composing › Docked).
#[component]
pub fn Reader() -> Element {
    let s = use_context::<AppState>();
    if !*s.docked_hidden.read()
        && let Some(d) = super::compose::docked_draft(&s)
    {
        return rsx! {
            main { class: "pane pane--reader pane--composing",
                super::compose::Composer { key: "{d.id}", draft: d, docked: true }
            }
        };
    }
    if !super::multi::items(&s).is_empty() {
        return rsx! { super::multi::MultiPane {} };
    }
    rsx! { ThreadReader {} }
}

/// Nothing open. With mail in the list, the app's bird waits on its perch,
/// looking toward the list; with an empty list the list's own (sleeping) bird
/// is the only one and this pane stays blank.
/// The empty reader's pigeon by the hour: in a nightcap after midnight,
/// yawning early in the morning, awake the rest of the day.
fn night_pose(hour: u32) -> super::bird::Pose {
    match hour {
        0..=4 => super::bird::Pose::Nightcap,
        5..=6 => super::bird::Pose::Yawn,
        _ => super::bird::Pose::Awake,
    }
}

#[component]
fn ReaderEmpty() -> Element {
    let s = use_context::<AppState>();
    if super::greeting::in_empty_reader() {
        return rsx! {
            div { class: "empty-state reader-empty", super::greeting::GreetingHello {} }
        };
    }
    let items = s.visible_items();
    if items.is_empty() {
        return rsx! { div { class: "pane-empty" } };
    }
    let unread = items
        .iter()
        .filter(|i| match i {
            pigeon_engine::service::ListItem::Thread(t) => t.unread_count > 0,
            pigeon_engine::service::ListItem::Message(m) => !m.header.is_read,
        })
        .count();
    let lede = match unread {
        0 => "Choose one on the left, or start at the top.".to_string(),
        1 => "1 unread here. Choose one on the left, or start at the top.".to_string(),
        n => format!("{n} unread here. Choose one on the left, or start at the top."),
    };
    rsx! {
        div { class: "empty-state reader-empty",
            div { class: "perch perch--awake",
                super::bird::Bird { pose: night_pose(chrono::Local::now().hour()) }
            }
            div { class: "empty-state__title", "Pick a conversation" }
            div { class: "empty-state__body", "{lede}" }
            div { class: "reader-empty__keys",
                span { kbd { class: "kbd", {hint(Do::Next)} } kbd { class: "kbd", {hint(Do::Prev)} } "Move" }
                span { kbd { class: "kbd", {hint(Do::Compose)} } "New message" }
                span { kbd { class: "kbd", "⌘F" } "Search this folder" }
                span { kbd { class: "kbd", "⌘K" } "Commands" }
            }
        }
    }
}

#[component]
fn ThreadReader() -> Element {
    let s = use_context::<AppState>();
    let view = s.reader.read().clone();
    let Some(view) = view else {
        return rsx! {
            main { class: "pane pane--reader",
                div { class: "reader-toolbar", super::compose::DockedDraftChip {} }
                ReaderEmpty {}
            }
        };
    };
    let item = selected_item(&s);
    let (pos, total) = {
        let list = s.list.read();
        let key = s.selected.read().clone();
        (key.and_then(|k| list.iter().position(|i| AppState::key(i) == k)).map(|p| p + 1).unwrap_or(0), list.len())
    };
    let flagged = item.as_ref().is_some_and(|i| i.header().is_flagged);
    // In Trash, mail is only restored (Move) or deleted for good (#).
    let in_trash = super::trash_view(&s).is_some();
    let (i1, i2, i3, i4, i5, i6) = (item.clone(), item.clone(), item.clone(), item.clone(), item.clone(), item.clone());
    let (i7, i8, i9) = (item.clone(), item.clone(), item.clone());
    // Spam, or Not spam in the spam folder (phishing is under More).
    let spam = item.as_ref().and_then(|i| {
        super::spam::for_items(&s, std::slice::from_ref(i)).into_iter().find(|a| *a != MailAction::Phishing)
    });

    rsx! {
        main { class: "pane pane--reader",
            super::greeting::GreetingCard {}
            div { class: "reader-toolbar",
                if !in_trash {
                button { class: "icon-btn", "aria-label": tip("Archive", Do::Archive), onclick: move |_| if let Some(i) = &i1 { act(s, i, MailAction::Archive) }, Icon { name: "archive", class: "icon--lg" } }
                button { class: "icon-btn", "aria-label": tip("Delete", Do::Delete), onclick: move |_| if let Some(i) = &i2 { act(s, i, MailAction::Trash) }, Icon { name: "trash", class: "icon--lg" } }
                button { class: "icon-btn", "aria-label": tip("Flag", Do::Flag),
                    onclick: move |_| if let Some(i) = &i3 { act(s, i, if flagged { MailAction::Unflag } else { MailAction::Flag }) },
                    super::bird::FlagIcon { flagged, class: "icon--lg", always: true }
                }
                }
                button { class: "icon-btn", "aria-label": tip("Move", Do::Move), onclick: move |_| super::move_picker::open(s, false), Icon { name: "folder", class: "icon--lg" } }
                if let Some(spam) = spam {
                    {
                        let (icon, tip) = if spam == MailAction::NotSpam {
                            ("inbox", tip("Not spam", Do::Spam))
                        } else {
                            ("alert", tip("Mark as spam", Do::Spam))
                        };
                        rsx! {
                            button { class: "icon-btn", "aria-label": "{tip}",
                                onclick: move |_| if let Some(i) = &i7 { act(s, i, spam.clone()) },
                                Icon { name: icon, class: "icon--lg" }
                            }
                        }
                    }
                }
                // Everything else for this message: the row's right-click menu.
                button { class: "icon-btn", "aria-label": "More",
                    onclick: move |e| if let Some(i) = &i8 {
                        let p = e.client_coordinates();
                        super::row_menu::open(s, i, p.x - 8.0, p.y + 14.0);
                    },
                    Icon { name: "more", class: "icon--lg" }
                }
                super::compose::DockedDraftChip {}
                span { class: "spacer" }
                ColorsButton { view: view.clone() }
                if total > 0 { span { class: "reader-toolbar__pos", "{pos} of {total}" } }
                span { class: "reader-toolbar__sep" }
                button { class: "icon-btn", "aria-label": tip("Reply", Do::Reply), onclick: move |_| if let Some(i) = &i4 { reply(s, i, ReplyKind::Reply) }, Icon { name: "reply", class: "icon--lg" } }
                button { class: "icon-btn", "aria-label": tip("Reply all", Do::ReplyAll), onclick: move |_| if let Some(i) = &i5 { reply(s, i, ReplyKind::ReplyAll) }, Icon { name: "replyall", class: "icon--lg" } }
                button { class: "icon-btn", "aria-label": tip("Forward", Do::Forward), onclick: move |_| if let Some(i) = &i6 { reply(s, i, ReplyKind::Forward) }, Icon { name: "forward", class: "icon--lg" } }
                button { class: "icon-btn", "aria-label": "Reuse message: send it again to the same people, editable", title: "Reuse message",
                    onclick: move |_| if let Some(i) = &i9 { reply(s, i, ReplyKind::Reuse) }, Icon { name: "repeat", class: "icon--lg" } }
            }
            Thread { key: "{view.account_id}|{view.thread_id}|{view.focus}", view: view.clone() }
        }
    }
}

/// A watch caught mail in this conversation: which one, its note for your
/// assistant, and Done (or what an assistant already did).
#[component]
fn NeedsBanner(account_id: String, message_ids: Vec<String>) -> Element {
    let s = use_context::<AppState>();
    let needs = s.needs.read();
    let mine: Vec<_> =
        needs.iter().filter(|n| n.account_id == account_id && message_ids.contains(&n.message_id)).collect();
    let item = mine.iter().find(|n| n.done_at.is_none()).or_else(|| mine.first()).map(|n| (*n).clone());
    let Some(n) = item else { return rsx! {} };
    let done = n.done_at.is_some();
    let id = n.id;
    let line = if done {
        let who = if n.done_by.is_empty() { "You".to_string() } else { n.done_by.clone() };
        if n.done_note.is_empty() { format!("{who} marked this done.") } else { format!("{who}: {}", n.done_note) }
    } else if n.note.is_empty() {
        format!("Caught by {}.", n.watch_name)
    } else {
        format!("Caught by {}. For your assistant: {}", n.watch_name, n.note)
    };
    let (icon, label) = if done { ("check", "Not done") } else { ("eye", "Done") };
    rsx! {
        div { class: "needs-banner", "data-done": done.then_some("true"), role: "status",
            Icon { name: icon, class: "icon--sm" }
            span { class: "needs-banner__text", dir: "auto", "{line}" }
            button { class: "btn btn--secondary btn--sm", r#type: "button",
                onclick: move |_| send_cmd(Cmd::NeedsDone { id, done: !done }),
                "{label}"
            }
        }
    }
}

/// The thread subject: selectable like any text, plus a copy button that
/// shows on hover and turns into a check for a moment once copied.
#[component]
fn SubjectLine(subject: String) -> Element {
    let mut copied = use_signal(|| false);
    let text = subject.clone();
    let (icon, tip) = if *copied.read() { ("check", "Copied") } else { ("copy", "Copy subject") };
    rsx! {
        div { class: "thread-subject-row",
            h2 { class: "thread-subject selectable", dir: "auto", "{subject}" }
            button { class: "icon-btn icon-btn--xs thread-subject__copy", r#type: "button", title: tip,
                "data-copied": if *copied.read() { "true" },
                onclick: move |_| {
                    let js = format!("navigator.clipboard.writeText({})", serde_json::to_string(&text).unwrap_or_default());
                    document::eval(&js);
                    copied.set(true);
                    spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                        copied.set(false);
                    });
                },
                Icon { name: icon, class: "icon--sm" }
            }
        }
    }
}

/// A conversation: the main reader's, or a message window's (`windowed`:
/// no inline reply, replies open in a compose window).
#[component]
pub(super) fn Thread(view: ReaderView, #[props(default)] windowed: bool) -> Element {
    let s = use_context::<AppState>();
    // The newest message is always open, plus the one the user picked.
    // The newest is checked at render, not only seeded: the thread can open
    // before its messages arrive (or gain a newer one), and the seed would
    // then miss it and show every message collapsed.
    let latest_id = latest_message_id(&view.messages).unwrap_or_default();
    let mut expanded = use_signal(|| HashSet::from([view.focus.clone()]));
    // Messages folded back to a row by a click on their header (the newest
    // one too, to see the whole conversation's rows at a glance).
    let mut folded = use_signal(HashSet::<String>::new);
    let is_open = |id: &str| (id == latest_id || expanded.read().contains(id)) && !folded.read().contains(id);
    let hue = s.hue(&view.account_id);
    let account_email = s
        .accounts
        .read()
        .iter()
        .find(|a| a.account.id == view.account_id)
        .map(|a| s.account_label(&a.account.id, &a.account.email))
        .unwrap_or_default();
    let subject = view
        .messages
        .last()
        .map(|m| if m.subject.is_empty() { "(no subject)".to_string() } else { m.subject.clone() })
        .unwrap_or_default();
    let mut people: Vec<String> = Vec::new();
    for m in &view.messages {
        if let Some(f) = &m.from {
            let n = f.display().to_string();
            if !people.contains(&n) {
                people.push(n);
            }
        }
    }
    let count = view.messages.len();
    // Newest on top by default (Settings-free toggle in the thread header).
    let mut newest_first = use_signal(|| crate::prefs::get().thread_newest_first);
    let ordered: Vec<MessageHeader> =
        if *newest_first.read() { view.messages.iter().rev().cloned().collect() } else { view.messages.clone() };
    let terms = search_terms(&s);
    let open_ids: Vec<String> = view.messages.iter().filter(|m| is_open(&m.id)).map(|m| m.id.clone()).collect();
    let matches = match_count(&s, &view.account_id, &open_ids, &terms);
    let finding = !windowed && s.find.read().is_some();
    // The reply being written here: the main window's, or this message
    // window's own (its compose slot).
    let slot = use_context::<super::compose::ComposeSlot>();
    let draft = slot.draft.read().clone();
    let inline_draft = draft
        .filter(|_| !super::compose::reply_window_mode())
        .filter(|d| d.reply.as_ref().is_some_and(|r| r.account_id == view.account_id && r.thread_id == view.thread_id));
    // A reply draft at the end of the conversation opens for editing right
    // away (inline, or in its own window per Settings › Composing); while it's
    // open the editor stands in for its read-only copy.
    let latest_draft = view.messages.last().filter(|m| m.is_draft).map(|m| m.id.clone());
    use_hook({
        let (account_id, thread_id, latest_draft) =
            (view.account_id.clone(), view.thread_id.clone(), latest_draft.clone());
        let mine = inline_draft.is_some();
        move || {
            if windowed || mine {
                return;
            }
            match latest_draft {
                Some(message_id) => send_cmd(Cmd::EditDraft { account_id, message_id }),
                // A reply saved only here (not in the server's Drafts) shows
                // as "Draft" in the list: open it too.
                None => send_cmd(Cmd::ResumeReply { account_id, thread_id }),
            }
        }
    });
    let ordered: Vec<MessageHeader> =
        if inline_draft.is_some() { ordered.into_iter().filter(|m| !m.is_draft).collect() } else { ordered };
    // A newly opened conversation starts at the top: no toolbar shadow
    // (the bridge sets it as the reader scrolls).
    use_hook(|| {
        document::eval(
            "document.querySelectorAll('.reader-toolbar[data-scrolled]').forEach(t=>t.removeAttribute('data-scrolled'))",
        );
    });
    let count = if inline_draft.is_some() { ordered.len() } else { count };

    rsx! {
        div { class: "reader",
            if finding {
                FindBar { total: matches }
            }
            SubjectLine { subject: subject.clone() }
            if !windowed {
                NeedsBanner { account_id: view.account_id.clone(), message_ids: view.messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>() }
            }
            div { class: "thread-meta",
                span { class: "tag", "data-hue": "{hue}", span { class: "dot dot--sm" } "{account_email}" }
                // A single message is just a message: no conversation summary.
                if count > 1 {
                    span { class: "thread-meta__people", dir: "auto", "{people.join(\", \")} · {count} messages" }
                }
                span { class: "spacer" }
                if matches > 0 && !finding {
                    MatchNav { total: matches }
                }
                if count > 1 {
                    {
                        let nf = *newest_first.read();
                        let tip = if nf { "Newest first · click for oldest first" } else { "Oldest first · click for newest first" };
                        rsx! {
                            button { class: "icon-btn icon-btn--sm thread-order", r#type: "button", "aria-label": tip, title: tip,
                                "data-order": if nf { "newest" } else { "oldest" },
                                onclick: move |_| {
                                    let v = !*newest_first.read();
                                    newest_first.set(v);
                                    crate::prefs::update(move |p| p.thread_newest_first = v);
                                },
                                Icon { name: "sort" }
                            }
                        }
                    }
                }
            }
            // One message of a conversation, opened from its rows in the list.
            if view.single
                && let Some(n) = s.thread_rows.read().get(&(view.account_id.clone(), view.thread_id.clone())).map(Vec::len).filter(|n| *n > 1)
            {
                {
                    let (account_id, thread_id) = (view.account_id.clone(), view.thread_id.clone());
                    rsx! {
                        button { class: "conversation-link", r#type: "button",
                            onclick: move |_| send_cmd(Cmd::OpenThread { account_id: account_id.clone(), thread_id: thread_id.clone() }),
                            Icon { name: "lines" }
                            span { "One message of {n} in this conversation" }
                            span { class: "conversation-link__action", "Show all" }
                        }
                    }
                }
            }
            div { class: "thread",
                for m in ordered.iter() {
                    if count == 1 || is_open(&m.id) {
                        {
                            let id = m.id.clone();
                            let (account, here) = (view.account_id.clone(), from_here(&view.messages, &m.id));
                            rsx! {
                                Message { key: "{m.id}", account_id: view.account_id.clone(), header: m.clone(), windowed,
                                    foldable: count > 1,
                                    on_fold: move |_| { folded.write().insert(id.clone()); },
                                    on_unread: move |_| unread_from(s, &account, here.clone()),
                                }
                            }
                        }
                    } else {
                        {
                            let id = m.id.clone();
                            let who = m.from.as_ref().map(|a| a.display().to_string()).unwrap_or_default();
                            let (account, here) = (view.account_id.clone(), from_here(&view.messages, &m.id));
                            rsx! {
                                div { class: "msg-collapsed", key: "{m.id}",
                                    onclick: move |_| { folded.write().remove(&id); expanded.write().insert(id.clone()); },
                                    // Right-click: this one message's actions.
                                    oncontextmenu: {
                                        let one = one_message(&view.account_id, m);
                                        move |e: Event<MouseData>| {
                                            if count > 1 && !windowed {
                                                e.prevent_default();
                                                let p = e.client_coordinates();
                                                super::row_menu::open(s, &one, p.x, p.y);
                                            }
                                        }
                                    },
                                    super::avatar::Avatar { email: m.from.as_ref().map(|a| a.email.clone()).unwrap_or_default(), label: who.clone() }
                                    span { class: "msg-collapsed__who", dir: "auto", "{who}" }
                                    span { class: "msg-collapsed__snip", dir: "auto", "{m.snippet}" }
                                    span { class: "msg-collapsed__time", "{format::row_time(m.received_at, chrono::Local::now())}" }
                                    button { class: "icon-btn icon-btn--sm msg-collapsed__unread", r#type: "button",
                                        "aria-label": UNREAD_FROM_HERE, title: UNREAD_FROM_HERE,
                                        onclick: move |e| { e.stop_propagation(); unread_from(s, &account, here.clone()) },
                                        Icon { name: "mail" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        div { class: "reply-dock",
            match inline_draft {
                Some(d) => rsx! { super::compose::InlineReply { key: "{d.id}", draft: d } },
                None => {
                    let last = view.messages.last().map(|m| m.id.clone()).unwrap_or_default();
                    let account_id = view.account_id.clone();
                    let to = view.messages.last().and_then(|m| m.from.as_ref()).map(|a| a.display().to_string()).unwrap_or_default();
                    let (me_email, me_label) = s
                        .accounts
                        .read()
                        .iter()
                        .find(|a| a.account.id == view.account_id)
                        .map(|a| (a.account.email.clone(), s.account_label(&a.account.id, &a.account.email)))
                        .unwrap_or_default();
                    let start = move |kind: ReplyKind| {
                        let (account_id, message_id) = (account_id.clone(), last.clone());
                        if windowed {
                            super::reader_window::reply_here(s, account_id, message_id, kind)
                        } else {
                            super::start_reply(Some(s), account_id, message_id, kind)
                        }
                    };
                    let (s1, s2, s3) = (start.clone(), start.clone(), start.clone());
                    let (k_reply, k_all, k_fwd) = (hint(Do::Reply), hint(Do::ReplyAll), hint(Do::Forward));
                    rsx! {
                        div { class: "reply-card inverse",
                            super::avatar::Avatar { email: me_email, label: me_label, class: "avatar--28" }
                            button { class: "reply-card__field", r#type: "button", onclick: move |_| start(ReplyKind::Reply),
                                span { dir: "auto", "Reply to {to}…" }
                            }
                            div { class: "reply-card__actions",
                                button { class: "btn btn--primary btn--sm reply-card__btn", r#type: "button", onclick: move |_| s1(ReplyKind::Reply),
                                    "Reply"
                                    if !k_reply.is_empty() { span { class: "reply-card__key", "{k_reply}" } }
                                }
                                button { class: "btn btn--secondary btn--sm reply-card__btn", r#type: "button", onclick: move |_| s2(ReplyKind::ReplyAll),
                                    "Reply all"
                                    if !k_all.is_empty() { kbd { class: "kbd", "{k_all}" } }
                                }
                                button { class: "btn btn--secondary btn--sm reply-card__btn", r#type: "button", onclick: move |_| s3(ReplyKind::Forward),
                                    "Forward"
                                    if !k_fwd.is_empty() { kbd { class: "kbd", "{k_fwd}" } }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

const UNREAD_FROM_HERE: &str = "Mark unread from here";

/// One message of a conversation as a list item, for its own menu.
fn one_message(account_id: &str, header: &MessageHeader) -> pigeon_engine::service::ListItem {
    pigeon_engine::service::ListItem::Message(pigeon_core::model::MessageRow {
        account_id: account_id.to_string(),
        header: header.clone(),
    })
}

/// The ids of message `id` and every newer one in a conversation
/// (`messages` run oldest first).
fn from_here(messages: &[MessageHeader], id: &str) -> Vec<String> {
    let at = messages.iter().find(|m| m.id == id).map(|m| m.received_at);
    messages.iter().filter(|m| at.is_some_and(|t| m.received_at >= t)).map(|m| m.id.clone()).collect()
}

/// Mark those messages unread: the conversation counts only them, so you
/// can come back to where you stopped reading.
fn unread_from(s: AppState, account_id: &str, ids: Vec<String>) {
    if ids.is_empty() {
        return;
    }
    let n = ids.len();
    send_cmd(Cmd::Act {
        account_id: account_id.to_string(),
        ids,
        thread_id: None,
        action: MailAction::MarkUnread,
        label: String::new(),
    });
    s.local_toast(
        if n == 1 { "Marked 1 message unread".to_string() } else { format!("Marked {n} messages unread") },
        false,
    );
}

#[component]
fn Message(
    account_id: String,
    header: MessageHeader,
    #[props(default)] windowed: bool,
    /// In a conversation: a click on the header folds the message to a row.
    #[props(default)]
    foldable: bool,
    #[props(default)] on_fold: EventHandler<()>,
    /// In a conversation: mark this message and the newer ones unread.
    #[props(default)]
    on_unread: EventHandler<()>,
) -> Element {
    let s = use_context::<AppState>();
    let key = (account_id.clone(), header.id.clone());
    let body = s.bodies.read().get(&key).cloned();
    let invite = body.as_ref().and_then(|b| b.invite.clone()).zip(s.invites.read().get(&key).cloned());
    let from = header.from.clone().unwrap_or_default();
    let time = format::long_time(header.received_at, chrono::Local::now());

    rsx! {
        article { class: "msg",
            div { class: "msg-head", "data-foldable": foldable.then_some("true"),
                title: if foldable { "Click to fold this message" } else { "" },
                // Names and buttons in the header keep their own clicks.
                onclick: move |_| if foldable { on_fold.call(()) },
                // Right-click in a conversation: this one message's actions.
                oncontextmenu: {
                    let one = one_message(&account_id, &header);
                    move |e: Event<MouseData>| {
                        if foldable && !windowed {
                            e.prevent_default();
                            let p = e.client_coordinates();
                            super::row_menu::open(s, &one, p.x, p.y);
                        }
                    }
                },
                super::avatar::Avatar { email: from.email.clone(), label: from.display().to_string(), class: "avatar--32 avatar--ring" }
                div {
                    div { class: "msg-head__from", dir: "auto",
                        super::sender_card::Person { account_id: account_id.clone(), message_id: Some(header.id.clone()), addr: from.clone(), sender: true,
                            "{from.display()} " span { class: "msg-head__addr", "{from.email}" }
                        }
                    }
                    Recipients { label: "to", list: header.to.clone(), account_id: account_id.clone(), message_id: header.id.clone() }
                    if !header.cc.is_empty() { Recipients { label: "cc", list: header.cc.clone(), account_id: account_id.clone(), message_id: header.id.clone() } }
                }
                // Drafts open for editing on their own in the main window; a
                // message window keeps the button.
                if header.is_draft && windowed {
                    {
                        let (account_id, message_id) = (account_id.clone(), header.id.clone());
                        rsx! {
                            button { class: "btn btn--secondary btn--sm", r#type: "button",
                                onclick: move |_| send_cmd(Cmd::EditDraft { account_id: account_id.clone(), message_id: message_id.clone() }),
                                Icon { name: "edit", class: "icon--sm" }
                                "Edit draft"
                            }
                        }
                    }
                }
                span { class: "msg-head__time", "{time}" }
                if foldable {
                    button { class: "icon-btn icon-btn--sm msg-head__btn", r#type: "button", "aria-label": UNREAD_FROM_HERE, title: UNREAD_FROM_HERE,
                        onclick: move |e| { e.stop_propagation(); on_unread.call(()) },
                        Icon { name: "mail" }
                    }
                }
                if !header.is_draft {
                    {
                        let (account_id, message_id) = (account_id.clone(), header.id.clone());
                        rsx! {
                            button { class: "icon-btn icon-btn--sm msg-head__btn", r#type: "button", "aria-label": tip("Reply", Do::Reply),
                                onclick: move |e| {
                                    e.stop_propagation();
                                    let (account_id, message_id) = (account_id.clone(), message_id.clone());
                                    if windowed {
                                        super::reader_window::reply_here(s, account_id, message_id, ReplyKind::Reply)
                                    } else {
                                        super::start_reply(Some(s), account_id, message_id, ReplyKind::Reply)
                                    }
                                },
                                Icon { name: "reply" }
                            }
                        }
                    }
                }
                if !windowed {
                    button { class: "icon-btn icon-btn--sm msg-head__btn", r#type: "button", "aria-label": "More",
                        onclick: move |e| {
                            e.stop_propagation();
                            if let Some(i) = selected_item(&s) {
                                let p = e.client_coordinates();
                                super::row_menu::open(s, &i, p.x - 8.0, p.y + 14.0);
                            }
                        },
                        Icon { name: "more" }
                    }
                }
            }
            if let Some((inv, view)) = invite {
                super::invite::InviteCard { account_id: account_id.clone(), invite: inv, view }
            }
            match body {
                None => match s.body_failed.read().get(&key).copied() {
                    Some(true) => rsx! { div { class: "plain-body t-3", "This message is no longer on the server: it was moved or deleted somewhere else." } },
                    Some(false) => {
                        let (a, m) = key.clone();
                        rsx! {
                            div { class: "plain-body t-3", "Coo couldn't load this message. "
                                button { class: "link-btn", r#type: "button",
                                    onclick: move |_| {
                                        let mut f = s.body_failed;
                                        f.write().remove(&(a.clone(), m.clone()));
                                        send_cmd(Cmd::LoadBody { account_id: a.clone(), message_id: m.clone() });
                                    },
                                    "Try again"
                                }
                            }
                        }
                    }
                    None => rsx! { div { class: "plain-body t-3", "Loading…" } },
                },
                Some(b) => rsx! { Body { account_id: account_id.clone(), message_id: header.id.clone(),
                    sender: header.from.as_ref().map(|a| a.email.to_lowercase()).unwrap_or_default(), body: b } },
            }
        }
    }
}

/// "to Dana Cohen <dana@x.io>, … +4 more" — every name with its real
/// address; long lists collapse until clicked.
#[component]
fn Recipients(
    label: &'static str,
    list: Vec<pigeon_core::model::Address>,
    account_id: String,
    message_id: String,
) -> Element {
    let mut open = use_signal(|| false);
    let shown = if *open.read() { list.len() } else { format::recipients_shown(list.len(), 3) };
    let more = list.len() - shown;
    rsx! {
        div { class: "msg-head__to", dir: "auto",
            span { class: "msg-head__label", "{label} " }
            for (i, a) in list.iter().take(shown).enumerate() {
                span { key: "{i}",
                    if i > 0 { ", " }
                    super::sender_card::Person { account_id: account_id.clone(), message_id: Some(message_id.clone()), addr: a.clone(),
                        class: "msg-head__rcpt", "{format::with_address(a)}"
                    }
                }
            }
            if more > 0 {
                button { class: "link-btn msg-head__more", r#type: "button", onclick: move |e| { e.stop_propagation(); open.set(true) }, "+{more} more" }
            }
        }
    }
}

/// Highlight terms: what Find (⌘F) looks for, as one phrase, or the
/// search's words while the message was opened from search.
fn search_terms(s: &AppState) -> Vec<String> {
    if let Some(q) = s.find.read().as_ref() {
        let q = q.trim().to_lowercase();
        return if q.is_empty() { Vec::new() } else { vec![q] };
    }
    s.search.read().as_ref().map(|st| mailframe::match_terms(&st.query)).unwrap_or_default()
}

/// The most recently received message (ties: the later one in thread order).
pub fn latest_message_id(messages: &[MessageHeader]) -> Option<String> {
    messages.iter().enumerate().max_by_key(|(i, m)| (m.received_at, *i)).map(|(_, m)| m.id.clone())
}

/// Matches in the expanded messages' loaded bodies.
fn match_count(s: &AppState, account_id: &str, ids: &[String], terms: &[String]) -> usize {
    if terms.is_empty() {
        return 0;
    }
    let bodies = s.bodies.read();
    ids.iter()
        .filter_map(|id| bodies.get(&(account_id.to_string(), id.clone())))
        .map(|b| match &b.html {
            Some(h) => mailframe::highlight_html(h, terms).1,
            None => {
                mailframe::split_matches(b.text.as_deref().unwrap_or_default(), terms).iter().filter(|r| r.1).count()
            }
        })
        .sum()
}

/// "2 of 5" with previous/next: moves `data-current` across the marks in
/// the reader (mail frames are same-origin srcdoc) and scrolls to it.
#[component]
fn MatchNav(total: usize) -> Element {
    let current = use_signal(|| 0usize);
    let go = move |i: usize| {
        let mut c = current;
        c.set(i);
        show_match(i);
    };
    // Mark the first match once the frames have loaded.
    use_effect(move || {
        spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            go(0);
        });
    });
    let i = *current.read();
    rsx! {
        div { class: "match-nav", role: "group", "aria-label": "Search matches",
            span { "{i + 1} of {total}" }
            button { class: "icon-btn icon-btn--xs", "aria-label": "Previous match",
                onclick: move |_| go(if i == 0 { total - 1 } else { i - 1 }), Icon { name: "chev-up", class: "icon--sm" } }
            button { class: "icon-btn icon-btn--xs", "aria-label": "Next match",
                onclick: move |_| go((i + 1) % total), Icon { name: "chev-down", class: "icon--sm" } }
        }
    }
}

/// Find in the open conversation (⌘F): matches are marked like search
/// matches; ↵ and ⇧↵ step through them, Esc closes.
#[component]
fn FindBar(total: usize) -> Element {
    let s = use_context::<AppState>();
    let mut find = s.find;
    let mut text = use_signal(|| find.peek().clone().unwrap_or_default());
    let mut current = use_signal(|| 0usize);
    let mut typed = use_signal(|| 0u64);
    // New text, new matches: start again at the first once the frames reload.
    use_effect(move || {
        let _ = find.read();
        current.set(0);
        spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
            show_match(0);
        });
    });
    let i = (*current.read()).min(total.saturating_sub(1));
    let mut go = move |next: bool| {
        if total == 0 {
            return;
        }
        let n = if next {
            (i + 1) % total
        } else if i == 0 {
            total - 1
        } else {
            i - 1
        };
        current.set(n);
        show_match(n);
    };
    let has_text = !text.read().trim().is_empty();
    rsx! {
        div { class: "find-bar", role: "search",
            Icon { name: "search", class: "icon--sm" }
            input { class: "find-bar__input", id: "find-input", r#type: "text", dir: "auto",
                placeholder: "Find in this conversation", autocomplete: "off", spellcheck: "false",
                value: "{text}",
                oninput: move |e| {
                    text.set(e.value());
                    // Each change re-marks the frames: wait for a pause in typing.
                    let n = *typed.peek() + 1;
                    typed.set(n);
                    spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(180)).await;
                        if *typed.peek() == n {
                            find.set(Some(text.peek().clone()));
                        }
                    });
                },
                onkeydown: move |e| {
                    if e.key() == Key::Enter {
                        e.prevent_default();
                        if text.peek().as_str() != find.peek().as_deref().unwrap_or_default() {
                            find.set(Some(text.peek().clone()));
                        } else {
                            go(!e.modifiers().shift());
                        }
                    }
                },
            }
            span { class: "find-bar__count",
                if !has_text { "" } else if total == 0 { "No matches" } else { "{i + 1} of {total}" }
            }
            button { class: "icon-btn icon-btn--xs", r#type: "button", "aria-label": "Previous match (⇧↵)",
                disabled: total == 0, onclick: move |_| go(false), Icon { name: "chev-up", class: "icon--sm" } }
            button { class: "icon-btn icon-btn--xs", r#type: "button", "aria-label": "Next match (↵)",
                disabled: total == 0, onclick: move |_| go(true), Icon { name: "chev-down", class: "icon--sm" } }
            button { class: "icon-btn icon-btn--xs", r#type: "button", "aria-label": "Close (Esc)",
                onclick: move |_| find.set(None), Icon { name: "x", class: "icon--sm" } }
        }
    }
}

/// Make match `i` the current one (marks in the reader and its same-origin
/// srcdoc mail frames) and scroll to it.
fn show_match(i: usize) {
    document::eval(&format!(
        "(()=>{{const r=document.querySelector('.pane--reader');if(!r)return;\
             const marks=[];for(const n of r.querySelectorAll('.plain-body mark[data-pg-match], iframe.mail-frame')){{\
             if(n.tagName==='IFRAME'){{try{{marks.push(...n.contentDocument.querySelectorAll('mark[data-pg-match]'))}}catch(_){{}}}}else marks.push(n);}}\
             marks.forEach((m,k)=>{{if(k==={i})m.setAttribute('data-current','');else m.removeAttribute('data-current');}});\
             const m=marks[{i}];if(!m)return;const f=m.ownerDocument.defaultView.frameElement;\
             const top=(f?f.getBoundingClientRect().top:0)+m.getBoundingClientRect().top;\
             const sc=r.querySelector('.reader');const box=(sc||r).getBoundingClientRect();\
             (sc||r).scrollBy({{top:top-box.top-box.height/3,behavior:'smooth'}});}})()"
    ));
}

#[component]
fn Body(account_id: String, message_id: String, sender: String, body: StoredBody) -> Element {
    let s = use_context::<AppState>();
    let mut remote_ok = s.remote_ok;
    let flip = s.render_flip;
    let prefs = crate::prefs::get();
    let trusted = prefs.remote_images_always || (!sender.is_empty() && prefs.remote_images_senders.contains(&sender));
    let allowed = trusted || remote_ok.read().contains(&message_id);
    let (always_id, always_sender) = (message_id.clone(), sender.clone());
    let dark = s.dark();
    let flipped = crate::themes::sender_colors_matter(&s.palette.read(), dark) && flip.read().contains(&message_id);
    let attachments: Vec<_> = body.attachments.iter().filter(|a| !a.meta.is_inline).cloned().collect();
    let files: Vec<super::attachments::File> =
        attachments.iter().map(|a| (a.meta.id.clone(), a.meta.name.clone())).collect();
    let total: u64 = attachments.iter().filter_map(|a| a.meta.size).sum();
    let att_menu = use_signal(|| None::<super::attachments::Menu>);
    let (save_account, save_message, save_files) = (account_id.clone(), message_id.clone(), files.clone());
    let id2 = message_id.clone();

    let terms = search_terms(&s);
    let content = match mailframe::shown(body.html.as_deref(), body.text.as_deref()) {
        mailframe::Shown::Empty => rsx! { div { class: "plain-body" } },
        mailframe::Shown::Html(html) => {
            let adapted = mailframe::is_complex(html) == flipped;
            // "Plain": the message as sent, one flow of text (a selection
            // can run from the reply into the quote).
            let plain = prefs.quote_style == "plain";
            let mut folded = if plain { None } else { folded_html(&message_id, html) };
            if prefs.quotes_open {
                folded = folded.map(|h| h.replace("<details class=\"coo-quoted", "<details open class=\"coo-quoted"));
            }
            let linked = mailframe::linkify_html(folded.as_deref().unwrap_or(html));
            let (marked, _) = mailframe::highlight_html(&linked, &terms);
            let doc = mailframe::srcdoc(
                &marked,
                &s.palette.read(),
                dark,
                adapted,
                allowed,
                if plain { "" } else { &prefs.quote_style },
            );
            rsx! {
                div { class: "mail-body", "data-render": if adapted { "adapted" } else { "paper" },
                    iframe { class: "mail-frame", "data-render": if adapted { "adapted" } else { "paper" },
                        "sandbox": "allow-same-origin allow-popups allow-popups-to-escape-sandbox",
                        srcdoc: "{doc}"
                    }
                }
            }
        }
        mailframe::Shown::Text(text) => {
            // A ">"-quoted history folds the way HTML quotes do.
            let split = if prefs.quote_style == "plain" { None } else { pigeon_core::quotes::split_text(text) };
            let main = split.as_ref().map_or(text, |(m, _)| m.as_str());
            let quote = split.as_ref().map(|(_, q)| q.clone());
            rsx! {
                div { class: "plain-body", dir: "auto", "data-quotes": "{prefs.quote_style}",
                    // One inline run: .plain-body is a flex column.
                    div { dir: "auto", style: "unicode-bidi:plaintext",
                        LinkedText { text: main.to_string(), terms }
                    }
                    if let Some(q) = quote {
                        TextQuoted { quote: q, open: prefs.quotes_open }
                    }
                }
            }
        }
    };

    let on_top = prefs.attachments_position != "bottom";
    // Several attachments can be ticked (a circle on each, ⌘- or Shift-click,
    // or a box dragged around them: bridge.rs) and saved, opened or dragged
    // out together.
    let all_ids: Vec<String> = attachments.iter().map(|a| a.meta.id.clone()).collect();
    let s_all_ids = all_ids.clone();
    let many_files = attachments.len() > 1;
    let picked = super::attachments::selected(&s, &message_id);
    let picked_files: Vec<super::attachments::File> = files.iter().filter(|f| picked.contains(&f.0)).cloned().collect();
    let (sel_m1, sel_m2, sel_m3, sel_all) =
        (message_id.clone(), message_id.clone(), message_id.clone(), all_ids.clone());
    let (open_account, open_message, open_ids) = (account_id.clone(), message_id.clone(), picked.clone());
    let (pick_account, pick_message) = (account_id.clone(), message_id.clone());
    let files_view = rsx! {
        if attachments.len() > 1 && picked.is_empty() {
            div { class: "attachments__head",
                Icon { name: "clip", class: "icon--sm" }
                span { class: "attachments__count", "{attachments.len()} attachments" }
                if total > 0 { span { class: "attachments__total", "· {format::size(total)}" } }
                button { class: "attachments__save", r#type: "button", title: "Tick every attachment",
                    onclick: move |_| super::attachments::select(s, &sel_m1, sel_all.clone()),
                    "Select all"
                }
                button { class: "attachments__save attachments__save--all", r#type: "button", title: "Save every attachment to a folder",
                    onclick: move |_| super::attachments::save_all(save_account.clone(), save_message.clone(), save_files.clone()),
                    Icon { name: "download", class: "icon--sm" }
                    "Save all…"
                }
            }
        }
        if !picked.is_empty() {
            div { class: "attachments__bar", role: "toolbar", "aria-label": "Selected attachments",
                span { class: "attachments__bar-count", "{picked.len()} selected" }
                span { class: "spacer" }
                button { class: "attachments__bar-btn attachments__bar-btn--main", r#type: "button", title: "Save the selected attachments to a folder",
                    onclick: move |_| super::attachments::save_all(pick_account.clone(), pick_message.clone(), picked_files.clone()),
                    "Save…"
                }
                button { class: "attachments__bar-btn", r#type: "button",
                    onclick: move |_| for id in open_ids.iter() {
                        send_cmd(Cmd::OpenAttachment {
                            account_id: open_account.clone(), message_id: open_message.clone(), attachment_id: id.clone(),
                            how: Default::default(),
                        });
                    },
                    "Open"
                }
                button { class: "attachments__bar-btn", r#type: "button",
                    onclick: move |_| super::attachments::select(s, &sel_m2, all_ids.clone()),
                    "All"
                }
                button { class: "attachments__bar-btn attachments__bar-x", r#type: "button", "aria-label": "Clear selection", title: "Clear selection",
                    onclick: move |_| super::attachments::select(s, &sel_m3, Vec::new()),
                    Icon { name: "x", class: "icon--sm" }
                }
            }
        }
        if !attachments.is_empty() {
            super::attachments::AttachmentMenu { account_id: account_id.clone(), message_id: message_id.clone(), all: files.clone(), menu: att_menu }
            div { class: "attachments", "data-message": "{message_id}", "data-selecting": (!picked.is_empty()).then_some("true"),
                for a in attachments {
                    {
                        let kind = match a.meta.content_type.as_deref().unwrap_or_default() {
                            ct if ct.contains("pdf") => "pdf",
                            ct if ct.contains("sheet") || ct.contains("excel") || ct.contains("csv") => "sheet",
                            ct if ct.contains("word") || ct.contains("document") => "doc",
                            _ => "file",
                        };
                        let icon = match kind { "pdf" => "pdf", "sheet" => "sheet", _ => "file" };
                        let size = a.meta.size.map(format::size).unwrap_or_default();
                        let (account_id, message_id, attachment_id) = (account_id.clone(), message_id.clone(), a.meta.id.clone());
                        let file = (a.meta.id.clone(), a.meta.name.clone());
                        let mut menu = att_menu;
                        let ringed = menu.read().as_ref().is_some_and(|m| m.file.0 == a.meta.id);
                        let on = picked.contains(&a.meta.id);
                        let (tick_m, tick_id, tick_all) = (message_id.clone(), a.meta.id.clone(), s_all_ids.clone());
                        let (click_m, click_id, click_all) = (message_id.clone(), a.meta.id.clone(), s_all_ids.clone());
                        let drag = serde_json::json!({
                            "account_id": account_id, "message_id": message_id,
                            "attachment_id": a.meta.id, "name": a.meta.name,
                        })
                        .to_string();
                        rsx! {
                            div { class: "attachment", key: "{a.meta.id}", title: "Open, or drag to a folder to save",
                                "data-drag-out": "{drag}",
                                "data-att-id": "{a.meta.id}",
                                "data-selected": on.then_some("true"),
                                "data-context": ringed.then_some("true"),
                                oncontextmenu: move |e| {
                                    e.prevent_default();
                                    let p = e.client_coordinates();
                                    menu.set(Some(super::attachments::Menu { x: p.x, y: p.y, file: file.clone() }));
                                },
                                // ⌘-click ticks it, Shift-click ticks up to it; a plain click opens.
                                onclick: move |e| {
                                    let m = e.modifiers();
                                    if m.meta() || m.shift() {
                                        super::attachments::tick(s, &click_m, &click_all, &click_id, m.shift());
                                    } else {
                                        send_cmd(Cmd::OpenAttachment {
                                            account_id: account_id.clone(), message_id: message_id.clone(), attachment_id: attachment_id.clone(),
                                            how: Default::default(),
                                        });
                                    }
                                },
                                if many_files {
                                    button { class: "attachment__tick", r#type: "button", role: "checkbox", "aria-checked": "{on}",
                                        "aria-label": if on { "Deselect {a.meta.name}" } else { "Select {a.meta.name}" },
                                        onclick: move |e| {
                                            e.stop_propagation();
                                            super::attachments::tick(s, &tick_m, &tick_all, &tick_id, e.modifiers().shift());
                                        },
                                        Icon { name: "check", class: "icon--xs" }
                                    }
                                }
                                span { class: "attachment__icon", "data-kind": "{kind}", Icon { name: icon, class: "icon--sm" } }
                                div { style: "min-width:0",
                                    div { class: "attachment__name", dir: "auto", "{a.meta.name}" }
                                    div { class: "attachment__size", "{size}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    };

    rsx! {
        if on_top { {files_view.clone()} }
        if body.has_remote_content && !allowed {
            div { class: "banner images-banner",
                Icon { name: "eye", class: "icon--sm" }
                span { class: "spacer", "Remote images are blocked to keep senders from tracking you." }
                button { class: "btn btn--secondary btn--sm", r#type: "button",
                    onclick: move |_| { remote_ok.write().insert(id2.clone()); },
                    "Load images"
                }
                if !sender.is_empty() {
                    button { class: "btn btn--ghost btn--sm", r#type: "button", title: "Settings › Privacy lists trusted senders",
                        onclick: move |_| {
                            let who = always_sender.clone();
                            crate::prefs::update(move |p| if !p.remote_images_senders.contains(&who) { p.remote_images_senders.push(who) });
                            remote_ok.write().insert(always_id.clone());
                        },
                        "Always from {sender}"
                    }
                }
            }
        }
        {content}
        if !on_top { {files_view} }
    }
}

/// The body with its quoted history folded (pigeon_core::quotes), or None
/// when it has none. Remembered per message: parsing a long newsletter on
/// every render would be wasted work.
fn folded_html(message_id: &str, html: &str) -> Option<String> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    thread_local! {
        static CACHE: RefCell<HashMap<(String, usize), Option<String>>> = RefCell::new(HashMap::new());
    }
    let key = (message_id.to_string(), html.len());
    CACHE.with(|c| {
        if let Some(hit) = c.borrow().get(&key) {
            return hit.clone();
        }
        let out = pigeon_core::quotes::fold_html(html).map(|(h, _)| h);
        let mut c = c.borrow_mut();
        if c.len() > 64 {
            c.clear();
        }
        c.insert(key, out.clone());
        out
    })
}

/// A plain-text message's quoted history, folded behind the same pill as
/// HTML quotes (app.css styles it with the frame's look).
#[component]
fn TextQuoted(quote: pigeon_core::quotes::TextQuote, open: bool) -> Element {
    let total = quote.depth();
    let more = match (total, quote.who.is_some()) {
        (1, false) => "Quoted text".to_string(),
        (1, true) => "Quoted: 1 earlier message".to_string(),
        (n, _) => format!("Quoted: {n} earlier messages"),
    };
    rsx! {
        details { class: "coo-quoted", open,
            summary { class: "coo-quoted__pill",
                span { class: "coo-quoted__dots", "aria-hidden": "true" }
                span { class: "coo-quoted__more", "{more}" }
                span { class: "coo-quoted__less", "Hide quoted text" }
            }
            TextQuoteLevel { quote, level: 1, open }
        }
    }
}

/// Plain text with its web and email addresses as links and the search
/// terms marked. A click opens a web link in the browser and starts a new
/// message to an email address.
#[component]
fn LinkedText(text: String, terms: Vec<String>) -> Element {
    let s = use_context::<AppState>();
    let mut runs = Vec::new();
    for (seg, link) in pigeon_core::links::split(&text) {
        let href = link.map(|l| l.href());
        for (t, m) in mailframe::split_matches(seg, &terms) {
            runs.push((t.to_string(), m, href.clone()));
        }
    }
    rsx! {
        for (i, (t, m, href)) in runs.into_iter().enumerate() {
            if let Some(href) = href {
                a { key: "{i}", class: "plain-link", href: "{href}", title: "{href}",
                    onclick: move |e| {
                        e.prevent_default();
                        super::open_link(&s, &href);
                    },
                    if m { mark { "data-pg-match": "true", "{t}" } } else { "{t}" }
                }
            } else if m {
                mark { key: "{i}", "data-pg-match": "true", "{t}" }
            } else {
                span { key: "{i}", "{t}" }
            }
        }
    }
}

#[component]
fn TextQuoteLevel(quote: pigeon_core::quotes::TextQuote, level: usize, open: bool) -> Element {
    let inner = quote.inner.as_deref().cloned();
    let text = quote.lines.join("\n");
    let deeper = inner.as_ref().map_or(0, |q| q.depth());
    rsx! {
        div { class: "coo-q",
            if let Some(w) = &quote.who {
                div { class: "coo-q__who",
                    span { class: "coo-q__av", "aria-hidden": "true", "{w.initial()}" }
                    b { dir: "auto", "{w.name}" }
                    if let Some(t) = &w.when { span { "{t}" } }
                }
            }
            div { class: "coo-q__body", dir: "auto", LinkedText { text, terms: Vec::new() } }
            if let Some(q) = inner {
                if level >= 2 {
                    details { class: "coo-quoted coo-quoted--deeper", open,
                        summary { class: "coo-quoted__pill",
                            span { class: "coo-quoted__dots", "aria-hidden": "true" }
                            span { class: "coo-quoted__more", if deeper == 1 { "1 more quoted message" } else { "{deeper} more quoted messages" } }
                            span { class: "coo-quoted__less", "Hide" }
                        }
                        TextQuoteLevel { quote: q, level: level + 1, open }
                    }
                } else {
                    TextQuoteLevel { quote: q, level: level + 1, open }
                }
            }
        }
    }
}

/// One button for the whole conversation: the senders' own colors (each
/// message on its own paper) or the theme's. Shown when a message in it has
/// an HTML body; per message, Coo starts from its own guess (`is_complex`).
#[component]
pub(super) fn ColorsButton(view: ReaderView) -> Element {
    let s = use_context::<AppState>();
    let htmls: Vec<(String, bool)> = {
        let bodies = s.bodies.read();
        view.messages
            .iter()
            .filter_map(|m| {
                let b = bodies.get(&(view.account_id.clone(), m.id.clone()))?;
                match mailframe::shown(b.html.as_deref(), b.text.as_deref()) {
                    mailframe::Shown::Html(h) => Some((m.id.clone(), mailframe::is_complex(h))),
                    _ => None,
                }
            })
            .collect()
    };
    if htmls.is_empty() || !crate::themes::sender_colors_matter(&s.palette.read(), s.dark()) {
        return rsx! {};
    }
    let mut flip = s.render_flip;
    // A message is adapted when complex == flipped; "original" when none is.
    let original = {
        let f = flip.read();
        htmls.iter().all(|(id, complex)| *complex != f.contains(id))
    };
    let tip = if original {
        "Showing the senders’ own colors · click to match your theme"
    } else {
        "Show the senders’ own colors"
    };
    rsx! {
        button { class: "icon-btn reader-colors", r#type: "button", "aria-pressed": "{original}", "aria-label": tip, title: tip,
            onclick: move |_| {
                let want_adapted = original;
                let mut f = flip.write();
                for (id, complex) in &htmls {
                    if *complex == want_adapted { f.insert(id.clone()); } else { f.remove(id); }
                }
            },
            Icon { name: "droplet", class: "icon--lg" }
        }
    }
}

#[cfg(test)]
mod thread_tests {
    use super::*;

    fn h(id: &str, at: i64) -> MessageHeader {
        MessageHeader { id: id.into(), received_at: at, ..Default::default() }
    }

    #[test]
    fn latest_is_by_time_not_position() {
        assert_eq!(latest_message_id(&[h("a", 3), h("b", 1), h("c", 2)]).as_deref(), Some("a"));
        assert_eq!(latest_message_id(&[h("a", 1), h("b", 1)]).as_deref(), Some("b"));
        assert_eq!(latest_message_id(&[]), None);
    }
}

#[cfg(test)]
mod night_tests {
    use super::*;

    #[test]
    fn the_pigeon_keeps_hours() {
        assert_eq!(night_pose(1), super::super::bird::Pose::Nightcap);
        assert_eq!(night_pose(6), super::super::bird::Pose::Yawn);
        assert_eq!(night_pose(14), super::super::bird::Pose::Awake);
        assert_eq!(night_pose(23), super::super::bird::Pose::Awake);
    }
}
