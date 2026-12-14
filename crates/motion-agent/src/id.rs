//! agent id：首次启动时生成 UUIDv7 并持久化，之后保持不变（换主机名不影响历史归属）。
//! id 会出现在公开接口和 URL 中，因此不包含主机名等任何主机信息。

use std::io;
use std::path::{Path, PathBuf};

/// 默认的状态文件位置。
pub fn default_path() -> PathBuf {
    #[cfg(windows)]
    {
        let base = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
        return PathBuf::from(base).join("motion-agent").join("id");
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join("Library/Application Support/motion-agent/id");
    }
    #[cfg(unix)]
    {
        if unsafe { libc::geteuid() } == 0 {
            return PathBuf::from("/var/lib/motion-agent/id");
        }
        if let Some(state) = std::env::var_os("XDG_STATE_HOME") {
            return PathBuf::from(state).join("motion-agent/id");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(".local/state/motion-agent/id");
        }
    }
    #[allow(unreachable_code)]
    PathBuf::from("motion-agent.id")
}

/// 读取已保存的 id；不存在时生成并写入。
pub fn load_or_create(path: &Path) -> io::Result<String> {
    match std::fs::read_to_string(path) {
        Ok(s) if motion_proto::is_valid_agent_id(s.trim()) => return Ok(s.trim().to_owned()),
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid agent id in {}", path.display()),
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let id = uuid::Uuid::now_v7().to_string();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // 先写临时文件再改名，避免中途崩溃留下半个 id。
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, format!("{id}\n"))?;
    std::fs::rename(&tmp, path)?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_unique_ids() {
        let dir = std::env::temp_dir().join(format!("motion-agent-ids-{}", std::process::id()));
        let a = load_or_create(&dir.join("a")).unwrap();
        let b = load_or_create(&dir.join("b")).unwrap();
        assert!(motion_proto::is_valid_agent_id(&a), "{a}");
        assert_eq!(uuid::Uuid::parse_str(&a).unwrap().get_version_num(), 7);
        assert_ne!(a, b);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn persists() {
        let dir = std::env::temp_dir().join(format!("motion-agent-id-{}", std::process::id()));
        let path = dir.join("sub/id");
        let a = load_or_create(&path).unwrap();
        assert_eq!(load_or_create(&path).unwrap(), a);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
