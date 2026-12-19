use super::HandyApplication;
use crate::application::AppError;
use crate::approved_endpoints::{
    ApprovedEndpoint, EndpointObservation, EndpointView, RemoveApprovedEndpointRequest,
    SaveApprovedEndpointRequest, MAX_ENDPOINTS,
};
use uuid::Uuid;

fn missing_endpoint() -> AppError {
    AppError::new(
        "ENDPOINT_NOT_FOUND",
        "Choose an endpoint approved in the desktop",
    )
}

impl HandyApplication {
    pub fn list_approved_endpoints(&self) -> Vec<EndpointView> {
        self.endpoint_views(true)
    }

    pub(crate) fn endpoint_views(&self, desktop: bool) -> Vec<EndpointView> {
        self.data
            .lock()
            .unwrap()
            .definitions
            .local
            .approved_endpoints
            .iter()
            .map(|(id, endpoint)| endpoint.view(id, desktop))
            .collect()
    }

    pub(crate) fn inspect_approved_endpoint(&self, id: &str) -> Result<EndpointView, AppError> {
        self.data
            .lock()
            .unwrap()
            .definitions
            .local
            .approved_endpoints
            .get(id)
            .map(|endpoint| endpoint.view(id, false))
            .ok_or_else(missing_endpoint)
    }

    pub fn save_approved_endpoint(
        &self,
        request: SaveApprovedEndpointRequest,
    ) -> Result<EndpointView, AppError> {
        let existing_id = request.endpoint.id.clone();
        let endpoint = ApprovedEndpoint::try_from(request.endpoint)?;
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        self.check_definition_revision(&data, request.expected_config_revision)?;
        let mut next = data.definitions.clone();
        let endpoints = &mut next.local.approved_endpoints;
        let id = if let Some(id) = existing_id {
            if !endpoints.contains_key(&id) {
                return Err(missing_endpoint());
            }
            id
        } else {
            if endpoints.len() >= MAX_ENDPOINTS {
                return Err(AppError::new(
                    "INVALID_ENDPOINT",
                    "The approved endpoint limit was reached",
                ));
            }
            Uuid::new_v4().to_string()
        };
        let view = endpoint.view(&id, true);
        endpoints.insert(id, endpoint);
        next.revision = data.config_revision + 1;
        self.require_edit_safe(&data, &next)?;
        self.commit_definitions(&mut data, next, None)?;
        Ok(view)
    }

    pub fn remove_approved_endpoint(
        &self,
        request: RemoveApprovedEndpointRequest,
    ) -> Result<(), AppError> {
        let mut data = self.data.lock().unwrap();
        self.reconcile_definition_commit(&mut data)?;
        self.check_definition_revision(&data, request.expected_config_revision)?;
        let mut next = data.definitions.clone();
        next.local
            .approved_endpoints
            .remove(&request.id)
            .ok_or_else(missing_endpoint)?;
        next.revision = data.config_revision + 1;
        self.require_edit_safe(&data, &next)?;
        self.commit_definitions(&mut data, next, None)
    }

    pub async fn observe_approved_endpoint(
        &self,
        id: &str,
    ) -> Result<EndpointObservation, AppError> {
        self.observe_endpoint(id, None).await
    }

    pub(super) async fn observe_local_readiness_endpoint(
        &self,
        id: &str,
        key: &crate::instance::InstanceKey,
        generation: &str,
    ) -> Result<EndpointObservation, AppError> {
        self.observe_endpoint(id, Some((key, generation))).await
    }

    async fn observe_endpoint(
        &self,
        id: &str,
        scope: Option<(&crate::instance::InstanceKey, &str)>,
    ) -> Result<EndpointObservation, AppError> {
        let (endpoint, scoped_socket) = {
            let data = self.data.lock().unwrap();
            let endpoint = data
                .definitions
                .local
                .approved_endpoints
                .get(id)
                .ok_or_else(missing_endpoint)?;
            if scope.is_some_and(|(key, generation)| {
                !data.allows_local_http_endpoint(key, generation, &endpoint.view(id, true))
            }) {
                return Err(AppError::new(
                    "ENDPOINT_SCOPE_MISMATCH",
                    "The approved endpoint does not match this lab generation's TCP allocation",
                ));
            }
            let scoped_socket = scope
                .filter(|(key, _)| data.is_isolated_lab(key.lab_id()))
                .map(|(key, generation)| {
                    let view = endpoint.view(id, true);
                    view.host
                        .parse::<std::net::IpAddr>()
                        .map(|address| (key, generation, (address, view.port).into()))
                        .map_err(|_| {
                            AppError::new(
                                "ENDPOINT_SCOPE_MISMATCH",
                                "The approved endpoint does not have an exact IP address",
                            )
                        })
                })
                .transpose()?;
            (endpoint.clone(), scoped_socket)
        };
        let listener = match scoped_socket {
            Some((key, generation, socket)) => Some(
                self.owned_tcp_proof(key, generation, socket)
                    .await
                    .ok_or_else(|| {
                        AppError::new(
                            "ENDPOINT_LISTENER_UNVERIFIED",
                            "The lab generation does not own the approved endpoint listener",
                        )
                    })?,
            ),
            None => None,
        };
        let observation = endpoint.observe(id).await;
        if let Some((key, generation, socket)) = scoped_socket {
            if self.owned_tcp_proof(key, generation, socket).await != listener {
                return Err(AppError::new(
                    "ENDPOINT_CHANGED",
                    "The lab generation's endpoint listener changed during observation",
                ));
            }
        }
        let data = self.data.lock().unwrap();
        if data.definitions.local.approved_endpoints.get(id) != Some(&endpoint)
            || scope.is_some_and(|(key, generation)| {
                !data.allows_local_http_endpoint(key, generation, &endpoint.view(id, true))
            })
        {
            return Err(AppError::new(
                "ENDPOINT_CHANGED",
                "The endpoint approval or lab allocation changed during observation",
            ));
        }
        observation
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approved_endpoints::{EndpointApproval, EndpointScheme};
    use crate::instance::InstanceKey;
    use crate::lab_isolation::lab_records::LabCreateRequest;

    #[tokio::test]
    async fn an_approved_http_endpoint_without_the_lab_generation_allocation_is_rejected() {
        let directory = std::env::temp_dir().join(format!("h-{}", Uuid::new_v4().simple()));
        let app = HandyApplication::open(directory.clone()).unwrap();
        let lab = app
            .create_lab(LabCreateRequest {
                name: "Readiness test".into(),
                expected_session_id: app.changes.session_id.clone(),
                request_id: Uuid::new_v4().to_string(),
            })
            .unwrap();
        let endpoint = app
            .save_approved_endpoint(SaveApprovedEndpointRequest {
                endpoint: EndpointApproval {
                    id: None,
                    name: "Other lab".into(),
                    scheme: EndpointScheme::Http,
                    host: "127.0.0.1".into(),
                    port: 54321,
                    path: "/health".into(),
                },
                expected_config_revision: app.snapshot().config_revision,
            })
            .unwrap();
        let key = InstanceKey::new(&lab.lab_id, "fixture");
        let error = app
            .observe_local_readiness_endpoint(&endpoint.id, &key, "another-generation")
            .await
            .unwrap_err();
        assert_eq!(error.code, "ENDPOINT_SCOPE_MISMATCH");
        crate::core_tests::close_profile(app, &directory).await;
    }
}
