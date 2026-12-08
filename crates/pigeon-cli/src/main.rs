//! `coo` — command-line access to the engine, for people and agents.
//!
//! Every command takes `--json` for machine-readable output (shapes in
//! `out.rs`). Writes from a non-interactive caller need `--yes`;
//! `PIGEON_AGENT_READONLY=1` blocks them entirely. `coo mcp` serves the
//! same operations over the Model Context Protocol.
//!
//! Exit codes: 0 ok, 1 error, 2 usage, 3 sign-in required, 4 write blocked.

mod dev;
mod guide;
mod mcp;
mod mcp_relay;
mod ops;
mod out;
mod rules;
mod watch;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use pigeon_core::compose::ReplyKind;
use pigeon_core::model::ProviderKind;
use pigeon_engine::{Pigeon, agent_setup};
use serde::Serialize;

use crate::ops::Writes;
use crate::out::*;

#[derive(Parser)]
#[command(
    name = "coo",
    before_help = "AI agents: run `coo agent-help` first (or use `coo mcp`).",
    about = "Coo mail + calendar from the command line",
    after_help = "Agents: add --json for structured output; writes need --yes when not run from a terminal; \
                  `coo mcp` starts an MCP server (read-only unless --allow-write)."
)]
struct Cli {
    /// Machine-readable JSON on stdout (errors too, with a non-zero exit code).
    #[arg(long, global = true)]
    json: bool,
    /// Allow writes (send, act, rsvp, ...) from a non-interactive caller.
    #[arg(long, global = true)]
    yes: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Sign in to an account (microsoft | google) in the browser.
    /// Sign in: microsoft | google (browser) or icloud (app-specific
    /// password, prompted without echo or read from PIGEON_ICLOUD_PASSWORD).
    Login {
        provider: String,
        /// iCloud address (prompted if omitted); for Google and Microsoft,
        /// pre-fills the sign-in page.
        #[arg(long)]
        email: Option<String>,
    },
    /// Remove an account and its local data.
    Logout { account: String },
    /// List signed-in accounts.
    Accounts,
    /// Pull new mail and events (one account, or all concurrently).
    Sync { account: Option<String> },
    /// An account's folders/labels with unread/total counts.
    Folders { account: String },
    /// List a mailbox. Folder is a role across accounts (inbox, sent, drafts,
    /// trash, spam, archive, starred, important) or, with --account, a name/id.
    Ls {
        #[arg(short, long)]
        account: Option<String>,
        #[arg(short, long, default_value = "inbox")]
        folder: String,
        /// Group into conversations.
        #[arg(short, long)]
        threads: bool,
        #[arg(long)]
        unread: bool,
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: u32,
    },
    /// Search: free text plus from: to: has:attachment is:unread is:flagged
    /// in: account: before: after:
    Search {
        query: Vec<String>,
        /// Also ask the servers for older matches.
        #[arg(long)]
        server: bool,
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: u32,
    },
    /// One message with its plain-text body (fetched on first use).
    #[command(alias = "show")]
    Get {
        account: String,
        message_id: String,
        #[arg(long, default_value_t = 20_000)]
        max_chars: usize,
    },
    /// A whole conversation, oldest first, with bodies.
    Thread {
        account: String,
        thread_id: String,
        #[arg(long, default_value_t = 20_000)]
        max_chars: usize,
    },
    /// Download an attachment and print its local path.
    Attachment {
        account: String,
        message_id: String,
        attachment_id: String,
        /// Also copy it into this folder (in your home folder), under a free name.
        #[arg(long)]
        save_to: Option<String>,
    },
    /// Events in a range. Times: now, today, tomorrow, +7d, -6h, YYYY-MM-DD,
    /// YYYY-MM-DDTHH:MM, RFC 3339.
    #[command(alias = "events")]
    Agenda {
        #[arg(long, default_value = "now")]
        from: String,
        #[arg(long, default_value = "+7d")]
        to: String,
        #[arg(short, long)]
        account: Option<String>,
    },
    /// Busy intervals for people, as seen by one of your accounts.
    Freebusy {
        account: String,
        #[arg(value_delimiter = ',')]
        emails: Vec<String>,
        #[arg(long, default_value = "now")]
        from: String,
        #[arg(long, default_value = "+1d")]
        to: String,
    },
    /// Every address you can send from (all accounts + aliases).
    Senders,
    /// Change messages: read | unread | flag | unflag | archive | trash | delete_forever | move | spam | not_spam | phishing.
    Act {
        action: String,
        account: String,
        message_ids: Vec<String>,
        /// Target folder/label (name, id or role) for `move`.
        #[arg(long)]
        to: Option<String>,
        /// Folder being viewed (Gmail `move` removes this label).
        #[arg(long)]
        from: Option<String>,
    },
    /// Undo an action by its handle.
    Undo { account: String, handle: i64 },
    /// Compose and send a new message.
    Send {
        /// Sender address (see `senders`).
        #[arg(long)]
        from: String,
        #[arg(long, value_delimiter = ',')]
        to: Vec<String>,
        #[arg(long, value_delimiter = ',')]
        cc: Vec<String>,
        #[arg(long, value_delimiter = ',')]
        bcc: Vec<String>,
        #[arg(long, default_value = "")]
        subject: String,
        /// Plain text; each line becomes an auto-direction paragraph.
        #[arg(long)]
        body: String,
        #[arg(long)]
        attach: Vec<String>,
        /// Save a draft instead of sending.
        #[arg(long)]
        dry_run: bool,
    },
    /// Reply / reply-all / forward, optionally from another account's address.
    Reply {
        account: String,
        message_id: String,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        forward: bool,
        #[arg(long)]
        from: Option<String>,
        /// Recipients (required for --forward).
        #[arg(long, value_delimiter = ',')]
        to: Vec<String>,
        #[arg(long)]
        body: String,
        /// A local file to attach (repeat for more).
        #[arg(long)]
        attach: Vec<String>,
        /// Save a draft instead of sending.
        #[arg(long)]
        dry_run: bool,
    },
    /// Send a saved draft (its draft_id, or the message id of a draft in Drafts).
    DraftSend { draft_id: String },
    /// Delete a saved draft, here and in the account's Drafts folder.
    DraftDelete { draft_id: String },
    /// Wait for new mail and print one line per message that matches (with
    /// --json, one JSON object per line). Runs until stopped (`coo unwatch`)
    /// or, with --once, until the first match. For background monitoring:
    /// Coo syncs, the watch only reads what arrives. Repeat a flag to match
    /// any of its values; different flags must all match.
    Watch {
        /// A conversation (thread id from ls/search/get).
        #[arg(long = "thread")]
        threads: Vec<String>,
        /// Sender address, or part of one (`@acme.com`).
        #[arg(long)]
        from: Vec<String>,
        /// Text the subject contains.
        #[arg(long = "subject")]
        subjects: Vec<String>,
        /// Account id or address (part matches).
        #[arg(long = "account")]
        accounts: Vec<String>,
        /// Also report mail you send yourself.
        #[arg(long)]
        include_mine: bool,
        /// Stop after the first match.
        #[arg(long)]
        once: bool,
    },
    /// Save a watch in Coo: matching new mail goes to Needs you while Coo
    /// runs, even with no agent open. Same filters as `watch`.
    WatchAdd {
        #[arg(long)]
        name: String,
        #[arg(long = "thread")]
        threads: Vec<String>,
        #[arg(long)]
        from: Vec<String>,
        #[arg(long = "subject")]
        subjects: Vec<String>,
        #[arg(long = "account")]
        accounts: Vec<String>,
        /// What the user wants done with a match.
        #[arg(long, default_value = "")]
        note: String,
        /// Also show a notification for each match.
        #[arg(long)]
        notify: bool,
        /// Stop watching after this many days.
        #[arg(long)]
        days: Option<i64>,
    },
    /// Saved watches and running `watch` streams.
    Watches,
    /// Make a mail rule: new mail that matches is handled as it arrives.
    /// Saved as a Gmail filter or Outlook rule when the server can run it,
    /// else applied by Coo. Repeat a condition flag to match any of its
    /// values; different flags must all match.
    RuleAdd {
        #[arg(long, default_value = "")]
        name: String,
        /// One account (id or address); all accounts when left out.
        #[arg(long)]
        account: Option<String>,
        /// Sender address, `@domain`, or part of an address or name.
        #[arg(long)]
        from: Vec<String>,
        #[arg(long)]
        to: Vec<String>,
        #[arg(long)]
        subject: Vec<String>,
        /// Words in the subject or message.
        #[arg(long)]
        words: Vec<String>,
        #[arg(long)]
        has_attachment: bool,
        /// archive | read | star | trash | quiet | needs_you (repeatable).
        #[arg(long = "do", required = true)]
        actions: Vec<String>,
        /// Add this label (Gmail) or move to this folder.
        #[arg(long)]
        label: Option<String>,
        /// Also do it now to matching mail in the inbox.
        #[arg(long)]
        apply_now: bool,
    },
    /// Mail rules, with where each runs.
    Rules,
    /// Remove a mail rule (and its Gmail filter or Outlook rule).
    RuleRemove { id: String },
    /// Remove a saved watch or stop a running stream by id, or stop every
    /// stream with --all.
    Unwatch {
        id: Option<String>,
        #[arg(long)]
        all: bool,
    },
    /// What needs the user: mail the saved watches caught, newest first.
    NeedsYou {
        /// Also items done in the last day.
        #[arg(long)]
        all: bool,
    },
    /// Mark a Needs-you item done, saying what was done.
    Done {
        id: i64,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Create an event (invites are sent to attendees).
    EventCreate {
        account: String,
        #[arg(long)]
        title: String,
        /// Start (see `agenda` for formats; a date with --all-day).
        #[arg(long)]
        start: String,
        /// Minutes (timed) or days (all-day).
        #[arg(long, default_value_t = 30)]
        duration: i64,
        #[arg(long)]
        all_day: bool,
        #[arg(long, value_delimiter = ',')]
        attendees: Vec<String>,
        #[arg(long)]
        location: Option<String>,
        #[arg(long)]
        description: Option<String>,
        /// Calendar id (default: the account's primary calendar).
        #[arg(long)]
        calendar: Option<String>,
        /// Add a video call: meet (Google calendars) or zoom (Zoom connected in Coo).
        #[arg(long)]
        video: Option<String>,
    },
    /// Delete an event (cancels it for attendees if you organize it).
    EventDelete { account: String, calendar_id: String, event_id: String },
    /// Answer an invitation: accept | tentative | decline.
    Rsvp {
        account: String,
        calendar_id: String,
        event_id: String,
        response: String,
        #[arg(long)]
        comment: Option<String>,
    },
    /// Developer tools (synthetic store, benchmarks).
    #[command(hide = true)]
    Dev {
        #[command(subcommand)]
        cmd: DevCmd,
    },
    /// Serve mail and calendar over MCP on stdio (for Claude and other agents).
    Mcp {
        /// Expose write tools (mail actions, reply/send, RSVP, create event).
        #[arg(long)]
        allow_write: bool,
    },
    /// Print the guide for AI agents: workflow, commands, JSON shapes, rules.
    AgentHelp,
    /// Print the MCP config for an agent (absolute path + required env).
    McpConfig {
        /// claude-code (terminal) | claude-code-desktop | claude-desktop
        #[arg(long, default_value = "claude-code")]
        client: String,
        /// Include write tools (--allow-write).
        #[arg(long)]
        allow_write: bool,
    },
    /// Install the Claude Code skill (~/.claude/skills/coo/SKILL.md).
    InstallSkill {
        /// Skill directory (default ~/.claude/skills/coo).
        #[arg(long)]
        dir: Option<std::path::PathBuf>,
        /// Replace an existing, different SKILL.md.
        #[arg(long)]
        force: bool,
    },
    /// Check setup: data dir, accounts, sign-in storage access, client ids.
    /// Run once in Terminal to approve Keychain access for this binary.
    Doctor,
    /// Send a test error to Sentry (verifies PIGEON_SENTRY_DSN + scrubbing).
    TelemetryTest,
}

#[derive(Subcommand)]
enum DevCmd {
    /// Fill PIGEON_DATA_DIR with a large synthetic mailbox.
    Seed {
        #[arg(long, default_value_t = 100_000)]
        messages: usize,
        #[arg(long, default_value_t = 5)]
        accounts: usize,
        #[arg(long, default_value_t = 3000)]
        events: usize,
    },
    /// Time the store's hot paths against PIGEON_DATA_DIR.
    Bench {
        #[arg(long, default_value_t = 50)]
        runs: usize,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    // Agents read stdout; keep stderr quiet unless RUST_LOG says otherwise.
    let quiet = cli.json || matches!(cli.cmd, Cmd::Mcp { .. });
    let _telemetry = pigeon_engine::telemetry::init(
        concat!("coo-cli@", env!("CARGO_PKG_VERSION")),
        if quiet { "warn" } else { "warn,pigeon=info" },
    );
    let json = cli.json;
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let (code, _) = classify(&e);
            let (kind, message) = ops::describe(&e);
            if json {
                let err = serde_json::json!({ "error": { "kind": kind, "message": message } });
                println!("{err}");
            } else {
                eprintln!("error: {message}");
            }
            ExitCode::from(code)
        }
    }
}

/// Setup checks. Reading each sign-in from a terminal is also how a Keychain
/// "allow access" prompt gets answered once for this binary.
fn doctor(app: &Pigeon, exe: &std::path::Path) -> serde_json::Value {
    let mut checks = Vec::new();
    let mut check = |name: &str, ok: bool, detail: String| {
        checks.push(serde_json::json!({"name": name, "ok": ok, "detail": detail}));
    };
    check("binary", true, exe.display().to_string());
    check("data dir", app.data_dir.join("pigeon.db").exists(), app.data_dir.display().to_string());
    let accounts = app.accounts().unwrap_or_default();
    check(
        "accounts",
        !accounts.is_empty(),
        if accounts.is_empty() {
            "none yet: run `coo login google|microsoft`".into()
        } else {
            accounts.len().to_string()
        },
    );
    check("token store", true, app.token_store_kind().to_string());
    if app.uses_broker() {
        match pigeon_engine::broker::ping(app) {
            Ok(v) => check("Coo app", true, format!("running (version {v}), sharing sign-ins")),
            Err(_) => check("Coo app", false, "not running: open Coo so agents can use your sign-ins".into()),
        }
    }
    for a in &accounts {
        match app.has_sign_in(a) {
            Ok(true) => check(&format!("sign-in {}", a.email), true, "stored and readable".into()),
            Ok(false) => check(
                &format!("sign-in {}", a.email),
                false,
                format!("missing: run `coo login {}`", a.provider.as_str()),
            ),
            Err(e) => check(&format!("sign-in {}", a.email), false, e.to_string()),
        }
    }
    // iCloud signs in with an app-specific password: no client id.
    let mut providers: Vec<ProviderKind> =
        accounts.iter().map(|a| a.provider).filter(|p| *p != ProviderKind::ICloud).collect();
    providers.sort_by_key(|p| p.as_str());
    providers.dedup();
    for p in providers {
        let ok = pigeon_core::auth::OAuthApp::from_env(p).is_ok();
        check(
            &format!("{} client id", p.as_str()),
            ok,
            if ok { "configured".into() } else { "not set: sign-ins can't refresh (see README)".into() },
        );
    }
    let ok = checks.iter().all(|c| c["ok"].as_bool().unwrap_or(false));
    serde_json::json!({"ok": ok, "checks": checks})
}

fn classify(e: &pigeon_core::Error) -> (u8, &'static str) {
    match e {
        pigeon_core::Error::SignInRequired(_) => (3, "sign_in_required"),
        e if e.to_string().starts_with(ops::WRITE_BLOCKED) => (4, "write_blocked"),
        _ => (1, "error"),
    }
}

/// Print `value` as JSON, or with the human formatter.
fn emit<T: Serialize>(json: bool, value: &T, human: impl FnOnce(&T)) {
    if json {
        println!("{}", serde_json::to_string_pretty(value).unwrap_or_default());
    } else {
        human(value);
    }
}

async fn run(cli: Cli) -> pigeon_core::Result<()> {
    let json = cli.json;
    let w = Writes::for_cli(cli.yes);
    if let Cmd::TelemetryTest = cli.cmd {
        if !pigeon_engine::telemetry::enabled() {
            return Err(pigeon_core::Error::Other("telemetry is off: set PIGEON_SENTRY_DSN".into()));
        }
        // The address below must arrive anonymized (<email:…>) in Sentry.
        tracing::error!(
            account = "microsoft:test@example.com",
            "telemetry test from pigeon-cli (scrub check: test@example.com)"
        );
        println!("sent a test error; check Sentry for “telemetry test from pigeon-cli”");
        return Ok(());
    }
    if let Cmd::AgentHelp = cli.cmd {
        print!("{}", guide::agent_help());
        return Ok(());
    }
    let exe = std::env::current_exe().and_then(std::fs::canonicalize)?;
    if let Cmd::InstallSkill { dir, force } = &cli.cmd {
        let (path, changed) = agent_setup::install_skill(dir.clone(), &exe, *force)?;
        let note = "Claude Code picks up new skills in the running session; restart it if the skills folder is new.";
        emit(json, &serde_json::json!({"path": path, "changed": changed, "note": note}), |_| {
            println!("{} {}\n{note}", if changed { "Installed" } else { "Already up to date:" }, path.display())
        });
        return Ok(());
    }
    if let Cmd::Dev { cmd } = &cli.cmd {
        let db = pigeon_core::paths::data_dir()?.join("pigeon.db");
        return match cmd {
            DevCmd::Seed { messages, accounts, events } => dev::seed(&db, *messages, *accounts, *events),
            DevCmd::Bench { runs } => dev::bench(&db, (*runs).max(3)),
        };
    }
    // The agent talks to a relay that restarts the real server if it dies.
    if matches!(cli.cmd, Cmd::Mcp { .. }) && std::env::var_os(mcp_relay::WORKER).is_none() {
        return mcp_relay::run().await;
    }
    // Sign-ins come from the running app (no Keychain prompts for agents).
    // Only a person at a terminal may fall back to the Keychain directly.
    let interactive = {
        use std::io::IsTerminal;
        !matches!(cli.cmd, Cmd::Mcp { .. }) && std::io::stdin().is_terminal()
    };
    let app = Pigeon::open_helper(interactive)?;
    let now = chrono::Local::now();
    match cli.cmd {
        Cmd::TelemetryTest | Cmd::AgentHelp | Cmd::InstallSkill { .. } => unreachable!(),
        Cmd::McpConfig { client, allow_write } => {
            let c = agent_setup::Client::parse(&client).ok_or_else(|| {
                pigeon_core::Error::Other(format!(
                    "unknown client {client:?} (claude-code, claude-code-desktop, claude-desktop)"
                ))
            })?;
            let setup = agent_setup::Setup::detect(exe, allow_write, app.token_store_kind());
            let snippet = match c {
                agent_setup::Client::ClaudeCodeCli => setup.claude_code_command(),
                other => setup.config_json(other),
            };
            let target = match c {
                agent_setup::Client::ClaudeCodeCli => "run in a terminal",
                agent_setup::Client::ClaudeCodeDesktop => {
                    "merge into ~/.claude.json (top-level \"mcpServers\"; shared by Claude Code's terminal and desktop app)"
                }
                agent_setup::Client::ClaudeDesktop => {
                    "merge into ~/Library/Application Support/Claude/claude_desktop_config.json"
                }
            };
            let agent = agent_setup::Agent::from_client(c);
            let status = agent_setup::Status::of(agent, &agent_setup::existing_entries());
            let mut notes = setup.notes();
            notes.extend(agent_setup::status_note(agent, status, allow_write));
            emit(
                json,
                &serde_json::json!({
                    "client": client, "snippet": snippet, "where": target, "notes": notes,
                    "status": status.label(allow_write),
                }),
                |_| {
                    println!("{snippet}");
                    eprintln!("\n# {target}; then restart the client.");
                    for n in &notes {
                        eprintln!("# {n}");
                    }
                },
            );
        }
        Cmd::Watch { threads, from, subjects, accounts, include_mine, once } => {
            let filters = watch::Filters { threads, from, subjects, accounts, include_mine };
            watch::run(&app, json, filters, once).await?;
        }
        Cmd::WatchAdd { name, threads, from, subjects, accounts, note, notify, days } => {
            let filters = watch::Filters { threads, from, subjects, accounts, include_mine: false };
            let until = days.map(|d| pigeon_core::now_ms() + d.max(1) * 86_400_000);
            let w = watch::add_watch(&app, &name, filters, &note, notify, until, "Your assistant")?;
            emit(json, &w, |w| println!("Watching: {} ({})", w.name, w.id));
        }
        Cmd::RuleAdd { name, account, from, to, subject, words, has_attachment, actions, label, apply_now } => {
            let spec =
                rules::Spec { name, account, from, to, subject, words, has_attachment, actions, label, apply_now };
            let v = rules::add(&app, w, &spec, "Your assistant").await?;
            emit(json, &v, |v| {
                println!(
                    "Rule saved: {} ({}), runs as: {}",
                    v["rule"]["name"].as_str().unwrap_or_default(),
                    v["rule"]["id"].as_str().unwrap_or_default(),
                    v["rule"]["runs"].as_str().unwrap_or_default()
                );
                if let Some(n) = v["applied_now"].as_u64().filter(|n| *n > 0) {
                    println!("Also done to {n} messages in the inbox.");
                }
            });
        }
        Cmd::Rules => emit(json, &rules::list(&app)?, |v| {
            for r in v {
                println!("{}  {}  [{}]  {} → {}", r.id, r.name, r.runs, r.when, r.then);
            }
        }),
        Cmd::RuleRemove { id } => {
            let v = rules::remove(&app, w, &id).await?;
            emit(json, &v, |_| println!("Removed {id}"));
        }
        Cmd::Watches => {
            let all = watch::all(&app)?;
            emit(json, &all, |v| {
                for w in v["saved"].as_array().into_iter().flatten() {
                    println!(
                        "{}  {}  {}",
                        w["id"].as_str().unwrap_or_default(),
                        w["name"].as_str().unwrap_or_default(),
                        w["filters"]
                    );
                }
                for w in v["running"].as_array().into_iter().flatten() {
                    println!(
                        "{}  (running since {})  {}",
                        w["id"].as_str().unwrap_or_default(),
                        w["started_at"].as_str().unwrap_or_default(),
                        w["filters"]
                    );
                }
            });
        }
        Cmd::Unwatch { id, all } => {
            if id.is_none() && !all {
                return Err(pigeon_core::Error::Other("give a watch id (see `coo watches`) or --all".into()));
            }
            let done = watch::remove(&app, id.as_deref().filter(|_| !all))?;
            emit(json, &done, |v| println!("{v}"));
        }
        Cmd::NeedsYou { all } => {
            let items = watch::needs_you(&app, all)?;
            emit(json, &items, |items| {
                if items.is_empty() {
                    println!("Nothing needs you.");
                }
                for n in items {
                    let from = n.message.from.as_ref().map(|a| a.email.as_str()).unwrap_or_default();
                    println!(
                        "{}  [{}]  {from}: {}{}",
                        n.id,
                        n.watch,
                        n.message.subject,
                        if n.done { "  (done)" } else { "" }
                    );
                }
            });
        }
        Cmd::Done { id, note } => {
            let v = watch::mark_done(&app, id, &note, "Your assistant")?;
            emit(json, &v, |_| println!("Done."));
        }
        Cmd::Doctor => {
            let report = doctor(&app, &exe);
            let ok = report["ok"].as_bool().unwrap_or(false);
            emit(json, &report, |r| {
                for check in r["checks"].as_array().into_iter().flatten() {
                    println!(
                        "{} {}: {}",
                        if check["ok"].as_bool().unwrap_or(false) { "✓" } else { "✗" },
                        check["name"].as_str().unwrap_or_default(),
                        check["detail"].as_str().unwrap_or_default()
                    );
                }
            });
            if !ok {
                return Err(pigeon_core::Error::Other("doctor found problems (see above)".into()));
            }
        }
        Cmd::Dev { .. } => unreachable!(),
        Cmd::Mcp { allow_write } => mcp::serve(app, allow_write).await?,
        Cmd::Login { provider, email } => {
            let kind = ProviderKind::parse(&provider)
                .ok_or_else(|| pigeon_core::Error::Other(format!("unknown provider {provider:?}")))?;
            let account = if kind == ProviderKind::ICloud {
                let (email, password) = icloud_credentials(email)?;
                app.login_password(kind, &email, &password).await?
            } else {
                app.login(kind, email.as_deref(), |url| {
                    eprintln!("Opening the browser to sign in. If it does not open, visit:\n{url}\n")
                })
                .await?
            };
            emit(json, &AccountOut::from(&account), |a| println!("Signed in as {} ({})", a.email, a.id));
        }
        Cmd::Logout { account } => {
            w.check()?;
            let a = app.find_account(&account)?;
            app.logout(&a.id)?;
            emit(json, &serde_json::json!({"removed": a.id}), |_| println!("Removed {}", a.email));
        }
        Cmd::Accounts => emit(json, &ops::accounts(&app)?, |v| {
            for a in v {
                println!("{:<10} {:<36} {}", a.provider, a.email, a.name);
            }
        }),
        Cmd::Sync { account } => {
            let started = std::time::Instant::now();
            let reports = ops::sync(&app, account.as_deref()).await?;
            emit(json, &reports, |v| {
                for r in v {
                    let part = |name: &str, p: &SyncPartOut| match &p.error {
                        None => println!("{}: {name} {}", r.account, p.stats),
                        Some(e) => println!("{}: {name} FAILED: {e}", r.account),
                    };
                    part("mail", &r.mail);
                    part("calendar", &r.calendar);
                }
                println!("done in {:.1}s", started.elapsed().as_secs_f64());
            });
        }
        Cmd::Folders { account } => emit(json, &ops::folders(&app, &account)?, |v| {
            for f in v {
                println!("{:>6} {:>6}  {:<10} {:<32} {}", f.unread, f.total, f.role.unwrap_or(""), f.name, f.id);
            }
        }),
        Cmd::Ls { account, folder, threads, unread, limit } => {
            match ops::list(&app, account.as_deref(), &folder, threads, unread, limit)? {
                ops::Listing::Threads(t) => emit(json, &t, |v| {
                    for t in v {
                        let count = if t.message_count > 1 { format!("({})", t.message_count) } else { String::new() };
                        println!(
                            "{} {} {:<28} {:<5} {}  {}  {}",
                            if t.unread_count > 0 { '*' } else { ' ' },
                            short_time(&t.latest.received_at),
                            clip(&t.participants.join(", "), 28),
                            count,
                            clip(&t.subject, 60),
                            short_account(&t.account),
                            t.thread_id
                        );
                    }
                }),
                ops::Listing::Messages(m) => emit(json, &m, |v| v.iter().for_each(print_message)),
            }
        }
        Cmd::Search { query, server, limit } => {
            emit(json, &ops::search(&app, &query.join(" "), server, limit).await?, |v| v.iter().for_each(print_message))
        }
        Cmd::Get { account, message_id, max_chars } => {
            emit(json, &ops::get_message(&app, &account, &message_id, max_chars).await?, print_full)
        }
        Cmd::Thread { account, thread_id, max_chars } => {
            emit(json, &ops::get_thread(&app, &account, &thread_id, max_chars).await?, |v| {
                for m in v {
                    print_full(m);
                    println!("{}", "-".repeat(72));
                }
            })
        }
        Cmd::Attachment { account, message_id, attachment_id, save_to } => {
            let f = ops::download_attachment(&app, &account, &message_id, &attachment_id, save_to.as_deref()).await?;
            emit(json, &f, |f| println!("{}", f.path));
        }
        Cmd::Agenda { from, to, account } => {
            let (from, to) = (ops::parse_when(&from, now)?, ops::parse_when(&to, now)?);
            emit(json, &ops::agenda(&app, from, to, account.as_deref())?, |v| {
                for e in v {
                    let time = if e.all_day { format!("{}  all-day", e.start) } else { short_time(&e.start) };
                    println!(
                        "{}  {:<50} {:<9} {:<7} {}  {} {}",
                        time,
                        clip(&e.title, 50),
                        e.my_response,
                        if e.online_url.is_some() { "[video]" } else { "" },
                        short_account(&e.account),
                        e.calendar_id,
                        e.id
                    );
                }
            })
        }
        Cmd::Freebusy { account, emails, from, to } => {
            let (from, to) = (ops::parse_when(&from, now)?, ops::parse_when(&to, now)?);
            emit(json, &ops::free_busy(&app, &account, &emails, from, to).await?, |v| {
                for b in v {
                    let spans: Vec<String> =
                        b.busy.iter().map(|s| format!("{}–{}", short_time(&s.start), short_time(&s.end))).collect();
                    println!("{}: {}", b.email, if spans.is_empty() { "free".into() } else { spans.join(", ") });
                }
            })
        }
        Cmd::Senders => {
            let senders: Vec<serde_json::Value> = app
                .senders()
                .await?
                .into_iter()
                .map(|s| serde_json::json!({"email": s.address.email, "name": s.address.name, "account": s.account_id}))
                .collect();
            emit(json, &senders, |v| {
                for s in v {
                    println!(
                        "{:<40} {:<24} {}",
                        s["email"].as_str().unwrap_or_default(),
                        s["name"].as_str().unwrap_or_default(),
                        s["account"].as_str().unwrap_or_default()
                    );
                }
            });
        }
        Cmd::Act { action, account, message_ids, to, from } => {
            let r = ops::act(&app, w, &account, &message_ids, &action, to.as_deref(), from.as_deref()).await?;
            emit(json, &r, print_act);
        }
        Cmd::Undo { account, handle } => emit(json, &ops::undo(&app, w, &account, handle).await?, print_act),
        Cmd::Send { from, to, cc, bcc, subject, body, attach, dry_run } => {
            let m = ops::NewMail {
                from: &from,
                to: &to,
                cc: &cc,
                bcc: &bcc,
                subject: &subject,
                body: &body,
                attach: &attach,
            };
            emit(json, &ops::send(&app, w, m, dry_run).await?, print_draft);
        }
        Cmd::Reply { account, message_id, all, forward, from, to, body, attach, dry_run } => {
            let kind = match (all, forward) {
                (_, true) => ReplyKind::Forward,
                (true, false) => ReplyKind::ReplyAll,
                _ => ReplyKind::Reply,
            };
            let r = ops::Reply {
                account: &account,
                message_id: &message_id,
                kind,
                from: from.as_deref(),
                to: &to,
                body: &body,
                attach: &attach,
            };
            emit(json, &ops::reply(&app, w, r, dry_run).await?, print_draft);
        }
        Cmd::DraftSend { draft_id } => emit(json, &ops::send_draft(&app, w, &draft_id).await?, print_draft),
        Cmd::DraftDelete { draft_id } => {
            let d = ops::delete_draft(&app, w, &draft_id).await?;
            emit(json, &d, |d| println!("deleted draft {} ({})", d.draft_id, d.subject));
        }
        Cmd::EventCreate {
            account,
            title,
            start,
            duration,
            all_day,
            attendees,
            location,
            description,
            calendar,
            video,
        } => {
            let start_at = if all_day {
                let d = chrono::NaiveDate::parse_from_str(&start, "%Y-%m-%d")
                    .map_err(|e| pigeon_core::Error::Other(format!("bad --start date: {e}")))?;
                d.and_hms_opt(0, 0, 0).expect("midnight").and_utc().timestamp_millis()
            } else {
                ops::parse_when(&start, now)?
            };
            let end_at = start_at + if all_day { duration.max(1) * 86_400_000 } else { duration * 60_000 };
            let e = ops::create_event(
                &app,
                w,
                ops::NewEvent {
                    account: &account,
                    title: &title,
                    start: start_at,
                    end: end_at,
                    all_day,
                    attendees: &attendees,
                    location: location.as_deref(),
                    description: description.as_deref(),
                    calendar: calendar.as_deref(),
                    video: video.as_deref(),
                },
            )
            .await?;
            emit(json, &e, |e| println!("created {} in {}", e.id, e.calendar_id));
        }
        Cmd::EventDelete { account, calendar_id, event_id } => {
            ops::delete_event(&app, w, &account, &calendar_id, &event_id).await?;
            emit(json, &serde_json::json!({"deleted": event_id}), |_| println!("deleted"));
        }
        Cmd::Rsvp { account, calendar_id, event_id, response, comment } => {
            let r = ops::rsvp(&app, w, &account, &calendar_id, &event_id, &response, comment.as_deref()).await?;
            emit(json, &r, |r| println!("responded {}", r["response"].as_str().unwrap_or_default()));
        }
    }
    Ok(())
}

/// Address from `--email` or a prompt; password from PIGEON_ICLOUD_PASSWORD
/// or a no-echo prompt (never a CLI argument: it would land in shell history).
fn icloud_credentials(email: Option<String>) -> pigeon_core::Result<(String, String)> {
    let email = match email {
        Some(e) => e,
        None => {
            eprint!("iCloud address: ");
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            line.trim().to_string()
        }
    };
    let password = match std::env::var("PIGEON_ICLOUD_PASSWORD") {
        Ok(p) if !p.is_empty() => p,
        _ => {
            eprintln!("Create an app-specific password at https://account.apple.com (Sign-In and Security).");
            rpassword::prompt_password("App-specific password: ")?
        }
    };
    Ok((email, password))
}

fn print_act(r: &ActOut) {
    println!("sent {}, deferred {}", r.sent, r.deferred);
    for e in &r.rejected {
        println!("rejected (rolled back): {e}");
    }
    if r.needs_sign_in {
        println!("sign-in required: run `coo login` again");
    }
    println!("undo handle: {}", r.undo_handle);
}

fn print_draft(d: &DraftOut) {
    let list = |v: &[AddrOut]| v.iter().map(|x| x.email.clone()).collect::<Vec<_>>().join(", ");
    println!("from:    {} ({})", d.from.email, d.from_account);
    if d.crosses_accounts {
        println!("         replying from a different account than the one that received it");
    }
    println!("to:      {}\ncc:      {}\nsubject: {}", list(&d.to), list(&d.cc), d.subject);
    if !d.attachments.is_empty() {
        println!("attach:  {}", d.attachments.join(", "));
    }
    match &d.message_id {
        Some(id) => println!("sent {id}"),
        None => println!("draft saved: {} (not sent)", d.draft_id),
    }
}

fn print_message(m: &MessageOut) {
    let flags = format!(
        "{}{}{}",
        if m.unread { '*' } else { ' ' },
        if m.flagged { '!' } else { ' ' },
        if m.has_attachments { '@' } else { ' ' }
    );
    let from = m.from.as_ref().map(|a| a.name.clone().unwrap_or_else(|| a.email.clone())).unwrap_or_default();
    println!(
        "{flags} {} {:<28} {}  {}  {}",
        short_time(&m.received_at),
        clip(&from, 28),
        clip(&m.subject, 70),
        short_account(&m.account),
        m.id
    );
}

fn print_full(m: &FullMessageOut) {
    let h = &m.message;
    let who = |a: &AddrOut| match &a.name {
        Some(n) => format!("{n} <{}>", a.email),
        None => a.email.clone(),
    };
    println!("From:    {}", h.from.as_ref().map(who).unwrap_or_default());
    println!("To:      {}", h.to.iter().map(who).collect::<Vec<_>>().join(", "));
    if !h.cc.is_empty() {
        println!("Cc:      {}", h.cc.iter().map(who).collect::<Vec<_>>().join(", "));
    }
    println!("Date:    {}\nSubject: {}\n", h.received_at, h.subject);
    println!("{}", m.text);
    if m.truncated {
        println!("[… truncated; use --max-chars]");
    }
    for a in m.attachments.iter().filter(|a| !a.inline) {
        println!("[attachment {}] {} {}", a.id, a.name, a.content_type.as_deref().unwrap_or(""));
    }
}

/// `Oct 23 10:24` from an RFC 3339 string (dates pass through).
fn short_time(iso: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(iso)
        .map(|d| d.with_timezone(&chrono::Local).format("%b %d %H:%M").to_string())
        .unwrap_or_else(|_| iso.to_string())
}

fn short_account(id: &str) -> String {
    id.split_once(':').map(|(_, email)| email).unwrap_or(id).to_string()
}

fn clip(s: &str, max: usize) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).collect();
    if s.chars().count() <= max {
        s
    } else {
        let mut out: String = s.chars().take(max - 1).collect();
        out.push('…');
        out
    }
}
