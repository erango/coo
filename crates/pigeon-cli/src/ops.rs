//! Operations shared by the CLI and the MCP server. Each returns the JSON
//! shapes from `out.rs`; the CLI prints them for humans or as JSON.

use chrono::{Duration, Local, NaiveDate, NaiveDateTime, TimeZone};
use pigeon_core::compose::{AttachmentSource, Draft, DraftAttachment, ReplyKind, Sender};
use pigeon_core::model::*;
use pigeon_core::store::{FolderSel, ListQuery};
use pigeon_core::{Error, Result};
use pigeon_engine::{MailAction, Pigeon};

use crate::out::*;

/// Why a write was refused. Surfaces as exit code 4 / MCP tool error.
pub const WRITE_BLOCKED: &str = "write blocked";

/// Whether mutating commands may run.
#[derive(Debug, Clone, Copy)]
pub struct Writes {
    pub allowed: bool,
    pub reason: &'static str,
}

impl Writes {
    /// CLI policy: `PIGEON_AGENT_READONLY` always blocks; otherwise a human
    /// at a terminal may write, and non-interactive callers need `--yes`.
    pub fn for_cli(yes: bool) -> Self {
        use std::io::IsTerminal;
        if readonly_env() {
            return Writes { allowed: false, reason: "PIGEON_AGENT_READONLY is set" };
        }
        if yes || std::io::stdin().is_terminal() {
            return Writes { allowed: true, reason: "" };
        }
        Writes { allowed: false, reason: "non-interactive write needs --yes" }
    }

    /// MCP policy: read-only unless the server was started with --allow-write.
    pub fn for_mcp(allow_write: bool) -> Self {
        if readonly_env() {
            Writes { allowed: false, reason: "PIGEON_AGENT_READONLY is set" }
        } else if allow_write {
            Writes { allowed: true, reason: "" }
        } else {
            Writes {
                allowed: false,
                reason: "this agent is set up read-only. To let it send, open Coo › Help › Connect an AI Agent, turn on \
                         sending and click Update, then restart the agent",
            }
        }
    }

    pub fn check(self) -> Result<()> {
        if self.allowed { Ok(()) } else { Err(Error::Other(format!("{WRITE_BLOCKED}: {}", self.reason))) }
    }
}

fn readonly_env() -> bool {
    std::env::var("PIGEON_AGENT_READONLY").is_ok_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"))
}

/// Parse a time for agent-friendly ranges: `now`, `today`, `tomorrow`,
/// `+3d` / `-2d` / `+6h` relative to now, `YYYY-MM-DD` (local midnight),
/// `YYYY-MM-DDTHH:MM` (local), or full RFC 3339.
pub fn parse_when(s: &str, now: chrono::DateTime<Local>) -> Result<i64> {
    let s = s.trim();
    let midnight = |d: NaiveDate| {
        Local
            .from_local_datetime(&d.and_hms_opt(0, 0, 0).expect("midnight"))
            .earliest()
            .map(|t| t.timestamp_millis())
            .ok_or_else(|| Error::Other(format!("no local midnight on {d}")))
    };
    match s {
        "now" => return Ok(now.timestamp_millis()),
        "today" => return midnight(now.date_naive()),
        "tomorrow" => return midnight(now.date_naive() + Duration::days(1)),
        "yesterday" => return midnight(now.date_naive() - Duration::days(1)),
        _ => {}
    }
    if let Some(rel) = s.strip_prefix('+').or_else(|| s.strip_prefix('-')) {
        let sign = if s.starts_with('-') { -1 } else { 1 };
        let (num, unit) = rel.split_at(rel.len().saturating_sub(1));
        if let Ok(n) = num.parse::<i64>() {
            let n = n * sign;
            // Days/weeks are calendar days at the same wall-clock time (so a
            // DST change in between doesn't shift the hour); h/m are exact.
            let wall = |days: i64| {
                Local
                    .from_local_datetime(&(now.naive_local() + Duration::days(days)))
                    .earliest()
                    .map(|t| t.timestamp_millis())
                    .ok_or_else(|| Error::Other(format!("{s} lands in a DST gap")))
            };
            return match unit {
                "d" => wall(n),
                "w" => wall(n * 7),
                "h" => Ok((now + Duration::hours(n)).timestamp_millis()),
                "m" => Ok((now + Duration::minutes(n)).timestamp_millis()),
                _ => Err(Error::Other(format!("bad relative time {s:?} (use +3d, -6h, +2w)"))),
            };
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return midnight(d);
    }
    if let Ok(t) = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M") {
        return Local
            .from_local_datetime(&t)
            .earliest()
            .map(|t| t.timestamp_millis())
            .ok_or_else(|| Error::Other(format!("{s} doesn't exist locally (DST)")));
    }
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|t| t.timestamp_millis())
        .map_err(|_| Error::Other(format!("can't read time {s:?} (try today, +7d, 2026-10-23, 2026-10-23T14:00)")))
}

pub fn parse_action(app: &Pigeon, account: &Account, action: &str, to: Option<&str>) -> Result<MailAction> {
    Ok(match action {
        "read" | "mark_read" => MailAction::MarkRead,
        "unread" | "mark_unread" => MailAction::MarkUnread,
        "flag" | "star" => MailAction::Flag,
        "unflag" | "unstar" => MailAction::Unflag,
        "archive" => MailAction::Archive,
        "trash" | "delete" => MailAction::Trash,
        "spam" | "junk" => MailAction::Spam,
        "not_spam" | "not-spam" | "not_junk" => MailAction::NotSpam,
        "phishing" | "phish" => MailAction::Phishing,
        "move" => MailAction::MoveTo(folder_id(
            app,
            account,
            to.ok_or_else(|| Error::Other("move needs a target folder".into()))?,
        )?),
        other => {
            return Err(Error::Other(format!(
                "unknown action {other:?} (read, unread, flag, unflag, archive, trash, delete_forever, move, spam, not_spam, phishing)"
            )));
        }
    })
}

/// A folder by id, name (case-insensitive) or role.
pub fn folder_id(app: &Pigeon, account: &Account, name: &str) -> Result<String> {
    let folders = app.store().folders(&account.id)?;
    folders
        .iter()
        .find(|f| {
            f.folder.id == name
                || f.folder.name.eq_ignore_ascii_case(name)
                || f.folder.role.is_some_and(|r| r.as_str().eq_ignore_ascii_case(name))
        })
        .map(|f| f.folder.id.clone())
        .ok_or_else(|| Error::Other(format!("no folder {name:?} in {}", account.email)))
}

pub fn accounts(app: &Pigeon) -> Result<Vec<AccountOut>> {
    Ok(app.accounts()?.iter().map(AccountOut::from).collect())
}

pub fn folders(app: &Pigeon, account: &str) -> Result<Vec<FolderOut>> {
    let a = app.find_account(account)?;
    Ok(app.store().folders(&a.id)?.iter().map(|f| FolderOut::new(&a.id, f)).collect())
}

pub enum Listing {
    Threads(Vec<ThreadOut>),
    Messages(Vec<MessageOut>),
}

/// List a mailbox: a role across all accounts (`inbox`, `sent`, ...) or,
/// with an account, a named folder.
pub fn list(
    app: &Pigeon,
    account: Option<&str>,
    folder: &str,
    threads: bool,
    unread_only: bool,
    limit: u32,
) -> Result<Listing> {
    let account = account.map(|a| app.find_account(a)).transpose()?;
    let sel = match FolderRole::parse(folder) {
        Some(role) => FolderSel::Role(role),
        None => {
            let a = account.as_ref().ok_or_else(|| {
                Error::Other(format!("folder {folder:?} needs an account (or use a role: inbox, sent, ...)"))
            })?;
            FolderSel::Id(folder_id(app, a, folder)?)
        }
    };
    let q = ListQuery { account_id: account.map(|a| a.id), folder: sel, limit, before: None };
    let store = app.store();
    Ok(if threads {
        Listing::Threads(
            store
                .list_threads(&q)?
                .iter()
                .filter(|t| !unread_only || t.unread_count > 0)
                .map(ThreadOut::from)
                .collect(),
        )
    } else {
        Listing::Messages(
            store
                .list_messages(&q)?
                .iter()
                .filter(|m| !unread_only || !m.header.is_read)
                .map(|m| MessageOut::new(&m.account_id, &m.header))
                .collect(),
        )
    })
}

/// Search with the app's operators. `server` also asks every account's
/// server for older matches first.
pub async fn search(app: &Pigeon, query: &str, server: bool, limit: u32) -> Result<Vec<MessageOut>> {
    let q = pigeon_core::search::parse(query);
    if q.is_empty() {
        return Err(Error::Other("empty query".into()));
    }
    if server {
        app.search_servers(&q, limit.min(100)).await?;
    }
    Ok(app.store().search_query(&q, limit)?.iter().map(|m| MessageOut::new(&m.account_id, &m.header)).collect())
}

fn body_text(body: &StoredBody) -> String {
    match (&body.text, &body.html) {
        (Some(t), _) if !t.trim().is_empty() => t.clone(),
        (_, Some(h)) => pigeon_core::text::html_to_text(h),
        (Some(t), None) => t.clone(),
        (None, None) => String::new(),
    }
}

/// One message with its plain-text body (fetched on first use).
pub async fn get_message(app: &Pigeon, account: &str, message_id: &str, max_chars: usize) -> Result<FullMessageOut> {
    let a = app.find_account(account)?;
    let h = app
        .store()
        .message(&a.id, message_id)?
        .ok_or_else(|| Error::Other(format!("message {message_id} not found in {} (sync first?)", a.email)))?;
    let body = app.body(&a, message_id).await?;
    let mut text = body_text(&body);
    let truncated = text.chars().count() > max_chars;
    if truncated {
        text = text.chars().take(max_chars).collect();
    }
    Ok(FullMessageOut {
        message: MessageOut::new(&a.id, &h),
        text,
        truncated,
        attachments: body
            .attachments
            .iter()
            .map(|x| AttachmentOut {
                id: x.meta.id.clone(),
                name: x.meta.name.clone(),
                content_type: x.meta.content_type.clone(),
                size: x.meta.size,
                inline: x.meta.is_inline,
            })
            .collect(),
        in_reply_to: body.in_reply_to,
        references: body.references,
        body_unavailable: None,
    })
}

/// Every message of a thread, oldest first, with bodies. `max_chars` is the
/// budget for all bodies together; older messages are trimmed first.
pub async fn get_thread(app: &Pigeon, account: &str, thread_id: &str, max_chars: usize) -> Result<Vec<FullMessageOut>> {
    let a = app.find_account(account)?;
    let messages = app.store().thread_messages(&a.id, thread_id)?;
    if messages.is_empty() {
        return Err(Error::Other(format!("thread {thread_id} not found in {}", a.email)));
    }
    let per = (max_chars / messages.len()).max(500);
    let mut out = Vec::with_capacity(messages.len());
    for (i, m) in messages.iter().enumerate() {
        // The newest message gets the whole remaining budget.
        let budget = if i + 1 == messages.len() { max_chars.saturating_sub(per * i).max(per) } else { per };
        // A body that can't be fetched now (not cached, server unreachable)
        // doesn't sink the whole thread: its snippet stands in, flagged.
        out.push(match get_message(app, &a.id, &m.id, budget).await {
            Ok(full) => full,
            Err(e) => FullMessageOut {
                message: MessageOut::new(&a.id, m),
                text: m.snippet.clone(),
                truncated: true,
                attachments: Vec::new(),
                in_reply_to: None,
                references: Vec::new(),
                body_unavailable: Some(format!("only the preview is shown: {}", describe(&e).1)),
            },
        });
    }
    Ok(out)
}

pub fn agenda(app: &Pigeon, from: i64, to: i64, account: Option<&str>) -> Result<Vec<EventOut>> {
    let account = account.map(|a| app.find_account(a)).transpose()?;
    Ok(app
        .store()
        .events_between(from, to)?
        .iter()
        .filter(|e| account.as_ref().is_none_or(|a| a.id == e.account_id))
        .map(EventOut::from)
        .collect())
}

pub async fn free_busy(app: &Pigeon, account: &str, emails: &[String], from: i64, to: i64) -> Result<Vec<BusyOut>> {
    let a = app.find_account(account)?;
    Ok(app
        .free_busy(&a, emails, from, to)
        .await?
        .into_iter()
        .map(|(email, busy)| BusyOut {
            email,
            busy: busy.into_iter().map(|(s, e)| SpanOut { start: iso(s), end: iso(e) }).collect(),
        })
        .collect())
}

pub async fn sync(app: &Pigeon, account: Option<&str>) -> Result<Vec<SyncOut>> {
    let reports = match account {
        Some(a) => vec![app.sync_account(&app.find_account(a)?).await],
        None => app.sync_all().await?,
    };
    Ok(reports
        .into_iter()
        .map(|r| SyncOut {
            account: r.account.id.clone(),
            mail: match &r.mail {
                Ok(s) => SyncPartOut {
                    ok: true,
                    error: None,
                    stats: serde_json::json!({"folders": s.folders, "pages": s.pages, "changes": s.changes}),
                },
                Err(e) => SyncPartOut { ok: false, error: Some(e.to_string()), stats: serde_json::json!({}) },
            },
            calendar: match &r.calendar {
                Ok(s) => SyncPartOut {
                    ok: true,
                    error: None,
                    stats: serde_json::json!({"calendars": s.calendars, "events": s.events}),
                },
                Err(e) => SyncPartOut { ok: false, error: Some(e.to_string()), stats: serde_json::json!({}) },
            },
        })
        .collect())
}

pub async fn act(
    app: &Pigeon,
    w: Writes,
    account: &str,
    ids: &[String],
    action: &str,
    to: Option<&str>,
    from: Option<&str>,
) -> Result<ActOut> {
    w.check()?;
    if ids.is_empty() {
        return Err(Error::Other("no message ids".into()));
    }
    let a = app.find_account(account)?;
    // Deleting for good is Delete as seen from Trash; it goes out after a
    // short grace period (undo works until then).
    let forever = matches!(action, "delete_forever" | "purge");
    if forever && a.provider == ProviderKind::Google && !app.gmail_purge_ready(&a.id).await? {
        return Err(Error::Other(format!(
            "{} hasn't given Coo full Gmail access, which deleting for good needs. Ask the user to empty Trash \
             (or delete a message in Trash) once in Coo and allow it in the browser.",
            a.email
        )));
    }
    let (action, from) = if forever {
        let trash = app.store().role_folder(&a.id, FolderRole::Trash)?;
        (MailAction::Trash, Some(trash.ok_or_else(|| Error::Other(format!("{} has no Trash", a.email)))?))
    } else {
        (parse_action(app, &a, action, to)?, from.map(|f| folder_id(app, &a, f)).transpose()?)
    };
    let handle = app.act(&a, ids, from.as_deref(), &action)?;
    let r = app.flush(&a).await?;
    Ok(ActOut {
        undo_handle: handle,
        sent: r.sent,
        deferred: r.deferred,
        rejected: r.rejected.iter().map(|(op, e)| format!("{op:?}: {e}")).collect(),
        needs_sign_in: r.needs_sign_in,
    })
}

pub async fn undo(app: &Pigeon, w: Writes, account: &str, handle: i64) -> Result<ActOut> {
    w.check()?;
    let a = app.find_account(account)?;
    app.undo(&a, handle)?;
    let r = app.flush(&a).await?;
    Ok(ActOut {
        undo_handle: handle,
        sent: r.sent,
        deferred: r.deferred,
        rejected: r.rejected.iter().map(|(op, e)| format!("{op:?}: {e}")).collect(),
        needs_sign_in: r.needs_sign_in,
    })
}

pub async fn find_sender(app: &Pigeon, email: &str) -> Result<Sender> {
    app.senders()
        .await?
        .into_iter()
        .find(|s| s.address.email.eq_ignore_ascii_case(email))
        .ok_or_else(|| Error::Other(format!("{email} is not one of your sending addresses (see `senders`)")))
}

pub fn addresses(list: &[String]) -> Vec<Address> {
    list.iter().flat_map(|s| pigeon_core::text::parse_address_list(s)).collect()
}

pub struct NewMail<'a> {
    pub from: &'a str,
    pub to: &'a [String],
    pub cc: &'a [String],
    pub bcc: &'a [String],
    pub subject: &'a str,
    pub body: &'a str,
    pub attach: &'a [String],
}

/// `raw` with `~/` expanded, if the result is an absolute path.
fn full_path(raw: &str) -> Option<std::path::PathBuf> {
    match raw.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(rest)),
        None => Some(std::path::PathBuf::from(raw)),
    }
    .filter(|p| p.is_absolute())
}

/// An attachment of a message as a local file. It is downloaded into Coo's
/// cache on first use; with `save_to` a copy goes into that folder too, under
/// a name no existing file has.
pub async fn download_attachment(
    app: &Pigeon,
    account: &str,
    message_id: &str,
    attachment_id: &str,
    save_to: Option<&str>,
) -> Result<AttachmentFileOut> {
    let a = app.find_account(account)?;
    // Check the folder before downloading anything.
    let dest = save_to.map(save_folder).transpose()?;
    // The attachment list comes with the body.
    let body = app.body(&a, message_id).await?;
    let meta =
        body.attachments.iter().find(|x| x.meta.id == attachment_id).map(|x| x.meta.clone()).ok_or_else(|| {
            Error::Other(format!("message {message_id} has no attachment {attachment_id} (ids are in get_message)"))
        })?;
    let cached = app.attachment(&a, message_id, attachment_id).await?;
    let path = match dest {
        Some(dir) => {
            let to = pigeon_engine::service::free_path(&dir, &pigeon_engine::service::safe_file_name(&meta.name));
            std::fs::copy(&cached, &to)?;
            to
        }
        None => cached,
    };
    let size = std::fs::metadata(&path).ok().map(|m| m.len()).or(meta.size);
    Ok(AttachmentFileOut {
        path: path.to_string_lossy().into_owned(),
        name: meta.name,
        content_type: meta.content_type,
        size,
    })
}

/// A folder an agent may save attachments into.
fn save_folder(raw: &str) -> Result<std::path::PathBuf> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).and_then(|h| h.canonicalize().ok());
    let data = pigeon_core::paths::data_dir().ok().and_then(|d| d.canonicalize().ok());
    save_folder_in(raw, home.as_deref(), data.as_deref())
}

/// The checks behind [`save_folder`]: an existing folder in the home folder,
/// outside ~/Library, hidden folders and Coo's data folder. Mail attachments
/// come from strangers, so they never land where macOS or a shell would
/// pick them up and run them.
fn save_folder_in(
    raw: &str,
    home: Option<&std::path::Path>,
    data: Option<&std::path::Path>,
) -> Result<std::path::PathBuf> {
    let bad = |why: &str| Error::Other(format!("save_to {raw:?}: {why}"));
    let path = full_path(raw).ok_or_else(|| bad("give a full path (starting with / or ~/)"))?;
    let real = path.canonicalize().map_err(|e| bad(&e.to_string()))?;
    if !real.is_dir() {
        return Err(bad("not a folder"));
    }
    let home = home.ok_or_else(|| bad("no home folder"))?;
    let inside = real.strip_prefix(home).map_err(|_| bad("pick a folder in your home folder, like ~/Downloads"))?;
    let first = inside.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned());
    if first.as_deref() == Some("Library")
        || inside.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
        || data.is_some_and(|d| real.starts_with(d))
    {
        return Err(bad("not in ~/Library or a hidden folder; pick a folder like ~/Downloads"));
    }
    Ok(real)
}

/// Local files to attach, checked first: each an existing regular file
/// (`~/` is expanded; otherwise the path must be absolute, since an agent's
/// working directory is anyone's guess), none inside Coo's own data folder
/// (it holds the mail database and sign-in tokens), and all together under
/// the 25 MB a message can carry.
pub fn files(paths: &[String]) -> Result<Vec<DraftAttachment>> {
    let data = pigeon_core::paths::data_dir().ok().and_then(|d| d.canonicalize().ok());
    files_outside(paths, data.as_deref())
}

fn files_outside(paths: &[String], data: Option<&std::path::Path>) -> Result<Vec<DraftAttachment>> {
    let mut total = 0u64;
    let mut out = Vec::new();
    for raw in paths {
        let path = full_path(raw)
            .ok_or_else(|| Error::Other(format!("attachment {raw:?}: give a full path (starting with / or ~/)")))?;
        let real = path.canonicalize().map_err(|e| Error::Other(format!("attachment {raw:?}: {e}")))?;
        let meta = std::fs::metadata(&real).map_err(|e| Error::Other(format!("attachment {raw:?}: {e}")))?;
        if !meta.is_file() {
            return Err(Error::Other(format!("attachment {raw:?} is not a file")));
        }
        // Attachments Coo downloaded may go back out (forwarding a file);
        // nothing else from the data folder may.
        if data.is_some_and(|d| real.starts_with(d) && !real.starts_with(d.join("attachments"))) {
            return Err(Error::Other(format!("attachment {raw:?} is in Coo's data folder, which can't be attached")));
        }
        total += meta.len();
        if total > pigeon_core::drive::MAX_MESSAGE_BYTES {
            return Err(Error::Other("attachments are over 25 MB in all, more than a message can carry".into()));
        }
        let name = real.file_name().map(|n| n.to_string_lossy().into_owned());
        out.push(DraftAttachment {
            name: name.unwrap_or_else(|| "attachment".into()),
            content_type: None,
            source: AttachmentSource::File { path: real.to_string_lossy().into_owned() },
        });
    }
    Ok(out)
}

/// Compose and send. With `dry_run`, saves a draft and returns it unsent.
pub async fn send(app: &Pigeon, w: Writes, m: NewMail<'_>, dry_run: bool) -> Result<DraftOut> {
    if !dry_run {
        w.check()?;
    }
    let mut d = Draft::new(find_sender(app, m.from).await?, pigeon_core::now_ms());
    d.to = addresses(m.to);
    d.cc = addresses(m.cc);
    d.bcc = addresses(m.bcc);
    d.subject = m.subject.to_string();
    d.html = pigeon_core::text::text_to_html(m.body);
    d.attachments = files(m.attach)?;
    if dry_run {
        app.save_draft(&mut d)?;
        return Ok(to_drafts(app, &d).await);
    }
    let id = app.send(&d).await?;
    Ok(DraftOut::new(&d, Some(id)))
}

/// An unsent draft, also put in its account's Drafts folder (saving only to
/// Coo's local store left agents' drafts invisible in Gmail and Outlook).
/// A draft sends nothing, so it doesn't need --yes or --allow-write; only
/// PIGEON_AGENT_READONLY keeps it out of the mailbox.
async fn to_drafts(app: &Pigeon, d: &Draft) -> DraftOut {
    let mut out = DraftOut::new(d, None);
    if readonly_env() {
        out.note = Some("kept in Coo only, not in the mailbox's Drafts: PIGEON_AGENT_READONLY is set".into());
        return out;
    }
    match app.sync_draft(&d.id).await {
        Ok(Some(_)) => out.in_server_drafts = true,
        Ok(None) => out.note = Some("kept in Coo only: the draft was gone before it could be saved".into()),
        Err(e) => out.note = Some(format!("kept in Coo only, the server didn't take it: {e}")),
    }
    out
}

/// A saved draft by Coo's `draft_id` (from send/reply) or by the message id
/// of a draft in an account's Drafts folder (from search or list).
async fn find_draft(app: &Pigeon, id: &str) -> Result<Draft> {
    if let Some(d) = app.store().draft(id)? {
        return Ok(d);
    }
    if let Some(d) = app.store().drafts()?.into_iter().find(|d| d.server.as_ref().is_some_and(|s| s.id == id)) {
        return Ok(d);
    }
    for a in app.accounts()? {
        if app.store().message(&a.id, id)?.is_some_and(|m| m.is_draft) {
            return app.edit_draft(&a, id).await;
        }
    }
    Err(Error::Other(format!("draft {id} not found (use draft_id from send/reply, or a Drafts message id)")))
}

/// Send a saved draft as it is.
pub async fn send_draft(app: &Pigeon, w: Writes, id: &str) -> Result<DraftOut> {
    w.check()?;
    let d = find_draft(app, id).await?;
    let sent = app.send(&d).await?;
    Ok(DraftOut::new(&d, Some(sent)))
}

/// Delete a saved draft, here and in the account's Drafts folder.
pub async fn delete_draft(app: &Pigeon, w: Writes, id: &str) -> Result<DraftOut> {
    w.check()?;
    let d = find_draft(app, id).await?;
    app.discard_draft(&d.id).await?;
    Ok(DraftOut::new(&d, None))
}

pub struct Reply<'a> {
    pub account: &'a str,
    pub message_id: &'a str,
    pub kind: ReplyKind,
    pub from: Option<&'a str>,
    pub to: &'a [String],
    pub body: &'a str,
    pub attach: &'a [String],
}

/// Reply / reply-all / forward. With `dry_run`, saves the draft unsent.
pub async fn reply(app: &Pigeon, w: Writes, r: Reply<'_>, dry_run: bool) -> Result<DraftOut> {
    if !dry_run {
        w.check()?;
    }
    let added = files(r.attach)?;
    let a = app.find_account(r.account)?;
    let from = match r.from {
        Some(f) => Some(find_sender(app, f).await?),
        None => None,
    };
    let mut d = app.reply(&a, r.message_id, r.kind, from).await?;
    d.html.insert_str(0, &pigeon_core::text::text_to_html(r.body));
    if !r.to.is_empty() {
        d.to = addresses(r.to);
    }
    d.attachments.extend(added);
    if d.to.is_empty() && d.cc.is_empty() {
        return Err(Error::Other("no recipients (forward needs `to`)".into()));
    }
    app.save_draft(&mut d)?;
    if dry_run {
        return Ok(to_drafts(app, &d).await);
    }
    let id = app.send(&d).await?;
    Ok(DraftOut::new(&d, Some(id)))
}

pub fn parse_response(s: &str) -> Result<Response> {
    Ok(match s {
        "accept" | "accepted" | "yes" => Response::Accepted,
        "tentative" | "maybe" => Response::Tentative,
        "decline" | "declined" | "no" => Response::Declined,
        other => return Err(Error::Other(format!("unknown response {other:?} (accept, tentative, decline)"))),
    })
}

pub async fn rsvp(
    app: &Pigeon,
    w: Writes,
    account: &str,
    calendar_id: &str,
    event_id: &str,
    response: &str,
    comment: Option<&str>,
) -> Result<serde_json::Value> {
    w.check()?;
    let a = app.find_account(account)?;
    let r = parse_response(response)?;
    app.rsvp(&a, calendar_id, event_id, r, comment).await?;
    Ok(serde_json::json!({"ok": true, "response": r.as_str()}))
}

pub struct NewEvent<'a> {
    pub account: &'a str,
    pub title: &'a str,
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    pub attendees: &'a [String],
    pub location: Option<&'a str>,
    pub description: Option<&'a str>,
    pub calendar: Option<&'a str>,
    /// "meet" (Google calendars), "zoom" (needs Zoom connected in Coo), or
    /// none.
    pub video: Option<&'a str>,
}

fn parse_video(v: Option<&str>) -> Result<Conferencing> {
    Ok(match v.map(str::trim).unwrap_or("") {
        "" | "none" => Conferencing::None,
        "meet" | "google_meet" | "google-meet" => Conferencing::GoogleMeet,
        "zoom" => Conferencing::Zoom,
        other => return Err(Error::Other(format!("unknown video {other:?} (meet, zoom or none)"))),
    })
}

pub async fn create_event(app: &Pigeon, w: Writes, n: NewEvent<'_>) -> Result<EventOut> {
    w.check()?;
    if n.end <= n.start {
        return Err(Error::Other("end must be after start".into()));
    }
    let a = app.find_account(n.account)?;
    let draft = EventDraft {
        calendar_id: match n.calendar {
            Some(c) => c.to_string(),
            None => app.primary_calendar(&a)?,
        },
        title: n.title.to_string(),
        start_at: n.start,
        end_at: n.end,
        all_day: n.all_day,
        timezone: None,
        location: n.location.map(String::from),
        description: n.description.map(String::from),
        attendees: addresses(n.attendees)
            .into_iter()
            .map(|address| Attendee { address, response: Response::None, optional: false })
            .collect(),
        conferencing: parse_video(n.video)?,
    };
    let e = app.create_event(&a, &draft).await?;
    Ok(EventOut::from(&EventRow { account_id: a.id.clone(), event: e }))
}

pub async fn delete_event(app: &Pigeon, w: Writes, account: &str, calendar_id: &str, event_id: &str) -> Result<()> {
    w.check()?;
    let a = app.find_account(account)?;
    app.delete_event(&a, calendar_id, event_id).await
}

/// What failed, for agents and people: a stable kind plus one plain sentence
/// on what to do. Provider refusals keep the provider's own message (a 403
/// usually names the missing permission).
pub fn describe(e: &Error) -> (&'static str, String) {
    match e {
        e if e.to_string().starts_with(WRITE_BLOCKED) => ("write_blocked", e.to_string()),
        Error::SignInRequired(account) => (
            "sign_in_required",
            format!(
                "The sign-in for {} has expired, and only the user can renew it. Ask them to do this: Open Coo, click Sign in on the bar above the mail list (or Settings › Accounts), then try again.",
                account.split_once(':').map_or(account.as_str(), |(_, email)| email)
            ),
        ),
        Error::TokenStore(msg) => ("sign_in_unavailable", msg.clone()),
        Error::Api { status, url, body } => {
            let who = if url.contains("googleapis.com") {
                "Google"
            } else if url.contains("graph.microsoft.com") {
                "Microsoft"
            } else {
                "The mail server"
            };
            let said = provider_message(body).unwrap_or_else(|| body.chars().take(300).collect());
            let hint = match status {
                401 => " Open Coo and sign in to this account again.",
                403 => " The account may not have granted Coo this permission; signing in again in Coo asks for it.",
                429 => " Too many requests right now; try again in a minute.",
                _ => "",
            };
            ("provider_error", format!("{who} refused the request ({status}): {said}.{hint}"))
        }
        e if e.is_network() => {
            ("network", format!("Couldn't reach the server: {e}. Check the connection and try again."))
        }
        e => ("error", e.to_string()),
    }
}

/// `error.message` from a Google / Microsoft JSON error body.
fn provider_message(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let m =
        v["error"]["message"].as_str().or_else(|| v["error_description"].as_str()).or_else(|| v["error"].as_str())?;
    Some(m.trim().trim_end_matches('.').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachments_are_saved_only_into_ordinary_home_folders() {
        let home = std::env::temp_dir().join(format!("coo-save-test-{}", std::process::id()));
        for d in ["Downloads/x", "Library/LaunchAgents", ".ssh", "data"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        let home = home.canonicalize().unwrap();
        let data = home.join("data");
        let p = |x: &str| home.join(x).to_string_lossy().into_owned();
        let ok = |x: &str| save_folder_in(&p(x), Some(&home), Some(&data));
        assert_eq!(ok("Downloads").unwrap(), home.join("Downloads"));
        assert!(ok("Downloads/x").is_ok());
        assert!(ok("Library/LaunchAgents").is_err());
        assert!(ok(".ssh").is_err());
        assert!(ok("data").is_err());
        assert!(ok("missing").is_err());
        assert!(save_folder_in("Downloads", Some(&home), Some(&data)).unwrap_err().to_string().contains("full path"));
        assert!(save_folder_in("/tmp", Some(&home), Some(&data)).is_err());
        // A link from an ordinary folder into a refused one is followed.
        std::os::unix::fs::symlink(home.join("Library/LaunchAgents"), home.join("Downloads/la")).unwrap();
        assert!(ok("Downloads/la").is_err());
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn attachments_must_be_full_paths_to_files_outside_the_data_folder() {
        let dir = std::env::temp_dir().join(format!("coo-attach-test-{}", std::process::id()));
        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let ok = dir.join("report.pdf");
        std::fs::write(&ok, b"pdf").unwrap();
        std::fs::write(data.join("tokens.json"), b"{}").unwrap();
        let data = data.canonicalize().unwrap();
        let p = |x: &std::path::Path| x.to_string_lossy().into_owned();

        let got = files_outside(&[p(&ok)], Some(&data)).unwrap();
        assert_eq!(got[0].name, "report.pdf");
        assert!(files_outside(&["report.pdf".into()], Some(&data)).unwrap_err().to_string().contains("full path"));
        assert!(files_outside(&[p(&dir)], Some(&data)).unwrap_err().to_string().contains("not a file"));
        assert!(files_outside(&[p(&dir.join("missing.pdf"))], Some(&data)).is_err());
        // Also through a path that leads in from outside.
        let sneaky = p(&dir.join("data/../data/tokens.json"));
        assert!(files_outside(&[sneaky], Some(&data)).unwrap_err().to_string().contains("data folder"));
        // Downloaded attachments can be forwarded.
        std::fs::create_dir_all(data.join("attachments/a/b")).unwrap();
        std::fs::write(data.join("attachments/a/b/scan.pdf"), b"pdf").unwrap();
        assert!(files_outside(&[p(&data.join("attachments/a/b/scan.pdf"))], Some(&data)).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A draft is found by its id or its server copy's id; deleting needs
    /// writes allowed and removes it (no server copy: no network).
    #[tokio::test]
    async fn saved_drafts_are_found_and_deleted() {
        let dir = std::env::temp_dir().join(format!("coo-drafts-{}", pigeon_core::auth::random_token(4)));
        std::fs::create_dir_all(&dir).unwrap();
        let app = Pigeon::open_with(dir.clone(), pigeon_core::tokens::TokenStore::File(dir.join("t.json"))).unwrap();
        let account = Account {
            id: Account::make_id(ProviderKind::Google, "me@x.com"),
            provider: ProviderKind::Google,
            email: "me@x.com".into(),
            display_name: "Me".into(),
        };
        app.store().upsert_account(&account).unwrap();
        let from = Sender { account_id: account.id.clone(), address: Address::new(None, "me@x.com") };
        let mut d = Draft::new(from, 1);
        app.save_draft(&mut d).unwrap();
        assert_eq!(find_draft(&app, &d.id).await.unwrap().id, d.id);
        assert!(find_draft(&app, "nope").await.is_err());
        let ro = Writes { allowed: false, reason: "x" };
        assert!(delete_draft(&app, ro, &d.id).await.is_err());
        assert!(app.store().draft(&d.id).unwrap().is_some());
        delete_draft(&app, Writes { allowed: true, reason: "" }, &d.id).await.unwrap();
        assert!(app.store().draft(&d.id).unwrap().is_none());
        std::fs::remove_dir_all(dir).ok();
    }

    /// The attachment list comes from the stored body and a file Coo already
    /// has needs no network; unknown ids are refused.
    #[tokio::test]
    async fn downloads_a_cached_attachment() {
        let dir = std::env::temp_dir().join(format!("coo-download-{}", pigeon_core::auth::random_token(4)));
        std::fs::create_dir_all(dir.join("attachments")).unwrap();
        let app = Pigeon::open_with(dir.clone(), pigeon_core::tokens::TokenStore::File(dir.join("t.json"))).unwrap();
        let account = Account {
            id: Account::make_id(ProviderKind::Google, "me@x.com"),
            provider: ProviderKind::Google,
            email: "me@x.com".into(),
            display_name: "Me".into(),
        };
        let file = dir.join("attachments/report.pdf");
        std::fs::write(&file, b"pdf!").unwrap();
        {
            let mut st = app.store();
            st.upsert_account(&account).unwrap();
            let h = MessageHeader { id: "m".into(), thread_id: "t".into(), ..Default::default() };
            st.apply_mail(&account.id, "f", &[MailChange::Upsert(h)], "1").unwrap();
            let body = StoredBody {
                text: Some("see attached".into()),
                attachments: vec![StoredAttachment {
                    meta: AttachmentMeta {
                        id: "a1".into(),
                        name: "report.pdf".into(),
                        content_type: Some("application/pdf".into()),
                        ..Default::default()
                    },
                    local_path: Some(file.to_string_lossy().into_owned()),
                }],
                ..Default::default()
            };
            assert!(st.save_body(&account.id, "m", &body).unwrap());
        }
        let got = download_attachment(&app, "me@x.com", "m", "a1", None).await.unwrap();
        assert_eq!(got.path, file.to_string_lossy());
        assert_eq!((got.name.as_str(), got.size), ("report.pdf", Some(4)));
        assert!(
            download_attachment(&app, "me@x.com", "m", "nope", None)
                .await
                .unwrap_err()
                .to_string()
                .contains("no attachment")
        );
        assert!(download_attachment(&app, "me@x.com", "m", "a1", Some("/tmp")).await.is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    fn now() -> chrono::DateTime<Local> {
        Local.with_ymd_and_hms(2026, 10, 23, 15, 30, 0).unwrap()
    }

    #[test]
    fn relative_and_absolute_times() {
        let n = now();
        let ms = |y, m, d, h, mi| Local.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap().timestamp_millis();
        assert_eq!(parse_when("now", n).unwrap(), n.timestamp_millis());
        assert_eq!(parse_when("today", n).unwrap(), ms(2026, 10, 23, 0, 0));
        assert_eq!(parse_when("tomorrow", n).unwrap(), ms(2026, 10, 24, 0, 0));
        assert_eq!(parse_when("+2d", n).unwrap(), ms(2026, 10, 25, 15, 30));
        assert_eq!(parse_when("-6h", n).unwrap(), ms(2026, 10, 23, 9, 30));
        assert_eq!(parse_when("+1w", n).unwrap(), ms(2026, 10, 30, 15, 30));
        assert_eq!(parse_when("2026-11-01", n).unwrap(), ms(2026, 11, 1, 0, 0));
        assert_eq!(parse_when("2026-11-01T09:15", n).unwrap(), ms(2026, 11, 1, 9, 15));
        assert_eq!(parse_when("2026-11-01T09:15:00Z", n).unwrap(), 1_793_524_500_000);
        assert!(parse_when("next tuesday", n).is_err());
        assert!(parse_when("+3x", n).is_err());
    }

    #[test]
    fn errors_say_what_failed() {
        let blocked = Error::Other(format!("{WRITE_BLOCKED}: server is read-only (start it with --allow-write)"));
        assert_eq!(describe(&blocked).0, "write_blocked");
        let (kind, msg) = describe(&Error::SignInRequired("google:a@x.com".into()));
        assert_eq!(kind, "sign_in_required");
        assert!(msg.contains("a@x.com") && msg.contains("Open Coo"), "{msg}");
        let body = r#"{"error":{"code":403,"message":"Request had insufficient authentication scopes.","status":"PERMISSION_DENIED"}}"#;
        let (kind, msg) = describe(&Error::Api {
            status: 403,
            url: "https://gmail.googleapis.com/gmail/v1/users/me/messages/send".into(),
            body: body.into(),
        });
        assert_eq!(kind, "provider_error");
        assert!(
            msg.starts_with("Google refused the request (403): Request had insufficient authentication scopes."),
            "{msg}"
        );
        assert!(msg.contains("permission"), "{msg}");
        let (kind, msg) = describe(&Error::TokenStore(pigeon_core::broker::APP_NOT_RUNNING.into()));
        assert_eq!(kind, "sign_in_unavailable");
        assert!(msg.contains("Open Coo"));
    }

    #[test]
    fn write_policy() {
        assert!(Writes::for_mcp(false).check().unwrap_err().to_string().starts_with(WRITE_BLOCKED));
        assert!(Writes::for_mcp(true).check().is_ok() || readonly_env());
        assert!(parse_response("maybe").is_ok() && parse_response("sure").is_err());
    }
}
