use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use rig::client::{CompletionClient, ProviderClient};
use rig::completion::message::{ImageMediaType, Message, UserContent};
use rig::one_or_many::OneOrMany;
use rig::providers::anthropic;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Projects {
    /// List of extracted projects
    pub projects: Vec<Project>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Project {
    /// Project name — from a title on the page, or a concise invented name
    pub name: String,
    /// Tidied-up project plan in markdown, faithful to the notes
    pub plan: String,
}

pub async fn extract_projects(image_dir: &Path, output_dir: &Path) -> Result<Vec<Project>> {
    let client = anthropic::Client::from_env();

    let extractor = client
        .extractor::<Projects>("claude-opus-4-6")
        .preamble(
            "You analyze pages from handwritten notebooks and extract project plans.\n\n\
             For each distinct project you find:\n\
             - Look for a title on the page. If there isn't an obvious one, invent a concise, descriptive name.\n\
             - Tidy up the details into a clear project plan in markdown, staying faithful to what's written in the notes. \
             Don't add information that isn't there — just organize and clarify.",
        )
        .build();

    let mut content: Vec<UserContent> = Vec::new();
    let mut paths: Vec<_> = std::fs::read_dir(image_dir)
        .context("Failed to read image directory")?
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .is_some_and(|ext| ext == "png" || ext == "jpg" || ext == "jpeg")
        })
        .map(|e| e.path())
        .collect();
    paths.sort();

    if paths.is_empty() {
        anyhow::bail!("No images found in {}", image_dir.display());
    }

    println!("Analyzing {} page(s)...", paths.len());

    for path in &paths {
        let data =
            std::fs::read(path).with_context(|| format!("Failed to read {}", path.display()))?;
        let media_type = match path.extension().and_then(|e| e.to_str()) {
            Some("jpg" | "jpeg") => ImageMediaType::JPEG,
            _ => ImageMediaType::PNG,
        };
        content.push(UserContent::image_base64(
            STANDARD.encode(&data),
            Some(media_type),
            None,
        ));
    }

    content.push(UserContent::text(
        "Extract all project plans from these notebook pages.",
    ));

    let message = Message::User {
        content: OneOrMany::many(content).context("No content to send")?,
    };

    let extracted: Projects = extractor
        .extract(message)
        .await
        .context("Failed to extract projects")?;

    std::fs::create_dir_all(output_dir)
        .with_context(|| format!("Failed to create {}", output_dir.display()))?;

    for project in &extracted.projects {
        let filename = slug(&project.name);
        let path = output_dir.join(format!("{filename}.md"));
        let content = format!("# {}\n\n{}\n", project.name, project.plan);
        std::fs::write(&path, &content)
            .with_context(|| format!("Failed to write {}", path.display()))?;
        println!("  wrote {}", path.display());
    }

    Ok(extracted.projects)
}

fn slug(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}
