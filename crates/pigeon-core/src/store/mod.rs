//! Local SQLite store: the single source of truth the UI renders from.
//!
//! `Store` is synchronous and owns one connection. The engine keeps it on a
//! dedicated thread (or behind a mutex in the CLI); never hold it across an
//! `.await`.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use crate::model::*;
use crate::{Error, Result, now_ms, text};

mod contact_photos;
mod contacts;
mod outbox;
mod rules;
mod search;
mod send_addresses;
mod services;
mod watches;
pub use outbox::{PURGE_GRACE_MS, undo_ops};

const MIGRATIONS: &[&str] = &[
    include_str!("001_init.sql"),
    include_str!("002_bodies.sql"),
    include_str!("003_outbox.sql"),
    include_str!("004_drafts.sql"),
    include_str!("005_invites.sql"),
    include_str!("006_folder_counts.sql"),
    include_str!("007_server_drafts.sql"),
    include_str!("008_body_origin.sql"),
    include_str!("009_services.sql"),
    include_str!("010_refetch_partial_graph.sql"),
    include_str!("011_account_scopes.sql"),
    include_str!("012_send_addresses.sql"),
    include_str!("013_main_address.sql"),
    include_str!("014_contact_photos.sql"),
    include_str!("015_draft_tombstones.sql"),
    include_str!("016_watches.sql"),
    include_str!("017_rules.sql"),
];

/// Which folder a list query reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderSel {
    /// Every folder with this role; across all accounts unless one is given
    /// (unified inbox).
    Role(FolderRole),
    /// One concrete folder; requires `account_id`.
    Id(String),
}

#[derive(Debug, Clone)]
pub struct ListQuery {
    pub account_id: Option<String>,
    pub folder: FolderSel,
    pub limit: u32,
    /// Only items received strictly before this (pagination).
    pub before: Option<i64>,
}

impl ListQuery {
    pub fn unified(role: FolderRole, limit: u32) -> Self {
        ListQuery { account_id: None, folder: FolderSel::Role(role), limit, before: None }
    }
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        // Agents' helpers write to the same file. A deferred transaction
        // that reads first and then writes fails at once ("database is
        // locked", busy_timeout doesn't apply) if a helper wrote in
        // between; taking the write lock up front waits its turn instead.
        conn.set_transaction_behavior(rusqlite::TransactionBehavior::Immediate);
        conn.execute_batch(
            "PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA temp_store = MEMORY;
             PRAGMA busy_timeout = 5000;
             PRAGMA mmap_size = 268435456;
             PRAGMA cache_size = -65536;",
        )?;
        migrate(&mut conn)?;
        Ok(Store { conn })
    }

    // ---- accounts ----

    pub fn upsert_account(&self, a: &Account) -> Result<()> {
        self.conn.execute(
            "INSERT INTO accounts (id, provider, email, display_name, created_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (id) DO UPDATE SET email = excluded.email, display_name = excluded.display_name",
            params![a.id, a.provider.as_str(), a.email, a.display_name, now_ms()],
        )?;
        Ok(())
    }

    pub fn accounts(&self) -> Result<Vec<Account>> {
        let mut stmt =
            self.conn.prepare_cached("SELECT id, provider, email, display_name FROM accounts ORDER BY created_at")?;
        let rows = stmt.query_map([], |r| {
            Ok(Account {
                id: r.get(0)?,
                provider: ProviderKind::parse(&r.get::<_, String>(1)?).unwrap_or(ProviderKind::Microsoft),
                email: r.get(2)?,
                display_name: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Removes the account and, via cascades, everything synced for it.
    pub fn delete_account(&self, account_id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM accounts WHERE id = ?1", [account_id])?;
        Ok(())
    }

    /// Record the scopes an account's sign-in was granted.
    pub fn set_account_scopes(&self, account_id: &str, scopes: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO account_scopes (account_id, scopes) VALUES (?1, ?2)
             ON CONFLICT (account_id) DO UPDATE SET scopes = excluded.scopes",
            params![account_id, scopes],
        )?;
        Ok(())
    }

    /// The scopes recorded for an account; None when unknown.
    pub fn account_scopes(&self, account_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT scopes FROM account_scopes WHERE account_id = ?1")?
            .query_row([account_id], |r| r.get(0))
            .optional()?)
    }

    // ---- folders ----

    pub fn replace_folders(&mut self, account_id: &str, folders: &[Folder]) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM folders WHERE account_id = ?1", [account_id])?;
        {
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO folders (account_id, id, name, parent_id, role, kind) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for f in folders {
                ins.execute(params![
                    account_id,
                    f.id,
                    f.name,
                    f.parent_id,
                    f.role.map(FolderRole::as_str),
                    f.kind.as_str()
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Folders with locally computed counts; role folders first.
    pub fn folders(&self, account_id: &str) -> Result<Vec<FolderInfo>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT f.id, f.name, f.parent_id, f.role, f.kind, COALESCE(c.total, 0), COALESCE(c.unread, 0)
             FROM folders f
             LEFT JOIN folder_counts c ON c.account_id = f.account_id AND c.folder_id = f.id
             WHERE f.account_id = ?1
             ORDER BY f.role IS NULL, f.name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([account_id], |r| {
            Ok(FolderInfo {
                folder: Folder {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    parent_id: r.get(2)?,
                    role: r.get::<_, Option<String>>(3)?.as_deref().and_then(FolderRole::parse),
                    kind: FolderKind::parse(&r.get::<_, String>(4)?),
                },
                total: r.get(5)?,
                unread: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- mail ----

    /// Apply one page of provider changes and advance the scope's cursor in a
    /// single transaction, so an interrupted sync resumes exactly.
    pub fn apply_mail(&mut self, account_id: &str, scope: &str, changes: &[MailChange], cursor: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        apply_changes(&tx, account_id, changes)?;
        set_cursor(&tx, account_id, scope, cursor)?;
        tx.commit()?;
        Ok(())
    }

    /// Store messages found outside normal sync (server search results).
    pub fn apply_found(&mut self, account_id: &str, changes: &[MailChange]) -> Result<()> {
        let tx = self.conn.transaction()?;
        apply_changes(&tx, account_id, changes)?;
        tx.commit()?;
        Ok(())
    }

    /// The concrete (account, folder) pairs a query reads.
    fn view_folders(&self, q: &ListQuery) -> Result<Vec<(String, String)>> {
        match &q.folder {
            FolderSel::Id(id) => {
                let account = q
                    .account_id
                    .clone()
                    .ok_or_else(|| Error::Other("listing a folder by id needs an account".into()))?;
                Ok(vec![(account, id.clone())])
            }
            FolderSel::Role(role) => {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT account_id, id FROM folders WHERE role = ?1 AND (?2 IS NULL OR account_id = ?2)",
                )?;
                let rows = stmt.query_map(params![role.as_str(), q.account_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            }
        }
    }

    /// Newest-first messages of one folder, straight off the
    /// (account, folder, received_at) index.
    fn folder_page(&self, account_id: &str, folder_id: &str, before: i64, limit: u32) -> Result<Vec<MessageRow>> {
        let sql = format!(
            "SELECT {MSG_COLS} FROM message_folders mf JOIN messages m ON m.pk = mf.message_pk
             WHERE mf.account_id = ?1 AND mf.folder_id = ?2 AND mf.received_at < ?3
             ORDER BY mf.received_at DESC LIMIT ?4"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![account_id, folder_id, before, limit], |r| {
            Ok(MessageRow { account_id: r.get(0)?, header: header_from_row(r)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Unified views read each role folder in index order and merge, instead
    /// of joining every matching row and sorting (60x faster at 100k).
    pub fn list_messages(&self, q: &ListQuery) -> Result<Vec<MessageRow>> {
        let before = q.before.unwrap_or(i64::MAX);
        let mut out = Vec::new();
        for (account, folder) in self.view_folders(q)? {
            out.extend(self.folder_page(&account, &folder, before, q.limit)?);
        }
        out.sort_by_key(|m| std::cmp::Reverse(m.header.received_at));
        out.truncate(q.limit as usize);
        Ok(out)
    }

    /// Conversations ordered by their newest message in the view. Walks the
    /// view newest-first (index order) until `limit` distinct threads are
    /// found, then aggregates each thread from the thread index.
    pub fn list_threads(&self, q: &ListQuery) -> Result<Vec<ThreadRow>> {
        let before = q.before.unwrap_or(i64::MAX);
        let views = self.view_folders(q)?;
        let want = q.limit as usize;
        // (account, thread) in newest-first order of their latest in-view message.
        let mut picked: Vec<(String, String)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut chunk = (q.limit.max(16) * 4).min(5_000);
        loop {
            let mut rows: Vec<(i64, String, String)> = Vec::new();
            let mut exhausted = true;
            for (account, folder) in &views {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT mf.received_at, m.thread_id FROM message_folders mf JOIN messages m ON m.pk = mf.message_pk
                     WHERE mf.account_id = ?1 AND mf.folder_id = ?2 AND mf.received_at < ?3
                     ORDER BY mf.received_at DESC LIMIT ?4",
                )?;
                let got: Vec<(i64, String)> = stmt
                    .query_map(params![account, folder, before, chunk], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                if got.len() as u32 == chunk {
                    exhausted = false;
                }
                rows.extend(got.into_iter().map(|(at, t)| (at, account.clone(), t)));
            }
            rows.sort_by_key(|r| std::cmp::Reverse(r.0));
            picked.clear();
            seen.clear();
            for (_, account, thread) in rows {
                if seen.insert((account.clone(), thread.clone())) {
                    picked.push((account, thread));
                    if picked.len() == want {
                        break;
                    }
                }
            }
            if picked.len() == want || exhausted {
                break;
            }
            chunk = chunk.saturating_mul(4);
        }

        let folder_of = |account: &str| views.iter().find(|(a, _)| a == account).map(|(_, f)| f.clone());
        let local_drafts: std::collections::HashSet<(String, String)> =
            self.drafts()?.into_iter().filter_map(|d| d.reply.map(|r| (r.account_id, r.thread_id))).collect();
        let sql = format!(
            "SELECT {MSG_COLS}, EXISTS(SELECT 1 FROM message_folders mf
                 WHERE mf.message_pk = m.pk AND mf.folder_id = ?3)
             FROM messages m WHERE m.account_id = ?1 AND m.thread_id = ?2 ORDER BY m.received_at"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut folders_stmt = self.conn.prepare_cached(
            "SELECT DISTINCT mf.folder_id FROM message_folders mf JOIN messages m ON m.pk = mf.message_pk
             WHERE m.account_id = ?1 AND m.thread_id = ?2",
        )?;
        let mut out = Vec::with_capacity(picked.len());
        for (account, thread) in picked {
            let folder = folder_of(&account).unwrap_or_default();
            let msgs: Vec<(MessageHeader, bool)> = stmt
                .query_map(params![account, thread, folder], |r| Ok((header_from_row(r)?, r.get(MSG_COL_COUNT)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let message_count = msgs.len() as u32;
            let mut participants: Vec<String> = Vec::new();
            let mut unread_count = 0;
            let mut latest = None;
            let mut has_draft = local_drafts.contains(&(account.clone(), thread.clone()));
            for (h, in_view) in msgs {
                has_draft |= h.is_draft;
                if !in_view || h.received_at >= before {
                    continue;
                }
                if !h.is_read {
                    unread_count += 1;
                }
                if let Some(p) = h.from.as_ref().map(|a| a.display().to_string())
                    && !participants.contains(&p)
                {
                    participants.push(p);
                }
                latest = Some(h);
            }
            let Some(mut latest) = latest else { continue };
            // The conversation's labels and folders, across its messages
            // (Gmail shows labels per conversation; the Label picker ticks them).
            latest.folder_ids =
                folders_stmt.query_map(params![account, thread], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            out.push(ThreadRow {
                account_id: account,
                thread_id: thread,
                latest,
                message_count,
                unread_count,
                participants,
                has_draft,
            });
        }
        Ok(out)
    }

    /// All messages of a thread, oldest first.
    pub fn thread_messages(&self, account_id: &str, thread_id: &str) -> Result<Vec<MessageHeader>> {
        let sql = format!(
            "SELECT {MSG_COLS} FROM messages m WHERE m.account_id = ?1 AND m.thread_id = ?2 ORDER BY m.received_at"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![account_id, thread_id], header_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Local full-text search over subject, sender, recipients and snippet.
    pub fn search(&self, input: &str, limit: u32) -> Result<Vec<MessageRow>> {
        let Some(query) = text::fts_query(input) else { return Ok(Vec::new()) };
        let sql = format!(
            "SELECT {MSG_COLS} FROM messages_fts JOIN messages m ON m.pk = messages_fts.rowid
             WHERE messages_fts MATCH ?1 ORDER BY m.received_at DESC LIMIT ?2"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![query, limit], |r| {
            Ok(MessageRow { account_id: r.get(0)?, header: header_from_row(r)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- bodies & attachments ----

    /// Store a fetched body and its attachment list. Returns false if the
    /// message is no longer in the store.
    pub fn save_body(&mut self, account_id: &str, message_id: &str, body: &StoredBody) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let Some(pk) = message_pk(&tx, account_id, message_id)? else { return Ok(false) };
        tx.prepare_cached(
            "INSERT OR REPLACE INTO bodies (message_pk, html, text, fetched_at, has_remote, in_reply_to, references_json,
                 invite_json, origin_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?
        .execute(params![
            pk,
            body.html,
            body.text,
            body.fetched_at,
            body.has_remote_content,
            body.in_reply_to,
            serde_json::to_string(&body.references)?,
            body.invite.as_ref().map(serde_json::to_string).transpose()?,
            body.origin.as_ref().map(serde_json::to_string).transpose()?
        ])?;
        tx.prepare_cached("DELETE FROM attachments WHERE message_pk = ?1")?.execute([pk])?;
        {
            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO attachments (message_pk, id, name, content_type, size, content_id, is_inline, local_path,
                     position)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for (position, a) in body.attachments.iter().enumerate() {
                let m = &a.meta;
                ins.execute(params![
                    pk,
                    m.id,
                    m.name,
                    m.content_type,
                    m.size.map(|n| n as i64),
                    m.content_id,
                    m.is_inline,
                    a.local_path,
                    position as i64
                ])?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// A stored body, with mis-decoded text repaired (`mojibake`): every
    /// reader (the reading pane, replies' quotes, the CLI) gets it fixed.
    pub fn body(&self, account_id: &str, message_id: &str) -> Result<Option<StoredBody>> {
        Ok(self.body_raw(account_id, message_id)?.map(crate::bodies::unmangle))
    }

    fn body_raw(&self, account_id: &str, message_id: &str) -> Result<Option<StoredBody>> {
        let Some(pk) = message_pk(&self.conn, account_id, message_id)? else { return Ok(None) };
        let body = self
            .conn
            .prepare_cached(
                "SELECT html, text, has_remote, in_reply_to, references_json, fetched_at, invite_json, origin_json
                 FROM bodies WHERE message_pk = ?1",
            )?
            .query_row([pk], |r| {
                Ok(StoredBody {
                    html: r.get(0)?,
                    text: r.get(1)?,
                    has_remote_content: r.get(2)?,
                    in_reply_to: r.get(3)?,
                    references: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                    fetched_at: r.get(5)?,
                    attachments: Vec::new(),
                    invite: r.get::<_, Option<String>>(6)?.and_then(|j| serde_json::from_str(&j).ok()),
                    origin: r.get::<_, Option<String>>(7)?.and_then(|j| serde_json::from_str(&j).ok()),
                })
            })
            .optional()?;
        let Some(mut body) = body else { return Ok(None) };
        body.attachments = self.attachments_of(pk)?;
        Ok(Some(body))
    }

    /// Messages from `email` already in this account (sender-card "first
    /// time" check). Uses the messages(account_id, …) index prefix.
    pub fn messages_from(&self, account_id: &str, email: &str) -> Result<u32> {
        Ok(self
            .conn
            .prepare_cached("SELECT count(*) FROM messages WHERE account_id = ?1 AND from_addr = ?2 COLLATE NOCASE")?
            .query_row(params![account_id, email], |r| r.get::<_, i64>(0))? as u32)
    }

    pub fn attachments(&self, account_id: &str, message_id: &str) -> Result<Vec<StoredAttachment>> {
        match message_pk(&self.conn, account_id, message_id)? {
            Some(pk) => self.attachments_of(pk),
            None => Ok(Vec::new()),
        }
    }

    fn attachments_of(&self, pk: i64) -> Result<Vec<StoredAttachment>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, name, content_type, size, content_id, is_inline, local_path FROM attachments
             WHERE message_pk = ?1 ORDER BY position",
        )?;
        let rows = stmt.query_map([pk], |r| {
            Ok(StoredAttachment {
                meta: AttachmentMeta {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    content_type: r.get(2)?,
                    size: r.get::<_, Option<i64>>(3)?.map(|n| n as u64),
                    content_id: r.get(4)?,
                    is_inline: r.get(5)?,
                },
                local_path: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_attachment_path(
        &self,
        account_id: &str,
        message_id: &str,
        attachment_id: &str,
        path: &str,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE attachments SET local_path = ?4
             WHERE id = ?3 AND message_pk = (SELECT pk FROM messages WHERE account_id = ?1 AND id = ?2)",
            params![account_id, message_id, attachment_id, path],
        )?;
        Ok(())
    }

    // ---- drafts ----

    /// Save `draft`, unless it was already sent or discarded (here or by an
    /// agent): an editor still open on it then saves nothing. Returns
    /// whether it was saved.
    pub fn save_draft(&self, draft: &crate::compose::Draft) -> Result<bool> {
        if self.draft_done(&draft.id)? {
            return Ok(false);
        }
        self.conn.execute(
            "INSERT OR REPLACE INTO drafts (id, account_id, json, updated_at, server_account, server_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                draft.id,
                draft.from.account_id,
                serde_json::to_string(draft)?,
                draft.updated_at,
                draft.server.as_ref().map(|s| s.account_id.as_str()),
                draft.server.as_ref().map(|s| s.id.as_str())
            ],
        )?;
        Ok(true)
    }

    /// Whether the draft was sent or discarded.
    pub fn draft_done(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM draft_tombstones WHERE id = ?1")?
            .query_row([id], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Drafts sent or discarded at or after `since` (epoch ms).
    pub fn drafts_done_since(&self, since: i64) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached("SELECT id FROM draft_tombstones WHERE at >= ?1")?;
        let ids = stmt.query_map([since], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    pub fn draft(&self, id: &str) -> Result<Option<crate::compose::Draft>> {
        let json: Option<String> = self
            .conn
            .prepare_cached("SELECT json FROM drafts WHERE id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    pub fn drafts(&self) -> Result<Vec<crate::compose::Draft>> {
        let mut stmt = self.conn.prepare_cached("SELECT json FROM drafts ORDER BY updated_at DESC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            out.push(serde_json::from_str(&json?)?);
        }
        Ok(out)
    }

    /// Local drafts linked to this server draft: copies opened for editing
    /// (an agent's draft, opened in the app) besides the one being sent.
    pub fn drafts_for_server(&self, server: &crate::compose::ServerDraft) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id FROM drafts
             WHERE json_extract(json, '$.server.account_id') = ?1 AND json_extract(json, '$.server.id') = ?2",
        )?;
        let rows = stmt.query_map(params![server.account_id, server.id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The newest reply draft for a conversation, if one is saved here.
    pub fn reply_draft(&self, account_id: &str, thread_id: &str) -> Result<Option<crate::compose::Draft>> {
        let json: Option<String> = self
            .conn
            .prepare_cached(
                "SELECT json FROM drafts
                 WHERE json_extract(json, '$.reply.account_id') = ?1 AND json_extract(json, '$.reply.thread_id') = ?2
                 ORDER BY updated_at DESC LIMIT 1",
            )?
            .query_row(params![account_id, thread_id], |r| r.get(0))
            .optional()?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    /// Reply drafts already answered: a message from the user (`mine`,
    /// lowercased addresses) landed in the conversation after the draft was
    /// last saved and isn't scheduled. Leftovers of a reply sent another way
    /// (an agent sent its own copy, or the reply went from the phone).
    pub fn answered_reply_drafts(&self, mine: &[String]) -> Result<Vec<String>> {
        if mine.is_empty() {
            return Ok(Vec::new());
        }
        let mine = serde_json::to_string(mine)?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT d.id FROM drafts d
             WHERE json_extract(d.json, '$.reply') IS NOT NULL
               AND json_extract(d.json, '$.scheduled_at') IS NULL
               AND EXISTS (SELECT 1 FROM messages m
                   WHERE m.account_id = json_extract(d.json, '$.reply.account_id')
                     AND m.thread_id = json_extract(d.json, '$.reply.thread_id')
                     AND m.is_draft = 0 AND m.received_at > d.updated_at
                     AND lower(m.from_addr) IN (SELECT value FROM json_each(?1)))",
        )?;
        let rows = stmt.query_map([mine], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The draft is done with (sent or discarded): gone, and never saved
    /// again under its id.
    pub fn delete_draft(&self, id: &str) -> Result<()> {
        const KEEP_MS: i64 = 30 * 24 * 3_600_000;
        let now = crate::now_ms();
        self.conn.execute("DELETE FROM drafts WHERE id = ?1", [id])?;
        self.conn.execute("INSERT OR REPLACE INTO draft_tombstones (id, at) VALUES (?1, ?2)", params![id, now])?;
        self.conn.execute("DELETE FROM draft_tombstones WHERE at < ?1", [now - KEEP_MS])?;
        Ok(())
    }

    /// One message with its folder membership.
    pub fn message(&self, account_id: &str, message_id: &str) -> Result<Option<MessageHeader>> {
        let sql = format!("SELECT {MSG_COLS}, m.pk FROM messages m WHERE m.account_id = ?1 AND m.id = ?2");
        let row = self
            .conn
            .prepare_cached(&sql)?
            .query_row(params![account_id, message_id], |r| Ok((header_from_row(r)?, r.get::<_, i64>(MSG_COL_COUNT)?)))
            .optional()?;
        let Some((mut h, pk)) = row else { return Ok(None) };
        let mut stmt = self.conn.prepare_cached("SELECT folder_id FROM message_folders WHERE message_pk = ?1")?;
        h.folder_ids = stmt.query_map([pk], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(Some(h))
    }

    // ---- sync cursors ----

    /// The newest stored message's key (0 with none): a watch (`coo watch`)
    /// reports only messages stored after it.
    pub fn last_message_pk(&self) -> Result<i64> {
        Ok(self.conn.query_row("SELECT COALESCE(MAX(pk), 0) FROM messages", [], |r| r.get(0))?)
    }

    /// Messages stored after key `pk`, oldest first, at most `limit`, with
    /// their keys. Keys only grow, and an update keeps a message's key, so
    /// each message shows up once.
    pub fn messages_after(&self, pk: i64, limit: u32) -> Result<Vec<(i64, MessageRow)>> {
        let sql = format!("SELECT {MSG_COLS}, m.pk FROM messages m WHERE m.pk > ?1 ORDER BY m.pk LIMIT ?2");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt
            .query_map(params![pk, limit], |r| {
                Ok((r.get(MSG_COL_COUNT)?, MessageRow { account_id: r.get(0)?, header: header_from_row(r)? }))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// SQLite's `data_version`: changes whenever another connection (the
    /// `coo` helper an agent runs) commits to this database.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self.conn.query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }

    /// Whether any mail scope of the account has synced at least one page
    /// (false = cold first sync, the list should show skeletons).
    pub fn has_mail_cursor(&self, account_id: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM sync_state WHERE account_id = ?1 AND scope NOT LIKE 'cal:%' LIMIT 1")?
            .query_row([account_id], |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub fn cursor(&self, account_id: &str, scope: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT cursor FROM sync_state WHERE account_id = ?1 AND scope = ?2")?
            .query_row(params![account_id, scope], |r| r.get(0))
            .optional()?)
    }

    pub fn clear_cursor(&self, account_id: &str, scope: &str) -> Result<()> {
        self.conn.execute("DELETE FROM sync_state WHERE account_id = ?1 AND scope = ?2", params![account_id, scope])?;
        Ok(())
    }

    // ---- calendar ----

    pub fn replace_calendars(&mut self, account_id: &str, calendars: &[Calendar]) -> Result<()> {
        let tx = self.conn.transaction()?;
        // Keep the user's visibility choice across refreshes.
        let ids: Vec<&str> = calendars.iter().map(|c| c.id.as_str()).collect();
        tx.execute(
            "DELETE FROM calendars WHERE account_id = ?1 AND id NOT IN (SELECT value FROM json_each(?2))",
            params![account_id, serde_json::to_string(&ids)?],
        )?;
        tx.execute(
            "DELETE FROM events WHERE account_id = ?1 AND calendar_id NOT IN (SELECT value FROM json_each(?2))",
            params![account_id, serde_json::to_string(&ids)?],
        )?;
        tx.execute(
            "DELETE FROM sync_state WHERE account_id = ?1 AND scope LIKE 'cal:%'
             AND substr(scope, 5) NOT IN (SELECT value FROM json_each(?2))",
            params![account_id, serde_json::to_string(&ids)?],
        )?;
        {
            let mut ins = tx.prepare_cached(
                "INSERT INTO calendars (account_id, id, name, color, is_primary, can_edit) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (account_id, id) DO UPDATE SET name = excluded.name, color = excluded.color,
                     is_primary = excluded.is_primary, can_edit = excluded.can_edit",
            )?;
            for c in calendars {
                ins.execute(params![account_id, c.id, c.name, c.color, c.is_primary, c.can_edit])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn calendars(&self, account_id: &str) -> Result<Vec<Calendar>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, name, color, is_primary, can_edit FROM calendars WHERE account_id = ?1
             ORDER BY is_primary DESC, name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([account_id], |r| {
            Ok(Calendar {
                id: r.get(0)?,
                name: r.get(1)?,
                color: r.get(2)?,
                is_primary: r.get(3)?,
                can_edit: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Replace every event of one calendar overlapping `[from, to)` with `events`.
    pub fn replace_events(
        &mut self,
        account_id: &str,
        calendar_id: &str,
        from: i64,
        to: i64,
        events: &[Event],
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM events WHERE account_id = ?1 AND calendar_id = ?2 AND start_at < ?4 AND end_at > ?3",
            params![account_id, calendar_id, from, to],
        )?;
        for e in events {
            insert_event(&tx, account_id, calendar_id, e)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Apply one page of calendar changes and (on the last page) persist the
    /// scope's cursor, atomically. `reset` drops the calendar's events first
    /// (start of a full snapshot).
    pub fn apply_events(
        &mut self,
        account_id: &str,
        calendar_id: &str,
        scope: &str,
        changes: &[CalendarChange],
        reset: bool,
        cursor: Option<&str>,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        if reset {
            tx.execute(
                "DELETE FROM events WHERE account_id = ?1 AND calendar_id = ?2",
                params![account_id, calendar_id],
            )?;
        }
        for change in changes {
            match change {
                CalendarChange::Upsert(e) => insert_event(&tx, account_id, calendar_id, e)?,
                CalendarChange::Delete { id } => {
                    tx.prepare_cached(
                        "DELETE FROM events WHERE account_id = ?1 AND calendar_id = ?2 AND (id = ?3 OR series_id = ?3)",
                    )?
                    .execute(params![account_id, calendar_id, id])?;
                }
            }
        }
        if let Some(cursor) = cursor {
            set_cursor(&tx, account_id, scope, cursor)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Store one event as returned by the server after a write.
    pub fn upsert_event(&self, account_id: &str, event: &Event) -> Result<()> {
        insert_event(&self.conn, account_id, &event.calendar_id, event)
    }

    pub fn delete_event(&self, account_id: &str, calendar_id: &str, event_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM events WHERE account_id = ?1 AND calendar_id = ?2 AND id = ?3",
            params![account_id, calendar_id, event_id],
        )?;
        Ok(())
    }

    pub fn set_my_response(&self, account_id: &str, calendar_id: &str, event_id: &str, r: Response) -> Result<()> {
        self.conn.execute(
            "UPDATE events SET my_response = ?4 WHERE account_id = ?1 AND calendar_id = ?2 AND id = ?3",
            params![account_id, calendar_id, event_id, r.as_str()],
        )?;
        Ok(())
    }

    /// One stored event, cancelled or not.
    pub fn event(&self, account_id: &str, calendar_id: &str, event_id: &str) -> Result<Option<Event>> {
        let sql =
            format!("SELECT {EVENT_COLS} FROM events e WHERE e.account_id = ?1 AND e.calendar_id = ?2 AND e.id = ?3");
        Ok(self
            .conn
            .prepare_cached(&sql)?
            .query_row(params![account_id, calendar_id, event_id], |r| Ok(event_from_row(r)?.event))
            .optional()?)
    }

    /// The local event an invite refers to: by provider event id (or its
    /// series) in that account, else by iCalendar UID in that account, else
    /// by UID in any account. Among a series' instances, the one closest to
    /// the invite's start wins.
    pub fn invite_event(&self, account_id: &str, invite: &Invite) -> Result<Option<EventRow>> {
        let near = invite.start_at;
        let pick = |sql: &str, args: &[&dyn rusqlite::ToSql]| -> Result<Option<EventRow>> {
            let sql = format!("SELECT {EVENT_COLS} FROM events e WHERE {sql} ORDER BY ABS(e.start_at - ?9) LIMIT 1");
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let mut all: Vec<&dyn rusqlite::ToSql> = args.to_vec();
            while all.len() < 8 {
                all.push(&rusqlite::types::Null);
            }
            all.push(&near);
            Ok(stmt.query_row(all.as_slice(), event_from_row).optional()?)
        };
        if let Some(id) = &invite.event_id
            && let Some(e) = pick("e.account_id = ?1 AND (e.id = ?2 OR e.series_id = ?2)", &[&account_id, id])?
        {
            return Ok(Some(e));
        }
        let Some(uid) = &invite.uid else { return Ok(None) };
        if let Some(e) = pick("e.account_id = ?1 AND e.ical_uid = ?2", &[&account_id, uid])? {
            return Ok(Some(e));
        }
        pick("e.ical_uid = ?2", &[&account_id, uid])
    }

    /// Non-cancelled events overlapping `[from, to)` on visible calendars.
    pub fn events_between(&self, from: i64, to: i64) -> Result<Vec<EventRow>> {
        let sql = format!(
            "SELECT {EVENT_COLS}
             FROM events e JOIN calendars c ON c.account_id = e.account_id AND c.id = e.calendar_id
             WHERE c.visible AND NOT e.cancelled AND e.start_at < ?2 AND e.end_at > ?1
             ORDER BY e.start_at, e.end_at"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![from, to], event_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let current = conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize;
    if current > MIGRATIONS.len() {
        return Err(Error::Other(format!("database schema v{current} is newer than this build")));
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

const EVENT_COLS: &str = "e.account_id, e.calendar_id, e.id, e.series_id, e.title, e.start_at, e.end_at, e.all_day,
    e.timezone, e.location, e.organizer_name, e.organizer_addr, e.attendees_json, e.my_response, e.online_url,
    e.cancelled, e.updated_at, e.ical_uid";

fn event_from_row(r: &Row) -> rusqlite::Result<EventRow> {
    let organizer = r
        .get::<_, Option<String>>(11)?
        .map(|email| Address::new(r.get::<_, Option<String>>(10).ok().flatten().as_deref(), &email));
    Ok(EventRow {
        account_id: r.get(0)?,
        event: Event {
            calendar_id: r.get(1)?,
            id: r.get(2)?,
            series_id: r.get(3)?,
            title: r.get(4)?,
            start_at: r.get(5)?,
            end_at: r.get(6)?,
            all_day: r.get(7)?,
            timezone: r.get(8)?,
            location: r.get(9)?,
            organizer,
            attendees: serde_json::from_str(&r.get::<_, String>(12)?).unwrap_or_default(),
            my_response: Response::parse(&r.get::<_, String>(13)?),
            online_url: r.get(14)?,
            cancelled: r.get(15)?,
            updated_at: r.get(16)?,
            ical_uid: r.get(17)?,
        },
    })
}

fn insert_event(conn: &Connection, account_id: &str, calendar_id: &str, e: &Event) -> Result<()> {
    conn.prepare_cached(
        "INSERT OR REPLACE INTO events (account_id, calendar_id, id, series_id, title, start_at, end_at, all_day,
             timezone, location, organizer_name, organizer_addr, attendees_json, my_response, online_url,
             cancelled, updated_at, ical_uid)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
    )?
    .execute(params![
        account_id,
        calendar_id,
        e.id,
        e.series_id,
        e.title,
        e.start_at,
        e.end_at,
        e.all_day,
        e.timezone,
        e.location,
        e.organizer.as_ref().and_then(|o| o.name.as_deref()),
        e.organizer.as_ref().map(|o| o.email.as_str()),
        serde_json::to_string(&e.attendees)?,
        e.my_response.as_str(),
        e.online_url,
        e.cancelled,
        e.updated_at,
        e.ical_uid,
    ])?;
    Ok(())
}

fn message_pk(conn: &Connection, account_id: &str, message_id: &str) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT pk FROM messages WHERE account_id = ?1 AND id = ?2")?
        .query_row(params![account_id, message_id], |r| r.get(0))
        .optional()?)
}

fn unlink(tx: &Transaction, account_id: &str, id: &str, folder_id: &str) -> Result<()> {
    tx.prepare_cached(
        "DELETE FROM message_folders WHERE folder_id = ?2
         AND message_pk = (SELECT pk FROM messages WHERE account_id = ?1 AND id = ?3)",
    )?
    .execute(params![account_id, folder_id, id])?;
    tx.prepare_cached(
        "DELETE FROM messages WHERE account_id = ?1 AND id = ?2
         AND NOT EXISTS (SELECT 1 FROM message_folders WHERE message_pk = messages.pk)",
    )?
    .execute(params![account_id, id])?;
    Ok(())
}

fn apply_changes(tx: &Transaction, account_id: &str, changes: &[MailChange]) -> Result<()> {
    for change in changes {
        match change {
            MailChange::Upsert(h) => upsert_message(tx, account_id, h)?,
            MailChange::Unlink { id, folder_id } => unlink(tx, account_id, id, folder_id)?,
            MailChange::Flags { id, is_read, is_flagged } => {
                tx.prepare_cached(
                    "UPDATE messages SET is_read = ?3, is_flagged = ?4 WHERE account_id = ?1 AND id = ?2",
                )?
                .execute(params![account_id, id, is_read, is_flagged])?;
            }
            MailChange::Patch { id, is_read, is_flagged } => {
                tx.prepare_cached(
                    "UPDATE messages SET is_read = COALESCE(?3, is_read), is_flagged = COALESCE(?4, is_flagged)
                     WHERE account_id = ?1 AND id = ?2",
                )?
                .execute(params![account_id, id, is_read, is_flagged])?;
                if let Some(read) = is_read {
                    tx.prepare_cached(
                        "UPDATE message_folders SET unread = ?3
                         WHERE message_pk = (SELECT pk FROM messages WHERE account_id = ?1 AND id = ?2)",
                    )?
                    .execute(params![account_id, id, !read])?;
                }
            }
            MailChange::Retain { folder_id, ids, since } => {
                let keep: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
                let stored: Vec<String> = tx
                    .prepare_cached(
                        "SELECT m.id FROM message_folders mf JOIN messages m ON m.pk = mf.message_pk
                         WHERE mf.account_id = ?1 AND mf.folder_id = ?2 AND mf.received_at >= ?3",
                    )?
                    .query_map(params![account_id, folder_id, since], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                for id in stored.iter().filter(|id| !keep.contains(id.as_str())) {
                    unlink(tx, account_id, id, folder_id)?;
                }
            }
            MailChange::Delete { id } => {
                tx.prepare_cached("DELETE FROM messages WHERE account_id = ?1 AND id = ?2")?
                    .execute(params![account_id, id])?;
            }
        }
    }
    outbox::reapply_pending(tx, account_id)
}

fn set_cursor(tx: &Transaction, account_id: &str, scope: &str, cursor: &str) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO sync_state (account_id, scope, cursor, updated_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (account_id, scope) DO UPDATE SET cursor = excluded.cursor, updated_at = excluded.updated_at",
    )?
    .execute(params![account_id, scope, cursor, now_ms()])?;
    Ok(())
}

fn upsert_message(tx: &Transaction, account_id: &str, h: &MessageHeader) -> Result<()> {
    let recipients =
        h.to.iter()
            .chain(&h.cc)
            .map(|a| match &a.name {
                Some(n) => format!("{n} {}", a.email),
                None => a.email.clone(),
            })
            .collect::<Vec<_>>()
            .join(" ");
    let pk: i64 = tx
        .prepare_cached(
            "INSERT INTO messages (account_id, id, thread_id, internet_message_id, subject, from_name, from_addr,
                 to_json, cc_json, recipients, snippet, received_at, is_read, is_flagged, has_attachments, is_draft)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT (account_id, id) DO UPDATE SET
                 thread_id = excluded.thread_id, internet_message_id = excluded.internet_message_id,
                 subject = excluded.subject, from_name = excluded.from_name, from_addr = excluded.from_addr,
                 to_json = excluded.to_json, cc_json = excluded.cc_json, recipients = excluded.recipients,
                 snippet = excluded.snippet, received_at = excluded.received_at, is_read = excluded.is_read,
                 is_flagged = excluded.is_flagged, has_attachments = excluded.has_attachments,
                 is_draft = excluded.is_draft
             RETURNING pk",
        )?
        .query_row(
            params![
                account_id,
                h.id,
                h.thread_id,
                h.internet_message_id,
                h.subject,
                h.from.as_ref().and_then(|a| a.name.as_deref()),
                h.from.as_ref().map(|a| a.email.as_str()),
                serde_json::to_string(&h.to)?,
                serde_json::to_string(&h.cc)?,
                recipients,
                h.snippet,
                h.received_at,
                h.is_read,
                h.is_flagged,
                h.has_attachments,
                h.is_draft,
            ],
            |r| r.get(0),
        )?;
    tx.prepare_cached("DELETE FROM message_folders WHERE message_pk = ?1")?.execute([pk])?;
    let mut ins = tx.prepare_cached(
        "INSERT OR IGNORE INTO message_folders (message_pk, account_id, folder_id, received_at, unread)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for folder_id in &h.folder_ids {
        ins.execute(params![pk, account_id, folder_id, h.received_at, !h.is_read])?;
    }
    Ok(())
}

const MSG_COLS: &str = "m.account_id, m.id, m.thread_id, m.internet_message_id, m.subject, m.from_name, m.from_addr,
    m.to_json, m.cc_json, m.snippet, m.received_at, m.is_read, m.is_flagged, m.has_attachments, m.is_draft";
const MSG_COL_COUNT: usize = 15;

fn header_from_row(r: &Row) -> rusqlite::Result<MessageHeader> {
    let from = r
        .get::<_, Option<String>>(6)?
        .map(|email| Address::new(r.get::<_, Option<String>>(5).ok().flatten().as_deref(), &email));
    Ok(MessageHeader {
        id: r.get(1)?,
        thread_id: r.get(2)?,
        internet_message_id: r.get(3)?,
        subject: r.get(4)?,
        from,
        to: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
        cc: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
        snippet: crate::text::preview_text(&r.get::<_, String>(9)?),
        received_at: r.get(10)?,
        is_read: r.get(11)?,
        is_flagged: r.get(12)?,
        has_attachments: r.get(13)?,
        is_draft: r.get(14)?,
        folder_ids: Vec::new(),
    })
}

#[cfg(test)]
mod tests;
