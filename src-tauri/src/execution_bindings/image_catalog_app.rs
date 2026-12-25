use super::image_source::{
    resolve_selected, valid_platform, valid_repository, valid_sha256, BuildInputs, ExactLocalBuild,
    ImageSelection, LaunchImage, LocalImage, SelectionError,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const PREVIEW_TTL: Duration = Duration::from_secs(120);
const MAX_PREVIEWS: usize = 256;
const MAX_CANDIDATES: usize = 4096;
const MAX_SCOPES: usize = 256;
const DEFAULT_PAGE: usize = 50;
const MAX_PAGE: usize = 200;

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageCatalogScope {
    pub lab_id: String,
    pub service_id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageCatalogRequest {
    #[serde(flatten)]
    pub scope: ImageCatalogScope,
    pub source_id: Option<String>,
    pub pull_request: Option<u64>,
    pub commit: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImagePreviewRequest {
    #[serde(flatten)]
    pub scope: ImageCatalogScope,
    pub candidate_id: Option<String>,
    #[serde(default)]
    pub restore: bool,
    #[serde(default)]
    pub pull_requested: bool,
    pub expected_session_id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageSwitchRequest {
    pub preview_id: String,
    pub expected_session_id: String,
    pub request_id: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ImageAvailability {
    Selectable,
    Archived,
    CheckedOnly,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ImageEvidence {
    PublishedDigest,
    InspectedLocalImage,
    ExactLocalBuild,
    ArchivedBlob,
    CheckedCommit,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ImageKind {
    Published,
    Local,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ImageProvenance {
    ConfiguredRegistry,
    ConfiguredLocal,
    ExactLocalBuild,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageArtifact {
    pub kind: ImageKind,
    pub identity: String,
    pub platform: String,
    pub provenance: ImageProvenance,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExactBuildInputs {
    pub revision: String,
    pub recipe_digest: String,
}

/// Typed artifact stored by configuration and, after successful execution, by
/// the runtime version record. No machine paths or credentials are stored.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ImageArtifactRef {
    Published {
        repository: String,
        digest: String,
        platform: String,
    },
    Local {
        image_id: String,
        platform: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exact_build: Option<ExactBuildInputs>,
    },
}

impl ImageArtifactRef {
    pub fn selection(&self, pull_requested: bool) -> ImageSelection<'_> {
        match self {
            Self::Published {
                repository,
                digest,
                platform,
            } => ImageSelection::Published {
                repository,
                digest,
                platform,
                pull_requested,
            },
            Self::Local {
                image_id,
                platform,
                exact_build: None,
            } => ImageSelection::Local { image_id, platform },
            Self::Local {
                image_id,
                platform,
                exact_build: Some(build),
            } => ImageSelection::ExactLocalBuild {
                image_id,
                inputs: BuildInputs {
                    revision: &build.revision,
                    platform,
                    recipe_digest: &build.recipe_digest,
                },
            },
        }
    }

    pub fn project(&self) -> ImageArtifact {
        match self {
            Self::Published {
                repository,
                digest,
                platform,
            } => ImageArtifact {
                kind: ImageKind::Published,
                identity: format!("{repository}@{digest}"),
                platform: platform.clone(),
                provenance: ImageProvenance::ConfiguredRegistry,
            },
            Self::Local {
                image_id,
                platform,
                exact_build,
            } => ImageArtifact {
                kind: ImageKind::Local,
                identity: image_id.clone(),
                platform: platform.clone(),
                provenance: if exact_build.is_some() {
                    ImageProvenance::ExactLocalBuild
                } else {
                    ImageProvenance::ConfiguredLocal
                },
            },
        }
    }

    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Published {
                repository,
                digest,
                platform,
            } => {
                repository.len() <= 255
                    && valid_repository(repository)
                    && valid_sha256(digest)
                    && valid_platform_name(platform)
            }
            Self::Local {
                image_id,
                platform,
                exact_build,
            } => {
                valid_sha256(image_id)
                    && valid_platform_name(platform)
                    && exact_build.as_ref().is_none_or(|build| {
                        valid_commit(&build.revision) && valid_sha256(&build.recipe_digest)
                    })
            }
        }
    }
}

/// Import only records proven by the selected, explicitly refreshed source.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageCandidateRecord {
    pub candidate_id: String,
    pub source_id: String,
    pub pull_request: Option<u64>,
    pub commit: Option<String>,
    pub tag: Option<String>,
    pub recorded_at: u64,
    pub evidence: ImageEvidence,
    pub artifact: Option<ImageArtifactRef>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageCandidate {
    pub candidate_id: String,
    pub source_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    pub recorded_at: u64,
    pub availability: ImageAvailability,
    pub evidence: ImageEvidence,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact: Option<ImageArtifact>,
}

impl ImageCandidateRecord {
    pub(crate) fn project(&self) -> ImageCandidate {
        ImageCandidate {
            candidate_id: self.candidate_id.clone(),
            source_id: self.source_id.clone(),
            pull_request: self.pull_request,
            commit: self.commit.clone(),
            tag: self.tag.clone(),
            recorded_at: self.recorded_at,
            availability: match self.evidence {
                ImageEvidence::ArchivedBlob => ImageAvailability::Archived,
                ImageEvidence::CheckedCommit => ImageAvailability::CheckedOnly,
                _ => ImageAvailability::Selectable,
            },
            evidence: self.evidence,
            artifact: self.artifact.as_ref().map(ImageArtifactRef::project),
        }
    }

    fn valid(&self) -> bool {
        if !routing_id(&self.candidate_id)
            || !routing_id(&self.source_id)
            || self.pull_request == Some(0)
            || self
                .commit
                .as_deref()
                .is_some_and(|commit| !valid_commit(commit))
            || self.tag.as_deref().is_some_and(|tag| !routing_id(tag))
            || self
                .artifact
                .as_ref()
                .is_some_and(|artifact| !artifact.valid())
        {
            return false;
        }
        match (self.evidence, self.artifact.as_ref()) {
            (ImageEvidence::PublishedDigest, Some(ImageArtifactRef::Published { .. }))
            | (
                ImageEvidence::InspectedLocalImage,
                Some(ImageArtifactRef::Local {
                    exact_build: None, ..
                }),
            )
            | (ImageEvidence::ArchivedBlob, None) => true,
            (
                ImageEvidence::ExactLocalBuild,
                Some(ImageArtifactRef::Local {
                    exact_build: Some(build),
                    ..
                }),
            ) => self.commit.as_deref() == Some(build.revision.as_str()),
            (ImageEvidence::CheckedCommit, None) => self.commit.is_some(),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageVersionRecord {
    pub current: Option<ImageArtifactRef>,
    pub previous: Option<ImageArtifactRef>,
}

impl ImageVersionRecord {
    /// Call only after the backend verified a successful replacement.
    pub fn switched(&self, selected: ImageArtifactRef) -> Self {
        Self {
            current: Some(selected),
            previous: self.current.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageCandidatePage {
    pub candidates: Vec<ImageCandidate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<ImageArtifact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<ImageArtifact>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageVersionPreview {
    pub preview_id: String,
    #[serde(flatten)]
    pub scope: ImageCatalogScope,
    pub generation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<ImageArtifact>,
    pub candidate: ImageCandidate,
    pub restoring: bool,
    pub pull_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readiness_deadline_ms: Option<u64>,
    pub expires_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connectivity: Option<crate::application::ConnectivityView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied_limits: Option<crate::execution_bindings::docker_lifecycle::DockerLimits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_settings: Option<crate::application::ContainerSettingsSummary>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageSwitchIntent {
    pub scope: ImageCatalogScope,
    pub expected_generation: String,
    pub expected_owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_revision: Option<u64>,
    pub expected_current: Option<ImageArtifactRef>,
    pub artifact: ImageArtifactRef,
    pub pull_requested: bool,
    pub restoring: bool,
}

/// Read from the current instance and receipt owner under the same app lock
/// that records mutation admissions. Actor identity is assigned by the app.
pub struct ImageAuthority<'a> {
    pub scope: &'a ImageCatalogScope,
    pub session_id: &'a str,
    pub actor_id: &'a str,
    pub generation_id: &'a str,
    pub owner_ids: &'a [String],
    pub settings_revision: Option<u64>,
    pub versions: &'a ImageVersionRecord,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageCatalogError {
    InvalidScope,
    InvalidFilter,
    InvalidCandidate,
    DuplicateCandidate,
    TooManyCandidates,
    TooManyPreviews,
    CandidateNotFound,
    CandidateUnavailable,
    OwnershipConflict,
    SessionChanged,
    PreviewExpired,
    StalePreview,
    PullApprovalRequired,
    Artifact(SelectionError),
}

#[derive(Default)]
pub struct ImageCatalogApp {
    state: Mutex<CatalogState>,
}

#[derive(Default)]
struct CatalogState {
    catalogs: BTreeMap<ImageCatalogScope, BTreeMap<String, ImageCandidateRecord>>,
    previews: BTreeMap<String, StoredPreview>,
}

struct StoredPreview {
    expires: Instant,
    session: String,
    actor: String,
    versions: ImageVersionRecord,
    candidate: Option<ImageCandidateRecord>,
    intent: ImageSwitchIntent,
    pull_required: bool,
}

impl ImageCatalogApp {
    pub fn remove_service(&self, service_id: &str) {
        let mut state = self.state.lock().unwrap();
        state
            .catalogs
            .retain(|scope, _| scope.service_id != service_id);
        state
            .previews
            .retain(|_, preview| preview.intent.scope.service_id != service_id);
    }

    /// Reconcile one configured source after an explicitly requested read.
    /// Unrelated sources and scopes retain their candidates.
    pub fn refresh_source(
        &self,
        scope: ImageCatalogScope,
        source_id: &str,
        submitted: impl IntoIterator<Item = ImageCandidateRecord>,
    ) -> Result<(), ImageCatalogError> {
        validate_scope(&scope)?;
        if !routing_id(source_id) {
            return Err(ImageCatalogError::InvalidCandidate);
        }
        let mut rows = BTreeMap::new();
        for record in submitted.into_iter().take(MAX_CANDIDATES + 1) {
            if record.source_id != source_id || !record.valid() {
                return Err(ImageCatalogError::InvalidCandidate);
            }
            if rows.insert(record.candidate_id.clone(), record).is_some() {
                return Err(ImageCatalogError::DuplicateCandidate);
            }
            if rows.len() > MAX_CANDIDATES {
                return Err(ImageCatalogError::TooManyCandidates);
            }
        }
        let mut state = self.state.lock().unwrap();
        if !state.catalogs.contains_key(&scope) && state.catalogs.len() >= MAX_SCOPES {
            return Err(ImageCatalogError::TooManyCandidates);
        }
        let catalog = state.catalogs.entry(scope).or_default();
        let existing = catalog
            .values()
            .filter(|record| record.source_id != source_id)
            .count();
        if existing + rows.len() > MAX_CANDIDATES {
            return Err(ImageCatalogError::TooManyCandidates);
        }
        if rows.keys().any(|id| {
            catalog
                .get(id)
                .is_some_and(|record| record.source_id != source_id)
        }) {
            return Err(ImageCatalogError::DuplicateCandidate);
        }
        catalog.retain(|_, record| record.source_id != source_id);
        catalog.append(&mut rows);
        Ok(())
    }

    /// Insert one verified discovery page and preserve previously browsed tags.
    pub fn merge_source(
        &self,
        scope: ImageCatalogScope,
        source_id: &str,
        submitted: &[ImageCandidateRecord],
    ) -> Result<(), ImageCatalogError> {
        validate_scope(&scope)?;
        if !routing_id(source_id) || submitted.len() > MAX_CANDIDATES {
            return Err(ImageCatalogError::InvalidCandidate);
        }
        let mut rows = BTreeMap::new();
        for record in submitted {
            if record.source_id != source_id || !record.valid() {
                return Err(ImageCatalogError::InvalidCandidate);
            }
            if rows
                .insert(record.candidate_id.clone(), record.clone())
                .is_some()
            {
                return Err(ImageCatalogError::DuplicateCandidate);
            }
        }
        let mut state = self.state.lock().unwrap();
        if !state.catalogs.contains_key(&scope) && state.catalogs.len() >= MAX_SCOPES {
            return Err(ImageCatalogError::TooManyCandidates);
        }
        let catalog = state.catalogs.entry(scope).or_default();
        if rows.keys().any(|id| {
            catalog
                .get(id)
                .is_some_and(|record| record.source_id != source_id)
        }) {
            return Err(ImageCatalogError::DuplicateCandidate);
        }
        let additions = rows.keys().filter(|id| !catalog.contains_key(*id)).count();
        if catalog.len() + additions > MAX_CANDIDATES {
            return Err(ImageCatalogError::TooManyCandidates);
        }
        catalog.append(&mut rows);
        Ok(())
    }

    pub fn list(
        &self,
        request: &ImageCatalogRequest,
        versions: &ImageVersionRecord,
    ) -> Result<ImageCandidatePage, ImageCatalogError> {
        validate_scope(&request.scope)?;
        let limit = request.limit.unwrap_or(DEFAULT_PAGE);
        if !(1..=MAX_PAGE).contains(&limit)
            || request
                .source_id
                .as_deref()
                .is_some_and(|id| !routing_id(id))
            || request.cursor.as_deref().is_some_and(|id| !routing_id(id))
            || request
                .commit
                .as_deref()
                .is_some_and(|commit| !valid_commit(commit))
            || request.pull_request == Some(0)
        {
            return Err(ImageCatalogError::InvalidFilter);
        }
        let state = self.state.lock().unwrap();
        let mut candidates: Vec<_> = state
            .catalogs
            .get(&request.scope)
            .into_iter()
            .flat_map(|rows| rows.values())
            .filter(|record| {
                request
                    .source_id
                    .as_ref()
                    .is_none_or(|id| id == &record.source_id)
                    && request
                        .commit
                        .as_ref()
                        .is_none_or(|commit| Some(commit) == record.commit.as_ref())
                    && request
                        .pull_request
                        .is_none_or(|pr| Some(pr) == record.pull_request)
                    && request
                        .cursor
                        .as_ref()
                        .is_none_or(|cursor| cursor < &record.candidate_id)
            })
            .take(limit + 1)
            .map(ImageCandidateRecord::project)
            .collect();
        let next_cursor = if candidates.len() > limit {
            candidates.pop();
            candidates.last().map(|record| record.candidate_id.clone())
        } else {
            None
        };
        Ok(ImageCandidatePage {
            candidates,
            next_cursor,
            current: versions.current.as_ref().map(ImageArtifactRef::project),
            previous: versions.previous.as_ref().map(ImageArtifactRef::project),
        })
    }

    pub fn candidate_artifact(
        &self,
        request: &ImagePreviewRequest,
        versions: &ImageVersionRecord,
    ) -> Result<ImageArtifactRef, ImageCatalogError> {
        validate_scope(&request.scope)?;
        if request.restore == request.candidate_id.is_some() {
            return Err(ImageCatalogError::InvalidCandidate);
        }
        if let Some(id) = &request.candidate_id {
            let state = self.state.lock().unwrap();
            return state
                .catalogs
                .get(&request.scope)
                .and_then(|rows| rows.get(id))
                .ok_or(ImageCatalogError::CandidateNotFound)?
                .artifact
                .clone()
                .ok_or(ImageCatalogError::CandidateUnavailable);
        }
        versions
            .previous
            .clone()
            .ok_or(ImageCatalogError::CandidateUnavailable)
    }

    pub fn preview(
        &self,
        request: ImagePreviewRequest,
        authority: ImageAuthority<'_>,
        cache: &[LocalImage<'_>],
        builds: &[ExactLocalBuild<'_>],
    ) -> Result<ImageVersionPreview, ImageCatalogError> {
        validate_scope(&request.scope)?;
        if &request.scope != authority.scope {
            return Err(ImageCatalogError::InvalidScope);
        }
        let owner = check_authority(&request.expected_session_id, &authority)?;
        if request.restore == request.candidate_id.is_some() {
            return Err(ImageCatalogError::InvalidCandidate);
        }
        let mut state = self.state.lock().unwrap();
        let candidate = request
            .candidate_id
            .as_ref()
            .map(|id| {
                if !routing_id(id) {
                    return Err(ImageCatalogError::InvalidCandidate);
                }
                state
                    .catalogs
                    .get(&request.scope)
                    .and_then(|rows| rows.get(id))
                    .cloned()
                    .ok_or(ImageCatalogError::CandidateNotFound)
            })
            .transpose()?;
        let artifact = if let Some(candidate) = &candidate {
            candidate.artifact.clone()
        } else {
            authority.versions.previous.clone()
        }
        .filter(ImageArtifactRef::valid)
        .ok_or(ImageCatalogError::CandidateUnavailable)?;
        let pull_required = matches!(
            resolve_selected(artifact.selection(true), cache, builds)
                .map_err(ImageCatalogError::Artifact)?,
            LaunchImage::RegistryPin { .. }
        );
        let now = Instant::now();
        state.previews.retain(|_, record| record.expires > now);
        if state.previews.len() >= MAX_PREVIEWS {
            return Err(ImageCatalogError::TooManyPreviews);
        }
        let preview_id = Uuid::new_v4().to_string();
        let projected = candidate
            .as_ref()
            .map(ImageCandidateRecord::project)
            .unwrap_or_else(|| restore_candidate(&artifact));
        let preview = ImageVersionPreview {
            preview_id: preview_id.clone(),
            scope: request.scope.clone(),
            generation_id: authority.generation_id.into(),
            current: authority
                .versions
                .current
                .as_ref()
                .map(ImageArtifactRef::project),
            candidate: projected,
            restoring: request.restore,
            pull_required,
            readiness_deadline_ms: None,
            expires_at: epoch_millis().saturating_add(PREVIEW_TTL.as_millis() as u64),
            connectivity: None,
            applied_limits: None,
            service_settings: None,
        };
        state.previews.insert(
            preview_id,
            StoredPreview {
                expires: now + PREVIEW_TTL,
                session: authority.session_id.into(),
                actor: authority.actor_id.into(),
                versions: authority.versions.clone(),
                candidate,
                intent: ImageSwitchIntent {
                    scope: request.scope,
                    expected_generation: authority.generation_id.into(),
                    expected_owner: owner.into(),
                    settings_revision: authority.settings_revision,
                    expected_current: authority.versions.current.clone(),
                    artifact,
                    pull_requested: pull_required && request.pull_requested,
                    restoring: request.restore,
                },
                pull_required,
            },
        );
        Ok(preview)
    }

    pub fn scope_for_preview(
        &self,
        request: &ImageSwitchRequest,
        actor_id: &str,
    ) -> Result<ImageCatalogScope, ImageCatalogError> {
        self.state
            .lock()
            .unwrap()
            .previews
            .get(&request.preview_id)
            .filter(|row| {
                row.expires > Instant::now()
                    && row.session == request.expected_session_id
                    && row.actor == actor_id
            })
            .map(|row| row.intent.scope.clone())
            .ok_or(ImageCatalogError::PreviewExpired)
    }

    /// Perform exact receipt-request lookup before using this method. Preview
    /// retries remain usable until expiration and never own idempotency keys.
    pub fn authorize_switch(
        &self,
        request: &ImageSwitchRequest,
        authority: ImageAuthority<'_>,
    ) -> Result<ImageSwitchIntent, ImageCatalogError> {
        let owner = check_authority(&request.expected_session_id, &authority)?;
        if Uuid::parse_str(&request.preview_id).is_err()
            || Uuid::parse_str(&request.request_id).is_err()
        {
            return Err(ImageCatalogError::InvalidCandidate);
        }
        let state = self.state.lock().unwrap();
        let preview = state
            .previews
            .get(&request.preview_id)
            .filter(|row| row.expires > Instant::now())
            .ok_or(ImageCatalogError::PreviewExpired)?;
        if &preview.intent.scope != authority.scope
            || preview.session != authority.session_id
            || preview.actor != authority.actor_id
            || preview.intent.expected_generation != authority.generation_id
            || preview.intent.expected_owner != owner
            || preview.intent.settings_revision != authority.settings_revision
            || &preview.versions != authority.versions
            || preview.candidate.as_ref().is_some_and(|candidate| {
                state
                    .catalogs
                    .get(&preview.intent.scope)
                    .and_then(|rows| rows.get(&candidate.candidate_id))
                    != Some(candidate)
            })
        {
            return Err(ImageCatalogError::StalePreview);
        }
        if preview.pull_required && !preview.intent.pull_requested {
            return Err(ImageCatalogError::PullApprovalRequired);
        }
        Ok(preview.intent.clone())
    }
}

fn check_authority<'a>(
    expected_session: &str,
    authority: &ImageAuthority<'a>,
) -> Result<&'a str, ImageCatalogError> {
    if expected_session != authority.session_id {
        return Err(ImageCatalogError::SessionChanged);
    }
    let [owner] = authority.owner_ids else {
        return Err(ImageCatalogError::OwnershipConflict);
    };
    if authority.generation_id.is_empty() || authority.actor_id.is_empty() || owner.is_empty() {
        return Err(ImageCatalogError::OwnershipConflict);
    }
    Ok(owner)
}

fn restore_candidate(artifact: &ImageArtifactRef) -> ImageCandidate {
    ImageCandidate {
        candidate_id: "previous".into(),
        source_id: "previous".into(),
        pull_request: None,
        commit: None,
        tag: None,
        recorded_at: 0,
        availability: ImageAvailability::Selectable,
        evidence: match artifact {
            ImageArtifactRef::Published { .. } => ImageEvidence::PublishedDigest,
            ImageArtifactRef::Local {
                exact_build: Some(_),
                ..
            } => ImageEvidence::ExactLocalBuild,
            ImageArtifactRef::Local { .. } => ImageEvidence::InspectedLocalImage,
        },
        artifact: Some(artifact.project()),
    }
}

fn validate_scope(scope: &ImageCatalogScope) -> Result<(), ImageCatalogError> {
    if !routing_id(&scope.lab_id) || !routing_id(&scope.service_id) {
        return Err(ImageCatalogError::InvalidScope);
    }
    Ok(())
}

fn routing_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

fn valid_commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_platform_name(value: &str) -> bool {
    value.len() <= 64 && valid_platform(value)
}

fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";

    fn scope(service: &str) -> ImageCatalogScope {
        ImageCatalogScope {
            lab_id: "default".into(),
            service_id: service.into(),
        }
    }

    fn published() -> ImageArtifactRef {
        ImageArtifactRef::Published {
            repository: "registry.example.test/project/api".into(),
            digest: DIGEST.into(),
            platform: "linux/amd64".into(),
        }
    }

    fn candidate() -> ImageCandidateRecord {
        ImageCandidateRecord {
            candidate_id: "pr-17".into(),
            source_id: "registry".into(),
            pull_request: Some(17),
            commit: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()),
            tag: None,
            recorded_at: 50,
            evidence: ImageEvidence::PublishedDigest,
            artifact: Some(published()),
        }
    }

    fn authority<'a>(
        scope: &'a ImageCatalogScope,
        owners: &'a [String],
        versions: &'a ImageVersionRecord,
    ) -> ImageAuthority<'a> {
        ImageAuthority {
            scope,
            session_id: "session",
            actor_id: "mcp",
            generation_id: "generation",
            owner_ids: owners,
            settings_revision: None,
            versions,
        }
    }

    fn preview_request(scope: &ImageCatalogScope, pull_requested: bool) -> ImagePreviewRequest {
        ImagePreviewRequest {
            scope: scope.clone(),
            candidate_id: Some("pr-17".into()),
            restore: false,
            pull_requested,
            expected_session_id: "session".into(),
        }
    }

    #[test]
    fn cold_preview_discloses_pull_and_needs_distinct_explicit_consent() {
        let catalog = ImageCatalogApp::default();
        let scope = scope("api");
        catalog
            .refresh_source(scope.clone(), "registry", [candidate()])
            .unwrap();
        let owners = ["owner".into()];
        let versions = ImageVersionRecord::default();
        let requested = catalog
            .preview(
                preview_request(&scope, false),
                authority(&scope, &owners, &versions),
                &[],
                &[],
            )
            .unwrap();
        assert!(requested.pull_required);
        let request = ImageSwitchRequest {
            preview_id: requested.preview_id,
            expected_session_id: "session".into(),
            request_id: Uuid::new_v4().to_string(),
        };
        assert_eq!(
            catalog.authorize_switch(&request, authority(&scope, &owners, &versions)),
            Err(ImageCatalogError::PullApprovalRequired)
        );

        let requested = catalog
            .preview(
                preview_request(&scope, true),
                authority(&scope, &owners, &versions),
                &[],
                &[],
            )
            .unwrap();
        let request = ImageSwitchRequest {
            preview_id: requested.preview_id,
            ..request
        };
        assert!(
            catalog
                .authorize_switch(&request, authority(&scope, &owners, &versions))
                .unwrap()
                .pull_requested
        );
        catalog
            .refresh_source(scope.clone(), "registry", [])
            .unwrap();
        assert_eq!(
            catalog.authorize_switch(&request, authority(&scope, &owners, &versions)),
            Err(ImageCatalogError::StalePreview)
        );
    }

    #[test]
    fn listing_is_scoped_and_checked_only_has_no_action() {
        let catalog = ImageCatalogApp::default();
        let api = scope("api");
        let worker = scope("worker");
        catalog
            .refresh_source(
                api.clone(),
                "registry",
                [ImageCandidateRecord {
                    artifact: None,
                    evidence: ImageEvidence::CheckedCommit,
                    ..candidate()
                }],
            )
            .unwrap();
        catalog
            .refresh_source(worker.clone(), "registry", [candidate()])
            .unwrap();
        let versions = ImageVersionRecord::default();
        let page = catalog
            .list(
                &ImageCatalogRequest {
                    scope: api.clone(),
                    source_id: None,
                    pull_request: Some(17),
                    commit: None,
                    cursor: None,
                    limit: None,
                },
                &versions,
            )
            .unwrap();
        assert_eq!(page.candidates.len(), 1);
        assert_eq!(
            page.candidates[0].availability,
            ImageAvailability::CheckedOnly
        );
        assert_eq!(
            catalog.preview(
                preview_request(&api, true),
                authority(&api, &["one".into()], &versions),
                &[],
                &[]
            ),
            Err(ImageCatalogError::CandidateUnavailable)
        );
    }
}
