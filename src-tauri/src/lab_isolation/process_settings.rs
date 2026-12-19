use super::dependency_ports::DependencyPortBinding;
use super::port_leases::PortRequest;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabProcessBinding {
    pub worktree_binding_id: String,
    pub data_variable: String,
    #[serde(default)]
    pub ports: Vec<LabPortBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependency_ports: Vec<DependencyPortBinding>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabPortBinding {
    pub variable: String,
    pub request: PortRequest,
}

impl LabProcessBinding {
    pub fn valid(&self) -> bool {
        if self.worktree_binding_id.is_empty()
            || self.worktree_binding_id.len() > 128
            || self.ports.len() > 16
            || self.dependency_ports.len() > 32
        {
            return false;
        }
        let mut variables = BTreeSet::new();
        let mut names = BTreeSet::new();
        valid_variable(&self.data_variable)
            && variables.insert(&self.data_variable)
            && self.ports.iter().all(|port| {
                valid_variable(&port.variable)
                    && variables.insert(&port.variable)
                    && names.insert(&port.request.name)
                    && (port.request.address.is_loopback() || port.request.address.is_unspecified())
            })
            && self.dependency_ports.iter().all(|port| {
                !port.service_id.is_empty()
                    && port.service_id.len() <= 128
                    && !port.port_name.is_empty()
                    && port.port_name.len() <= 64
                    && valid_variable(&port.host_variable)
                    && valid_variable(&port.port_variable)
                    && variables.insert(&port.host_variable)
                    && variables.insert(&port.port_variable)
            })
    }
}

fn valid_variable(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 64
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_uppercase() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}
