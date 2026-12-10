//! Reads every Cursor database and directory into one classification inventory.
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io::{BufRead, BufReader},
    path::PathBuf,
};

use serde_json::Value;
use sqlx::{Row, SqliteConnection};

use super::{keys, paths::CursorPaths, sql, workspaces, Error, Result};

/// One conversation row from `composerHeaders`, reduced to what cleanup needs.
pub(super) struct Header {
    pub parents: Vec<String>,
    pub subagent: bool,
    pub archived: bool,
    pub draft: bool,
    pub name: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// A conversation's stored messages. Cursor keeps them as
/// `bubbleId:<conversation>:<bubble>` rows, possibly in more than one database.
pub(super) type Messages = i64;

/// Classification inputs for every conversation Cursor still knows about.
pub(super) struct Inventory {
    pub headers: HashMap<String, Header>,
    pub messages: HashMap<String, Messages>,
    /// Parents whose deletion would remove a descendant's stored history.
    pub parents_with_history: HashSet<String>,
    /// Draft, open and queued conversations, their descendants, and their ancestors.
    pub protected: HashSet<String>,
    pub transcript_roots: HashMap<String, Vec<PathBuf>>,
    pub store_roots: HashMap<String, PathBuf>,
    pub local_loop_roots: HashMap<String, PathBuf>,
    pub plan_registry: Option<Vec<u8>>,
    pub tab_places: Vec<(String, Vec<u8>)>,
    pub workspace_prune: workspaces::WorkspacePrune,
    /// Rows and layout keys whose conversation no longer has a header.
    pub orphan_database_keys: HashMap<PathBuf, HashMap<String, Vec<String>>>,
    pub orphan_layout_keys: HashMap<PathBuf, HashMap<String, Vec<String>>>,
    pub orphan_database_bytes: u64,
    pub orphan_layout_bytes: u64,
    /// Conversation ids the search index reports as archived.
    pub search_archived: HashSet<String>,
    pub search_titles: HashMap<String, String>,
    pub search_updated: HashMap<String, i64>,
}

impl Inventory {
    pub(super) fn session_paths(&self, ids: &BTreeSet<String>) -> Vec<PathBuf> {
        super::paths::topmost(
            ids.iter()
                .flat_map(|id| {
                    self.transcript_roots
                        .get(id)
                        .into_iter()
                        .flatten()
                        .chain(self.store_roots.get(id))
                        .chain(self.local_loop_roots.get(id))
                        .cloned()
                })
                .collect(),
        )
    }
    /// A conversation id may be deleted only while it is neither open, queued,
    /// a descendant of one, nor a subagent that a parent owns.
    pub(super) fn deletable(&self, id: &str) -> bool {
        !self.protected.contains(id) && !self.headers.get(id).is_some_and(|header| header.subagent)
    }

    /// Whether a scan would list this id. An id nothing knows about was never
    /// offered for deletion, so it must not become a target.
    pub(super) fn offers(&self, id: &str) -> bool {
        self.headers.contains_key(id)
            || self.transcript_roots.contains_key(id)
            || self.store_roots.contains_key(id)
            || self.local_loop_roots.contains_key(id)
            || self.search_updated.contains_key(id)
    }
}

/// Rescans every Cursor database and directory. `plan` and `apply` both call
/// this so neither acts on state it did not read itself.
pub(super) async fn load_inventory(paths: &CursorPaths) -> Result<Inventory> {
    if !paths.global_db().is_file() {
        return Err(Error::Config(format!(
            "Cursor database not found: {}",
            paths.global_db().display()
        )));
    }
    let search = load_search_index(paths).await?;
    let transcript_roots = paths.transcript_roots()?;
    let store_roots = paths.store_roots();
    let local_loop_roots = paths.local_loop_roots();
    let mut connection = sql::open(&paths.global_db()).await?;
    let headers = load_headers(&mut connection).await?;
    let mut messages = HashMap::new();
    let mut active = HashSet::new();
    for database in paths.state_databases()? {
        let mut other;
        let state = if database == paths.global_db() {
            &mut connection
        } else {
            other = sql::open(&database).await?;
            &mut other
        };
        count_bubbles(state, &mut messages).await?;
        active.extend(load_active(state).await?);
    }
    for (id, directories) in &transcript_roots {
        let count = messages.entry(id.clone()).or_default();
        for directory in directories {
            *count += transcript_messages(directory).map_err(|error| {
                std::io::Error::new(
                    error.kind(),
                    format!(
                        "cannot read Cursor transcripts in {}: {error}",
                        directory.display()
                    ),
                )
            })?;
        }
    }

    active.extend(
        headers
            .iter()
            .filter(|(_, h)| h.draft)
            .map(|(id, _)| id.clone()),
    );
    let protected = protected_ids(&headers, &active);
    let history = messages
        .iter()
        .filter(|(_, n)| **n > 0)
        .map(|(id, _)| id)
        .chain(search.updated.keys())
        .chain(headers.iter().filter(|(_, h)| h.archived).map(|(id, _)| id));
    let parents_with_history = ancestors(&headers, history);
    let plan_registry = item_value(&mut connection, "composer.planRegistry").await?;
    let tab_places = load_tab_places(&mut connection).await?;
    let metadata = item_value(&mut connection, "workspaceMetadata.entries").await?;
    let recent = item_value(&mut connection, "history.recentlyOpenedPathsList").await?;
    let projects = item_value(&mut connection, "cursor/glass.additionalProjects").await?;
    let workspace_prune = workspaces::prune(
        paths,
        metadata.as_deref(),
        recent.as_deref(),
        projects.as_deref(),
    )?;
    let (orphan_database_keys, orphan_layout_keys, orphan_database_bytes, orphan_layout_bytes) =
        load_orphans(
            paths,
            &mut connection,
            &headers,
            &protected,
            &transcript_roots
                .keys()
                .chain(store_roots.keys())
                .chain(local_loop_roots.keys())
                .chain(search.updated.keys())
                .cloned()
                .collect(),
        )
        .await?;
    Ok(Inventory {
        headers,
        messages,
        parents_with_history,
        protected,
        transcript_roots,
        store_roots,
        local_loop_roots,
        plan_registry,
        tab_places,
        workspace_prune,
        orphan_database_keys,
        orphan_layout_keys,
        orphan_database_bytes,
        orphan_layout_bytes,
        search_archived: search.archived,
        search_titles: search.titles,
        search_updated: search.updated,
    })
}

async fn item_value(connection: &mut SqliteConnection, key: &str) -> Result<Option<Vec<u8>>> {
    if !sql::table_exists(connection, "ItemTable").await? {
        return Ok(None);
    }
    Ok(
        sqlx::query_scalar("SELECT CAST(value AS BLOB) FROM ItemTable WHERE key = ?")
            .bind(key)
            .fetch_optional(connection)
            .await?,
    )
}

async fn load_tab_places(connection: &mut SqliteConnection) -> Result<Vec<(String, Vec<u8>)>> {
    let mut places = Vec::new();
    if !sql::table_exists(connection, "ItemTable").await? {
        return Ok(places);
    }
    sql::for_each_row(
        connection,
        "SELECT key, CAST(value AS BLOB) AS value FROM ItemTable WHERE key GLOB 'cursor/glass.tabs.v2/*/places.json'",
        |row| places.push((row.get("key"), row.get("value"))),
    )
    .await?;
    Ok(places)
}

async fn load_orphans(
    paths: &CursorPaths,
    global: &mut SqliteConnection,
    headers: &HashMap<String, Header>,
    protected: &HashSet<String>,
    offered: &HashSet<String>,
) -> Result<(
    HashMap<PathBuf, HashMap<String, Vec<String>>>,
    HashMap<PathBuf, HashMap<String, Vec<String>>>,
    u64,
    u64,
)> {
    let mut database_keys = HashMap::new();
    let mut layout_keys = HashMap::new();
    let mut database_bytes = 0;
    let mut layout_bytes = 0;
    for database in paths.state_databases()? {
        let mut other;
        let state = if database == paths.global_db() {
            &mut *global
        } else {
            other = sql::open(&database).await?;
            &mut other
        };
        for table in ["cursorDiskKV", "ItemTable"] {
            if !sql::table_exists(state, table).await? {
                continue;
            }
            sql::for_each_row(
                state,
                &format!("SELECT key, length(CAST(value AS BLOB)) AS bytes FROM {table}"),
                |row| {
                    let key: String = row.get("key");
                    let bytes = row.get::<i64, _>("bytes") as u64;
                    let owner = keys::conversation_owner(&key);
                    if let Some(owner) = owner {
                        if !headers.contains_key(owner)
                            && !protected.contains(owner)
                            && !offered.contains(owner)
                        {
                            database_keys
                                .entry(database.clone())
                                .or_insert_with(HashMap::new)
                                .entry(table.to_owned())
                                .or_insert_with(Vec::new)
                                .push(key);
                            database_bytes += bytes;
                        }
                        return;
                    }
                    if let Some(owner) = keys::layout_owner(&key) {
                        if !headers.contains_key(owner)
                            && !protected.contains(owner)
                            && !offered.contains(owner)
                        {
                            layout_keys
                                .entry(database.clone())
                                .or_insert_with(HashMap::new)
                                .entry(table.to_owned())
                                .or_insert_with(Vec::new)
                                .push(key);
                            layout_bytes += bytes;
                        }
                    }
                },
            )
            .await?;
        }
    }
    Ok((database_keys, layout_keys, database_bytes, layout_bytes))
}

async fn load_headers(connection: &mut SqliteConnection) -> Result<HashMap<String, Header>> {
    if !sql::table_exists(connection, "composerHeaders").await? {
        return Err(Error::Config(
            "Cursor database is missing the composerHeaders table".into(),
        ));
    }
    let mut headers = HashMap::new();
    use futures_util::TryStreamExt as _;
    let mut rows = sqlx::query("SELECT composerId, isSubagent, isArchived, createdAt, lastUpdatedAt, CAST(value AS BLOB) AS value FROM composerHeaders").fetch(connection);
    while let Some(row) = rows.try_next().await? {
        let id: String = row.try_get("composerId")?;
        let bytes: Vec<u8> = row.try_get("value")?;
        let value = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .filter(|v| v.is_object() && v.get("isDraft").is_none_or(Value::is_boolean))
            .ok_or_else(|| Error::Config(format!("invalid Cursor conversation header: {id}")))?;
        let header = parse_header(&id, &value, &row);
        headers.insert(id, header);
    }
    Ok(headers)
}

fn parse_header(id: &str, value: &Value, row: &sqlx::sqlite::SqliteRow) -> Header {
    let parents = ["parentComposerId", "rootParentConversationId"]
        .into_iter()
        .filter_map(|key| value.get("subagentInfo")?.get(key)?.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect();
    Header {
        parents,
        subagent: row.get::<i64, _>("isSubagent") != 0,
        archived: row.get::<i64, _>("isArchived") != 0,
        draft: value
            .get("isDraft")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || id == "empty-state-draft",
        name: value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        created_at_ms: row.get::<Option<i64>, _>("createdAt").unwrap_or(0),
        updated_at_ms: row.get::<Option<i64>, _>("lastUpdatedAt").unwrap_or(0),
    }
}

async fn count_bubbles(
    connection: &mut SqliteConnection,
    messages: &mut HashMap<String, Messages>,
) -> Result<()> {
    for table in ["cursorDiskKV", "ItemTable"] {
        if !sql::table_exists(connection, table).await? {
            continue;
        }
        sql::for_each_row(
            connection,
            &format!("SELECT key FROM {table} WHERE key GLOB 'bubbleId:*:*'"),
            |row| {
                let key: &str = row.get("key");
                if let Some(id) = key.split(':').nth(1) {
                    *messages.entry(id.to_owned()).or_default() += 1;
                }
            },
        )
        .await?;
    }
    Ok(())
}

/// Non-empty lines of every JSONL file in one transcript directory.
fn transcript_messages(directory: &std::path::Path) -> std::io::Result<i64> {
    let mut count = 0;
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("jsonl") {
            continue;
        }
        if !super::paths::checked_unlinked(&path)? || !entry.file_type()?.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("expected a regular transcript file: {}", path.display()),
            ));
        }
        for line in BufReader::new(std::fs::File::open(path)?).lines() {
            if !line?.trim().is_empty() {
                count += 1;
            }
        }
    }
    Ok(count)
}

async fn load_active(connection: &mut SqliteConnection) -> Result<HashSet<String>> {
    if !sql::table_exists(connection, "ItemTable").await? {
        return Ok(HashSet::new());
    }
    let mut active = HashSet::new();
    let queues: Vec<Vec<u8>> = sqlx::query_scalar("SELECT CAST(value AS BLOB) FROM ItemTable WHERE key = 'workbench.backgroundComposer.persistentData'")
        .fetch_all(connection).await?;
    for bytes in queues {
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| invalid_queue())?;
        if !value.is_object() && !value.is_array() {
            return Err(invalid_queue());
        }
        collect_composer_ids(&value, &mut active)?;
    }
    Ok(active)
}

fn invalid_queue() -> Error {
    Error::Config("无法读取 Cursor 后台会话队列；为保护排队中的会话，已停止清理。".into())
}

fn collect_composer_ids(value: &Value, result: &mut HashSet<String>) -> Result<()> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if key == "composerId" {
                    let id = child
                        .as_str()
                        .filter(|id| !id.trim().is_empty())
                        .ok_or_else(invalid_queue)?;
                    result.insert(id.to_owned());
                } else {
                    collect_composer_ids(child, result)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_composer_ids(item, result)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `active` plus every conversation whose ancestor chain reaches it. A subagent
/// of an open conversation is still open, so it can never be a deletion target.
fn protected_ids(headers: &HashMap<String, Header>, active: &HashSet<String>) -> HashSet<String> {
    let children = children_by_parent(headers);
    let mut protected = active.clone();
    let mut queue: Vec<&str> = active.iter().map(String::as_str).collect();
    while let Some(id) = queue.pop() {
        for child in children.get(id).into_iter().flatten() {
            if protected.insert((*child).to_owned()) {
                queue.push(child);
            }
        }
    }
    protected.extend(ancestors(headers, &protected));
    protected
}

fn ancestors<'a>(
    headers: &HashMap<String, Header>,
    ids: impl IntoIterator<Item = &'a String>,
) -> HashSet<String> {
    let mut ancestors = HashSet::new();
    let mut queue: Vec<&Header> = ids.into_iter().filter_map(|id| headers.get(id)).collect();
    while let Some(header) = queue.pop() {
        for parent in &header.parents {
            if ancestors.insert(parent.clone()) {
                queue.extend(headers.get(parent));
            }
        }
    }
    ancestors
}

fn children_by_parent(headers: &HashMap<String, Header>) -> HashMap<&str, Vec<&str>> {
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for (id, header) in headers {
        for parent in &header.parents {
            children.entry(parent).or_default().push(id);
        }
    }
    children
}

/// Every conversation id a cleanup of `roots` touches: the roots plus each
/// descendant subagent, so no child survives a deleted parent.
pub(super) fn expand_targets(
    headers: &HashMap<String, Header>,
    roots: &BTreeSet<String>,
) -> BTreeSet<String> {
    let children = children_by_parent(headers);
    let mut targets = roots.clone();
    let mut queue: Vec<&str> = roots.iter().map(String::as_str).collect();
    while let Some(id) = queue.pop() {
        for child in children.get(id).into_iter().flatten() {
            if targets.insert((*child).to_owned()) {
                queue.push(child);
            }
        }
    }
    targets
}

struct SearchIndex {
    archived: HashSet<String>,
    titles: HashMap<String, String>,
    updated: HashMap<String, i64>,
}

async fn load_search_index(paths: &CursorPaths) -> Result<SearchIndex> {
    let mut index = SearchIndex {
        archived: HashSet::new(),
        titles: HashMap::new(),
        updated: HashMap::new(),
    };
    if !super::paths::optional_unlinked(&paths.search_db())? {
        return Ok(index);
    }
    let mut connection = sql::open(&paths.search_db()).await?;
    if !sql::table_exists(&mut connection, "conversations").await? {
        return Ok(index);
    }
    let mut rows = Vec::new();
    sql::for_each_row(
        &mut connection,
        "SELECT id, title, updated_at, is_archived FROM conversations",
        |row| {
            rows.push((
                row.get::<String, _>("id"),
                row.try_get::<String, _>("title").ok(),
                row.get::<i64, _>("updated_at"),
                row.get::<i64, _>("is_archived"),
            ));
        },
    )
    .await?;
    let mut reopened = HashSet::new();
    for (id, title, updated_at, is_archived) in rows {
        if let Some(title) = title {
            index.titles.entry(id.clone()).or_insert(title);
        }
        index.updated.entry(id.clone()).or_insert(updated_at);
        if is_archived != 0 {
            index.archived.insert(id);
        } else {
            reopened.insert(id);
        }
    }
    // A conversation reopened after being archived must not stay archived.
    index.archived.retain(|id| !reopened.contains(id));
    Ok(index)
}
