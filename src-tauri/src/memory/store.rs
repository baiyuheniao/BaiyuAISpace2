// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//! MemoryState 的存储层：建库、读写条目、向量、审计

use super::*;

impl MemoryState {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(err)?;
        }
        Self::from_connection(Connection::open(path).map_err(err)?)
    }
    pub(super) fn from_connection(db: Connection) -> Result<Self, String> {
        db.execute_batch("PRAGMA secure_delete=ON;
            CREATE TABLE IF NOT EXISTS memory_entries(id TEXT PRIMARY KEY, scope TEXT NOT NULL, owner TEXT NOT NULL, kind TEXT NOT NULL, content TEXT NOT NULL, source TEXT NOT NULL, updated_at INTEGER NOT NULL, confirmed INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS memory_scope ON memory_entries(scope,owner);
            CREATE TABLE IF NOT EXISTS memory_config(id INTEGER PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS memory_vectors(id TEXT PRIMARY KEY, signature TEXT NOT NULL, content TEXT NOT NULL, vector TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS memory_audit(id INTEGER PRIMARY KEY AUTOINCREMENT, action TEXT NOT NULL, entry_id TEXT NOT NULL, at INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS memory_forgotten(id TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS memory_compactions(owner TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS memory_dream_runs(owner TEXT PRIMARY KEY, last_source INTEGER NOT NULL);").map_err(err)?;
        Ok(Self {
            db: Mutex::new(db),
            active: Arc::new(AtomicUsize::new(0)),
            last_activity: Arc::new(AtomicI64::new(now())),
            dream_cancel: Mutex::new(None),
        })
    }
    pub fn activity(&self) -> Activity {
        self.active.fetch_add(1, Ordering::Relaxed);
        self.last_activity.store(now(), Ordering::Relaxed);
        if let Ok(token) = self.dream_cancel.lock() {
            if let Some(token) = token.as_ref() {
                token.cancel();
            }
        }
        Activity {
            active: self.active.clone(),
            last: self.last_activity.clone(),
        }
    }
    pub fn settings(&self) -> Settings {
        let Ok(db) = self.db.lock() else {
            return Settings {
                enabled: false,
                ..Settings::default()
            };
        };
        match db.query_row("SELECT value FROM memory_config WHERE id=1", [], |r| {
            r.get::<_, String>(0)
        }) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|_| Settings {
                enabled: false,
                ..Settings::default()
            }),
            Err(rusqlite::Error::QueryReturnedNoRows) => Settings::default(),
            Err(_) => Settings {
                enabled: false,
                ..Settings::default()
            },
        }
    }
    pub fn compaction(&self, owner: &str) -> Option<llm::ContextCompaction> {
        self.db
            .lock()
            .ok()
            .and_then(|db| {
                db.query_row(
                    "SELECT value FROM memory_compactions WHERE owner=?1",
                    [owner],
                    |r| r.get::<_, String>(0),
                )
                .ok()
            })
            .and_then(|s| serde_json::from_str(&s).ok())
    }
    pub fn save_compaction(
        &self,
        owner: &str,
        value: &llm::ContextCompaction,
    ) -> Result<(), String> {
        self.db
            .lock()
            .map_err(err)?
            .execute(
                "INSERT OR REPLACE INTO memory_compactions VALUES(?1,?2)",
                params![owner, serde_json::to_string(value).map_err(err)?],
            )
            .map_err(err)?;
        Ok(())
    }
    pub fn entries(&self) -> Result<Vec<Entry>, String> {
        let db = self.db.lock().map_err(err)?;
        let mut query = db.prepare("SELECT id,scope,owner,kind,content,source,updated_at,confirmed FROM memory_entries ORDER BY updated_at DESC").map_err(err)?;
        let rows = query
            .query_map([], |r| {
                Ok(Entry {
                    id: r.get(0)?,
                    scope: r.get(1)?,
                    owner: r.get(2)?,
                    kind: r.get(3)?,
                    content: r.get(4)?,
                    source: r.get(5)?,
                    updated_at: r.get(6)?,
                    confirmed: r.get(7)?,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }
    pub(super) fn put(&self, e: Entry) -> Result<(), String> {
        let mut db = self.db.lock().map_err(err)?;
        let tx = db.transaction().map_err(err)?;
        let forgotten: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_forgotten WHERE id=?1)",
                [&e.id],
                |r| r.get(0),
            )
            .map_err(err)?;
        if forgotten {
            return Ok(());
        }
        tx.execute("INSERT INTO memory_entries VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(id) DO UPDATE SET content=excluded.content,kind=excluded.kind,updated_at=excluded.updated_at,confirmed=excluded.confirmed", params![e.id,e.scope,e.owner,e.kind,redact(&cap(&e.content,16000)),cap(&redact(&e.source),4096),e.updated_at,e.confirmed]).map_err(err)?;
        tx.execute("DELETE FROM memory_vectors WHERE id=?1", [&e.id])
            .map_err(err)?;
        tx.execute(
            "INSERT INTO memory_audit(action,entry_id,at) VALUES('remember',?1,?2)",
            params![e.id, now()],
        )
        .map_err(err)?;
        tx.commit().map_err(err)
    }
    pub fn capture(&self, ctx: &Context, message_id: &str, text: &str) -> Result<(), String> {
        let settings = self.settings();
        if !settings.enabled || !settings.capture || text.trim().is_empty() {
            return Ok(());
        }
        let id = format!(
            "capture:{:x}",
            Sha256::digest(format!("{}:{message_id}", ctx.session).as_bytes())
        );
        if self
            .entries()?
            .iter()
            .any(|e| e.id == id && (e.confirmed || e.content == redact(&cap(text, 8000))))
        {
            return Ok(());
        }
        self.put(Entry {
            id,
            scope: "session".into(),
            owner: ctx.session.clone(),
            kind: "context".into(),
            content: cap(text, 8000),
            source: format!("{} / {}", ctx.workspace, message_id),
            updated_at: now(),
            confirmed: false,
        })
    }
    pub(super) fn forget(&self, ids: &[String]) -> Result<usize, String> {
        let mut db = self.db.lock().map_err(err)?;
        let tx = db.transaction().map_err(err)?;
        let mut count = 0;
        // 由原记录派生的后台建议也一并遗忘，避免正文从派生记忆中泄漏回来。
        let mut all_ids = ids.to_vec();
        {
            let mut stmt = tx
                .prepare("SELECT id,source FROM memory_entries")
                .map_err(err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(err)?;
            let dependencies = rows.collect::<Result<Vec<_>, _>>().map_err(err)?;
            loop {
                let before = all_ids.len();
                for (id, source) in &dependencies {
                    if !all_ids.contains(id)
                        && all_ids
                            .iter()
                            .any(|parent| source.split(',').any(|s| s == parent))
                    {
                        all_ids.push(id.clone());
                    }
                }
                if all_ids.len() == before {
                    break;
                }
            }
        }
        all_ids.sort();
        all_ids.dedup();
        for id in &all_ids {
            count += tx
                .execute("DELETE FROM memory_entries WHERE id=?1", [id])
                .map_err(err)?;
            tx.execute("DELETE FROM memory_vectors WHERE id=?1", [id])
                .map_err(err)?;
            // 保留不可逆的 ID 墓碑，防止相同历史消息下次被自动采集回来；审计不存正文。
            tx.execute("INSERT OR IGNORE INTO memory_forgotten VALUES(?1)", [id])
                .map_err(err)?;
            tx.execute(
                "INSERT INTO memory_audit(action,entry_id,at) VALUES('forget',?1,?2)",
                params![id, now()],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)?;
        Ok(count)
    }
}
