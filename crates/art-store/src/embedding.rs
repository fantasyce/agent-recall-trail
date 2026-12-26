//! Provider-neutral OpenAI-compatible embedding adapter (Decision D1).
//! Allows `https://*` and loopback `http://*` (`127.0.0.1`, `localhost`, `[::1]`).
//! Rejects non-loopback plaintext HTTP, inline secrets, symlinks, and unknown fields.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

use art_core::{ArtError, ArtResult, ensure_private_file};
use reqwest::{Certificate, Url, blocking::Client};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_INPUT_BYTES: usize = 64 * 1024;
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_EMBED_BATCH: usize = 32;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct EndpointFile {
    schema: String,
    protocol: String,
    endpoint: String,
    model: String,
    #[serde(default)]
    revision: Option<String>,
    dimensions: usize,
    #[serde(default)]
    normalized: bool,
    timeout_ms: u64,
    #[serde(default)]
    token_file: Option<PathBuf>,
    #[serde(default)]
    ca_file: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderFingerprint {
    pub value: String,
    pub dimensions: usize,
    pub normalized: bool,
}

#[derive(Debug, Clone)]
pub struct EmbeddingEndpoint {
    protocol: String,
    endpoint: Url,
    model: String,
    revision: Option<String>,
    dimensions: usize,
    normalized: bool,
    timeout: Duration,
    token_file: Option<PathBuf>,
    ca_file: Option<PathBuf>,
    fingerprint: ProviderFingerprint,
}

pub trait EmbeddingProvider: std::fmt::Debug + Send + Sync {
    fn fingerprint(&self) -> ProviderFingerprint;
    fn embed(&self, inputs: &[String]) -> ArtResult<Vec<Vec<f32>>>;
}

fn invalid_endpoint(msg: &str) -> ArtError {
    ArtError::InvalidInput(msg.to_owned())
}

fn is_loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

impl EmbeddingEndpoint {
    pub fn load(path: &Path) -> ArtResult<Self> {
        ensure_private_file(path)?;
        let bytes = fs::read(path).map_err(|e| ArtError::Io(e.to_string()))?;
        let raw: EndpointFile = serde_json::from_slice(&bytes)
            .map_err(|_| invalid_endpoint("invalid embedding endpoint JSON"))?;
        let endpoint = Url::parse(&raw.endpoint)
            .map_err(|_| invalid_endpoint("invalid embedding endpoint URL"))?;

        let transport_ok = endpoint.scheme() == "https"
            || (endpoint.scheme() == "http" && is_loopback_host(&endpoint));
        let version_ok = matches!(
            raw.schema.as_str(),
            "art.embedding.endpoint.v1" | "art.embedding.endpoint.v2"
        );
        if !version_ok
            || raw.protocol != "openai_compatible"
            || !transport_ok
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || raw.model.trim().is_empty()
            || raw.revision.as_ref().is_some_and(|v| v.trim().is_empty())
            || !(1..=65_536).contains(&raw.dimensions)
            || !(50..=30_000).contains(&raw.timeout_ms)
        {
            return Err(invalid_endpoint("invalid embedding endpoint contract"));
        }

        for file in [raw.token_file.as_deref(), raw.ca_file.as_deref()]
            .into_iter()
            .flatten()
        {
            if !file.is_absolute() {
                return Err(invalid_endpoint("embedding runtime paths must be absolute"));
            }
            ensure_private_file(file)?;
        }

        let fp_hash = hex::encode(Sha256::digest(
            format!(
                "{}\n{}\n{}\n{}\n{}\n{}",
                raw.protocol,
                endpoint,
                raw.model,
                raw.revision.as_deref().unwrap_or(""),
                raw.dimensions,
                raw.normalized
            )
            .as_bytes(),
        ));
        Ok(Self {
            protocol: raw.protocol,
            endpoint,
            model: raw.model,
            revision: raw.revision,
            dimensions: raw.dimensions,
            normalized: raw.normalized,
            timeout: Duration::from_millis(raw.timeout_ms),
            token_file: raw.token_file,
            ca_file: raw.ca_file,
            fingerprint: ProviderFingerprint {
                value: fp_hash,
                dimensions: raw.dimensions,
                normalized: raw.normalized,
            },
        })
    }

    pub fn protocol(&self) -> &str {
        &self.protocol
    }

    pub fn endpoint_url(&self) -> &str {
        self.endpoint.as_str()
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn revision(&self) -> Option<&str> {
        self.revision.as_deref()
    }

    pub const fn dimensions(&self) -> usize {
        self.dimensions
    }

    pub const fn normalized(&self) -> bool {
        self.normalized
    }

    pub fn fingerprint(&self) -> ProviderFingerprint {
        self.fingerprint.clone()
    }
}

#[derive(Debug, Clone)]
pub struct OpenAiCompatibleEmbeddingProvider {
    endpoint: EmbeddingEndpoint,
}

#[derive(Debug, Serialize)]
struct EmbeddingRequest<'a> {
    model: &'a str,
    input: &'a [String],
}

#[derive(Debug, Deserialize)]
struct EmbeddingResponse {
    data: Vec<EmbeddingItem>,
}

#[derive(Debug, Deserialize)]
struct EmbeddingItem {
    index: usize,
    embedding: Vec<f32>,
}

impl OpenAiCompatibleEmbeddingProvider {
    pub fn new(endpoint: EmbeddingEndpoint) -> Self {
        Self { endpoint }
    }

    pub fn load(path: &Path) -> ArtResult<Self> {
        Ok(Self::new(EmbeddingEndpoint::load(path)?))
    }

    fn build_client(&self) -> ArtResult<Client> {
        let mut builder = Client::builder().timeout(self.endpoint.timeout);
        if let Some(ca_path) = self.endpoint.ca_file.as_deref() {
            ensure_private_file(ca_path)?;
            let pem = fs::read(ca_path).map_err(|e| ArtError::Io(e.to_string()))?;
            let cert = Certificate::from_pem(&pem)
                .map_err(|_| invalid_endpoint("invalid CA certificate PEM"))?;
            builder = builder.add_root_certificate(cert);
        }
        builder
            .build()
            .map_err(|_| ArtError::Internal("failed to build embedding HTTP client".into()))
    }

    fn read_token(&self) -> ArtResult<Option<String>> {
        let Some(token_path) = self.endpoint.token_file.as_deref() else {
            return Ok(None);
        };
        ensure_private_file(token_path)?;
        let raw = fs::read_to_string(token_path).map_err(|e| ArtError::Io(e.to_string()))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(invalid_endpoint("embedding token_file is empty"));
        }
        Ok(Some(trimmed.to_owned()))
    }
}

impl EmbeddingProvider for OpenAiCompatibleEmbeddingProvider {
    fn fingerprint(&self) -> ProviderFingerprint {
        self.endpoint.fingerprint()
    }

    fn embed(&self, inputs: &[String]) -> ArtResult<Vec<Vec<f32>>> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        if inputs.len() > MAX_EMBED_BATCH {
            return Err(ArtError::InvalidInput(format!(
                "embedding batch exceeds max size {MAX_EMBED_BATCH}"
            )));
        }
        for text in inputs {
            if text.len() > MAX_INPUT_BYTES {
                return Err(ArtError::InvalidInput(
                    "embedding input exceeds 64 KiB bound".into(),
                ));
            }
        }

        let client = self.build_client()?;
        let mut req = client
            .post(self.endpoint.endpoint.clone())
            .json(&EmbeddingRequest {
                model: &self.endpoint.model,
                input: inputs,
            });
        if let Some(token) = self.read_token()? {
            req = req.bearer_auth(token);
        }

        let resp = req
            .send()
            .map_err(|_| ArtError::Internal("embedding_endpoint_unreachable".into()))?;
        if !resp.status().is_success() {
            return Err(ArtError::Internal(format!(
                "embedding endpoint returned HTTP {}",
                resp.status().as_u16()
            )));
        }

        let mut buf = Vec::new();
        resp.take(MAX_RESPONSE_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|_| ArtError::Internal("failed to read embedding response".into()))?;
        if buf.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(ArtError::Internal(
                "embedding response exceeds 16 MiB".into(),
            ));
        }

        let mut parsed: EmbeddingResponse = serde_json::from_slice(&buf)
            .map_err(|_| ArtError::Internal("invalid embedding response JSON".into()))?;
        if parsed.data.len() != inputs.len() {
            return Err(ArtError::Internal(
                "embedding response count mismatch".into(),
            ));
        }
        parsed.data.sort_by_key(|item| item.index);

        let mut out = Vec::with_capacity(parsed.data.len());
        for (expected_idx, item) in parsed.data.into_iter().enumerate() {
            if item.index != expected_idx {
                return Err(ArtError::Internal(
                    "embedding response indices are not contiguous".into(),
                ));
            }
            if item.embedding.len() != self.endpoint.dimensions {
                return Err(ArtError::Internal(format!(
                    "embedding dimension mismatch: expected {}, got {}",
                    self.endpoint.dimensions,
                    item.embedding.len()
                )));
            }
            out.push(normalize_l2(&item.embedding)?);
        }
        Ok(out)
    }
}

/// L2-normalize a finite float vector in pure safe Rust.
pub fn normalize_l2(vec: &[f32]) -> ArtResult<Vec<f32>> {
    if vec.is_empty() {
        return Err(ArtError::InvalidInput(
            "cannot normalize empty vector".into(),
        ));
    }
    let mut sum_sq = 0.0f64;
    for &v in vec {
        if !v.is_finite() {
            return Err(ArtError::InvalidInput(
                "embedding contains NaN or Inf".into(),
            ));
        }
        let d = f64::from(v);
        sum_sq += d * d;
    }
    let norm = sum_sq.sqrt();
    if norm <= f64::EPSILON {
        return Err(ArtError::InvalidInput(
            "embedding vector has zero norm".into(),
        ));
    }
    #[allow(clippy::cast_possible_truncation)]
    Ok(vec.iter().map(|&v| (f64::from(v) / norm) as f32).collect())
}

/// Encode `f32` slice as little-endian bytes (zero `unsafe`).
pub fn encode_f32_le(vec: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes
}

/// Decode little-endian bytes into `Vec<f32>` (zero `unsafe`).
pub fn decode_f32_le(bytes: &[u8]) -> Option<Vec<f32>> {
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for &chunk in bytes.as_chunks::<4>().0 {
        let val = f32::from_le_bytes(chunk);
        if !val.is_finite() {
            return None;
        }
        out.push(val);
    }
    Some(out)
}

/// Pure safe Rust dot product (cosine similarity for L2-normalized vectors).
pub fn dot_product(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return 0.0;
    }
    let mut acc = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        acc += f64::from(x) * f64::from(y);
    }
    #[allow(clippy::cast_possible_truncation)]
    let res = acc as f32;
    res
}
