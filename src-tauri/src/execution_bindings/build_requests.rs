use super::image_catalog_app::ImageCatalogScope;
use super::local_build::BuildRecipe;
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageBuildPreviewRequest {
    #[serde(flatten)]
    pub scope: ImageCatalogScope,
    pub binding_id: String,
    pub expected_session_id: String,
    pub recipe: BuildRecipe,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ImageBuildApprovalRequest {
    pub preview_id: String,
    pub recipe_digest: String,
    pub expected_session_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageBuildApplyRequest {
    pub preview_id: String,
    pub recipe_digest: String,
    pub expected_session_id: String,
    pub request_id: String,
}
