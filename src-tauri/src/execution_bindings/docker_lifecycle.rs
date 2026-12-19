use super::compose::ComposePlan;
use super::docker_images::{DockerReadError, LocalDockerImages, SelectorCache};
use super::image_source::{
    resolve_selected, verify_running_image, ExactLocalBuild, ImageSelection, LaunchImage,
    RuntimeVerification, SelectionError,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::time::Duration;

const INSTANCE_LABEL: &str = "io.handy.instance";
const GENERATION_LABEL: &str = "io.handy.generation";
const COMPOSE_PROJECT_LABEL: &str = "io.handy.compose-project";
const COMPOSE_SERVICE_LABEL: &str = "io.handy.compose-service";
const PULL_DEADLINE: Duration = Duration::from_secs(45);

#[derive(Debug, Eq, PartialEq)]
pub enum LifecycleError {
    InvalidIdentity,
    InvalidLogLimit,
    StaleGeneration,
    IdentityMismatch,
    ExitedBeforeAcknowledgement,
    Backend(DockerReadError),
    Source(SelectionError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DockerObservation {
    Running,
    Exited(i32),
    NotRunning,
}

impl From<DockerReadError> for LifecycleError {
    fn from(error: DockerReadError) -> Self {
        Self::Backend(error)
    }
}

/// Produced only by preflight against the caller's explicitly selected image.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedImage {
    id: String,
    platform: String,
    backend_session_id: u64,
    compose: Option<ComposeIdentity>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ComposeIdentity {
    project: String,
    service: String,
}

impl PreparedImage {
    pub fn image_id(&self) -> &str {
        &self.id
    }

    pub fn platform(&self) -> &str {
        &self.platform
    }
}

/// Returned by a run acknowledgement with an exact ID. Cleanup must still
/// confirm all backend facts before applying any effect.
#[derive(Debug, Eq, PartialEq)]
pub struct PendingContainerClaim(ContainerClaim);

impl PendingContainerClaim {
    pub fn runtime_id(&self) -> &str {
        self.0.runtime_id()
    }
}

/// Authority for one exact container returned by a successful typed launch.
/// A caller cannot construct it from a container name or matching labels.
#[derive(Debug, Eq, PartialEq)]
pub struct ContainerClaim {
    id: String,
    instance: String,
    generation: String,
    image: PreparedImage,
}

impl ContainerClaim {
    pub fn runtime_id(&self) -> &str {
        &self.id
    }
    pub fn generation(&self) -> &str {
        &self.generation
    }
    pub fn image_id(&self) -> &str {
        &self.image.id
    }
    pub fn image_platform(&self) -> &str {
        &self.image.platform
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum LaunchFailure {
    /// Input failed before the run command, or the stopped failed container
    /// has been verified and removed. No unresolved launch cleanup remains.
    Safe(LifecycleError),
    /// The adapter could not prove the launch or cleanup outcome. Expose the
    /// exact ID if returned by Docker, and retain the attempted generation.
    Unconfirmed {
        error: LifecycleError,
        generation: String,
        container_id: Option<String>,
        pending: Option<PendingContainerClaim>,
    },
}

#[derive(Debug, Eq, PartialEq)]
pub enum ReplacementFailure {
    Preflight {
        error: LifecycleError,
        previous: ContainerClaim,
    },
    PreviousCleanup {
        error: LifecycleError,
        previous: ContainerClaim,
    },
    Restored {
        replacement: LaunchFailure,
        restored: ContainerClaim,
    },
    RestoreFailed {
        replacement: LaunchFailure,
        restore: LaunchFailure,
    },
    ReplacementUnconfirmed(LaunchFailure),
}

pub struct ReplacementInputs<'a> {
    pub expected_generation: &'a str,
    pub next_generation: &'a str,
    pub rollback_generation: &'a str,
    pub selection: ImageSelection<'a>,
    pub cache: &'a SelectorCache<'a>,
    pub local_builds: &'a [ExactLocalBuild<'a>],
}

pub struct DockerLifecycle<'a> {
    docker: &'a LocalDockerImages,
}

impl<'a> DockerLifecycle<'a> {
    pub fn new(docker: &'a LocalDockerImages) -> Self {
        Self { docker }
    }

    /// Cache evidence comes from the selected local context. Re-inspect the
    /// exact immutable ID here before issuing a run or stopping a predecessor.
    pub async fn prepare(
        &self,
        selection: ImageSelection<'_>,
        cache: &SelectorCache<'_>,
        local_builds: &[ExactLocalBuild<'_>],
    ) -> Result<PreparedImage, LifecycleError> {
        let planned = resolve_selected(selection, &cache.views(), local_builds)
            .map_err(LifecycleError::Source)?;
        let image = match planned {
            LaunchImage::LocalId { image_id, .. } => self.docker.inspect(image_id).await?,
            LaunchImage::RegistryPin {
                repository,
                digest,
                platform,
            } => {
                // RegistryPin requires explicit pull consent from the typed resolver.
                let reference = format!("{repository}@{digest}");
                self.docker
                    .run_with_deadline(
                        &[
                            "image",
                            "pull",
                            "--quiet",
                            "--platform",
                            platform,
                            "--",
                            &reference,
                        ],
                        PULL_DEADLINE,
                    )
                    .await?;
                self.docker.inspect_reference(&reference).await?
            }
        };
        let cache = SelectorCache::new(std::slice::from_ref(&image));
        let views = cache.views();
        if verify_running_image(planned, views.first().copied()) != RuntimeVerification::Verified {
            return Err(LifecycleError::IdentityMismatch);
        }
        if let ImageSelection::Published {
            repository,
            digest,
            platform,
            ..
        } = selection
        {
            let expected = LaunchImage::RegistryPin {
                repository,
                digest,
                platform,
            };
            if verify_running_image(expected, views.first().copied())
                != RuntimeVerification::Verified
            {
                return Err(LifecycleError::IdentityMismatch);
            }
        }
        Ok(PreparedImage {
            id: image.image_id,
            platform: image.platform,
            backend_session_id: self.docker.session_id(),
            compose: None,
        })
    }

    pub async fn prepare_compose(
        &self,
        plan: &ComposePlan,
        pull_requested: bool,
        cache: &SelectorCache<'_>,
    ) -> Result<PreparedImage, LifecycleError> {
        self.prepare_compose_selection(plan, plan.selection(pull_requested), cache, &[])
            .await
    }

    pub(crate) async fn prepare_compose_selection(
        &self,
        plan: &ComposePlan,
        selection: ImageSelection<'_>,
        cache: &SelectorCache<'_>,
        builds: &[ExactLocalBuild<'_>],
    ) -> Result<PreparedImage, LifecycleError> {
        let mut image = self.prepare(selection, cache, builds).await?;
        if image.platform != plan.platform() {
            return Err(LifecycleError::IdentityMismatch);
        }
        image.compose = Some(ComposeIdentity {
            project: plan.project_name().into(),
            service: plan.service_id().into(),
        });
        Ok(image)
    }

    pub async fn launch(
        &self,
        instance: &str,
        generation: &str,
        image: PreparedImage,
    ) -> Result<ContainerClaim, LaunchFailure> {
        self.launch_checked(instance, generation, image, false)
            .await
            .map(|(claim, _)| claim)
    }

    pub(crate) async fn launch_one_shot(
        &self,
        instance: &str,
        generation: &str,
        image: PreparedImage,
    ) -> Result<(ContainerClaim, DockerObservation), LaunchFailure> {
        self.launch_checked(instance, generation, image, true).await
    }

    async fn launch_checked(
        &self,
        instance: &str,
        generation: &str,
        image: PreparedImage,
        allow_exit: bool,
    ) -> Result<(ContainerClaim, DockerObservation), LaunchFailure> {
        if !valid_launch_key(instance, generation) {
            return Err(LaunchFailure::Safe(LifecycleError::InvalidIdentity));
        }
        self.check_image(&image)
            .await
            .map_err(LaunchFailure::Safe)?;
        let name = format!("handy-{generation}");
        let instance_label = format!("{INSTANCE_LABEL}={instance}");
        let generation_label = format!("{GENERATION_LABEL}={generation}");
        let mut args = vec![
            "container",
            "run",
            "--detach",
            "--pull=never",
            "--network=none",
            "--name",
            &name,
            "--label",
            &instance_label,
            "--label",
            &generation_label,
        ];
        let compose_labels = image.compose.as_ref().map(|compose| {
            [
                format!("{COMPOSE_PROJECT_LABEL}={}", compose.project),
                format!("{COMPOSE_SERVICE_LABEL}={}", compose.service),
            ]
        });
        if let Some(labels) = &compose_labels {
            args.extend(["--label", labels[0].as_str(), "--label", labels[1].as_str()]);
        }
        args.extend(["--", image.id.as_str()]);
        let output = self.docker.run(&args).await;
        let output = match output {
            Ok(output) => output,
            Err(DockerReadError::LaunchFailed) => {
                return Err(LaunchFailure::Safe(DockerReadError::LaunchFailed.into()))
            }
            Err(error) => return Err(unconfirmed(error.into(), generation, None)),
        };
        let Some(id) = std::str::from_utf8(&output)
            .ok()
            .map(str::trim)
            .filter(|value| valid_container_id(value))
        else {
            return Err(unconfirmed(
                LifecycleError::InvalidIdentity,
                generation,
                None,
            ));
        };
        let claim = ContainerClaim {
            id: id.into(),
            instance: instance.into(),
            generation: generation.into(),
            image,
        };
        let observed = match self.observe(&claim).await {
            Ok(observed) => observed,
            Err(error) => return Err(unconfirmed(error, generation, Some(claim))),
        };
        if matches!(observed, DockerObservation::Running)
            || (allow_exit && matches!(observed, DockerObservation::Exited(_)))
        {
            return Ok((claim, observed));
        }
        if let Err(error) = self.stop(&claim).await {
            return Err(unconfirmed(error, generation, Some(claim)));
        }
        Err(LaunchFailure::Safe(
            LifecycleError::ExitedBeforeAcknowledgement,
        ))
    }

    /// Verifies the exact backend claim before reporting the Docker running bit.
    pub async fn is_running(&self, claim: &ContainerClaim) -> Result<bool, LifecycleError> {
        Ok(self.inspect_claim(claim).await?.state.running)
    }

    pub(crate) async fn observe(
        &self,
        claim: &ContainerClaim,
    ) -> Result<DockerObservation, LifecycleError> {
        let state = self.inspect_claim(claim).await?.state;
        Ok(
            match (state.running, state.status.as_deref(), state.exit_code) {
                (true, _, _) => DockerObservation::Running,
                (false, Some("exited"), Some(code)) => DockerObservation::Exited(code),
                _ => DockerObservation::NotRunning,
            },
        )
    }

    /// Private output. The caller must redact it before publishing or storing it.
    pub async fn logs(
        &self,
        claim: &ContainerClaim,
        tail: usize,
    ) -> Result<(Vec<u8>, Vec<u8>), LifecycleError> {
        if !(1..=200).contains(&tail) {
            return Err(LifecycleError::InvalidLogLimit);
        }
        self.inspect_claim(claim).await?;
        Ok(self
            .docker
            .run_capture_streams(&[
                "container",
                "logs",
                "--tail",
                &tail.to_string(),
                "--",
                &claim.id,
            ])
            .await?)
    }

    pub async fn cleanup_pending(
        &self,
        claim: &PendingContainerClaim,
    ) -> Result<(), LifecycleError> {
        self.stop(&claim.0).await
    }

    pub async fn stop(&self, claim: &ContainerClaim) -> Result<(), LifecycleError> {
        if self.inspect_claim(claim).await?.state.running {
            self.docker
                .run(&["container", "stop", "--time", "3", "--", &claim.id])
                .await?;
            if self.inspect_claim(claim).await?.state.running {
                return Err(LifecycleError::IdentityMismatch);
            }
        }
        self.docker
            .run(&["container", "rm", "--", &claim.id])
            .await?;
        Ok(())
    }

    /// Call under the application's scoped owner/admission guard. Unconfirmed
    /// effects block automatic rollback until the caller reconciles the attempt.
    pub async fn replace(
        &self,
        previous: ContainerClaim,
        inputs: ReplacementInputs<'_>,
    ) -> Result<ContainerClaim, ReplacementFailure> {
        let preparation = async {
            if previous.generation != inputs.expected_generation {
                return Err(LifecycleError::StaleGeneration);
            }
            if !valid_launch_key(&previous.instance, inputs.next_generation)
                || !valid_launch_key(&previous.instance, inputs.rollback_generation)
                || inputs.next_generation == previous.generation
                || inputs.rollback_generation == previous.generation
                || inputs.rollback_generation == inputs.next_generation
            {
                return Err(LifecycleError::InvalidIdentity);
            }
            self.inspect_claim(&previous).await?;
            self.check_image(&previous.image).await?;
            self.prepare(inputs.selection, inputs.cache, inputs.local_builds)
                .await
        }
        .await;
        let replacement = match preparation {
            Ok(image) => image,
            Err(error) => return Err(ReplacementFailure::Preflight { error, previous }),
        };
        if let Err(error) = self.stop(&previous).await {
            return Err(ReplacementFailure::PreviousCleanup { error, previous });
        }
        match self
            .launch(&previous.instance, inputs.next_generation, replacement)
            .await
        {
            Ok(claim) => Ok(claim),
            Err(error @ LaunchFailure::Unconfirmed { .. }) => {
                Err(ReplacementFailure::ReplacementUnconfirmed(error))
            }
            Err(replacement) => match self
                .launch(
                    &previous.instance,
                    inputs.rollback_generation,
                    previous.image,
                )
                .await
            {
                Ok(restored) => Err(ReplacementFailure::Restored {
                    replacement,
                    restored,
                }),
                Err(restore) => Err(ReplacementFailure::RestoreFailed {
                    replacement,
                    restore,
                }),
            },
        }
    }

    async fn check_image(&self, expected: &PreparedImage) -> Result<(), LifecycleError> {
        if expected.backend_session_id != self.docker.session_id() {
            return Err(LifecycleError::IdentityMismatch);
        }
        let observed = self.docker.inspect(&expected.id).await?;
        if observed.platform != expected.platform {
            return Err(LifecycleError::IdentityMismatch);
        }
        Ok(())
    }

    async fn inspect_claim(&self, claim: &ContainerClaim) -> Result<ContainerInfo, LifecycleError> {
        if claim.image.backend_session_id != self.docker.session_id() {
            return Err(LifecycleError::IdentityMismatch);
        }
        let output = self
            .docker
            .run(&["container", "inspect", "--", &claim.id])
            .await?;
        let mut containers: Vec<ContainerInfo> =
            serde_json::from_slice(&output).map_err(|_| LifecycleError::IdentityMismatch)?;
        if containers.len() != 1 {
            return Err(LifecycleError::IdentityMismatch);
        }
        let container = containers.pop().unwrap();
        if container.id != claim.id
            || container.image != claim.image.id
            || container.config.labels.get(INSTANCE_LABEL) != Some(&claim.instance)
            || container.config.labels.get(GENERATION_LABEL) != Some(&claim.generation)
        {
            return Err(LifecycleError::IdentityMismatch);
        }
        if claim.image.compose.as_ref().is_some_and(|compose| {
            container.config.labels.get(COMPOSE_PROJECT_LABEL) != Some(&compose.project)
                || container.config.labels.get(COMPOSE_SERVICE_LABEL) != Some(&compose.service)
        }) {
            return Err(LifecycleError::IdentityMismatch);
        }
        Ok(container)
    }
}

fn unconfirmed(
    error: LifecycleError,
    generation: &str,
    claim: Option<ContainerClaim>,
) -> LaunchFailure {
    LaunchFailure::Unconfirmed {
        error,
        generation: generation.into(),
        container_id: claim.as_ref().map(|claim| claim.id.clone()),
        pending: claim.map(PendingContainerClaim),
    }
}

fn valid_launch_key(instance: &str, generation: &str) -> bool {
    !instance.is_empty()
        && instance.len() <= 512
        && !instance.chars().any(char::is_control)
        && valid_generation(generation)
}

fn valid_generation(generation: &str) -> bool {
    if generation.len() == 32 {
        return lower_hex(generation);
    }
    generation.len() == 36
        && generation.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            }
        })
}

fn valid_container_id(id: &str) -> bool {
    id.len() == 64 && lower_hex(id)
}

fn lower_hex(input: &str) -> bool {
    input
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerInfo {
    id: String,
    image: String,
    config: ContainerConfig,
    state: ContainerState,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerConfig {
    labels: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerState {
    running: bool,
    status: Option<String>,
    exit_code: Option<i32>,
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const OLD: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
    const NEW: &str = "sha256:2222222222222222222222222222222222222222222222222222222222222222";
    const DIGEST: &str = "sha256:3333333333333333333333333333333333333333333333333333333333333333";
    const REPOSITORY: &str = "registry.example.test/handy/service";
    const PLATFORM: &str = "linux/amd64";
    const FIRST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const NEXT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const ROLLBACK: &str = "cccccccccccccccccccccccccccccccc";

    struct Fixture(PathBuf);

    impl Fixture {
        async fn new(mode: &str) -> (Self, LocalDockerImages) {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "handy-life-fixture-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("mode"), mode).unwrap();
            let fixture = Self(root);
            let docker = fixture.open().await;
            (fixture, docker)
        }

        async fn open(&self) -> LocalDockerImages {
            let executable = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src/execution_bindings/docker_lifecycle_fixture.py");
            LocalDockerImages::open(executable, self.0.clone(), "fixture")
                .await
                .unwrap()
        }

        fn calls(&self) -> Vec<Vec<String>> {
            std::fs::read_to_string(self.0.join("calls"))
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn local(image_id: &str) -> ImageSelection<'_> {
        ImageSelection::Local {
            image_id,
            platform: PLATFORM,
        }
    }

    fn published(pull_requested: bool) -> ImageSelection<'static> {
        ImageSelection::Published {
            repository: REPOSITORY,
            digest: DIGEST,
            platform: PLATFORM,
            pull_requested,
        }
    }

    async fn launch_first(
        lifecycle: &DockerLifecycle<'_>,
        docker: &LocalDockerImages,
    ) -> ContainerClaim {
        let images = [docker.inspect(OLD).await.unwrap()];
        let cache = SelectorCache::new(&images);
        let image = lifecycle.prepare(local(OLD), &cache, &[]).await.unwrap();
        lifecycle.launch("fixture-api", FIRST, image).await.unwrap()
    }

    #[tokio::test]
    async fn one_shot_retains_exact_cleanup_authority_and_reports_verified_exit_code() {
        for (mode, code) in [("one_shot_success", 0), ("one_shot_failure", 7)] {
            let (fixture, docker) = Fixture::new(mode).await;
            let lifecycle = DockerLifecycle::new(&docker);
            let images = [docker.inspect(OLD).await.unwrap()];
            let cache = SelectorCache::new(&images);
            let image = lifecycle.prepare(local(OLD), &cache, &[]).await.unwrap();
            let (claim, observation) = lifecycle
                .launch_one_shot("fixture-job", FIRST, image)
                .await
                .unwrap();
            assert_eq!(observation, DockerObservation::Exited(code));
            assert_eq!(lifecycle.observe(&claim).await.unwrap(), observation);
            assert!(!fixture
                .calls()
                .iter()
                .any(|args| args.starts_with(&["container".into(), "rm".into()])));
            lifecycle.stop(&claim).await.unwrap();
            assert!(fixture.calls().iter().any(|args| {
                args.starts_with(&["container".into(), "rm".into()])
                    && args.last().unwrap() == claim.runtime_id()
            }));
        }
    }

    #[tokio::test]
    async fn warm_run_and_stop_use_exact_verified_identity_only() {
        let (fixture, docker) = Fixture::new("ok").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let claim = launch_first(&lifecycle, &docker).await;
        assert_eq!(claim.image_id(), OLD);
        assert!(lifecycle.is_running(&claim).await.unwrap());
        let (stdout, stderr) = lifecycle.logs(&claim, 20).await.unwrap();
        assert_eq!(stdout, b"fixture stdout\n");
        assert_eq!(stderr, b"fixture stderr\n");
        lifecycle.stop(&claim).await.unwrap();
        let calls = fixture.calls();
        assert!(calls
            .iter()
            .any(|call| call.starts_with(&["container".into(), "run".into()])
                && call.contains(&"--pull=never".into())
                && call.last().unwrap() == OLD));
        assert!(calls
            .iter()
            .any(|call| call == &["container", "stop", "--time", "3", "--", claim.runtime_id()]));
        assert!(calls
            .iter()
            .any(|call| call == &["container", "rm", "--", claim.runtime_id()]));
        assert!(!calls
            .iter()
            .flatten()
            .any(|arg| arg == "pull" || arg == "--volumes"));
    }

    #[tokio::test]
    async fn compose_starts_only_its_selected_service_with_a_private_claim() {
        use crate::execution_bindings::compose::{inspect_compose, ComposeInputs};
        let (fixture, docker) = Fixture::new("ok").await;
        std::fs::write(fixture.0.join("compose.yml"), "# fixture only").unwrap();
        let plan = inspect_compose(
            &docker,
            ComposeInputs {
                approved_root: &fixture.0,
                compose_path: std::path::Path::new("compose.yml"),
                project_name: "handy-fixture",
                service_id: "api",
                explicit_services: &["api"],
                selected_platform: PLATFORM,
            },
        )
        .await
        .unwrap();
        let lifecycle = DockerLifecycle::new(&docker);
        let images = [docker.inspect(OLD).await.unwrap()];
        let prepared = lifecycle
            .prepare_compose(&plan, false, &SelectorCache::new(&images))
            .await
            .unwrap();
        let claim = lifecycle
            .launch("compose-api", FIRST, prepared)
            .await
            .unwrap();
        assert_eq!(claim.image_id(), OLD);
        assert!(fixture.calls().iter().any(|call| {
            call.starts_with(&["container".into(), "run".into()])
                && call.contains(&"io.handy.compose-project=handy-fixture".into())
                && call.contains(&"io.handy.compose-service=api".into())
        }));
        lifecycle.stop(&claim).await.unwrap();
    }

    #[tokio::test]
    async fn pull_requires_explicit_consent_and_manifest_identity() {
        let (fixture, docker) = Fixture::new("ok").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let empty = SelectorCache::new(&[]);
        assert_eq!(
            lifecycle.prepare(published(false), &empty, &[]).await,
            Err(LifecycleError::Source(SelectionError::RegistryPullRequired))
        );
        assert!(!fixture.calls().iter().flatten().any(|arg| arg == "pull"));
        assert_eq!(
            lifecycle
                .prepare(published(true), &empty, &[])
                .await
                .unwrap()
                .id,
            NEW
        );
        assert!(fixture.calls().iter().any(|call| call
            == &[
                "image",
                "pull",
                "--quiet",
                "--platform",
                PLATFORM,
                "--",
                &format!("{REPOSITORY}@{DIGEST}")
            ]));
        let (_fixture, docker) = Fixture::new("wrong_manifest").await;
        let lifecycle = DockerLifecycle::new(&docker);
        assert_eq!(
            lifecycle.prepare(published(true), &empty, &[]).await,
            Err(LifecycleError::IdentityMismatch)
        );
    }

    #[tokio::test]
    async fn switch_rolls_back_only_confirmed_failed_launch_and_only_exact_target() {
        let (fixture, docker) = Fixture::new("exits").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let previous = launch_first(&lifecycle, &docker).await;
        let old_id = previous.runtime_id().to_owned();
        let available = [docker.inspect(NEW).await.unwrap()];
        let cache = SelectorCache::new(&available);
        let result = lifecycle
            .replace(
                previous,
                ReplacementInputs {
                    expected_generation: FIRST,
                    next_generation: NEXT,
                    rollback_generation: ROLLBACK,
                    selection: local(NEW),
                    cache: &cache,
                    local_builds: &[],
                },
            )
            .await;
        let Err(ReplacementFailure::Restored {
            replacement,
            restored,
        }) = result
        else {
            panic!("unexpected replacement outcome: {result:?}");
        };
        assert_eq!(
            replacement,
            LaunchFailure::Safe(LifecycleError::ExitedBeforeAcknowledgement)
        );
        assert_eq!(restored.generation(), ROLLBACK);
        assert_eq!(restored.image_id(), OLD);
        let calls = fixture.calls();
        let stopped = calls
            .iter()
            .filter(|call| call.starts_with(&["container".into(), "stop".into()]))
            .collect::<Vec<_>>();
        assert_eq!(stopped.len(), 1);
        assert_eq!(stopped[0].last(), Some(&old_id));
        let first_stop = calls
            .iter()
            .position(|call| call.starts_with(&["container".into(), "stop".into()]))
            .unwrap();
        assert!(calls[..first_stop]
            .iter()
            .any(|call| call == &["image", "inspect", "--", NEW]));
    }

    #[tokio::test]
    async fn successful_switch_and_explicit_restore_preserve_neighbor() {
        let (fixture, docker) = Fixture::new("ok").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let original = launch_first(&lifecycle, &docker).await;
        let images = [
            docker.inspect(OLD).await.unwrap(),
            docker.inspect(NEW).await.unwrap(),
        ];
        let cache = SelectorCache::new(&images);
        let neighbor = lifecycle
            .launch(
                "neighbor",
                "dddddddddddddddddddddddddddddddd",
                lifecycle.prepare(local(OLD), &cache, &[]).await.unwrap(),
            )
            .await
            .unwrap();
        let switched = lifecycle
            .replace(
                original,
                ReplacementInputs {
                    expected_generation: FIRST,
                    next_generation: NEXT,
                    rollback_generation: ROLLBACK,
                    selection: local(NEW),
                    cache: &cache,
                    local_builds: &[],
                },
            )
            .await
            .unwrap();
        assert_eq!(switched.image_id(), NEW);
        let restored = lifecycle
            .replace(
                switched,
                ReplacementInputs {
                    expected_generation: NEXT,
                    next_generation: ROLLBACK,
                    rollback_generation: "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                    selection: local(OLD),
                    cache: &cache,
                    local_builds: &[],
                },
            )
            .await
            .unwrap();
        assert_eq!(restored.image_id(), OLD);
        assert!(
            lifecycle
                .inspect_claim(&neighbor)
                .await
                .unwrap()
                .state
                .running
        );
        assert!(!fixture.calls().iter().any(|call| {
            (call[1] == "stop" || call[1] == "rm") && call.last().unwrap() == neighbor.runtime_id()
        }));
    }

    #[tokio::test]
    async fn stale_preview_and_changed_claim_cannot_stop_or_pull() {
        let (fixture, docker) = Fixture::new("ok").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let previous = launch_first(&lifecycle, &docker).await;
        let result = lifecycle
            .replace(
                previous,
                ReplacementInputs {
                    expected_generation: ROLLBACK,
                    next_generation: NEXT,
                    rollback_generation: ROLLBACK,
                    selection: published(true),
                    cache: &SelectorCache::new(&[]),
                    local_builds: &[],
                },
            )
            .await;
        let Err(ReplacementFailure::Preflight {
            error: LifecycleError::StaleGeneration,
            previous,
        }) = result
        else {
            panic!("unexpected replacement outcome: {result:?}");
        };
        std::fs::write(fixture.0.join("mode"), "changed_identity").unwrap();
        assert_eq!(
            lifecycle.stop(&previous).await,
            Err(LifecycleError::IdentityMismatch)
        );
        assert!(!fixture
            .calls()
            .iter()
            .flatten()
            .any(|arg| arg == "stop" || arg == "pull"));
    }

    #[tokio::test]
    async fn claim_is_bound_to_the_resolved_local_backend_session() {
        let (_first_fixture, first) = Fixture::new("ok").await;
        let (second_fixture, second) = Fixture::new("ok").await;
        let claim = launch_first(&DockerLifecycle::new(&first), &first).await;
        let second_lifecycle = DockerLifecycle::new(&second);
        assert_eq!(
            second_lifecycle.stop(&claim).await,
            Err(LifecycleError::IdentityMismatch)
        );
        assert_eq!(
            second_fixture.calls(),
            [vec!["context", "inspect", "--", "fixture"]]
        );
    }

    #[tokio::test]
    async fn durable_cleanup_revalidates_exact_id_labels_and_daemon() {
        let (fixture, docker) = Fixture::new("ok").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let claim = launch_first(&lifecycle, &docker).await;
        let retained = claim.durable_identity(docker.daemon_id().await.unwrap());
        let id = claim.runtime_id().to_owned();
        let restarted = fixture.open().await;
        let cleanup = DockerLifecycle::new(&restarted);
        assert_eq!(
            cleanup.observe_durable(&id, &retained).await,
            DurableDockerObservation::ExactRunning
        );

        std::fs::write(fixture.0.join("mode"), "changed_engine").unwrap();
        assert!(cleanup.cleanup_durable(&id, &retained).await.is_err());
        std::fs::write(fixture.0.join("mode"), "changed_identity").unwrap();
        assert!(cleanup.cleanup_durable(&id, &retained).await.is_err());
        assert!(!fixture.calls().iter().any(|call| call
            .get(1)
            .is_some_and(|action| matches!(action.as_str(), "stop" | "rm"))));

        std::fs::write(fixture.0.join("mode"), "ok").unwrap();
        cleanup.cleanup_durable(&id, &retained).await.unwrap();
        assert_eq!(
            cleanup.observe_durable(&id, &retained).await,
            DurableDockerObservation::Missing
        );
        cleanup.cleanup_durable(&id, &retained).await.unwrap();
        assert_eq!(
            fixture
                .calls()
                .iter()
                .filter(|call| call.get(1).is_some_and(|action| action == "rm"))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn unconfirmed_run_blocks_automatic_rollback() {
        let (fixture, docker) = Fixture::new("unconfirmed").await;
        let lifecycle = DockerLifecycle::new(&docker);
        let previous = launch_first(&lifecycle, &docker).await;
        let available = [docker.inspect(NEW).await.unwrap()];
        let result = lifecycle
            .replace(
                previous,
                ReplacementInputs {
                    expected_generation: FIRST,
                    next_generation: NEXT,
                    rollback_generation: ROLLBACK,
                    selection: local(NEW),
                    cache: &SelectorCache::new(&available),
                    local_builds: &[],
                },
            )
            .await;
        assert!(
            matches!(result, Err(ReplacementFailure::ReplacementUnconfirmed(LaunchFailure::Unconfirmed { generation, .. })) if generation == NEXT)
        );
        assert!(!fixture
            .calls()
            .iter()
            .flatten()
            .any(|arg| arg == &format!("handy-{ROLLBACK}")));
    }
}

/// Durable facts recorded only after the launched container was verified.
#[derive(Clone, Debug, serde::Deserialize, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DurableDockerIdentity {
    pub daemon_id: String,
    pub instance_id: String,
    pub generation_id: String,
    pub image_id: String,
    pub compose_project: Option<String>,
    pub compose_service: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DurableDockerObservation {
    ExactRunning,
    ExactStopped,
    Missing,
    Changed,
    Unavailable,
}

impl PreparedImage {
    pub(crate) fn is_compose(&self) -> bool {
        self.compose.is_some()
    }
}

impl ContainerClaim {
    pub(crate) fn durable_identity(&self, daemon_id: String) -> DurableDockerIdentity {
        DurableDockerIdentity {
            daemon_id,
            instance_id: self.instance.clone(),
            generation_id: self.generation.clone(),
            image_id: self.image.id.clone(),
            compose_project: self
                .image
                .compose
                .as_ref()
                .map(|compose| compose.project.clone()),
            compose_service: self
                .image
                .compose
                .as_ref()
                .map(|compose| compose.service.clone()),
        }
    }
}

impl LocalDockerImages {
    pub(crate) async fn daemon_id(&self) -> Result<String, DockerReadError> {
        let output = self.run(&["info", "--format", "{{.ID}}"]).await?;
        let value = std::str::from_utf8(&output)
            .map_err(|_| DockerReadError::InvalidResponse)?
            .trim();
        if value.is_empty()
            || value.len() > 128
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b":._-".contains(&byte))
        {
            return Err(DockerReadError::InvalidResponse);
        }
        Ok(value.into())
    }
}

impl DockerLifecycle<'_> {
    pub(crate) async fn observe_durable(
        &self,
        id: &str,
        expected: &DurableDockerIdentity,
    ) -> DurableDockerObservation {
        use DurableDockerObservation::*;
        if !valid_container_id(id)
            || !valid_launch_key(&expected.instance_id, &expected.generation_id)
        {
            return Changed;
        }
        if !matches!(self.docker.daemon_id().await, Ok(id) if id == expected.daemon_id) {
            return Unavailable;
        }
        let output = match self.docker.run(&["container", "inspect", "--", id]).await {
            Ok(output) => output,
            Err(_) => {
                let selector = format!("id={id}");
                return match self
                    .docker
                    .run(&[
                        "container",
                        "ls",
                        "--all",
                        "--no-trunc",
                        "--filter",
                        &selector,
                        "--format",
                        "{{.ID}}",
                    ])
                    .await
                {
                    Ok(output) if output.iter().all(u8::is_ascii_whitespace) => Missing,
                    _ => Unavailable,
                };
            }
        };
        let Ok(containers) = serde_json::from_slice::<Vec<ContainerInfo>>(&output) else {
            return Unavailable;
        };
        let [container] = containers.as_slice() else {
            return Changed;
        };
        if container.id != id
            || container.image != expected.image_id
            || container.config.labels.get(INSTANCE_LABEL) != Some(&expected.instance_id)
            || container.config.labels.get(GENERATION_LABEL) != Some(&expected.generation_id)
            || container.config.labels.get(COMPOSE_PROJECT_LABEL)
                != expected.compose_project.as_ref()
            || container.config.labels.get(COMPOSE_SERVICE_LABEL)
                != expected.compose_service.as_ref()
        {
            return Changed;
        }
        if container.state.running {
            ExactRunning
        } else {
            ExactStopped
        }
    }

    /// Explicit cleanup for a reviewed durable identity. No name-based stop,
    /// Compose down, volume removal or recovery of runtime authority.
    pub(crate) async fn cleanup_durable(
        &self,
        id: &str,
        expected: &DurableDockerIdentity,
    ) -> Result<(), ()> {
        use DurableDockerObservation::*;
        match self.observe_durable(id, expected).await {
            Missing => return Ok(()),
            ExactRunning => {
                self.docker
                    .run(&["container", "stop", "--time", "3", "--", id])
                    .await
                    .map_err(|_| ())?;
                if self.observe_durable(id, expected).await != ExactStopped {
                    return Err(());
                }
            }
            ExactStopped => {}
            Changed | Unavailable => return Err(()),
        }
        self.docker
            .run(&["container", "rm", "--", id])
            .await
            .map_err(|_| ())?;
        if self.observe_durable(id, expected).await == Missing {
            Ok(())
        } else {
            Err(())
        }
    }
}
