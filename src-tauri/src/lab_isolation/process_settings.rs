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
