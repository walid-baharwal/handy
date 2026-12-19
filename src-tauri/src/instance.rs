pub const DEFAULT_LAB_ID: &str = "default";

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct InstanceKey {
    lab_id: String,
    command_id: String,
}

impl InstanceKey {
    pub fn new(lab_id: &str, command_id: &str) -> Self {
        Self {
            lab_id: lab_id.into(),
            command_id: command_id.into(),
        }
    }

    pub fn default_for(command_id: &str) -> Self {
        Self::new(DEFAULT_LAB_ID, command_id)
    }

    pub fn lab_id(&self) -> &str {
        &self.lab_id
    }

    pub fn command_id(&self) -> &str {
        &self.command_id
    }

    /// The length prefix delimits the lab by byte length regardless of ID contents.
    pub fn encoded(&self) -> String {
        format!("{}:{}{}", self.lab_id.len(), self.lab_id, self.command_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_encoding_distinguishes_ambiguous_pairs() {
        assert_ne!(
            InstanceKey::new("á", ":api").encoded(),
            InstanceKey::new("á:", "api").encoded()
        );
        assert_eq!(InstanceKey::default_for("api").encoded(), "7:defaultapi");
    }
}
