//! 管理员登录会话存储（内存热表 + SQLite 异步持久化）。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::sync::watch;

use super::{random_token, token_hash};
use crate::clock::now_ms;
use crate::db::{Db, SessionRecord};

#[derive(Debug, Clone)]
struct SessionEntry {
    email: String,
    expires_ms: u64,
}

pub struct SessionStore {
    db: Arc<Db>,
    entries: RwLock<HashMap<String, SessionEntry>>,
    /// 每次删除或清理过期会话时递增，供活跃 SSE 连接即时感知会话失效。
    revocations: watch::Sender<u64>,
}

impl SessionStore {
    pub fn new(db: Arc<Db>, loaded: Vec<SessionRecord>) -> Self {
        let entries = loaded
            .into_iter()
            .map(|s| {
                (
                    s.token_hash,
                    SessionEntry {
                        email: s.email,
                        expires_ms: s.expires_ms,
                    },
                )
            })
            .collect();
        Self {
            db,
            entries: RwLock::new(entries),
            revocations: watch::channel(0).0,
        }
    }

    pub fn subscribe_revocations(&self) -> watch::Receiver<u64> {
        self.revocations.subscribe()
    }

    /// 创建会话，返回写入 Cookie 的明文令牌；服务端只保存其 SHA-256。
    pub fn create(&self, email: &str, ttl: Duration) -> String {
        let token = random_token(32);
        let hash = token_hash(&token);
        let now = now_ms();
        let expires_ms = now + ttl.as_millis() as u64;
        self.entries.write().unwrap().insert(
            hash.clone(),
            SessionEntry {
                email: email.to_owned(),
                expires_ms,
            },
        );
        self.db.save_session(SessionRecord {
            token_hash: hash,
            email: email.to_owned(),
            created_ms: now,
            expires_ms,
        });
        token
    }

    /// 按令牌哈希查询有效会话，返回登录邮箱。
    pub fn email(&self, hash: &str) -> Option<String> {
        let entries = self.entries.read().unwrap();
        let s = entries.get(hash)?;
        (s.expires_ms > now_ms()).then(|| s.email.clone())
    }

    pub fn delete(&self, hash: &str) {
        if self.entries.write().unwrap().remove(hash).is_some() {
            self.db.delete_session(hash.to_owned());
            self.revocations.send_modify(|v| *v = v.wrapping_add(1));
        }
    }

    /// 清理内存中的过期会话（数据库中的由后台维护任务清理）。
    pub fn gc(&self) {
        let now = now_ms();
        let mut entries = self.entries.write().unwrap();
        let before = entries.len();
        entries.retain(|_, s| s.expires_ms > now);
        let removed = entries.len() < before;
        drop(entries);
        if removed {
            self.revocations.send_modify(|v| *v = v.wrapping_add(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Retention;

    #[test]
    fn sessions_persist_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let retention = Retention {
            raw: Duration::from_secs(3600),
            rollup: Duration::from_secs(86400),
        };
        let token = {
            let (db, _, loaded) = Db::open(&path, retention).unwrap();
            let db = Arc::new(db);
            let store = SessionStore::new(db.clone(), loaded);
            let tok = store.create("alice@example.com", Duration::from_secs(3600));
            assert_eq!(
                store.email(&token_hash(&tok)).as_deref(),
                Some("alice@example.com")
            );
            db.close();
            tok
        };

        let (db, _, loaded) = Db::open(&path, retention).unwrap();
        let db = Arc::new(db);
        let store = SessionStore::new(db.clone(), loaded);
        let hash = token_hash(&token);
        assert_eq!(store.email(&hash).as_deref(), Some("alice@example.com"));
        store.delete(&hash);
        assert!(store.email(&hash).is_none());
        db.close();
    }
}
