use anyhow::{Context, Result};
use serde::Deserialize;
use uuid::Uuid;

const AUTH_BASE: &str = "https://webapp-prod.cloud.remarkable.engineering";
const SYNC_BASE: &str = "https://eu.tectonic.remarkable.com";

#[derive(Debug)]
pub struct Document {
    pub visible_name: String,
    pub doc_type: String,
    pub hash: String,
}

#[derive(Debug)]
struct Entry {
    hash: String,
    id: String,
}

#[derive(Debug, Deserialize)]
struct RootResponse {
    hash: String,
}

#[derive(Debug, Deserialize)]
struct Metadata {
    #[serde(rename = "visibleName")]
    visible_name: String,
    #[serde(rename = "type")]
    doc_type: String,
}

pub struct Client {
    http: reqwest::Client,
    token: String,
}

impl Client {
    pub fn new(token: String) -> Self {
        Self {
            http: reqwest::Client::new(),
            token,
        }
    }

    async fn get_authed(&self, url: &str) -> Result<reqwest::Response> {
        let resp = self
            .http
            .get(url)
            .header("Authorization", format!("Bearer {}", self.token))
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Request failed ({status}): {body}");
        }

        Ok(resp)
    }

    async fn get_root_hash(&self) -> Result<String> {
        let resp = self
            .get_authed(&format!("{SYNC_BASE}/sync/v3/root"))
            .await?;
        let root: RootResponse = resp.json().await.context("Failed to parse root response")?;
        Ok(root.hash)
    }

    async fn get_file(&self, hash: &str) -> Result<Vec<u8>> {
        let resp = self
            .get_authed(&format!("{SYNC_BASE}/sync/v3/files/{hash}"))
            .await?;
        resp.bytes()
            .await
            .map(|b| b.to_vec())
            .context("Failed to read file data")
    }

    fn parse_entries(&self, data: &[u8]) -> Result<Vec<Entry>> {
        let text = std::str::from_utf8(data).context("Entries file is not valid UTF-8")?;
        let mut lines = text.lines();

        // First line is the schema version
        let _version = lines.next().context("Empty entries file")?;

        let mut entries = Vec::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }

            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() < 3 {
                continue;
            }

            // Skip info lines in v4 format (start with "0:")
            if parts[0] == "0" {
                continue;
            }

            entries.push(Entry {
                hash: parts[0].to_string(),
                id: parts[2].to_string(),
            });
        }

        Ok(entries)
    }

    pub async fn list_documents(&self) -> Result<Vec<Document>> {
        let root_hash = self.get_root_hash().await?;
        let root_data = self.get_file(&root_hash).await?;
        let root_entries = self.parse_entries(&root_data)?;

        let mut documents = Vec::new();

        for entry in &root_entries {
            let item_data = self.get_file(&entry.hash).await?;
            let item_entries = self.parse_entries(&item_data)?;

            // Find the .metadata file for this item
            let meta_entry = item_entries.iter().find(|e| e.id.ends_with(".metadata"));

            let Some(meta_entry) = meta_entry else {
                continue;
            };

            let meta_data = self.get_file(&meta_entry.hash).await?;
            let metadata: Metadata = match serde_json::from_slice(&meta_data) {
                Ok(m) => m,
                Err(_) => continue,
            };

            documents.push(Document {
                visible_name: metadata.visible_name,
                doc_type: metadata.doc_type,
                hash: entry.hash.clone(),
            });
        }

        Ok(documents)
    }

    pub async fn download_document(&self, doc: &Document) -> Result<Vec<u8>> {
        let item_data = self.get_file(&doc.hash).await?;
        let item_entries = self.parse_entries(&item_data)?;

        // Collect all file contents into a zip archive
        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let options = zip::write::SimpleFileOptions::default();

            for entry in &item_entries {
                let file_data = self.get_file(&entry.hash).await?;
                zip.start_file(&entry.id, options)?;
                std::io::Write::write_all(&mut zip, &file_data)?;
            }

            zip.finish()?;
        }

        Ok(buf)
    }
}

pub async fn register_device(code: &str) -> Result<String> {
    let client = reqwest::Client::new();
    let device_id = Uuid::new_v4().to_string();

    let resp = client
        .post(format!("{AUTH_BASE}/token/json/2/device/new"))
        .header("Authorization", "Bearer")
        .json(&serde_json::json!({
            "code": code,
            "deviceDesc": "desktop-linux",
            "deviceID": device_id,
        }))
        .send()
        .await?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("Device registration failed ({status}): {body}");
    }

    resp.text().await.context("Failed to read device token")
}

pub async fn refresh_token(device_token: &str) -> Result<String> {
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{AUTH_BASE}/token/json/2/user/new"))
        .header("Authorization", format!("Bearer {device_token}"))
        .header("Content-Length", "0")
        .send()
        .await?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!(
            "Token refresh failed ({status}): {body}. Try re-registering with `arcana register`."
        );
    }

    resp.text().await.context("Failed to read user token")
}
