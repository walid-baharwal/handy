use super::*;
use crate::dependency_graph::Transport;
use crate::integration_review::{
    self, DatasetMode, IntegrationRequest, IntegrationReview, SamplePurpose,
};
use crate::integration_sample::{
    gateway_url, observe_read, valid_synthetic_token, Observation, SampleState,
};
use std::io::Read;

const PREVIEW_TTL: std::time::Duration = std::time::Duration::from_secs(300);
const RECEIPT_LIMIT: u64 = 512 * 1024;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationPreview {
    pub preview_id: String,
    pub session_id: String,
    pub config_revision: u64,
    pub manifest_revision: u64,
    pub review: IntegrationReview,
}

#[derive(Clone)]
pub(super) struct PendingIntegration {
    expires: Instant,
    preview: IntegrationPreview,
    gateway: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IntegrationApply {
    pub preview_id: String,
    pub expected_session_id: String,
    pub expected_config_revision: u64,
    pub request_id: String,
    pub synthetic_bearer: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum IntegrationState {
    Running,
    Passed,
    Failed,
    Interrupted,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationReceipt {
    pub request_id: String,
    pub preview_id: String,
    pub session_id: String,
    pub config_revision: u64,
    pub manifest_revision: u64,
    pub actor: Actor,
    pub started_at: u64,
    pub completed_at: Option<u64>,
    pub state: IntegrationState,
    pub review: IntegrationReview,
    pub sample: Observation,
    pub refusal: Observation,
}

impl HandyApplication {
    pub fn inspect_integration_scenario(
        &self,
        scenario: IntegrationRequest,
    ) -> Result<Value, AppError> {
        let data = self.data.lock().unwrap();
        let (review, _, manifest_revision) = self.integration_review(&data, scenario)?;
        Ok(json!({
            "sessionId": self.changes.session_id,
            "data": {"configRevision": data.config_revision, "manifestRevision": manifest_revision, "review": review}
        }))
    }

    pub fn preview_integration(
        &self,
        scenario: IntegrationRequest,
    ) -> Result<IntegrationPreview, AppError> {
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        if data.closing {
            return Err(AppError::new("SHUTTING_DOWN", "Handy is shutting down"));
        }
        let now = Instant::now();
        data.integration_previews
            .retain(|_, review| review.expires > now);
        if data.integration_previews.len() >= 16 {
            return Err(AppError::new(
                "PREVIEW_CAPACITY",
                "Too many integration plans are open",
            ));
        }
        let (review, gateway, manifest_revision) = self.integration_review(&data, scenario)?;
        let preview = IntegrationPreview {
            preview_id: Uuid::new_v4().to_string(),
            session_id: self.changes.session_id.clone(),
            config_revision: data.config_revision,
            manifest_revision,
            review,
        };
        data.integration_previews.insert(
            preview.preview_id.clone(),
            PendingIntegration {
                expires: now + PREVIEW_TTL,
                preview: preview.clone(),
                gateway,
            },
        );
        Ok(preview)
    }

    pub async fn apply_integration(
        &self,
        request: IntegrationApply,
    ) -> Result<IntegrationReceipt, AppError> {
        self.apply_integration_with(request, Actor::desktop(), |admit| admit())
            .await
    }

    pub(crate) async fn apply_integration_with(
        &self,
        request: IntegrationApply,
        actor: Actor,
        authorize_admission: impl FnOnce(
                &dyn Fn() -> Result<(IntegrationReceipt, Option<String>), AppError>,
            ) -> Result<(IntegrationReceipt, Option<String>), AppError>
            + Send,
    ) -> Result<IntegrationReceipt, AppError> {
        let _guard = self.integration_gate.try_lock().map_err(|_| {
            AppError::new(
                "INTEGRATION_BUSY",
                "Another integration check is already running",
            )
        })?;
        let (mut receipt, gateway) =
            authorize_admission(&|| self.admit_integration(&request, actor.clone()))?;
        if receipt.state != IntegrationState::Running || gateway.is_none() {
            return Ok(receipt);
        }
        let gateway = gateway.unwrap();
        let sample = &receipt.review.scenario.sample;
        receipt.sample = observe_read(
            &gateway,
            Some(&request.synthetic_bearer),
            &sample.expected_effect,
            sample.expected_refusal,
        )
        .await;
        drop(request.synthetic_bearer);
        receipt.refusal = observe_read(
            &gateway,
            None,
            &sample.expected_effect,
            sample.expected_refusal,
        )
        .await;
        let data = self.data.lock().unwrap();
        let current = self.integration_review(&data, receipt.review.scenario.clone());
        receipt.state = match current {
            Ok((review, Some(url), manifest_revision))
                if !data.closing
                    && url == gateway
                    && data.config_revision == receipt.config_revision
                    && manifest_revision == receipt.manifest_revision
                    && same_evidence(&receipt.review, &review) =>
            {
                if receipt.sample.state == SampleState::Passed
                    && receipt.refusal.state == SampleState::Passed
                {
                    IntegrationState::Passed
                } else {
                    IntegrationState::Failed
                }
            }
            _ => IntegrationState::Interrupted,
        };
        receipt.completed_at = Some(timestamp_millis());
        self.store_integration_receipt(&receipt)?;
        Ok(receipt)
    }

    fn admit_integration(
        &self,
        request: &IntegrationApply,
        actor: Actor,
    ) -> Result<(IntegrationReceipt, Option<String>), AppError> {
        let request_id = normalize_uuid(
            &request.request_id,
            "INVALID_REQUEST_ID",
            "requestId must be a UUID",
        )?;
        let preview_id = normalize_uuid(
            &request.preview_id,
            "INVALID_PREVIEW_ID",
            "previewId must be a UUID",
        )?;
        let session = normalize_uuid(
            &request.expected_session_id,
            "INVALID_SESSION_ID",
            "expectedSessionId must be a UUID",
        )?;
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        if let Some(previous) = self.integration_receipt_by_id(&request_id)? {
            if previous.preview_id == preview_id
                && previous.session_id == session
                && previous.config_revision == request.expected_config_revision
            {
                return Ok((previous, None));
            }
            return Err(AppError::new(
                "IDEMPOTENCY_CONFLICT",
                "This request key identifies a different integration check",
            ));
        }
        if session != self.changes.session_id {
            return Err(AppError::new(
                "SESSION_CHANGED",
                "Review the scenario in the current Handy session",
            ));
        }
        self.check_definition_revision(&data, request.expected_config_revision)?;
        if data.closing {
            return Err(AppError::new("SHUTTING_DOWN", "Handy is shutting down"));
        }
        let pending = data
            .integration_previews
            .get(&preview_id)
            .filter(|pending| pending.expires > Instant::now())
            .ok_or_else(|| {
                AppError::new("PREVIEW_EXPIRED", "Review the integration scenario again")
            })?;
        let (review, gateway, manifest_revision) =
            self.integration_review(&data, pending.preview.review.scenario.clone())?;
        if pending.preview.config_revision != data.config_revision
            || pending.preview.manifest_revision != manifest_revision
            || pending.gateway != gateway
            || !same_evidence(&pending.preview.review, &review)
        {
            return Err(changed());
        }
        let Some(gateway) = gateway.filter(|_| review.blockers.is_empty()) else {
            return Err(AppError::new(
                "INTEGRATION_BLOCKED",
                "Resolve the integration plan blockers first",
            ));
        };
        if !valid_synthetic_token(&request.synthetic_bearer)
            || serde_json::to_string(&review)
                .is_ok_and(|projection| projection.contains(&request.synthetic_bearer))
        {
            return Err(AppError::new(
                "INVALID_TEST_CREDENTIAL",
                "Supply a disposable bearer separately from the reviewed fixture metadata",
            ));
        }
        let receipt = IntegrationReceipt {
            request_id,
            preview_id: preview_id.clone(),
            session_id: session,
            config_revision: data.config_revision,
            manifest_revision,
            actor,
            started_at: timestamp_millis(),
            completed_at: None,
            state: IntegrationState::Running,
            review,
            sample: skipped(),
            refusal: skipped(),
        };
        self.store_integration_receipt(&receipt)?;
        data.integration_previews.remove(&preview_id);
        Ok((receipt, Some(gateway)))
    }

    fn integration_review(
        &self,
        data: &Data,
        scenario: IntegrationRequest,
    ) -> Result<(IntegrationReview, Option<String>, u64), AppError> {
        scenario.validate()?;
        validate_lab(&scenario.lab_id)?;
        data.require_known_lab(&scenario.lab_id)?;
        let graph = self.plan_graph_inner(
            data,
            &data.definitions,
            &scenario.target,
            &scenario.lab_id,
            true,
        )?;
        let (runtime, _) = self.runtime.view_lab(&scenario.lab_id, graph.nodes.keys());
        let manifest = data.lab_records.manifest(&scenario.lab_id).map_err(|_| {
            AppError::new(
                "LAB_MANIFEST_UNAVAILABLE",
                "The selected lab resource manifest is unavailable",
            )
        })?;
        let gateway = data
            .definitions
            .local
            .approved_endpoints
            .get(&scenario.sample.endpoint_id)
            .and_then(|endpoint| {
                let endpoint = endpoint.view(&scenario.sample.endpoint_id, true);
                let host = endpoint.host.parse::<std::net::IpAddr>().ok()?;
                let node = graph.nodes.get(&scenario.sample.gateway_service_id)?;
                let approved_port = node.policy.ports.iter().any(|port| {
                    port.address == host
                        && port.port == endpoint.port
                        && port.transport == Transport::Tcp
                });
                approved_port.then(|| gateway_url(&endpoint)).flatten()
            });
        let rollbacks = self.verified_rollbacks(&scenario)?;
        let review = integration_review::review(
            scenario,
            &graph,
            &runtime,
            &manifest,
            gateway.is_some(),
            &rollbacks,
        )?;
        Ok((review, gateway, manifest.revision))
    }

    fn verified_rollbacks(
        &self,
        scenario: &IntegrationRequest,
    ) -> Result<BTreeSet<String>, AppError> {
        let mut verified = BTreeSet::new();
        for dataset in &scenario.datasets {
            let DatasetMode::Migrated {
                previous_resource_id,
                previous_schema_revision,
                previous_version,
                rollback_receipt_id,
                ..
            } = &dataset.mode
            else {
                continue;
            };
            let id = normalize_uuid(
                rollback_receipt_id,
                "INVALID_REQUEST_ID",
                "Rollback receipt ID must be a UUID",
            )?;
            let Some(rollback) = self.integration_receipt_by_id(&id)? else {
                continue;
            };
            let evidence = &rollback.review;
            let same_scope = evidence.scenario.lab_id == scenario.lab_id
                && evidence.scenario.sample.endpoint_id == scenario.sample.endpoint_id
                && evidence.scenario.sample.test_identity == scenario.sample.test_identity;
            let previous_data = evidence.scenario.datasets.iter().any(|prior| {
                &prior.resource_id == previous_resource_id && prior.store_service_id == dataset.store_service_id
                    && matches!(&prior.mode, DatasetMode::Fresh { schema_revision } if schema_revision == previous_schema_revision)
            });
            let exact_version = evidence.inventory.iter().any(|item| {
                item.service_id == dataset.store_service_id
                    && item.actual.as_ref() == Some(previous_version)
            });
            if rollback.state == IntegrationState::Passed
                && evidence.scenario.purpose == SamplePurpose::Rollback
                && same_scope
                && previous_data
                && exact_version
            {
                verified.insert(rollback_receipt_id.clone());
            }
        }
        Ok(verified)
    }

    pub fn integration_receipt(&self, request_id: &str) -> Result<IntegrationReceipt, AppError> {
        let id = normalize_uuid(request_id, "INVALID_REQUEST_ID", "requestId must be a UUID")?;
        self.integration_receipt_by_id(&id)?.ok_or_else(|| {
            AppError::new(
                "INTEGRATION_RECEIPT_NOT_FOUND",
                "Unknown integration receipt",
            )
        })
    }

    fn integration_receipt_by_id(&self, id: &str) -> Result<Option<IntegrationReceipt>, AppError> {
        let file = match std::fs::File::open(self.integration_receipt_path(id)) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(receipt_error()),
        };
        let mut payload = Vec::new();
        file.take(RECEIPT_LIMIT + 1)
            .read_to_end(&mut payload)
            .map_err(|_| receipt_error())?;
        if payload.len() as u64 > RECEIPT_LIMIT {
            return Err(receipt_error());
        }
        let mut receipt: IntegrationReceipt =
            serde_json::from_slice(&payload).map_err(|_| receipt_error())?;
        if receipt.request_id != id {
            return Err(receipt_error());
        }
        if receipt.session_id != self.changes.session_id
            && receipt.state == IntegrationState::Running
        {
            receipt.state = IntegrationState::Interrupted;
        }
        Ok(Some(receipt))
    }

    fn integration_receipt_path(&self, id: &str) -> PathBuf {
        self.profile_directory
            .join(format!("integration-{id}.json"))
    }

    fn store_integration_receipt(&self, receipt: &IntegrationReceipt) -> Result<(), AppError> {
        if serde_json::to_vec_pretty(receipt)
            .map_or(true, |bytes| bytes.len() as u64 > RECEIPT_LIMIT)
        {
            return Err(receipt_error());
        }
        let path = self.integration_receipt_path(&receipt.request_id);
        crate::store::replace_private_json(&path, receipt).map_err(|error| {
            if error.replaced {
                AppError::new(
                    "INTEGRATION_RECEIPT_UNCERTAIN",
                    "Could not confirm the receipt on disk; inspect the original request ID",
                )
            } else {
                receipt_error()
            }
        })
    }
}

fn same_evidence(previous: &IntegrationReview, current: &IntegrationReview) -> bool {
    previous.ports == current.ports
        && previous.blockers == current.blockers
        && previous.inventory.len() == current.inventory.len()
        && previous
            .inventory
            .iter()
            .zip(&current.inventory)
            .all(|(previous, current)| {
                previous.service_id == current.service_id
                    && previous.instance_id == current.instance_id
                    && previous.generation_id == current.generation_id
                    && previous.actual == current.actual
                    && previous.status == current.status
            })
}

fn skipped() -> Observation {
    Observation {
        state: SampleState::Skipped,
        status: None,
        elapsed_ms: 0,
    }
}

fn changed() -> AppError {
    AppError::new(
        "INTEGRATION_REVIEW_CHANGED",
        "The lab or its observed deployment changed; preview the scenario again",
    )
}

fn receipt_error() -> AppError {
    AppError::new(
        "INTEGRATION_RECEIPT_UNAVAILABLE",
        "The integration receipt could not be saved or read",
    )
}
