use super::*;
use crate::execution_bindings::docker_images::LocalDockerImages;
use crate::execution_bindings::docker_lifecycle::PreparedImage;
use crate::execution_bindings::docker_network::{
    create_bridge, valid_alias, valid_peer_settings, verify_bridge, NetworkClaim, NetworkError,
    NetworkIdentity, NetworkIntent, PeerSetting,
};
use crate::execution_bindings::image_catalog_app::ImageArtifactRef;
use crate::lab_isolation::{
    lab_records::LabError,
    lab_resources::{
        begin_creation, cancel_unstarted_creation, finish_creation, retain_unconfirmed_creation,
        ExactResource, ResourceKind, ResourceLifetime, ResourceState,
    },
};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContainerConnectivity {
    pub lab_id: String,
    pub alias: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<PeerSetting>,
}

impl ContainerConnectivity {
    pub(super) fn valid(&self) -> bool {
        crate::lab_isolation::lab_records::valid_lab_id(&self.lab_id)
            && valid_alias(&self.alias)
            && valid_peer_settings(&self.peers)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectivityView {
    pub lab_id: String,
    pub service_id: String,
    pub mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    pub peers: Vec<ConnectivityPeer>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub peer_settings: Vec<PeerSetting>,
    pub attached: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectivityPeer {
    pub service_id: String,
    pub alias: String,
    pub attached: bool,
}

fn same_engine(left: &ContainerBinding, right: &ContainerBinding) -> bool {
    left.docker_executable == right.docker_executable
        && left.docker_config == right.docker_config
        && left.docker_context == right.docker_context
}

pub(super) fn validate_members(
    bindings: &BTreeMap<String, ContainerBinding>,
) -> Result<(), AppError> {
    let mut aliases = BTreeMap::new();
    for (service_id, binding) in bindings {
        let Some(member) = &binding.connectivity else {
            continue;
        };
        if !member.valid() {
            return Err(AppError::new(
                "INVALID_CONNECTIVITY",
                "Choose a valid lab, alias and peer settings",
            ));
        }
        if aliases
            .insert((&member.lab_id, &member.alias), (service_id, binding))
            .is_some()
        {
            return Err(AppError::new(
                "LAB_ALIAS_CONFLICT",
                "Each approved lab alias must identify one service",
            ));
        }
    }
    for (service_id, binding) in bindings {
        let Some(member) = &binding.connectivity else {
            continue;
        };
        for peer in &member.peers {
            if !aliases.get(&(&member.lab_id, &peer.alias)).is_some_and(
                |(peer_service, peer_binding)| {
                    *peer_service != service_id && same_engine(binding, peer_binding)
                },
            ) {
                return Err(AppError::new(
                    "LAB_PEER_NOT_APPROVED",
                    "Each peer must be another approved service in the same lab and Docker context",
                ));
            }
        }
    }
    Ok(())
}

impl HandyApplication {
    pub fn container_connectivity(
        &self,
        lab_id: &str,
        service_id: &str,
    ) -> Result<ConnectivityView, AppError> {
        self.connectivity_view(&self.data.lock().unwrap(), lab_id, service_id)
    }

    pub(super) fn connectivity_view(
        &self,
        data: &Data,
        lab_id: &str,
        service_id: &str,
    ) -> Result<ConnectivityView, AppError> {
        data.require_known_lab(lab_id)?;
        let bindings = &data.definitions.local.containers;
        let binding = bindings.get(service_id).ok_or_else(|| {
            AppError::new("TARGET_NOT_FOUND", "The container service is unavailable")
        })?;
        let member = binding.connectivity_for(lab_id);
        let peers = member.map_or_else(Vec::new, |_| {
            bindings
                .iter()
                .filter_map(|(id, peer)| {
                    let member = peer.connectivity_for(lab_id)?;
                    (id != service_id && same_engine(binding, peer)).then(|| ConnectivityPeer {
                        service_id: id.clone(),
                        alias: member.alias.clone(),
                        attached: self.network_attachment_is_current(lab_id, id, &member.alias),
                    })
                })
                .collect()
        });
        let attached = member.is_some_and(|member| {
            self.network_attachment_is_current(lab_id, service_id, &member.alias)
        });
        Ok(ConnectivityView {
            lab_id: lab_id.into(),
            service_id: service_id.into(),
            mode: if member.is_some() {
                "internalBridge"
            } else {
                "detached"
            },
            alias: member.map(|member| member.alias.clone()),
            peers,
            peer_settings: member.map_or_else(Vec::new, |member| member.peers.clone()),
            attached,
        })
    }

    fn network_attachment_is_current(&self, lab_id: &str, service_id: &str, alias: &str) -> bool {
        let entry = self
            .runtime
            .entry_instance(&InstanceKey::new(lab_id, service_id));
        entry.status == ProcessStatus::Running
            && entry
                .container
                .as_ref()
                .is_some_and(|evidence| evidence.network_alias.as_deref() == Some(alias))
    }

    pub(super) async fn launch_configured_container(
        &self,
        key: &InstanceKey,
        docker: Arc<LocalDockerImages>,
        prepared: PreparedImage,
        artifact: &ImageArtifactRef,
        one_shot: bool,
    ) -> Result<StartDisposition, String> {
        let (binding, member, settings) = {
            let data = self.data.lock().unwrap();
            let bindings = &data.definitions.local.containers;
            let binding = bindings.get(key.command_id()).ok_or_else(|| {
                "CONTAINER_BINDING_REQUIRED: the selected lab service has no container binding"
                    .to_owned()
            })?;
            let member = binding.connectivity_for(key.lab_id());
            if member.is_some() {
                validate_members(bindings).map_err(format_network_error)?;
            }
            let settings = self
                .checked_launch_settings(&data, key, binding, artifact)
                .map_err(format_network_error)?;
            (binding.clone(), member.cloned(), settings)
        };
        if member.is_none() && settings.is_none() {
            let environment = self.runtime.environment.clone();
            return if one_shot {
                self.runtime
                    .launch_container_with_mode(key, docker, prepared, environment, true)
                    .await
            } else {
                self.runtime
                    .launch_container(key, docker, prepared, environment)
                    .await
            };
        }
        let _guard = self.network_gate.lock().await;
        let prepared = if let Some(identity) = prepared.network_identity() {
            self.verify_scoped_bridge(&docker, identity)
                .await
                .map_err(format_network_error)?;
            prepared
        } else if let Some(member) = member {
            let claim = self
                .ensure_scoped_bridge(&docker, key.lab_id())
                .await
                .map_err(format_network_error)?;
            prepared
                .with_network(claim, &member.alias, member.peers)
                .map_err(|_| {
                    "LAB_NETWORK_UNAVAILABLE: Approved container connectivity cannot be attached"
                        .to_owned()
                })?
        } else {
            prepared
        };
        let identity = prepared.network_identity().cloned();
        let input_revision = settings.as_ref().map(|settings| settings.input_revision);
        let launch = if let Some(frozen) = self.runtime.frozen_container(key) {
            let comparable = prepared
                .with_local_settings(frozen.prepared.local_settings().clone())
                .map_err(|_| {
                    "LOCAL_INPUT_UNAVAILABLE: the approved inputs cannot be reused".to_owned()
                })?
                .with_host_relay(frozen.prepared.is_host_relay());
            if frozen.prepared != comparable
                || frozen.one_shot != one_shot
                || !Arc::ptr_eq(&frozen.docker, &docker)
                || frozen.input_revision != input_revision
            {
                return Err("INSTANCE_CONFLICT: the running instance uses different frozen container settings".into());
            }
            frozen
        } else {
            let (prepared, gateway_lease, resolved_inputs) = if let Some(settings) = &settings {
                self.prepare_scoped_local_inputs(key, &docker, prepared, settings)
                    .await
                    .map_err(format_network_error)?
            } else {
                (prepared, None, None)
            };
            let environment = resolved_inputs.as_ref().map_or_else(
                || self.runtime.environment.clone(),
                |inputs| Arc::new(inputs.redactor(&self.runtime.environment)),
            );
            crate::runtime::ContainerLaunchSettings {
                docker: Arc::clone(&docker),
                prepared,
                environment,
                one_shot,
                gateway_lease,
                resolved_inputs,
                input_revision,
            }
        };
        {
            let data = self.data.lock().unwrap();
            let unchanged = data.definitions.local.containers.get(key.command_id())
                == Some(&binding)
                && super::container_settings_application::scoped_container_settings(&data, key)
                    .map(|settings| settings.input_revision)
                    == input_revision;
            if !unchanged {
                return Err("LOCAL_INPUT_CHANGED: review the current container binding and local settings before launch".into());
            }
        }
        let started = self
            .runtime
            .launch_container_with_settings(key, launch)
            .await?;
        if let Some(identity) = identity.as_ref() {
            self.verify_scoped_bridge(&docker, identity)
                .await
                .map_err(format_network_error)?;
        }
        Ok(started)
    }

    pub(super) async fn verify_scoped_bridge(
        &self,
        docker: &LocalDockerImages,
        identity: &NetworkIdentity,
    ) -> Result<NetworkClaim, AppError> {
        let (claim, members) = verify_bridge(docker, identity)
            .await
            .map_err(|_| network_unavailable())?;
        let unverified = || {
            AppError::new(
                "LAB_NETWORK_MEMBER_UNVERIFIED",
                "The lab network contains an attachment without a verified Handy claim",
            )
        };
        let revalidated = self
            .runtime
            .verify_network_members(identity, &members)
            .await
            .ok_or_else(unverified)?;
        if revalidated {
            let (current, attached) = verify_bridge(docker, identity)
                .await
                .map_err(|_| network_unavailable())?;
            if current != claim || attached != members {
                return Err(unverified());
            }
        }
        Ok(claim)
    }

    async fn ensure_scoped_bridge(
        &self,
        docker: &LocalDockerImages,
        lab_id: &str,
    ) -> Result<NetworkClaim, AppError> {
        let records = self.data.lock().unwrap().lab_records.clone();
        let daemon_id = docker
            .daemon_id()
            .await
            .map_err(|_| network_unavailable())?;
        let logical_slot = format!("network-{:x}", Sha256::digest(daemon_id.as_bytes()));
        let manifest = records.manifest(lab_id).map_err(network_manifest_error)?;
        if let Some(resource) = manifest.resources.values().find(|resource| {
            resource.logical_slot.as_deref() == Some(&logical_slot)
                && resource.state != ResourceState::Removed
        }) {
            let identity = match &resource.state {
                ResourceState::Owned { identity } => identity
                    .network
                    .as_ref()
                    .filter(|identity| identity.daemon_id == daemon_id),
                _ => None,
            }
            .ok_or_else(network_manifest_pending)?;
            return self.verify_scoped_bridge(docker, identity).await;
        }
        let token = Uuid::new_v4().to_string();
        let intent = NetworkIntent::new(lab_id, &token).map_err(|_| network_unavailable())?;
        let pending = retry_manifest(&records, lab_id, |revision| {
            begin_creation(
                &records,
                lab_id,
                revision,
                ResourceKind::DockerNetwork,
                ResourceLifetime::Disposable,
                &token,
                Some(&logical_slot),
            )
        })
        .map_err(network_manifest_error)?;
        let exact = |identity: &NetworkIdentity| ExactResource {
            backend_id: identity.network_id.clone(),
            docker: None,
            network: Some(identity.clone()),
            volume: None,
            namespace: format!("handy-{lab_id}"),
            lab_id: lab_id.into(),
            name: pending.intended_name.clone(),
            kind: pending.kind,
        };
        match create_bridge(docker, &intent).await {
            Ok(claim) if claim.identity().daemon_id == daemon_id => {
                retry_manifest(&records, lab_id, |revision| {
                    finish_creation(
                        &records,
                        lab_id,
                        revision,
                        &pending.id,
                        Some(exact(claim.identity())),
                    )
                })
                .map_err(network_manifest_error)?;
                let manifest = records.manifest(lab_id).map_err(network_manifest_error)?;
                if !manifest.resources.get(&pending.id).is_some_and(|resource| {
                    matches!(&resource.state, ResourceState::Owned { identity } if identity.network.as_ref() == Some(claim.identity()))
                }) {
                    return Err(network_manifest_pending());
                }
                Ok(claim)
            }
            Err(NetworkError::Unavailable) => {
                retry_manifest(&records, lab_id, |revision| {
                    cancel_unstarted_creation(&records, lab_id, revision, &pending.id)
                })
                .map_err(network_manifest_error)?;
                Err(network_unavailable())
            }
            outcome => {
                let identity = match outcome {
                    Ok(claim) => Some(exact(claim.identity())),
                    Err(NetworkError::Unconfirmed { identity }) => identity.as_ref().map(exact),
                    Err(_) => None,
                };
                retry_manifest(&records, lab_id, |revision| {
                    retain_unconfirmed_creation(
                        &records,
                        lab_id,
                        revision,
                        &pending.id,
                        identity.clone(),
                    )
                })
                .map_err(network_manifest_error)?;
                Err(network_manifest_pending())
            }
        }
    }
}

fn retry_manifest<T>(
    records: &LabRecords,
    lab_id: &str,
    mut edit: impl FnMut(u64) -> Result<T, LabError>,
) -> Result<T, LabError> {
    for _ in 0..4 {
        let revision = records.manifest(lab_id)?.revision;
        match edit(revision) {
            Err(LabError::ManifestConflict) => continue,
            result => return result,
        }
    }
    Err(LabError::ManifestConflict)
}

fn format_network_error(error: AppError) -> String {
    format!("{}: {}", error.code, error.message)
}

fn network_unavailable() -> AppError {
    AppError::new(
        "LAB_NETWORK_UNAVAILABLE",
        "The exact internal lab network could not be verified",
    )
}

fn network_manifest_pending() -> AppError {
    AppError::new(
        "LAB_NETWORK_CLEANUP_PENDING",
        "The lab network has an unresolved ownership record",
    )
}

fn network_manifest_error(_: LabError) -> AppError {
    AppError::new(
        "LAB_NETWORK_MANIFEST_CONFLICT",
        "The lab network ownership record could not be updated",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution_bindings::image_catalog_app::ImageArtifactRef;

    fn binding(lab: &str, alias: &str, context: &str) -> ContainerBinding {
        ContainerBinding {
            docker_executable: PathBuf::from("/fixture/docker"),
            docker_config: PathBuf::from("/fixture/config"),
            docker_context: context.into(),
            artifact: ImageArtifactRef::Local {
                image_id: format!("sha256:{}", "a".repeat(64)),
                platform: "linux/amd64".into(),
                exact_build: None,
            },
            compose: None,
            connectivity: Some(ContainerConnectivity {
                lab_id: lab.into(),
                alias: alias.into(),
                peers: Vec::new(),
            }),
            candidates: Vec::new(),
            list_local_images: false,
        }
    }

    #[test]
    fn lab_members_require_unique_aliases_and_exact_approved_peers() {
        let other_lab = "0".repeat(32);
        let mut api = binding("default", "api", "fixture");
        api.connectivity.as_mut().unwrap().peers.push(PeerSetting {
            variable: "DB_HOST".into(),
            alias: "db".into(),
        });
        let mut bindings = BTreeMap::from([
            ("api".into(), api),
            ("db".into(), binding("default", "db", "fixture")),
            ("other-db".into(), binding(&other_lab, "db", "fixture")),
        ]);
        assert!(validate_members(&bindings).is_ok());
        assert!(bindings["db"].connectivity_for(&other_lab).is_none());
        assert_eq!(
            bindings["other-db"]
                .connectivity_for(&other_lab)
                .unwrap()
                .alias,
            "db"
        );

        bindings.get_mut("db").unwrap().docker_context = "elsewhere".into();
        assert_eq!(
            validate_members(&bindings).unwrap_err().code,
            "LAB_PEER_NOT_APPROVED"
        );

        bindings.insert("extra-db".into(), binding("default", "db", "fixture"));
        assert_eq!(
            validate_members(&bindings).unwrap_err().code,
            "LAB_ALIAS_CONFLICT"
        );

        bindings.remove("extra-db");
        bindings.remove("db");
        assert_eq!(
            validate_members(&bindings).unwrap_err().code,
            "LAB_PEER_NOT_APPROVED"
        );
    }
}
