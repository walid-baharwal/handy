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
        let endpoint = self
            .data
            .lock()
            .unwrap()
            .definitions
            .local
            .approved_endpoints
            .get(id)
            .cloned()
            .ok_or_else(missing_endpoint)?;
        let observation = endpoint.observe(id).await;
        if self
            .data
            .lock()
            .unwrap()
            .definitions
            .local
            .approved_endpoints
            .get(id)
            != Some(&endpoint)
        {
            return Err(AppError::new(
                "ENDPOINT_CHANGED",
                "The endpoint approval changed during observation",
            ));
        }
        observation
    }
}
