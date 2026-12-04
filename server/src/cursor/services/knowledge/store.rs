//! Persists rules as markdown files with a JSON metadata sidecar.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex, OnceLock, Weak},
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

const META_FILE: &str = "meta.json";
const TRANSACTION_FILE: &str = ".transaction.json";
const RULE_EXTENSION: &str = "md";
pub const LOCAL_ID_PREFIX: &str = "local-";

/// 一条规则的完整视图:knowledge 来自 md 文件,其余字段来自 meta.json。
#[derive(Clone, Debug, PartialEq)]
pub struct RuleRecord {
    pub id: String,
    pub knowledge: String,
    pub title: String,
    pub created_at: String,
    pub is_generated: bool,
    pub git_origin: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalOp {
    Add,
    Update,
    Remove,
}

/// 离线期间未同步到上游的一次变更。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub op: JournalOp,
    pub id: String,
    /// Composer that created an offline add; replayed so the upstream keeps
    /// the same association instead of receiving an anonymous rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composer_id: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Meta {
    #[serde(default)]
    rules: BTreeMap<String, RuleMeta>,
    #[serde(default)]
    journal: Vec<JournalEntry>,
}

/// A write-ahead transaction makes the Markdown projection and replay metadata
/// one recoverable mutation. Applying it is idempotent, so startup can finish an
/// interrupted commit before serving reads.
#[derive(Serialize, Deserialize)]
struct Transaction {
    meta: Meta,
    #[serde(default)]
    writes: BTreeMap<String, String>,
    #[serde(default)]
    deletes: Vec<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct RuleMeta {
    #[serde(default)]
    title: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    is_generated: bool,
    #[serde(default)]
    git_origin: String,
}

/// md 文件为核心的规则存储。
///
/// Every instance opened for the same root in this process shares one lock, so
/// a separately opened store (the prompt merge) cannot read or apply a
/// half-committed transaction next to a service handler. Writers in another
/// process are not serialized; the managed data directory is owned by this
/// server process.
pub struct RuleStore {
    root: PathBuf,
    lock: Arc<Mutex<()>>,
}

fn root_lock(root: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<StdMutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Default::default)
        .lock()
        .expect("rule store registry poisoned");
    if let Some(lock) = locks.get(root).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(root.to_path_buf(), Arc::downgrade(&lock));
    lock
}

impl RuleStore {
    pub fn open(root: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&root)?;
        let root = std::fs::canonicalize(&root)?;
        let store = Self {
            lock: root_lock(&root),
            root,
        };
        {
            let _guard = store.lock.lock();
            store.recover()?;
        }
        Ok(store)
    }

    pub fn list(&self) -> Result<Vec<RuleRecord>> {
        let _guard = self.lock.lock();
        let meta = self.read_meta()?;
        let mut records = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let path = entry?.path();
            if path.extension().and_then(|value| value.to_str()) != Some(RULE_EXTENSION) {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            if validate_id(id).is_err() {
                continue;
            }
            let knowledge = match std::fs::read_to_string(&path) {
                Ok(knowledge) => knowledge,
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "skipping unreadable rule; file left unchanged");
                    continue;
                }
            };
            records.push(assemble(id, knowledge, meta.rules.get(id), &path));
        }
        records.sort_by(|left, right| {
            timestamp(&right.created_at)
                .cmp(&timestamp(&left.created_at))
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(records)
    }

    pub fn get(&self, id: &str) -> Result<Option<RuleRecord>> {
        validate_id(id)?;
        let _guard = self.lock.lock();
        let meta = self.read_meta()?;
        let path = self.rule_path(id);
        let knowledge = match std::fs::read_to_string(&path) {
            Ok(knowledge) => knowledge,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        Ok(Some(assemble(id, knowledge, meta.rules.get(id), &path)))
    }

    pub fn insert_new(&self, record: &RuleRecord) -> Result<()> {
        validate_id(&record.id)?;
        let _guard = self.lock.lock();
        let meta = self.read_meta()?;
        if meta.rules.contains_key(&record.id)
            || self.rule_path(&record.id).try_exists()?
            || meta.journal.iter().any(|entry| entry.id == record.id)
        {
            return Err(Error::Protocol(format!(
                "upstream rule id {} is already occupied; insertion rejected",
                record.id
            )));
        }
        self.upsert_locked(record)
    }

    pub fn upsert(&self, record: &RuleRecord) -> Result<()> {
        let _guard = self.lock.lock();
        self.upsert_locked(record)
    }

    fn upsert_locked(&self, record: &RuleRecord) -> Result<()> {
        validate_id(&record.id)?;
        let mut meta = self.read_meta()?;
        meta.rules.insert(record.id.clone(), rule_meta(record));
        self.commit(Transaction {
            meta,
            writes: BTreeMap::from([(record.id.clone(), record.knowledge.clone())]),
            deletes: Vec::new(),
        })
    }

    pub fn upsert_and_record_add(
        &self,
        record: &RuleRecord,
        composer_id: Option<&str>,
    ) -> Result<()> {
        validate_id(&record.id)?;
        let _guard = self.lock.lock();
        let mut meta = self.read_meta()?;
        meta.rules.insert(record.id.clone(), rule_meta(record));
        meta.journal.push(JournalEntry {
            op: JournalOp::Add,
            id: record.id.clone(),
            composer_id: composer_id.map(str::to_owned),
        });
        self.commit(Transaction {
            meta,
            writes: BTreeMap::from([(record.id.clone(), record.knowledge.clone())]),
            deletes: Vec::new(),
        })
    }

    pub fn upsert_and_record_update(&self, record: &RuleRecord) -> Result<()> {
        validate_id(&record.id)?;
        let _guard = self.lock.lock();
        let mut meta = self.read_meta()?;
        meta.rules.insert(record.id.clone(), rule_meta(record));
        if !journal_contains(&meta.journal, &record.id, JournalOp::Add) {
            let op = if record.id.starts_with(LOCAL_ID_PREFIX) {
                JournalOp::Add
            } else {
                JournalOp::Update
            };
            if !journal_contains(&meta.journal, &record.id, op) {
                meta.journal.push(JournalEntry {
                    op,
                    id: record.id.clone(),
                    composer_id: None,
                });
            }
        }
        self.commit(Transaction {
            meta,
            writes: BTreeMap::from([(record.id.clone(), record.knowledge.clone())]),
            deletes: Vec::new(),
        })
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        validate_id(id)?;
        let _guard = self.lock.lock();
        let mut meta = self.read_meta()?;
        meta.rules.remove(id);
        self.commit(Transaction {
            meta,
            writes: BTreeMap::new(),
            deletes: vec![id.into()],
        })
    }

    pub fn remove_and_record(&self, id: &str) -> Result<()> {
        validate_id(id)?;
        let _guard = self.lock.lock();
        let mut meta = self.read_meta()?;
        meta.rules.remove(id);
        let never_synced = journal_contains(&meta.journal, id, JournalOp::Add);
        meta.journal.retain(|entry| entry.id != id);
        if !never_synced && !id.starts_with(LOCAL_ID_PREFIX) {
            meta.journal.push(JournalEntry {
                op: JournalOp::Remove,
                id: id.into(),
                composer_id: None,
            });
        }
        self.commit(Transaction {
            meta,
            writes: BTreeMap::new(),
            deletes: vec![id.into()],
        })
    }

    /// An incremental mirror must not claim an existing hand-written file.
    pub fn mirror_upsert(&self, record: &RuleRecord) -> Result<()> {
        validate_id(&record.id)?;
        let _guard = self.lock.lock();
        let meta = self.read_meta()?;
        if meta.journal.iter().any(|entry| entry.id == record.id)
            || (!meta.rules.contains_key(&record.id) && self.rule_path(&record.id).try_exists()?)
        {
            return Ok(());
        }
        self.upsert_locked(record)
    }

    /// 用上游的完整列表覆盖本地镜像;仅应在日志为空(已全部回放)时调用。
    pub fn replace_all(&self, records: &[RuleRecord]) -> Result<()> {
        let _guard = self.lock.lock();
        let mut meta = self.read_meta()?;
        if !meta.journal.is_empty() {
            return Err(Error::Store(
                "cannot replace rules while offline changes are pending".into(),
            ));
        }
        let previous = std::mem::take(&mut meta.rules);
        let mut writes = BTreeMap::new();
        for record in records {
            validate_id(&record.id)?;
            if !previous.contains_key(&record.id) && self.rule_path(&record.id).try_exists()? {
                continue;
            }
            writes.insert(record.id.clone(), record.knowledge.clone());
            meta.rules.insert(record.id.clone(), rule_meta(record));
        }
        // With no pending journal, `local-*` belongs to LocalMock rather than
        // the upstream mirror. Preserve its metadata and Markdown when a
        // complete upstream snapshot omits it.
        for (id, rule) in &previous {
            if id.starts_with(LOCAL_ID_PREFIX) {
                meta.rules.entry(id.clone()).or_insert_with(|| rule.clone());
            }
        }
        // For mirror IDs, only metadata establishes ownership. A valid
        // Markdown name alone does not authorize deleting a hand-written file.
        let deletes = previous
            .into_keys()
            .filter(|id| !meta.rules.contains_key(id))
            .collect();
        self.commit(Transaction {
            meta,
            writes,
            deletes,
        })
    }

    pub fn scope(&self, id: &str) -> Result<Option<String>> {
        validate_id(id)?;
        let _guard = self.lock.lock();
        Ok(self
            .read_meta()?
            .rules
            .get(id)
            .map(|rule| rule.git_origin.clone()))
    }

    pub fn pending_ids(&self) -> Result<HashSet<String>> {
        let _guard = self.lock.lock();
        let meta = self.read_meta()?;
        Ok(meta.journal.into_iter().map(|entry| entry.id).collect())
    }

    pub fn journal_len(&self) -> Result<usize> {
        let _guard = self.lock.lock();
        Ok(self.read_meta()?.journal.len())
    }

    /// Keep an unreadable rule's intent durable, but let this replay inspect
    /// the remaining entries. The caller visits at most the initial length.
    pub fn defer_journal(&self) -> Result<()> {
        let _guard = self.lock.lock();
        let mut meta = self.read_meta()?;
        if !meta.journal.is_empty() {
            let entry = meta.journal.remove(0);
            meta.journal.push(entry);
            self.write_meta(&meta)?;
        }
        Ok(())
    }

    pub fn journal_front(&self) -> Result<Option<JournalEntry>> {
        let _guard = self.lock.lock();
        Ok(self.read_meta()?.journal.first().cloned())
    }

    pub fn pop_journal(&self) -> Result<()> {
        let _guard = self.lock.lock();
        let mut meta = self.read_meta()?;
        if !meta.journal.is_empty() {
            meta.journal.remove(0);
            self.write_meta(&meta)?;
        }
        Ok(())
    }

    pub fn promote_and_pop(&self, old_id: &str, new_id: &str) -> Result<()> {
        validate_id(old_id)?;
        let _guard = self.lock.lock();
        validate_id(new_id)?;
        let mut meta = self.read_meta()?;
        if old_id != new_id
            && (meta.rules.contains_key(new_id)
                || self.rule_path(new_id).try_exists()?
                || meta.journal.iter().any(|entry| entry.id == new_id))
        {
            return Err(Error::Protocol(format!(
                "upstream rule id {new_id} is already occupied; promotion rejected"
            )));
        }
        let knowledge = std::fs::read_to_string(self.rule_path(old_id))?;
        if let Some(rule) = meta.rules.remove(old_id) {
            meta.rules.insert(new_id.into(), rule);
        }
        if meta
            .journal
            .first()
            .is_some_and(|entry| entry.id == old_id && entry.op == JournalOp::Add)
        {
            meta.journal.remove(0);
        }
        self.commit(Transaction {
            meta,
            writes: BTreeMap::from([(new_id.into(), knowledge)]),
            deletes: if old_id == new_id {
                Vec::new()
            } else {
                vec![old_id.into()]
            },
        })
    }

    fn rule_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.{RULE_EXTENSION}"))
    }

    fn meta_path(&self) -> PathBuf {
        self.root.join(META_FILE)
    }

    fn transaction_path(&self) -> PathBuf {
        self.root.join(TRANSACTION_FILE)
    }

    fn read_meta(&self) -> Result<Meta> {
        self.recover()?;
        let bytes = match std::fs::read(self.meta_path()) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Meta::default())
            }
            Err(error) => return Err(error.into()),
        };
        let meta = serde_json::from_slice::<Meta>(&bytes).map_err(|error| {
            Error::Store(format!("rules metadata cannot be decoded; original file retained for explicit recovery: {error}"))
        })?;
        for id in meta
            .rules
            .keys()
            .chain(meta.journal.iter().map(|entry| &entry.id))
        {
            validate_id(id).map_err(|error| {
                Error::Store(format!(
                    "rules metadata contains an invalid id; original file retained for explicit recovery: {error}"
                ))
            })?;
        }
        Ok(meta)
    }

    fn write_meta(&self, meta: &Meta) -> Result<()> {
        write_atomic(&self.meta_path(), &serde_json::to_vec_pretty(meta)?)
    }

    fn commit(&self, transaction: Transaction) -> Result<()> {
        write_atomic(
            &self.transaction_path(),
            &serde_json::to_vec_pretty(&transaction)?,
        )?;
        self.apply_transaction(&transaction)?;
        remove_file_if_exists(&self.transaction_path())
    }

    fn recover(&self) -> Result<()> {
        let bytes = match std::fs::read(self.transaction_path()) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let transaction = serde_json::from_slice::<Transaction>(&bytes)
            .map_err(Error::from)
            .and_then(|transaction| {
                for id in transaction
                    .writes
                    .keys()
                    .chain(transaction.deletes.iter())
                    .chain(transaction.meta.rules.keys())
                {
                    validate_id(id)?;
                }
                for entry in &transaction.meta.journal {
                    validate_id(&entry.id)?;
                }
                Ok(transaction)
            });
        let transaction = match transaction {
            Ok(transaction) => transaction,
            Err(error) => {
                self.quarantine(&self.transaction_path())?;
                tracing::error!(%error, "invalid rules transaction isolated before any writes");
                return Ok(());
            }
        };
        self.apply_transaction(&transaction)?;
        remove_file_if_exists(&self.transaction_path())
    }

    fn quarantine(&self, path: &Path) -> Result<()> {
        let name = path
            .file_name()
            .expect("rule files have a name")
            .to_string_lossy();
        let backup = self
            .root
            .join(format!("{name}.corrupt-{}", uuid::Uuid::new_v4()));
        std::fs::rename(path, &backup)?;
        tracing::error!(path = %path.display(), backup = %backup.display(), "isolated corrupt rule data; original bytes preserved");
        Ok(())
    }

    fn apply_transaction(&self, transaction: &Transaction) -> Result<()> {
        for (id, knowledge) in &transaction.writes {
            validate_id(id)?;
            write_atomic(&self.rule_path(id), knowledge.as_bytes())?;
        }
        for id in &transaction.deletes {
            validate_id(id)?;
            remove_file_if_exists(&self.rule_path(id))?;
        }
        self.write_meta(&transaction.meta)
    }
}

fn assemble(id: &str, knowledge: String, meta: Option<&RuleMeta>, path: &Path) -> RuleRecord {
    match meta {
        Some(meta) => RuleRecord {
            id: id.into(),
            knowledge,
            title: meta.title.clone(),
            created_at: meta.created_at.clone(),
            is_generated: meta.is_generated,
            git_origin: meta.git_origin.clone(),
        },
        // 用户手放的 md 文件没有元数据,用文件名当标题、修改时间当创建时间。
        None => RuleRecord {
            id: id.into(),
            knowledge,
            title: id.into(),
            created_at: file_modified_at(path),
            is_generated: false,
            git_origin: String::new(),
        },
    }
}

fn rule_meta(record: &RuleRecord) -> RuleMeta {
    RuleMeta {
        title: record.title.clone(),
        created_at: record.created_at.clone(),
        is_generated: record.is_generated,
        git_origin: record.git_origin.clone(),
    }
}

fn journal_contains(journal: &[JournalEntry], id: &str, op: JournalOp) -> bool {
    journal.iter().any(|entry| entry.id == id && entry.op == op)
}

fn timestamp(created_at: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(created_at)
        .map(|time| time.timestamp_millis())
        .unwrap_or(0)
}

fn file_modified_at(path: &Path) -> String {
    let modified = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .unwrap_or_else(|_| std::time::SystemTime::now());
    chrono::DateTime::<chrono::Utc>::from(modified)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn validate_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(Error::Protocol(format!("invalid rule id: {id:?}")));
    }
    Ok(())
}

fn remove_file_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let directory = path.parent().expect("rule path has a parent");
    let temporary = directory.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    crate::fs::replace_file(&temporary, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })?;
    Ok(())
}

#[cfg(test)]
#[path = "../../../tests/unit/cursor/services/knowledge/store.rs"]
mod tests;
