use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct AdminApiError {
    pub error: String,
}

#[derive(Serialize, Deserialize)]
pub struct CreateProjectReq {
    pub project_id: String,
    pub full_project_name: String,
    pub namespace: String,
    pub fqdn: String,
}

#[derive(Serialize, Deserialize)]
pub struct DeleteProjectReq {
    pub project_id: String,
}

#[derive(Serialize, Deserialize)]
pub struct GetCertificatesReq {
    pub project_id: String,
}

#[derive(Serialize, Deserialize)]
pub struct AddCertificateReq {
    pub project_id: String,
    pub domain: String,
}

#[derive(Serialize, Deserialize)]
pub struct DeleteCertificateReq {
    pub project_id: String,
    pub domain: String,
}
