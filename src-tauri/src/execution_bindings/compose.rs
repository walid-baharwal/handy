use super::docker_images::{DockerReadError, LocalDockerImages};
use super::image_source::{valid_platform, valid_repository, valid_sha256, ImageSelection};
use serde_json::{Map, Value};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComposeError {
    PathNotApproved,
    InvalidProject,
    InvalidResponse,
    ServiceMissing,
    ImageNotPinned,
    UnsupportedConfiguration,
    ConnectedSourceRequired,
    DependencyNotSelected,
    DependencyOrderingUnavailable,
    Backend(DockerReadError),
}

/// The isolated subset maps to the typed Docker backend. Configurations that
/// would require a different execution contract fail before any container run.
pub struct ComposePlan {
    service_id: String,
    project_name: String,
    source: PathBuf,
    image: ComposeImage,
    platform: String,
    connected: bool,
}

enum ComposeImage {
    Published { repository: String, digest: String },
    Local { image_id: String },
}

impl ComposePlan {
    pub fn project_name(&self) -> &str {
        &self.project_name
    }

    pub(crate) fn platform(&self) -> &str {
        &self.platform
    }

    pub fn service_id(&self) -> &str {
        &self.service_id
    }

    pub(crate) fn connected(&self) -> bool {
        self.connected
    }

    pub fn selection(&self, pull_requested: bool) -> ImageSelection<'_> {
        match &self.image {
            ComposeImage::Published { repository, digest } => ImageSelection::Published {
                repository,
                digest,
                platform: &self.platform,
                pull_requested,
            },
            ComposeImage::Local { image_id } => ImageSelection::Local {
                image_id,
                platform: &self.platform,
            },
        }
    }

    pub fn desktop_source(&self) -> &Path {
        &self.source
    }
}

pub struct ComposeInputs<'a> {
    pub approved_root: &'a Path,
    pub compose_path: &'a Path,
    /// Stable private project name allocated by the local application.
    pub project_name: &'a str,
    pub service_id: &'a str,
    pub explicit_services: &'a [&'a str],
    pub selected_platform: &'a str,
}

pub async fn inspect_compose(
    docker: &LocalDockerImages,
    inputs: ComposeInputs<'_>,
) -> Result<ComposePlan, ComposeError> {
    if !valid_project(inputs.project_name)
        || !valid_platform(inputs.selected_platform)
        || !valid_service(inputs.service_id)
    {
        return Err(ComposeError::InvalidProject);
    }
    let source = approved_source(inputs.approved_root, inputs.compose_path)?;
    let directory = source
        .parent()
        .and_then(Path::to_str)
        .ok_or(ComposeError::PathNotApproved)?;
    let path = source.to_str().ok_or(ComposeError::PathNotApproved)?;
    // Resolves configuration only. There are no Compose up/down or volume commands.
    let output = docker
        .run(&[
            "compose",
            "--project-name",
            inputs.project_name,
            "--project-directory",
            directory,
            "--file",
            path,
            "config",
            "--no-interpolate",
            "--no-env-resolution",
            "--format",
            "json",
        ])
        .await
        .map_err(ComposeError::Backend)?;
    parse_selected(&output, inputs, source)
}

/// Read a self-contained local Compose JSON document into the same strict
/// selected-service planner. No Compose subprocess, environment interpolation,
/// includes, file extensions or transport occur in this path.
pub(crate) fn inspect_compose_json(inputs: ComposeInputs<'_>) -> Result<ComposePlan, ComposeError> {
    inspect_compose_json_for_connectivity(inputs, false)
}

pub(crate) fn inspect_compose_json_for_connectivity(
    inputs: ComposeInputs<'_>,
    connected: bool,
) -> Result<ComposePlan, ComposeError> {
    if !valid_project(inputs.project_name)
        || !valid_platform(inputs.selected_platform)
        || !valid_service(inputs.service_id)
    {
        return Err(ComposeError::InvalidProject);
    }
    let source = approved_source(inputs.approved_root, inputs.compose_path)?;
    if source.extension().and_then(std::ffi::OsStr::to_str) != Some("json") {
        return Err(ComposeError::UnsupportedConfiguration);
    }
    const MAX_INPUT: u64 = 256 * 1024;
    let mut bytes = Vec::new();
    std::fs::File::open(&source)
        .map_err(|_| ComposeError::PathNotApproved)?
        .take(MAX_INPUT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ComposeError::InvalidResponse)?;
    if bytes.len() as u64 > MAX_INPUT {
        return Err(ComposeError::InvalidResponse);
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| ComposeError::InvalidResponse)?;
    if !value.as_object().is_some_and(|document| {
        document
            .keys()
            .all(|key| matches!(key.as_str(), "services" | "networks" | "volumes"))
    }) {
        return Err(ComposeError::UnsupportedConfiguration);
    }
    if connected && (value.get("networks").is_some() || value.get("volumes").is_some()) {
        return Err(ComposeError::ConnectedSourceRequired);
    }
    parse_selected_value(value, inputs, source, connected)
}

fn parse_selected(
    output: &[u8],
    inputs: ComposeInputs<'_>,
    source: PathBuf,
) -> Result<ComposePlan, ComposeError> {
    let projection: Value =
        serde_json::from_slice(output).map_err(|_| ComposeError::InvalidResponse)?;
    parse_selected_value(projection, inputs, source, false)
}

fn parse_selected_value(
    projection: Value,
    inputs: ComposeInputs<'_>,
    source: PathBuf,
    connected: bool,
) -> Result<ComposePlan, ComposeError> {
    let services = projection
        .get("services")
        .and_then(Value::as_object)
        .ok_or(ComposeError::InvalidResponse)?;
    let selected = services
        .get(inputs.service_id)
        .and_then(Value::as_object)
        .ok_or(ComposeError::ServiceMissing)?;
    check_dependencies(selected, inputs.explicit_services)?;
    if connected && selected.contains_key("network_mode") {
        return Err(ComposeError::ConnectedSourceRequired);
    }
    if selected.keys().any(|field| {
        !matches!(
            field.as_str(),
            "image" | "platform" | "network_mode" | "depends_on"
        )
    }) || selected
        .get("network_mode")
        .is_some_and(|mode| mode.as_str() != Some("none"))
        || selected
            .get("platform")
            .is_some_and(|platform| platform.as_str() != Some(inputs.selected_platform))
    {
        return Err(ComposeError::UnsupportedConfiguration);
    }
    let image = selected
        .get("image")
        .and_then(Value::as_str)
        .ok_or(ComposeError::ImageNotPinned)?;
    let image = if let Some((repository, digest)) = image.split_once('@') {
        if !valid_repository(repository) || !valid_sha256(digest) {
            return Err(ComposeError::ImageNotPinned);
        }
        ComposeImage::Published {
            repository: repository.into(),
            digest: digest.into(),
        }
    } else if valid_sha256(image) {
        ComposeImage::Local {
            image_id: image.into(),
        }
    } else {
        return Err(ComposeError::ImageNotPinned);
    };
    Ok(ComposePlan {
        service_id: inputs.service_id.into(),
        project_name: inputs.project_name.into(),
        source,
        image,
        platform: inputs.selected_platform.into(),
        connected,
    })
}

fn check_dependencies(
    selected: &Map<String, Value>,
    explicit_services: &[&str],
) -> Result<(), ComposeError> {
    let Some(dependencies) = selected.get("depends_on") else {
        return Ok(());
    };
    let dependencies = dependencies
        .as_object()
        .ok_or(ComposeError::UnsupportedConfiguration)?;
    if dependencies
        .keys()
        .any(|id| !explicit_services.contains(&id.as_str()))
    {
        return Err(ComposeError::DependencyNotSelected);
    }
    if !dependencies.is_empty() {
        return Err(ComposeError::DependencyOrderingUnavailable);
    }
    Ok(())
}

fn valid_project(name: &str) -> bool {
    name.starts_with("handy-")
        && (7..=63).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn valid_service(service: &str) -> bool {
    !service.is_empty()
        && service.len() <= 128
        && service
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn approved_source(root: &Path, path: &Path) -> Result<PathBuf, ComposeError> {
    if !root.is_absolute()
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err(ComposeError::PathNotApproved);
    }
    let root = root
        .canonicalize()
        .map_err(|_| ComposeError::PathNotApproved)?;
    let source = root
        .join(path)
        .canonicalize()
        .map_err(|_| ComposeError::PathNotApproved)?;
    if !root.is_dir() || !source.is_file() || !source.starts_with(&root) {
        return Err(ComposeError::PathNotApproved);
    }
    Ok(source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(value: Value, services: &[&str]) -> Result<ComposePlan, ComposeError> {
        let payload =
            serde_json::to_vec(&json!({"services": {"api": value, "db": {"ignored":true}}}))
                .unwrap();
        parse_selected(
            &payload,
            ComposeInputs {
                approved_root: Path::new("fixture"),
                compose_path: Path::new("fixture/compose.yml"),
                project_name: "handy-fixture",
                service_id: "api",
                explicit_services: services,
                selected_platform: "linux/amd64",
            },
            "fixture/compose.yml".into(),
        )
    }

    #[test]
    fn selected_service_requires_exact_image_and_isolated_supported_contract() {
        let digest = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
        let pinned = format!("registry.example.test/fixture/api@{digest}");
        let result = fixture(json!({"image": pinned, "network_mode": "none"}), &["api"]).unwrap();
        assert!(
            matches!(result.selection(false), ImageSelection::Published { digest: actual, pull_requested: false, .. } if actual == digest)
        );
        assert!(matches!(
            fixture(
                json!({"image": "api:latest", "network_mode": "none"}),
                &["api"]
            ),
            Err(ComposeError::ImageNotPinned)
        ));
        assert!(matches!(
            fixture(
                json!({"image": digest, "network_mode": "none", "volumes": []}),
                &["api"]
            ),
            Err(ComposeError::UnsupportedConfiguration)
        ));
    }

    #[test]
    fn dependency_membership_is_checked_before_refusing_unavailable_ordering() {
        let service = json!({"image": "fixture", "network_mode": "none", "depends_on": {"db":{"condition":"service_started"}}});
        assert!(matches!(
            fixture(service.clone(), &["api"]),
            Err(ComposeError::DependencyNotSelected)
        ));
        assert!(matches!(
            fixture(service, &["api", "db"]),
            Err(ComposeError::DependencyOrderingUnavailable)
        ));
    }
}

#[cfg(test)]
mod local_json_tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn approved_local_json_rejects_dynamic_or_external_configuration() {
        let root = std::env::temp_dir().join(format!("handy-compose-json-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let source = root.join("compose.json");
        let request = || ComposeInputs {
            approved_root: &root,
            compose_path: Path::new("compose.json"),
            project_name: "handy-fixture",
            service_id: "api",
            explicit_services: &["api"],
            selected_platform: "linux/amd64",
        };
        std::fs::write(
            &source,
            serde_json::to_vec(&json!({
                "include": ["https://fixture.example.test/extra.json"],
                "services": {"api": {"image": "ignored", "network_mode": "none"}}
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(matches!(
            inspect_compose_json(request()),
            Err(ComposeError::UnsupportedConfiguration)
        ));
        std::fs::write(&source, serde_json::to_vec(&json!({
            "services": {"api": {"image": "sha256:1111111111111111111111111111111111111111111111111111111111111111",
                                 "network_mode": "none"}}
        })).unwrap()).unwrap();
        let selected = inspect_compose_json(request()).unwrap();
        assert_eq!(selected.project_name(), "handy-fixture");
        assert_eq!(selected.service_id(), "api");
        assert!(matches!(
            inspect_compose_json_for_connectivity(request(), true),
            Err(ComposeError::ConnectedSourceRequired)
        ));
        std::fs::write(&source, serde_json::to_vec(&json!({
            "services": {"api": {"image": "sha256:1111111111111111111111111111111111111111111111111111111111111111"}}
        })).unwrap()).unwrap();
        assert!(inspect_compose_json_for_connectivity(request(), true)
            .unwrap()
            .connected());
        assert!(!inspect_compose_json_for_connectivity(request(), false)
            .unwrap()
            .connected());
        std::fs::remove_dir_all(root).unwrap();
    }
}
