use super::image_catalog_app::{
    ImageArtifactRef, ImageCandidatePage, ImageCandidateRecord, ImageCatalogScope, ImageEvidence,
};
use super::image_source::{valid_platform, valid_repository, valid_sha256};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use url::Url;

const PAGE_SIZE: usize = 16;
const MAX_EXACT_PAGES: usize = 4;
const MAX_RESPONSE: usize = 512 * 1024;
const MANIFESTS: &str = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";
const REVISION: &str = "org.opencontainers.image.revision";
const CREATED: &str = "org.opencontainers.image.created";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegistrySource {
    pub id: String,
    pub repository: String,
    pub platform: String,
    pub curl_executable: PathBuf,
    pub token_origin: Option<String>,
    pub blob_redirect_origin: Option<String>,
    pub tag_prefix: Option<String>,
    pub pull_request_annotation: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegistrySourceSave {
    pub scope: ImageCatalogScope,
    pub source: RegistrySource,
    pub expected_config_revision: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageDiscoverRequest {
    #[serde(flatten)]
    pub scope: ImageCatalogScope,
    pub source_id: String,
    pub commit: Option<String>,
    pub pull_request: Option<u64>,
    pub tag: Option<String>,
    pub after_tag: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageDiscoveryPage {
    pub page: ImageCandidatePage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_tag: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegistryError {
    InvalidSource,
    InvalidFilter,
    Transport,
    Timeout,
    Unauthorized,
    BadStatus,
    InvalidResponse,
    DigestMismatch,
    PlatformUnavailable,
    AmbiguousPlatform,
    AmbiguousRevision,
    IncompleteRevisionScan,
}

pub struct DiscoveredRecords {
    pub records: Vec<ImageCandidateRecord>,
    pub next_tag: Option<String>,
}

impl RegistrySource {
    pub fn validate(&self) -> Result<(), RegistryError> {
        if !self.curl_executable.is_absolute()
            || self.curl_executable.file_name().is_none()
            || self.id.is_empty()
            || self.id.len() > 48
            || !self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
            || self.repository.len() > 255
            || !valid_repository(&self.repository)
            || self.platform.len() > 64
            || !valid_platform(&self.platform)
            || self
                .tag_prefix
                .as_deref()
                .is_some_and(|value| !valid_tag(value))
            || self
                .pull_request_annotation
                .as_deref()
                .is_some_and(|value| {
                    value.is_empty()
                        || value.len() > 160
                        || !value
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"./_-".contains(&byte))
                })
        {
            return Err(RegistryError::InvalidSource);
        }
        for origin in [&self.token_origin, &self.blob_redirect_origin]
            .into_iter()
            .flatten()
        {
            let approved = safe_https(origin)?;
            if approved.path() != "/" || approved.query().is_some() {
                return Err(RegistryError::InvalidSource);
            }
        }
        Ok(())
    }
}

struct Response {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

trait Transport {
    async fn get(
        &self,
        url: &Url,
        accept: &str,
        bearer: Option<&str>,
    ) -> Result<Response, RegistryError>;
}

pub async fn discover(
    source: &RegistrySource,
    request: &ImageDiscoverRequest,
) -> Result<DiscoveredRecords, RegistryError> {
    let transport = Curl(&source.curl_executable);
    tokio::time::timeout(
        Duration::from_secs(30),
        discover_with(source, request, &transport),
    )
    .await
    .map_err(|_| RegistryError::Timeout)?
}

async fn discover_with(
    source: &RegistrySource,
    request: &ImageDiscoverRequest,
    transport: &impl Transport,
) -> Result<DiscoveredRecords, RegistryError> {
    source.validate()?;
    if request.source_id != source.id
        || request
            .commit
            .as_deref()
            .is_some_and(|commit| !valid_commit(commit))
        || request.pull_request == Some(0)
        || request.tag.as_deref().is_some_and(|tag| !valid_tag(tag))
        || request
            .after_tag
            .as_deref()
            .is_some_and(|tag| !valid_tag(tag))
        || (request.after_tag.is_some() && (request.tag.is_some() || request.commit.is_some()))
    {
        return Err(RegistryError::InvalidFilter);
    }
    let (host, repository) = source
        .repository
        .split_once('/')
        .ok_or(RegistryError::InvalidSource)?;
    let api_host = if host == "docker.io" {
        "registry-1.docker.io"
    } else {
        host
    };
    let mut registry = Registry {
        transport,
        origin: safe_https(&format!("https://{api_host}"))?,
        repository,
        source,
        bearer: None,
    };
    let mut next_tag = request.after_tag.clone();
    let mut records = Vec::new();
    let pages = if request.commit.is_some() && request.tag.is_none() {
        MAX_EXACT_PAGES
    } else {
        1
    };
    for _ in 0..pages {
        let tags = if let Some(tag) = &request.tag {
            next_tag = None;
            vec![tag.clone()]
        } else {
            let (tags, next) = registry.tags(next_tag.as_deref()).await?;
            next_tag = next;
            tags
        };
        for tag in tags {
            if source
                .tag_prefix
                .as_ref()
                .is_some_and(|prefix| !tag.starts_with(prefix))
            {
                continue;
            }
            let record = match registry.candidate(&tag).await {
                Ok(record) => record,
                Err(RegistryError::PlatformUnavailable) if request.tag.is_none() => continue,
                Err(error) => return Err(error),
            };
            if request
                .commit
                .as_ref()
                .is_none_or(|commit| record.commit.as_ref() == Some(commit))
                && request
                    .pull_request
                    .is_none_or(|number| record.pull_request == Some(number))
            {
                records.push(record);
            }
        }
        if next_tag.is_none() {
            break;
        }
    }
    if request.commit.is_some() {
        if next_tag.is_some() {
            return Err(RegistryError::IncompleteRevisionScan);
        }
        if let Some(first) = records.first() {
            if records
                .iter()
                .any(|candidate| candidate.artifact != first.artifact)
            {
                return Err(RegistryError::AmbiguousRevision);
            }
        }
    }
    Ok(DiscoveredRecords { records, next_tag })
}

struct Registry<'a, T> {
    transport: &'a T,
    origin: Url,
    repository: &'a str,
    source: &'a RegistrySource,
    bearer: Option<String>,
}

impl<T: Transport> Registry<'_, T> {
    async fn request(&mut self, url: &Url, accept: &str) -> Result<Response, RegistryError> {
        let mut response = self
            .transport
            .get(url, accept, self.bearer.as_deref())
            .await?;
        if response.status == 401 && self.bearer.is_none() {
            let header = response
                .headers
                .get("www-authenticate")
                .ok_or(RegistryError::Unauthorized)?;
            let mut challenge = bearer_challenge(header)?;
            let realm = challenge
                .remove("realm")
                .ok_or(RegistryError::Unauthorized)?;
            let mut token_url = safe_https(&realm).map_err(|_| RegistryError::Unauthorized)?;
            let approved = self
                .source
                .token_origin
                .as_deref()
                .map(safe_https)
                .transpose()?;
            let approved = approved.as_ref().unwrap_or(&self.origin);
            if token_url.origin() != approved.origin() || token_url.query().is_some() {
                return Err(RegistryError::Unauthorized);
            }
            {
                let mut query = token_url.query_pairs_mut();
                if let Some(service) = challenge.get("service") {
                    query.append_pair("service", service);
                }
                query.append_pair("scope", &format!("repository:{}:pull", self.repository));
            }
            let grant = self
                .transport
                .get(&token_url, "application/json", None)
                .await?;
            if grant.status != 200 {
                return Err(RegistryError::Unauthorized);
            }
            let payload = decode(&grant.body)?;
            let token = payload
                .get("token")
                .or_else(|| payload.get("access_token"))
                .and_then(Value::as_str)
                .filter(|token| {
                    !token.is_empty()
                        && token.len() <= 8192
                        && token
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"._~+/-=".contains(&byte))
                })
                .ok_or(RegistryError::Unauthorized)?;
            self.bearer = Some(token.into());
            response = self
                .transport
                .get(url, accept, self.bearer.as_deref())
                .await?;
        }
        Ok(response)
    }

    async fn fetch(&mut self, url: &Url, accept: &str) -> Result<Response, RegistryError> {
        check_status(self.request(url, accept).await?)
    }

    async fn fetch_blob(&mut self, url: &Url) -> Result<Response, RegistryError> {
        let accept = "application/octet-stream, application/json";
        let response = self.request(url, accept).await?;
        if !matches!(response.status, 302 | 303 | 307 | 308) {
            return check_status(response);
        }
        // A configured blob CDN may receive its signed URL, never the registry token.
        let configured = self
            .source
            .blob_redirect_origin
            .as_deref()
            .ok_or(RegistryError::BadStatus)?;
        let approved = safe_https(configured)?;
        let location = response
            .headers
            .get("location")
            .ok_or(RegistryError::InvalidResponse)?;
        let destination = url
            .join(location)
            .map_err(|_| RegistryError::InvalidResponse)?;
        let destination = safe_https(destination.as_str())?;
        if destination.origin() != approved.origin() {
            return Err(RegistryError::Unauthorized);
        }
        check_status(self.transport.get(&destination, accept, None).await?)
    }

    async fn tags(
        &mut self,
        after: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), RegistryError> {
        let mut url = self
            .origin
            .join(&format!("v2/{}/tags/list", self.repository))
            .map_err(|_| RegistryError::InvalidSource)?;
        url.query_pairs_mut()
            .append_pair("n", &PAGE_SIZE.to_string());
        if let Some(after) = after {
            url.query_pairs_mut().append_pair("last", after);
        }
        let response = self.fetch(&url, "application/json").await?;
        let payload = decode(&response.body)?;
        if payload.get("name").and_then(Value::as_str) != Some(self.repository) {
            return Err(RegistryError::InvalidResponse);
        }
        let tags = match payload.get("tags") {
            Some(Value::Null) => Vec::new(),
            Some(Value::Array(rows)) if rows.len() <= PAGE_SIZE => rows
                .iter()
                .map(|tag| {
                    tag.as_str()
                        .filter(|tag| valid_tag(tag))
                        .map(str::to_owned)
                        .ok_or(RegistryError::InvalidResponse)
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => return Err(RegistryError::InvalidResponse),
        };
        if tags.windows(2).any(|pair| pair[0] >= pair[1])
            || after.is_some_and(|after| tags.first().is_some_and(|tag| tag.as_str() <= after))
        {
            return Err(RegistryError::InvalidResponse);
        }
        let next = if let Some(link) = response.headers.get("link") {
            let (target, relation) = link
                .strip_prefix('<')
                .and_then(|value| value.split_once('>'))
                .ok_or(RegistryError::InvalidResponse)?;
            if !matches!(relation.trim(), "; rel=\"next\"" | "; rel=next") {
                return Err(RegistryError::InvalidResponse);
            }
            let page = url
                .join(target)
                .map_err(|_| RegistryError::InvalidResponse)?;
            if page.origin() != url.origin() || page.path() != url.path() {
                return Err(RegistryError::InvalidResponse);
            }
            let last = tags.last().ok_or(RegistryError::InvalidResponse)?;
            let cursors: Vec<_> = page
                .query_pairs()
                .filter(|(key, _)| key == "last")
                .collect();
            if cursors.len() != 1 || cursors[0].1.as_ref() != last.as_str() {
                return Err(RegistryError::InvalidResponse);
            }
            Some(last.clone())
        } else {
            None
        };
        Ok((tags, next))
    }

    async fn manifest(
        &mut self,
        reference: &str,
    ) -> Result<(Value, String, String), RegistryError> {
        let url = self
            .origin
            .join(&format!("v2/{}/manifests/{reference}", self.repository))
            .map_err(|_| RegistryError::InvalidSource)?;
        let response = self.fetch(&url, MANIFESTS).await?;
        let actual = content_digest(&response.body);
        if (valid_sha256(reference) && reference != actual)
            || response
                .headers
                .get("docker-content-digest")
                .is_some_and(|header| header != &actual)
        {
            return Err(RegistryError::DigestMismatch);
        }
        let object = decode(&response.body)?;
        if object.get("schemaVersion").and_then(Value::as_u64) != Some(2) {
            return Err(RegistryError::InvalidResponse);
        }
        let mime = object
            .get("mediaType")
            .and_then(Value::as_str)
            .or_else(|| {
                response
                    .headers
                    .get("content-type")
                    .map(|header| header.split(';').next().unwrap_or_default())
            })
            .ok_or(RegistryError::InvalidResponse)?
            .to_owned();
        Ok((object, actual, mime))
    }

    async fn candidate(&mut self, tag: &str) -> Result<ImageCandidateRecord, RegistryError> {
        let (first, first_digest, kind) = self.manifest(tag).await?;
        let mut index_annotations = None;
        let (manifest, digest, kind) = match kind.as_str() {
            "application/vnd.oci.image.index.v1+json"
            | "application/vnd.docker.distribution.manifest.list.v2+json" => {
                let descriptors = first
                    .get("manifests")
                    .and_then(Value::as_array)
                    .ok_or(RegistryError::InvalidResponse)?;
                let mut matching = descriptors.iter().filter(|descriptor| {
                    descriptor.get("platform").and_then(platform).as_deref()
                        == Some(self.source.platform.as_str())
                });
                let selected = matching.next().ok_or(RegistryError::PlatformUnavailable)?;
                if matching.next().is_some() {
                    return Err(RegistryError::AmbiguousPlatform);
                }
                let digest = selected
                    .get("digest")
                    .and_then(Value::as_str)
                    .filter(|digest| valid_sha256(digest))
                    .ok_or(RegistryError::InvalidResponse)?;
                index_annotations = first.get("annotations").and_then(Value::as_object);
                self.manifest(digest).await?
            }
            _ => (first, first_digest, kind),
        };
        if !matches!(
            kind.as_str(),
            "application/vnd.oci.image.manifest.v1+json"
                | "application/vnd.docker.distribution.manifest.v2+json"
        ) {
            return Err(RegistryError::InvalidResponse);
        }
        let config_digest = manifest
            .get("config")
            .and_then(|config| config.get("digest"))
            .and_then(Value::as_str)
            .filter(|digest| valid_sha256(digest))
            .ok_or(RegistryError::InvalidResponse)?;
        let url = self
            .origin
            .join(&format!("v2/{}/blobs/{config_digest}", self.repository))
            .map_err(|_| RegistryError::InvalidSource)?;
        let response = self.fetch_blob(&url).await?;
        if content_digest(&response.body) != config_digest {
            return Err(RegistryError::DigestMismatch);
        }
        let config = decode(&response.body)?;
        if platform(&config).as_deref() != Some(self.source.platform.as_str()) {
            return Err(RegistryError::PlatformUnavailable);
        }
        let labels = config
            .get("config")
            .and_then(|config| config.get("Labels"))
            .and_then(Value::as_object);
        let annotations = manifest.get("annotations").and_then(Value::as_object);
        let evidence = [index_annotations, annotations, labels];
        let commit = unique_metadata(&evidence, REVISION)?;
        let commit = commit
            .filter(|value| valid_commit(value))
            .map(str::to_owned);
        let pull_request = if let Some(key) = &self.source.pull_request_annotation {
            unique_metadata(&evidence, key)?
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|number| *number > 0)
        } else {
            None
        };
        let date = config
            .get("created")
            .and_then(Value::as_str)
            .or(unique_metadata(&evidence, CREATED)?);
        let recorded_at = date
            .and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok())
            .and_then(|time| u64::try_from(time.timestamp_millis()).ok())
            .unwrap_or(0);
        let tag_id = format!("{:x}", Sha256::digest(tag.as_bytes()));
        Ok(ImageCandidateRecord {
            candidate_id: format!("registry-{}-{tag_id}", self.source.id),
            source_id: self.source.id.clone(),
            pull_request,
            commit,
            tag: Some(tag.into()),
            recorded_at,
            evidence: ImageEvidence::PublishedDigest,
            artifact: Some(ImageArtifactRef::Published {
                repository: self.source.repository.clone(),
                digest,
                platform: self.source.platform.clone(),
            }),
        })
    }
}

fn check_status(response: Response) -> Result<Response, RegistryError> {
    match response.status {
        200 => Ok(response),
        401 | 403 => Err(RegistryError::Unauthorized),
        _ => Err(RegistryError::BadStatus),
    }
}

fn platform(object: &Value) -> Option<String> {
    let os = object.get("os")?.as_str()?;
    let arch = object.get("architecture")?.as_str()?;
    let variant = object
        .get("variant")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let platform = match variant {
        Some(variant) => format!("{os}/{arch}/{variant}"),
        None => format!("{os}/{arch}"),
    };
    valid_platform(&platform).then_some(platform)
}

fn unique_metadata<'a>(
    sources: &[Option<&'a Map<String, Value>>],
    key: &str,
) -> Result<Option<&'a str>, RegistryError> {
    let mut selected = None;
    for source in sources.iter().flatten() {
        if let Some(value) = source.get(key) {
            let value = value.as_str().ok_or(RegistryError::InvalidResponse)?;
            if selected.is_some_and(|previous| previous != value) {
                return Err(RegistryError::AmbiguousRevision);
            }
            selected = Some(value);
        }
    }
    Ok(selected)
}

fn content_digest(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn decode(bytes: &[u8]) -> Result<Value, RegistryError> {
    serde_json::from_slice(bytes).map_err(|_| RegistryError::InvalidResponse)
}

fn safe_https(value: &str) -> Result<Url, RegistryError> {
    let url = Url::parse(value).map_err(|_| RegistryError::InvalidSource)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(RegistryError::InvalidSource);
    }
    Ok(url)
}

fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 128
        && !tag.starts_with(['.', '-'])
        && tag
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn valid_commit(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64)
        && commit
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn bearer_challenge(header: &str) -> Result<BTreeMap<&str, String>, RegistryError> {
    let (scheme, mut fields) = header.split_once(' ').ok_or(RegistryError::Unauthorized)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(RegistryError::Unauthorized);
    }
    let mut values = BTreeMap::new();
    while !fields.trim().is_empty() {
        let (name, rest) = fields
            .trim_start()
            .split_once('=')
            .ok_or(RegistryError::Unauthorized)?;
        let (value, tail) = rest
            .strip_prefix('"')
            .and_then(|value| value.split_once('"'))
            .ok_or(RegistryError::Unauthorized)?;
        if value.chars().any(char::is_control) || values.insert(name, value.into()).is_some() {
            return Err(RegistryError::Unauthorized);
        }
        if tail.trim().is_empty() {
            break;
        }
        fields = tail
            .trim_start()
            .strip_prefix(',')
            .ok_or(RegistryError::Unauthorized)?;
    }
    Ok(values)
}

struct Curl<'a>(&'a Path);

impl Transport for Curl<'_> {
    async fn get(
        &self,
        url: &Url,
        accept: &str,
        bearer: Option<&str>,
    ) -> Result<Response, RegistryError> {
        let mut command = Command::new(self.0);
        command
            .current_dir(self.0.parent().ok_or(RegistryError::InvalidSource)?)
            .env_clear()
            .args([
                "--disable",
                "--silent",
                "--include",
                "--http1.1",
                "--proto",
                "=https",
                "--noproxy",
                "*",
                "--max-redirs",
                "0",
                "--connect-timeout",
                "3",
                "--max-time",
                "7",
            ])
            .arg("--header")
            .arg(format!("Accept: {accept}"))
            .args(["--config", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        tokio::time::timeout(Duration::from_secs(8), async {
            let mut child = command.spawn().map_err(|_| RegistryError::Transport)?;
            let mut input = child.stdin.take().ok_or(RegistryError::Transport)?;
            let output = child.stdout.take().ok_or(RegistryError::Transport)?;
            // Curl waits for EOF on --config - before issuing its request.
            let write = async move {
                // Quote Curl configuration values without adding any URL or token to argv.
                let quoted_url = url.as_str().replace('\\', "\\\\").replace('"', "\\\"");
                input
                    .write_all(format!("url = \"{quoted_url}\"\n").as_bytes())
                    .await
                    .map_err(|_| RegistryError::Transport)?;
                if let Some(token) = bearer {
                    input
                        .write_all(
                            format!("header = \"Authorization: Bearer {token}\"\n").as_bytes(),
                        )
                        .await
                        .map_err(|_| RegistryError::Transport)?;
                }
                input
                    .shutdown()
                    .await
                    .map_err(|_| RegistryError::Transport)?;
                Ok::<_, RegistryError>(())
            };
            let read = async {
                let mut output = output.take((MAX_RESPONSE + 1) as u64);
                let mut bytes = Vec::new();
                output
                    .read_to_end(&mut bytes)
                    .await
                    .map_err(|_| RegistryError::Transport)?;
                if bytes.len() > MAX_RESPONSE {
                    return Err(RegistryError::InvalidResponse);
                }
                Ok(bytes)
            };
            let ((), bytes) = tokio::try_join!(write, read)?;
            if !child
                .wait()
                .await
                .map_err(|_| RegistryError::Transport)?
                .success()
            {
                return Err(RegistryError::Transport);
            }
            parse_http(&bytes)
        })
        .await
        .map_err(|_| RegistryError::Timeout)?
    }
}

fn parse_http(raw: &[u8]) -> Result<Response, RegistryError> {
    let separator = raw
        .windows(4)
        .position(|chunk| chunk == b"\r\n\r\n")
        .filter(|size| *size < 16 * 1024)
        .ok_or(RegistryError::InvalidResponse)?;
    let headers =
        std::str::from_utf8(&raw[..separator]).map_err(|_| RegistryError::InvalidResponse)?;
    let mut rows = headers.split("\r\n");
    let status = rows
        .next()
        .and_then(|row| {
            row.strip_prefix("HTTP/1.1 ")
                .or(row.strip_prefix("HTTP/1.0 "))
        })
        .and_then(|row| row.split_whitespace().next())
        .and_then(|status| status.parse::<u16>().ok())
        .ok_or(RegistryError::InvalidResponse)?;
    let mut fields = BTreeMap::new();
    for row in rows {
        let (name, value) = row.split_once(':').ok_or(RegistryError::InvalidResponse)?;
        let name = name.to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "content-type" | "docker-content-digest" | "link" | "location" | "www-authenticate"
        ) && fields.insert(name, value.trim().into()).is_some()
        {
            return Err(RegistryError::InvalidResponse);
        }
    }
    Ok(Response {
        status,
        headers: fields,
        body: raw[separator + 4..].to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[cfg(unix)]
    #[tokio::test]
    async fn curl_receives_config_eof_before_handy_reads_the_response() {
        use std::os::unix::fs::PermissionsExt;
        let directory = std::env::temp_dir().join(format!("handy-curl-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("fixture");
        // Like curl --config -, consume all input before returning a response.
        std::fs::write(
            &path,
            r#"#!/bin/sh
while read -r line; do :; done
printf 'HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}'
"#,
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let url = Url::parse("https://registry.example.test/v2/").unwrap();
        let response = Curl(&path).get(&url, "application/json", None).await;
        std::fs::remove_dir_all(directory).unwrap();
        assert_eq!(response.unwrap().body, b"{}");
    }

    struct Fixture {
        responses: RefCell<VecDeque<(String, Response)>>,
    }

    impl Fixture {
        fn new(responses: impl IntoIterator<Item = (String, Response)>) -> Self {
            Self {
                responses: RefCell::new(responses.into_iter().collect()),
            }
        }
    }

    impl Transport for Fixture {
        async fn get(
            &self,
            url: &Url,
            _: &str,
            bearer: Option<&str>,
        ) -> Result<Response, RegistryError> {
            assert!(bearer.is_none());
            let (expected, response) = self.responses.borrow_mut().pop_front().unwrap();
            assert_eq!(url.as_str(), expected);
            Ok(response)
        }
    }

    fn response(value: Value) -> Response {
        Response {
            status: 200,
            headers: BTreeMap::new(),
            body: serde_json::to_vec(&value).unwrap(),
        }
    }

    fn source() -> RegistrySource {
        RegistrySource {
            id: "fixture".into(),
            repository: "registry.example.test/project/api".into(),
            platform: "linux/amd64".into(),
            curl_executable: std::env::current_dir().unwrap().join("fake-curl"),
            token_origin: None,
            blob_redirect_origin: None,
            tag_prefix: None,
            pull_request_annotation: Some("example.test.pull-request".into()),
        }
    }

    fn request(tag: Option<&str>) -> ImageDiscoverRequest {
        ImageDiscoverRequest {
            scope: ImageCatalogScope {
                lab_id: "default".into(),
                service_id: "api".into(),
            },
            source_id: "fixture".into(),
            commit: Some(COMMIT.into()),
            pull_request: None,
            tag: tag.map(str::to_owned),
            after_tag: None,
        }
    }

    fn candidate_responses(tag: &str, change: &str) -> [(String, Response); 2] {
        let config = response(json!({
            "os": "linux", "architecture": "amd64",
            "config": {"Labels": {"org.opencontainers.image.revision": COMMIT, "example.test.pull-request": "17"}}
        }));
        let config_digest = content_digest(&config.body);
        let manifest = response(json!({
            "schemaVersion": 2, "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": {"digest": config_digest}, "annotations": {"example.test.fixture": change},
        }));
        [
            (
                format!("https://registry.example.test/v2/project/api/manifests/{tag}"),
                manifest,
            ),
            (
                format!("https://registry.example.test/v2/project/api/blobs/{config_digest}"),
                config,
            ),
        ]
    }

    #[tokio::test]
    async fn tagged_candidate_uses_verified_manifest_and_exact_revision_evidence() {
        let rows = candidate_responses("pr-17", "first");
        let expected = content_digest(&rows[0].1.body);
        let fixture = Fixture::new(rows);
        let discovered = discover_with(&source(), &request(Some("pr-17")), &fixture)
            .await
            .unwrap();
        assert_eq!(discovered.records.len(), 1);
        assert_eq!(discovered.records[0].pull_request, Some(17));
        assert!(matches!(&discovered.records[0].artifact,
            Some(ImageArtifactRef::Published { digest, .. }) if digest == &expected));
    }

    #[tokio::test]
    async fn exact_revision_lookup_fails_for_conflicting_digests() {
        let listing = (
            "https://registry.example.test/v2/project/api/tags/list?n=16".into(),
            response(json!({"name": "project/api", "tags": ["first","second"]})),
        );
        let fixture = Fixture::new(
            std::iter::once(listing)
                .chain(candidate_responses("first", "first"))
                .chain(candidate_responses("second", "second")),
        );
        assert!(matches!(
            discover_with(&source(), &request(None), &fixture).await,
            Err(RegistryError::AmbiguousRevision)
        ));
    }

    #[tokio::test]
    async fn incompatible_digest_header_and_unapproved_token_origin_fail_closed() {
        let [mut manifest, config] = candidate_responses("pr-17", "first");
        manifest.1.headers.insert(
            "docker-content-digest".into(),
            format!("sha256:{}", "1".repeat(64)),
        );
        let fixture = Fixture::new([manifest, config]);
        assert!(matches!(
            discover_with(&source(), &request(Some("pr-17")), &fixture).await,
            Err(RegistryError::DigestMismatch)
        ));

        let mut denied = response(json!({}));
        denied.status = 401;
        denied.headers.insert(
            "www-authenticate".into(),
            "Bearer realm=\"https://unapproved.example.test/token\"".into(),
        );
        let fixture = Fixture::new([(
            "https://registry.example.test/v2/project/api/manifests/pr-17".into(),
            denied,
        )]);
        assert!(matches!(
            discover_with(&source(), &request(Some("pr-17")), &fixture).await,
            Err(RegistryError::Unauthorized)
        ));
        assert!(fixture.responses.borrow().is_empty());
    }
}
