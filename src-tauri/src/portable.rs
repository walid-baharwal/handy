//! Portable recipe data and graph validation. This module never resolves local inputs.

use crate::execution_bindings::image_source::{valid_platform, valid_repository, valid_sha256};
use crate::security::safe_routing_id;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub const PORTABLE_VERSION: u32 = 1;
pub(crate) fn portable_repository(repository: &str) -> bool {
    valid_repository(repository)
        && repository.split_once('/').is_some_and(|(host, _)| {
            !host.contains(':')
                && host.parse::<std::net::IpAddr>().is_err()
                && host.rsplit_once('.').is_some_and(|(_, suffix)| {
                    !matches!(
                        suffix,
                        "localhost" | "local" | "internal" | "lan" | "test" | "invalid" | "example"
                    )
                })
        })
}

pub const MAX_PORTABLE_BYTES: usize = 256 * 1024;
const MAX_JSON_DEPTH: usize = 24;
const MAX_RECORDS: usize = 1024;
const MAX_REFERENCES: usize = 8192;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PortableError {
    InvalidJson,
    UnsupportedVersion,
    LimitsExceeded,
    InvalidId,
    DuplicateId,
    InvalidReference,
    DuplicateReference,
    Cycle,
    UnsafeField,
    UnrelatedRecord,
    ReuseConflict,
}

impl PortableError {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidJson => "INVALID_PORTABLE_JSON",
            Self::UnsupportedVersion => "UNSUPPORTED_PORTABLE_VERSION",
            Self::LimitsExceeded => "PORTABLE_LIMIT_EXCEEDED",
            Self::InvalidId => "INVALID_BUNDLE_ID",
            Self::DuplicateId => "DUPLICATE_BUNDLE_ID",
            Self::InvalidReference => "INVALID_BUNDLE_REFERENCE",
            Self::DuplicateReference => "DUPLICATE_BUNDLE_REFERENCE",
            Self::Cycle => "PORTABLE_GRAPH_CYCLE",
            Self::UnsafeField => "UNSAFE_PORTABLE_FIELD",
            Self::UnrelatedRecord => "UNRELATED_PORTABLE_RECORD",
            Self::ReuseConflict => "PORTABLE_REUSE_CONFLICT",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::InvalidJson => "Provide one valid portable recipe JSON document",
            Self::UnsupportedVersion => "This portable recipe format version is not supported",
            Self::LimitsExceeded => "The recipe exceeds the portable document limits",
            Self::InvalidId => "A bundle-local identifier is invalid",
            Self::DuplicateId => "Bundle-local identifiers must be unique",
            Self::InvalidReference => "The bundle contains a missing or incompatible reference",
            Self::DuplicateReference => "The same graph reference appears more than once",
            Self::Cycle => "Recipe membership and service dependencies must be acyclic",
            Self::UnsafeField => "The bundle contains a field that cannot be transferred safely",
            Self::UnrelatedRecord => "The bundle contains records outside the selected graph",
            Self::ReuseConflict => {
                "A selected local definition is incompatible with the imported graph"
            }
        }
    }
}

impl std::fmt::Display for PortableError {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str(self.message())
    }
}

impl std::error::Error for PortableError {}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TargetKind {
    Project,
    Service,
    Recipe,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TargetRef {
    pub kind: TargetKind,
    pub id: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SlotKind {
    ProjectRoot,
    Worktree,
    LocalLaunch,
    DockerEngine,
    ComposeSource,
    ContainerImage,
    ApprovedEndpoint,
    TcpEndpoint,
    LocalProbe,
    Environment,
    Port,
    LabRoot,
    LoopbackPort,
    PersistentData,
    ConfigFile,
    SecretInput,
    ContainerEnvironment,
    LocalEndpoint,
}

pub(crate) const CONTAINER_INPUT_SLOTS: [(SlotKind, &str); 6] = [
    (SlotKind::LoopbackPort, "Local loopback publication"),
    (SlotKind::PersistentData, "Local persistent data"),
    (SlotKind::ConfigFile, "Local read-only configuration file"),
    (SlotKind::SecretInput, "Local secret input"),
    (
        SlotKind::ContainerEnvironment,
        "Local container environment",
    ),
    (SlotKind::LocalEndpoint, "Local emulator endpoint"),
];

impl SlotKind {
    pub(crate) fn is_container_input(self) -> bool {
        CONTAINER_INPUT_SLOTS.iter().any(|(kind, _)| *kind == self)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BindingSlot {
    pub id: String,
    pub name: String,
    pub kind: SlotKind,
}

/// Desktop-only link to settings already configured through an approval workflow.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PortableSlotLink {
    Root {
        root_slot: String,
    },
    Worktree {
        binding_id: String,
    },
    Endpoint {
        endpoint_id: String,
    },
    Port {
        service_id: String,
        claim: crate::dependency_graph::PortClaim,
    },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableBindingChoice {
    pub selection: PortableSlotLink,
    pub label: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableBindingRequirement {
    pub slot: BindingSlot,
    pub resolved: bool,
    pub choices: Vec<PortableBindingChoice>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableBindingView {
    pub config_revision: u64,
    pub requirements: Vec<PortableBindingRequirement>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortableBindingRequest {
    pub service_id: String,
    pub slot_id: String,
    pub selection: PortableSlotLink,
    pub expected_config_revision: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortableProject {
    pub id: String,
    pub name: String,
    pub root_slot: Option<String>,
    pub members: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishedImage {
    pub repository: String,
    pub digest: String,
    pub platform: String,
}

impl PublishedImage {
    fn valid(&self) -> bool {
        portable_repository(&self.repository)
            && valid_sha256(&self.digest)
            && valid_platform(&self.platform)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum LaunchSpec {
    Local {
        launch_slot: String,
    },
    PublishedContainer {
        image: PublishedImage,
        engine_slot: String,
    },
    BoundContainer {
        image_slot: String,
        engine_slot: String,
    },
    ComposeService {
        engine_slot: String,
        source_slot: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image: Option<PublishedImage>,
    },
    ApprovedEndpoint {
        endpoint_slot: String,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DependencyCondition {
    Started,
    Ready,
    Completed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DependencyEdge {
    pub service_id: String,
    pub condition: DependencyCondition,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum ProbeSpec {
    Tcp { slot: String },
    Http { slot: String },
    Local { slot: String },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortableService {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub cwd: String,
    pub launch: LaunchSpec,
    pub one_shot: bool,
    pub dependencies: Vec<DependencyEdge>,
    pub probe: Option<ProbeSpec>,
    pub bindings: Vec<String>,
}

impl PortableService {
    pub(crate) fn slot_ids(&self) -> impl Iterator<Item = &str> {
        let (launch, secondary) = match &self.launch {
            LaunchSpec::Local { launch_slot } => (launch_slot, None),
            LaunchSpec::PublishedContainer { engine_slot, .. } => (engine_slot, None),
            LaunchSpec::BoundContainer {
                image_slot,
                engine_slot,
            } => (engine_slot, Some(image_slot)),
            LaunchSpec::ComposeService {
                engine_slot,
                source_slot,
                ..
            } => (engine_slot, Some(source_slot)),
            LaunchSpec::ApprovedEndpoint { endpoint_slot } => (endpoint_slot, None),
        };
        let probe = self.probe.as_ref().map(|probe| match probe {
            ProbeSpec::Tcp { slot } | ProbeSpec::Http { slot } | ProbeSpec::Local { slot } => slot,
        });
        std::iter::once(launch)
            .chain(secondary)
            .chain(probe)
            .chain(&self.bindings)
            .map(String::as_str)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortableRecipe {
    pub id: String,
    pub name: String,
    pub targets: Vec<TargetRef>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortableBundle {
    pub format_version: u32,
    pub entry: TargetRef,
    pub projects: Vec<PortableProject>,
    pub services: Vec<PortableService>,
    pub recipes: Vec<PortableRecipe>,
    pub slots: Vec<BindingSlot>,
}

#[derive(Default)]
struct Reachable<'a> {
    projects: BTreeSet<&'a str>,
    services: BTreeSet<&'a str>,
    recipes: BTreeSet<&'a str>,
    slots: BTreeSet<&'a str>,
}

struct Records<'a> {
    projects: BTreeMap<&'a str, &'a PortableProject>,
    services: BTreeMap<&'a str, &'a PortableService>,
    recipes: BTreeMap<&'a str, &'a PortableRecipe>,
    slots: BTreeMap<&'a str, &'a BindingSlot>,
}

impl PortableBundle {
    pub fn parse(bytes: &[u8]) -> Result<Self, PortableError> {
        if bytes.len() > MAX_PORTABLE_BYTES || !nesting_is_bounded(bytes) {
            return Err(PortableError::LimitsExceeded);
        }
        // Decode only the version before the full schema, so unknown future
        // fields cannot mask an unsupported version.
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Version {
            format_version: u32,
        }
        let version: Version =
            serde_json::from_slice(bytes).map_err(|_| PortableError::InvalidJson)?;
        if version.format_version != PORTABLE_VERSION {
            return Err(PortableError::UnsupportedVersion);
        }
        let mut bundle: Self =
            serde_json::from_slice(bytes).map_err(|_| PortableError::InvalidJson)?;
        bundle.validate()?;
        bundle.sort_records();
        Ok(bundle)
    }

    pub fn validate(&self) -> Result<(), PortableError> {
        let records = self.records()?;
        let reachable = records.reachable(&self.entry);
        if reachable.projects.len() != self.projects.len()
            || reachable.services.len() != self.services.len()
            || reachable.recipes.len() != self.recipes.len()
            || reachable.slots.len() != self.slots.len()
        {
            return Err(PortableError::UnrelatedRecord);
        }
        Ok(())
    }

    /// Take only the selected graph from a catalog of projected records.
    pub fn select(mut self) -> Result<Self, PortableError> {
        let records = self.records()?;
        let reachable = records.reachable(&self.entry);
        let projects: BTreeSet<_> = reachable.projects.into_iter().map(str::to_owned).collect();
        let services: BTreeSet<_> = reachable.services.into_iter().map(str::to_owned).collect();
        let recipes: BTreeSet<_> = reachable.recipes.into_iter().map(str::to_owned).collect();
        let slots: BTreeSet<_> = reachable.slots.into_iter().map(str::to_owned).collect();
        self.projects
            .retain(|project| projects.contains(&project.id));
        self.services
            .retain(|service| services.contains(&service.id));
        self.recipes.retain(|recipe| recipes.contains(&recipe.id));
        self.slots.retain(|slot| slots.contains(&slot.id));
        for project in &mut self.projects {
            project.members.retain(|member| services.contains(member));
        }
        self.validate()?;
        self.sort_records();
        // Emit only bundles the import path can read.
        if serde_json::to_vec(&self)
            .map_err(|_| PortableError::InvalidJson)?
            .len()
            > MAX_PORTABLE_BYTES
        {
            return Err(PortableError::LimitsExceeded);
        }
        Ok(self)
    }

    fn sort_records(&mut self) {
        self.projects.sort_by(|a, b| a.id.cmp(&b.id));
        self.services.sort_by(|a, b| a.id.cmp(&b.id));
        self.recipes.sort_by(|a, b| a.id.cmp(&b.id));
        self.slots.sort_by(|a, b| a.id.cmp(&b.id));
        for service in &mut self.services {
            service.bindings.sort();
            service
                .dependencies
                .sort_by(|a, b| a.service_id.cmp(&b.service_id));
        }
    }

    fn records(&self) -> Result<Records<'_>, PortableError> {
        if self.format_version != PORTABLE_VERSION {
            return Err(PortableError::UnsupportedVersion);
        }
        let record_count =
            self.projects.len() + self.services.len() + self.recipes.len() + self.slots.len();
        let references = self
            .projects
            .iter()
            .map(|project| project.members.len())
            .sum::<usize>()
            + self
                .services
                .iter()
                .map(|service| service.dependencies.len() + service.bindings.len())
                .sum::<usize>()
            + self
                .recipes
                .iter()
                .map(|recipe| recipe.targets.len())
                .sum::<usize>();
        if record_count > MAX_RECORDS || references > MAX_REFERENCES {
            return Err(PortableError::LimitsExceeded);
        }
        let mut used = BTreeSet::new();
        for (id, name) in self
            .projects
            .iter()
            .map(|item| (&item.id, &item.name))
            .chain(self.services.iter().map(|item| (&item.id, &item.name)))
            .chain(self.recipes.iter().map(|item| (&item.id, &item.name)))
            .chain(self.slots.iter().map(|item| (&item.id, &item.name)))
        {
            if !safe_id(id) {
                return Err(PortableError::InvalidId);
            }
            if !safe_name(name) {
                return Err(PortableError::UnsafeField);
            }
            if !used.insert(id) {
                return Err(PortableError::DuplicateId);
            }
        }
        let records = Records {
            projects: self
                .projects
                .iter()
                .map(|item| (item.id.as_str(), item))
                .collect(),
            services: self
                .services
                .iter()
                .map(|item| (item.id.as_str(), item))
                .collect(),
            recipes: self
                .recipes
                .iter()
                .map(|item| (item.id.as_str(), item))
                .collect(),
            slots: self
                .slots
                .iter()
                .map(|item| (item.id.as_str(), item))
                .collect(),
        };
        if self.entry.kind == TargetKind::Service || !records.contains(&self.entry) {
            return Err(PortableError::InvalidReference);
        }
        records.validate_rows()?;
        Ok(records)
    }
}

impl<'a> Records<'a> {
    fn contains(&self, target: &TargetRef) -> bool {
        match target.kind {
            TargetKind::Project => self.projects.contains_key(target.id.as_str()),
            TargetKind::Service => self.services.contains_key(target.id.as_str()),
            TargetKind::Recipe => self.recipes.contains_key(target.id.as_str()),
        }
    }

    fn require_slot(&self, id: &str, kind: SlotKind) -> Result<(), PortableError> {
        self.slots
            .get(id)
            .filter(|slot| slot.kind == kind)
            .map(|_| ())
            .ok_or(PortableError::InvalidReference)
    }

    fn validate_rows(&self) -> Result<(), PortableError> {
        for project in self.projects.values() {
            if let Some(slot) = &project.root_slot {
                self.require_slot(slot, SlotKind::ProjectRoot)?;
            }
            unique(&project.members)?;
            for member in &project.members {
                if !self
                    .services
                    .get(member.as_str())
                    .is_some_and(|service| service.project_id == project.id)
                {
                    return Err(PortableError::InvalidReference);
                }
            }
        }
        for service in self.services.values() {
            self.validate_service(service)?;
        }
        for recipe in self.recipes.values() {
            unique(&recipe.targets)?;
            if recipe.targets.iter().any(|target| !self.contains(target)) {
                return Err(PortableError::InvalidReference);
            }
        }
        acyclic(self.recipes.values().map(|recipe| {
            (
                recipe.id.as_str(),
                recipe
                    .targets
                    .iter()
                    .filter(|target| target.kind == TargetKind::Recipe)
                    .map(|target| target.id.as_str())
                    .collect(),
            )
        }))?;
        acyclic(self.services.values().map(|service| {
            (
                service.id.as_str(),
                service
                    .dependencies
                    .iter()
                    .map(|edge| edge.service_id.as_str())
                    .collect(),
            )
        }))
    }

    fn validate_service(&self, service: &PortableService) -> Result<(), PortableError> {
        if !self.projects.contains_key(service.project_id.as_str()) {
            return Err(PortableError::InvalidReference);
        }
        if !safe_relative(&service.cwd) {
            return Err(PortableError::UnsafeField);
        }
        unique(&service.bindings)?;
        if service.bindings.iter().any(|id| {
            self.slots.get(id.as_str()).is_none_or(|slot| {
                slot.kind == SlotKind::ComposeSource
                    || slot.kind.is_container_input()
                        && !matches!(
                            service.launch,
                            LaunchSpec::PublishedContainer { .. }
                                | LaunchSpec::BoundContainer { .. }
                                | LaunchSpec::ComposeService { .. }
                        )
            })
        }) {
            return Err(PortableError::InvalidReference);
        }
        unique(
            service
                .dependencies
                .iter()
                .map(|edge| edge.service_id.as_str()),
        )?;
        for dependency in &service.dependencies {
            let dependency_service = self
                .services
                .get(dependency.service_id.as_str())
                .ok_or(PortableError::InvalidReference)?;
            if (dependency.condition == DependencyCondition::Completed
                && !dependency_service.one_shot)
                || (dependency.condition == DependencyCondition::Ready
                    && dependency_service.probe.is_none())
                || (matches!(
                    &dependency_service.launch,
                    LaunchSpec::ApprovedEndpoint { .. }
                ) && dependency.condition != DependencyCondition::Ready)
            {
                return Err(PortableError::InvalidReference);
            }
        }
        match &service.launch {
            LaunchSpec::Local { launch_slot } => {
                self.require_slot(launch_slot, SlotKind::LocalLaunch)?
            }
            LaunchSpec::PublishedContainer { image, engine_slot } => {
                if !image.valid() {
                    return Err(PortableError::UnsafeField);
                }
                self.require_slot(engine_slot, SlotKind::DockerEngine)?;
            }
            LaunchSpec::BoundContainer {
                image_slot,
                engine_slot,
            } => {
                self.require_slot(image_slot, SlotKind::ContainerImage)?;
                self.require_slot(engine_slot, SlotKind::DockerEngine)?;
            }
            LaunchSpec::ComposeService {
                engine_slot,
                source_slot,
                image,
            } => {
                self.require_slot(engine_slot, SlotKind::DockerEngine)?;
                self.require_slot(source_slot, SlotKind::ComposeSource)?;
                if image.as_ref().is_some_and(|image| !image.valid()) {
                    return Err(PortableError::UnsafeField);
                }
            }
            LaunchSpec::ApprovedEndpoint { endpoint_slot } => {
                self.require_slot(endpoint_slot, SlotKind::ApprovedEndpoint)?;
                if service.one_shot
                    || service.cwd != "."
                    || !matches!(&service.probe, Some(ProbeSpec::Http { slot }) if slot == endpoint_slot)
                    || service
                        .bindings
                        .iter()
                        .any(|id| self.slots[id.as_str()].kind == SlotKind::Port)
                {
                    return Err(PortableError::InvalidReference);
                }
            }
        }
        match &service.probe {
            Some(ProbeSpec::Tcp { slot }) => self.require_slot(slot, SlotKind::TcpEndpoint)?,
            Some(ProbeSpec::Http { slot }) => {
                self.require_slot(slot, SlotKind::ApprovedEndpoint)?
            }
            Some(ProbeSpec::Local { slot })
                if matches!(&service.launch, LaunchSpec::Local { .. }) =>
            {
                self.require_slot(slot, SlotKind::LocalProbe)?;
            }
            Some(ProbeSpec::Local { .. }) => return Err(PortableError::InvalidReference),
            None => {}
        }
        Ok(())
    }

    fn reachable(&self, entry: &'a TargetRef) -> Reachable<'a> {
        let mut result = Reachable::default();
        let mut expanded_projects = BTreeSet::new();
        let mut pending = VecDeque::from([(entry.kind, entry.id.as_str())]);
        while let Some((kind, id)) = pending.pop_front() {
            match kind {
                TargetKind::Recipe if result.recipes.insert(id) => {
                    pending.extend(
                        self.recipes[id]
                            .targets
                            .iter()
                            .map(|target| (target.kind, target.id.as_str())),
                    );
                }
                TargetKind::Project if expanded_projects.insert(id) => {
                    result.projects.insert(id);
                    pending.extend(
                        self.projects[id]
                            .members
                            .iter()
                            .map(|member| (TargetKind::Service, member.as_str())),
                    );
                }
                TargetKind::Service if result.services.insert(id) => {
                    let service = self.services[id];
                    result.projects.insert(&service.project_id);
                    pending.extend(
                        service
                            .dependencies
                            .iter()
                            .map(|edge| (TargetKind::Service, edge.service_id.as_str())),
                    );
                    result.slots.extend(service.slot_ids());
                }
                _ => {}
            }
        }
        result.slots.extend(
            result
                .projects
                .iter()
                .filter_map(|id| self.projects[id].root_slot.as_deref()),
        );
        result
    }
}

fn nesting_is_bounded(bytes: &[u8]) -> bool {
    let (mut in_string, mut escaped, mut depth) = (false, false, 0usize);
    for byte in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > MAX_JSON_DEPTH {
                    return false;
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    true
}

fn safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn safe_name(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 128
        && safe_routing_id(value)
        && !value.contains("://")
        && !value.split_whitespace().any(|word| {
            word.starts_with('/')
                || word.starts_with('\\')
                || word.contains(":\\")
                || word.contains(":/")
        })
}

fn safe_relative(value: &str) -> bool {
    value == "."
        || (!value.is_empty()
            && value.len() <= 512
            && !value
                .chars()
                .any(|ch| ch.is_control() || matches!(ch, '\\' | ':' | '?' | '#' | '%'))
            && value
                .split('/')
                .all(|part| !part.is_empty() && !matches!(part, "." | "..")))
}

fn unique<T: Ord>(values: impl IntoIterator<Item = T>) -> Result<(), PortableError> {
    let mut seen = BTreeSet::new();
    if values.into_iter().all(|value| seen.insert(value)) {
        Ok(())
    } else {
        Err(PortableError::DuplicateReference)
    }
}

fn acyclic<'a>(nodes: impl Iterator<Item = (&'a str, Vec<&'a str>)>) -> Result<(), PortableError> {
    let edges: BTreeMap<_, _> = nodes.collect();
    let mut incoming: BTreeMap<_, _> = edges.keys().map(|id| (*id, 0usize)).collect();
    for neighbors in edges.values() {
        for neighbor in neighbors {
            *incoming
                .get_mut(neighbor)
                .ok_or(PortableError::InvalidReference)? += 1;
        }
    }
    let mut queue: VecDeque<_> = incoming
        .iter()
        .filter_map(|(&id, &count)| (count == 0).then_some(id))
        .collect();
    let mut visited = 0;
    while let Some(id) = queue.pop_front() {
        visited += 1;
        for neighbor in &edges[id] {
            let count = incoming.get_mut(neighbor).unwrap();
            *count -= 1;
            if *count == 0 {
                queue.push_back(neighbor);
            }
        }
    }
    if visited == edges.len() {
        Ok(())
    } else {
        Err(PortableError::Cycle)
    }
}

#[path = "portable_export.rs"]
mod export;
pub use export::{project_export, ExportOmission, ExportProjection};

#[path = "portable_import.rs"]
mod import;
pub use import::{
    preview_import, ExistingDefinitions, ImportEntry, ImportPlan, RecordKind, ReuseChoice,
};

#[cfg(test)]
#[path = "portable_tests.rs"]
mod tests;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortableExportRequest {
    pub target: TargetRef,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortableImportRequest {
    pub bundle_json: String,
    #[serde(default)]
    pub reuse: Vec<ReuseChoice>,
}

impl PortableImportRequest {
    pub fn validated_bundle(&self) -> Result<PortableBundle, PortableError> {
        PortableBundle::parse(self.bundle_json.as_bytes())
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableExportPreview {
    pub session_id: String,
    pub config_revision: u64,
    #[serde(flatten)]
    pub projection: ExportProjection,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableImportPreview {
    pub preview_id: String,
    pub session_id: String,
    pub config_revision: u64,
    #[serde(flatten)]
    pub plan: ImportPlan,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortableImportApplied {
    pub request_id: String,
    pub preview_id: String,
    pub session_id: String,
    pub config_revision: u64,
    pub mapping: BTreeMap<String, String>,
}
