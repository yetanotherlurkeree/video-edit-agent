use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct AiConfig {
    pub enabled: bool,
    pub model: String,
    pub api_key_env: String,
    pub endpoint: String,
    pub timeout_secs: u64,
    pub max_candidates: usize,
}

impl Default for AiConfig {
    fn default() -> Self {
        AiConfig {
            enabled: false,
            model: "mistral-small-latest".to_string(),
            api_key_env: "MISTRAL_API_KEY".to_string(),
            endpoint: "https://api.mistral.ai/v1/chat/completions".to_string(),
            timeout_secs: 45,
            max_candidates: 30,
        }
    }
}

impl AiConfig {
    pub fn from_file(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("parsing config {}", path.display()))
    }

    fn parse(text: &str) -> Result<Self> {
        let mut config = Self::default();
        for (index, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .with_context(|| format!("line {}: expected KEY=VALUE", index + 1))?;
            let key = key.trim();
            let value = value.trim();
            match key {
                "AI_ENABLED" => config.enabled = parse_bool(value)?,
                "AI_PROVIDER" => {
                    if value != "mistral" {
                        bail!("line {}: unsupported AI_PROVIDER '{value}'", index + 1);
                    }
                }
                "AI_MODEL" => config.model = required_value(value, key, index)?,
                "AI_API_KEY_ENV" => config.api_key_env = required_value(value, key, index)?,
                "AI_ENDPOINT" => config.endpoint = required_value(value, key, index)?,
                "AI_TIMEOUT_SECS" => {
                    config.timeout_secs = value
                        .parse()
                        .with_context(|| format!("line {}: invalid AI_TIMEOUT_SECS", index + 1))?
                }
                "AI_MAX_CANDIDATES" => {
                    config.max_candidates = value
                        .parse()
                        .with_context(|| format!("line {}: invalid AI_MAX_CANDIDATES", index + 1))?
                }
                _ => bail!("line {}: unknown config key '{key}'", index + 1),
            }
        }
        if config.max_candidates == 0 {
            bail!("AI_MAX_CANDIDATES must be at least 1");
        }
        Ok(config)
    }
}

fn required_value(value: &str, key: &str, index: usize) -> Result<String> {
    if value.is_empty() {
        bail!("line {}: {key} cannot be empty", index + 1);
    }
    Ok(value.to_string())
}

fn parse_bool(value: &str) -> Result<bool> {
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => bail!("invalid boolean '{value}'"),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct AiCandidate {
    pub id: String,
    pub kind: String,
    pub file: String,
    pub start_seconds: f64,
    pub duration_seconds: f64,
    pub local_score: f64,
    pub motion: Option<f64>,
    pub audio_energy: Option<f64>,
    pub sharpness: Option<f64>,
    pub luma: Option<f64>,
    pub landscape: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub struct AiSelection {
    #[serde(default)]
    pub photos: Vec<String>,
    #[serde(default)]
    pub clips: Vec<String>,
    #[serde(default)]
    pub note: String,
}

pub fn choose_candidates(
    config: &AiConfig,
    candidates: &[AiCandidate],
    requested_photos: usize,
    requested_clips: usize,
    style: &str,
    chronological: bool,
) -> Result<Option<AiSelection>> {
    if !config.enabled {
        return Ok(None);
    }
    let api_key = std::env::var(&config.api_key_env).with_context(|| {
        format!(
            "AI is enabled but environment variable {} is not set",
            config.api_key_env
        )
    })?;
    if candidates.is_empty() {
        return Ok(None);
    }

    let payload = json!({
        "model": config.model,
        "temperature": 0.2,
        "max_tokens": 1500,
        "response_format": { "type": "json_object" },
        "messages": [
            {
                "role": "system",
                "content": "You direct short personal video recaps. Select and order editing candidates using only the supplied metadata and analysis signals. Return only one JSON object with keys photos, clips and note. photos and clips are arrays of existing candidate IDs in desired order, without duplicates. Select at most the requested counts. Favor variety, pacing, strong moments, sharp images and good exposure. Prefer landscape photos without excluding portrait photos solely for orientation. Do not invent IDs and do not claim to have watched the media."
            },
            {
                "role": "user",
                "content": json!({
                    "style": style,
                    "ordering": if chronological { "chronological" } else { "score" },
                    "requested_photos": requested_photos,
                    "requested_clips": requested_clips,
                    "candidates": candidates,
                }).to_string()
            }
        ]
    });

    eprintln!(
        "asking Mistral model {} to direct {} candidates...",
        config.model,
        candidates.len()
    );
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(config.timeout_secs))
        .build()
        .context("building Mistral HTTP client")?;
    let response = client
        .post(&config.endpoint)
        .bearer_auth(api_key)
        .json(&payload)
        .send()
        .context("calling Mistral API")?;
    let status = response.status();
    let body = response.text().context("reading Mistral API response")?;
    if !status.is_success() {
        let detail: String = body.chars().take(500).collect();
        bail!("Mistral API returned {status}: {detail}");
    }
    let selection = parse_response(&body)?;
    validate_selection(&selection, candidates)?;
    if !selection.note.trim().is_empty() {
        eprintln!("Mistral AI: {}", selection.note.trim());
    }
    Ok(Some(selection))
}

fn parse_response(body: &str) -> Result<AiSelection> {
    let response: Value = serde_json::from_str(body).context("decoding Mistral API response")?;
    let content = response
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .context("Mistral response has no text content")?;
    parse_selection(content)
}

fn parse_selection(content: &str) -> Result<AiSelection> {
    let start = content
        .find('{')
        .context("Mistral returned no JSON object")?;
    let end = content
        .rfind('}')
        .context("Mistral returned an incomplete JSON object")?;
    if end < start {
        bail!("Mistral returned an invalid JSON object");
    }
    serde_json::from_str(&content[start..=end]).context("decoding Mistral edit decisions")
}

fn validate_selection(selection: &AiSelection, candidates: &[AiCandidate]) -> Result<()> {
    for (ids, kind) in [(&selection.photos, "photo"), (&selection.clips, "clip")] {
        for id in ids {
            match candidates.iter().find(|candidate| candidate.id == *id) {
                Some(candidate) if candidate.kind == kind => {}
                Some(_) => bail!("Mistral returned candidate '{id}' under the wrong media type"),
                None => bail!("Mistral returned unknown candidate '{id}'"),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_enables_mistral_from_key_value_pairs() {
        let config = AiConfig::parse(
            "AI_ENABLED=true\nAI_PROVIDER=mistral\nAI_MODEL=mistral-small-latest\nAI_API_KEY_ENV=TEST_KEY\nAI_MAX_CANDIDATES=12\n",
        )
        .unwrap();
        assert!(config.enabled);
        assert_eq!(config.model, "mistral-small-latest");
        assert_eq!(config.api_key_env, "TEST_KEY");
        assert_eq!(config.max_candidates, 12);
    }

    #[test]
    fn config_is_disabled_by_default() {
        let config = AiConfig::parse("# no AI\n").unwrap();
        assert!(!config.enabled);
    }

    #[test]
    fn config_rejects_unknown_keys() {
        assert!(AiConfig::parse("AI_UNKNOWN=true\n").is_err());
    }

    #[test]
    fn example_config_is_valid_and_disabled() {
        let config = AiConfig::parse(include_str!("../videorecap.conf.example")).unwrap();
        assert!(!config.enabled);
        assert_eq!(config.api_key_env, "MISTRAL_API_KEY");
    }

    #[test]
    fn selection_accepts_json_inside_code_fence() {
        let selection = parse_selection(
            "```json\n{\"photos\":[\"p2\"],\"clips\":[\"c1\"],\"note\":\"Variety first\"}\n```",
        )
        .unwrap();
        assert_eq!(selection.photos, ["p2"]);
        assert_eq!(selection.clips, ["c1"]);
        assert_eq!(selection.note, "Variety first");
    }

    #[test]
    fn selection_rejects_unknown_candidates() {
        let candidates = vec![AiCandidate {
            id: "p1".to_string(),
            kind: "photo".to_string(),
            file: "one.jpg".to_string(),
            start_seconds: 0.0,
            duration_seconds: 0.0,
            local_score: 1.0,
            motion: None,
            audio_energy: None,
            sharpness: Some(0.5),
            luma: Some(0.5),
            landscape: Some(true),
        }];
        let selection = AiSelection {
            photos: vec!["p9".to_string()],
            clips: vec![],
            note: String::new(),
        };
        assert!(validate_selection(&selection, &candidates).is_err());
    }
}
