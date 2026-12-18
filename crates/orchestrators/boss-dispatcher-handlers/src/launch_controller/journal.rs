//! The launch controller's durable file journal.
use super::Journal;
use async_trait::async_trait;
use serde_json::Value;
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

pub struct FileJournal {
    root: PathBuf,
    sequence: u64,
    last: std::collections::BTreeMap<String, PathBuf>,
}

impl FileJournal {
    pub async fn create(root: &Path) -> Result<Self, String> {
        let mut builder = tokio::fs::DirBuilder::new();
        // mode-bits-ok: a new controller-owned private durable run journal
        builder.mode(0o700);
        builder.create(root).await.map_err(|e| e.to_string())?;
        Ok(Self {
            root: root.to_path_buf(),
            sequence: 0,
            last: std::collections::BTreeMap::new(),
        })
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn latest(&self, kind: &str) -> Option<&Path> {
        self.last.get(kind).map(PathBuf::as_path)
    }
    async fn original(&mut self, name: &str, bytes: &[u8]) -> Result<(), String> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or("journal sequence overflow")?;
        let path = self.root.join(format!("{:08}-{name}", self.sequence));
        durable_file(&path, bytes).await?;
        self.last.insert(name.into(), path);
        Ok(())
    }
}

pub async fn durable_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut options = tokio::fs::OpenOptions::new();
    // mode-bits-ok: exact original evidence private to the controller
    options.write(true).create_new(true).mode(0o600);
    let mut file = options.open(path).await.map_err(|e| e.to_string())?;
    file.write_all(bytes).await.map_err(|e| e.to_string())?;
    file.sync_all().await.map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent() {
        tokio::fs::File::open(parent)
            .await
            .map_err(|e| e.to_string())?
            .sync_all()
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[async_trait]
impl Journal for FileJournal {
    async fn append(&mut self, kind: &str, bytes: &[u8]) -> Result<(), String> {
        if !kind
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err("invalid journal kind".into());
        }
        self.original(kind, bytes).await
    }
    async fn record(&mut self, key: &str, value: &Value) -> Result<(), String> {
        if !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err("invalid monotonic journal key".into());
        }
        let path = self.root.join(format!("{key}.json"));
        let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
        if path.exists() {
            if tokio::fs::read(&path).await.map_err(|e| e.to_string())? == bytes {
                return Ok(());
            }
            return Err(format!("journal refuses to replace {key}"));
        }
        durable_file(&path, &bytes).await
    }
}
